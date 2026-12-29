use std::fmt;

use reqwest::Response;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

use crate::model::{CLIENT_KIND_HEADER, MCP_ARCHITECT_CLIENT};

#[derive(Debug)]
pub enum ClientError {
    InvalidUrl(String),
    Transport(String),
    Http {
        status: u16,
        code: Option<String>,
        message: String,
    },
    Decode(String),
}

impl ClientError {
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Http { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn is_client_http_error(&self) -> bool {
        matches!(self.http_status(), Some(400..=499))
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(message) => write!(f, "invalid hub URL: {message}"),
            Self::Transport(message) => write!(f, "cannot reach agent-hub: {message}"),
            Self::Http {
                status,
                code,
                message,
                ..
            } => match code {
                Some(code) => write!(f, "agent-hub returned HTTP {status} ({code}): {message}"),
                None => write!(f, "agent-hub returned HTTP {status}: {message}"),
            },
            Self::Decode(message) => write!(f, "invalid agent-hub response: {message}"),
        }
    }
}

impl std::error::Error for ClientError {}

pub type ClientResult<T> = Result<T, ClientError>;

#[derive(Clone)]
pub struct ApiClient {
    base: String,
    http: reqwest::Client,
}

impl ApiClient {
    pub fn new(base: &str) -> ClientResult<Self> {
        Self::with_client_kind(base, MCP_ARCHITECT_CLIENT)
    }

    /// Build a client that identifies itself with an explicit
    /// `X-Agent-Hub-Client` marker. Architect-mode callers keep using [`new`],
    /// which sends `mcp-architect`; the lead-mode MCP proxy passes `mcp-lead`.
    pub fn with_client_kind(base: &str, client_kind: &str) -> ClientResult<Self> {
        let base = base.trim().trim_end_matches('/');
        let parsed = url::Url::parse(base)
            .map_err(|error| ClientError::InvalidUrl(format!("{base:?}: {error}")))?;
        if parsed.scheme() != "http" || parsed.host_str().is_none() {
            return Err(ClientError::InvalidUrl(
                "expected an http:// URL with a host".into(),
            ));
        }
        // The API client is the MCP proxy's transport (and the CLI's thin HTTP
        // client); every request identifies itself with a seat marker so the
        // owner-only decision route can hard-reject MCP clients with HTTP 403.
        let header_value = HeaderValue::from_str(client_kind).map_err(|error| {
            ClientError::Transport(format!(
                "invalid X-Agent-Hub-Client value {client_kind:?}: {error}"
            ))
        })?;
        let mut default_headers = HeaderMap::new();
        default_headers.insert(HeaderName::from_static(CLIENT_KIND_HEADER), header_value);
        let http = reqwest::Client::builder()
            .no_proxy()
            .default_headers(default_headers)
            .build()
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        Ok(Self {
            base: base.to_owned(),
            http,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    pub async fn get(&self, path: &str) -> ClientResult<Value> {
        let response = self
            .http
            .get(self.url(path))
            .send()
            .await
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        decode_response(response).await
    }

    pub async fn post(&self, path: &str, body: Option<&Value>) -> ClientResult<Value> {
        let payload = body.cloned().unwrap_or_else(|| serde_json::json!({}));
        let response = self
            .http
            .post(self.url(path))
            .json(&payload)
            .send()
            .await
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        decode_response(response).await
    }

    /// Open the long-lived SSE response. Regular GETs use `get`; this one keeps
    /// the body streaming instead of buffering a JSON value.
    pub async fn get_sse(&self, path_and_query: &str) -> ClientResult<Response> {
        let response = self
            .http
            .get(self.url(path_and_query))
            .header("Accept", "text/event-stream")
            .send()
            .await
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response
            .text()
            .await
            .map_err(|error| ClientError::Transport(error.to_string()))?;
        Err(http_error(status.as_u16(), body))
    }
}

fn http_error(status: u16, body: String) -> ClientError {
    let parsed = serde_json::from_str::<Value>(&body).ok();
    let code = parsed
        .as_ref()
        .and_then(|value| value.pointer("/error/code"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let message = parsed
        .as_ref()
        .and_then(|value| value.pointer("/error/message"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                "empty response body".to_owned()
            } else {
                trimmed.chars().take(512).collect()
            }
        });
    ClientError::Http {
        status,
        code,
        message,
    }
}

async fn decode_response(response: Response) -> ClientResult<Value> {
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|error| ClientError::Transport(error.to_string()))?;
    if !status.is_success() {
        return Err(http_error(status.as_u16(), text));
    }
    serde_json::from_str(&text).map_err(|error| {
        ClientError::Decode(format!(
            "expected JSON ({error}): {}",
            text.chars().take(256).collect::<String>()
        ))
    })
}
