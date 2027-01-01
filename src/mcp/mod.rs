//! Minimal standards-compliant stdio MCP server.
//!
//! Every tool call is forwarded to the running Hub HTTP API through
//! [`ApiClient`]. This process never opens the SQLite database and therefore
//! cannot diverge from the server's committed state or SSE stream.
//!
//! Architect mode (`--role architect`, the default) exposes the full review
//! toolset and keeps the historical `mcp-architect` client marker. Lead mode
//! (`--role lead --work-package-id <id>`) exposes only four hard-bound
//! delivery tools (`hub_get_context`, `hub_submit`, `hub_save_handoff`,
//! `hub_escalate`), sends the `mcp-lead` client marker, and rejects every
//! other tool before any HTTP request is made.

mod tools;

use std::io::ErrorKind;

use clap::ValueEnum;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::cli::client::ApiClient;
use crate::model::MCP_ARCHITECT_CLIENT;
use tools::{ToolError, call_tool};

/// Client marker sent by the stdio MCP proxy in `--role lead` mode.
pub const MCP_LEAD_CLIENT: &str = "mcp-lead";

/// Seat exposed by one stdio MCP proxy process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum McpRole {
    /// Full review proxy, preserving the historical 12-tool behavior.
    #[default]
    Architect,
    /// Hard-bound delivery seat exposing only the four `hub_*` delivery tools.
    Lead,
}

/// Host-provided binding for a lead-mode proxy. The identifiers are fixed at
/// process start and can never be supplied or forged by the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadBinding {
    pub work_package_id: u64,
    pub session_id: Option<String>,
}

/// Validated process-level MCP options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpOptions {
    pub role: McpRole,
    pub binding: Option<LeadBinding>,
}

impl McpOptions {
    /// Resolve CLI/env inputs into validated options. Architect mode ignores
    /// any bindings so existing invocations stay byte-for-byte compatible.
    /// Lead mode requires a present, positive work package id and fails fast
    /// otherwise; the session id is optional at startup but required for
    /// `hub_save_handoff`.
    pub fn from_parts(
        role: McpRole,
        work_package_id: Option<u64>,
        session_id: Option<String>,
    ) -> Result<Self, String> {
        match role {
            McpRole::Architect => Ok(Self {
                role,
                binding: None,
            }),
            McpRole::Lead => {
                let Some(work_package_id) = work_package_id else {
                    return Err(
                        "invalid MCP configuration: --role lead requires --work-package-id <positive integer> (or AGENT_HUB_WORK_PACKAGE_ID)"
                            .to_owned(),
                    );
                };
                if work_package_id == 0 {
                    return Err(
                        "invalid MCP configuration: --work-package-id must be a positive integer, got 0"
                            .to_owned(),
                    );
                }
                let session_id = session_id
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty());
                Ok(Self {
                    role,
                    binding: Some(LeadBinding {
                        work_package_id,
                        session_id,
                    }),
                })
            }
        }
    }

    pub fn client_kind(&self) -> &'static str {
        match self.role {
            McpRole::Architect => MCP_ARCHITECT_CLIENT,
            McpRole::Lead => MCP_LEAD_CLIENT,
        }
    }
}

#[derive(Debug, Default)]
struct ServerState {
    initialized: bool,
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn initialize_result(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("2024-11-05");
    json!({
        "protocolVersion": requested,
        "capabilities": {
            "tools": {
                "listChanged": false
            }
        },
        "serverInfo": {
            "name": "agent-hub",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": "Agent Hub MCP is a thin proxy to the local agent-hub HTTP API. Start `agent-hub serve` first (default http://127.0.0.1:7788)."
    })
}

fn tool_result(value: &Value) -> Value {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn tool_error_result(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true
    })
}

async fn handle_message(
    client: &ApiClient,
    options: &McpOptions,
    state: &mut ServerState,
    message: Value,
) -> Option<Value> {
    let Some(object) = message.as_object() else {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    };
    let id = object.get("id").cloned();
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Some(rpc_error(
            id.unwrap_or(Value::Null),
            -32600,
            "Invalid Request",
        ));
    };
    let params = object.get("params").cloned().unwrap_or_else(|| json!({}));

    if id.is_none() {
        // Notifications never receive a response. The initialized notification
        // is intentionally idempotent; unknown notifications are ignored.
        if method == "notifications/initialized" {
            state.initialized = true;
        }
        return None;
    }
    let id = id.unwrap_or(Value::Null);
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(rpc_error(
            id,
            -32600,
            "Invalid Request: jsonrpc must be 2.0",
        ));
    }

    match method {
        "initialize" => {
            state.initialized = true;
            Some(rpc_result(id, initialize_result(&params)))
        }
        "ping" => Some(rpc_result(id, json!({}))),
        "tools/list" => {
            if !state.initialized {
                return Some(rpc_error(id, -32002, "Server not initialized"));
            }
            Some(rpc_result(
                id,
                json!({ "tools": tools::definitions(options.role) }),
            ))
        }
        "tools/call" => {
            if !state.initialized {
                return Some(rpc_error(id, -32002, "Server not initialized"));
            }
            let Some(params_object) = params.as_object() else {
                return Some(rpc_error(id, -32602, "Invalid params: expected an object"));
            };
            let Some(name) = params_object.get("name").and_then(Value::as_str) else {
                return Some(rpc_error(
                    id,
                    -32602,
                    "Invalid params: tools/call requires a string name",
                ));
            };
            let arguments = params_object
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                return Some(rpc_error(
                    id,
                    -32602,
                    "Invalid params: arguments must be a JSON object",
                ));
            }
            match call_tool(
                client,
                options.role,
                options.binding.as_ref(),
                name,
                arguments,
            )
            .await
            {
                Ok(value) => Some(rpc_result(id, tool_result(&value))),
                Err(ToolError::InvalidParams(message)) => {
                    Some(rpc_error(id, -32602, format!("Invalid params: {message}")))
                }
                Err(ToolError::Backend(error)) => {
                    Some(rpc_result(id, tool_error_result(error.to_string())))
                }
            }
        }
        other => Some(rpc_error(id, -32601, format!("Method not found: {other}"))),
    }
}

async fn handle_line(
    client: &ApiClient,
    options: &McpOptions,
    state: &mut ServerState,
    line: &str,
) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(error) => {
            return Some(rpc_error(
                Value::Null,
                -32700,
                format!("Parse error: {error}"),
            ));
        }
    };
    if let Value::Array(items) = message {
        if items.is_empty() {
            return Some(rpc_error(
                Value::Null,
                -32600,
                "Invalid Request: empty batch",
            ));
        }
        let mut responses = Vec::new();
        for item in items {
            if let Some(response) = handle_message(client, options, state, item).await {
                responses.push(response);
            }
        }
        return if responses.is_empty() {
            None
        } else {
            Some(Value::Array(responses))
        };
    }
    handle_message(client, options, state, message).await
}

async fn write_response(stdout: &mut tokio::io::Stdout, response: &Value) -> Result<(), String> {
    let mut text = serde_json::to_string(response)
        .map_err(|error| format!("cannot encode JSON-RPC response: {error}"))?;
    text.push('\n');
    stdout
        .write_all(text.as_bytes())
        .await
        .map_err(|error| format!("cannot write to stdout: {error}"))?;
    stdout
        .flush()
        .await
        .map_err(|error| format!("cannot flush stdout: {error}"))
}

/// Run the historical architect-mode stdio proxy.
pub async fn serve(url: &str) -> Result<(), String> {
    let options = McpOptions::from_parts(McpRole::Architect, None, None)?;
    serve_with_options(url, options).await
}

/// Run the stdio proxy with validated role and binding options.
pub async fn serve_with_options(url: &str, options: McpOptions) -> Result<(), String> {
    let client = ApiClient::with_client_kind(url, options.client_kind())
        .map_err(|error| error.to_string())?;
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::stdout();
    let mut state = ServerState::default();
    loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) if error.kind() == ErrorKind::InvalidData => {
                return Err(format!("stdin is not valid UTF-8: {error}"));
            }
            Err(error) => return Err(format!("cannot read stdin: {error}")),
        };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = handle_line(&client, &options, &mut state, &line).await {
            write_response(&mut stdout, &response).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_options_architect_default_remains_compatible() {
        let options =
            McpOptions::from_parts(McpRole::Architect, Some(35), Some("sid".into())).unwrap();
        assert_eq!(options.role, McpRole::Architect);
        assert!(options.binding.is_none());
        assert_eq!(options.client_kind(), "mcp-architect");
    }

    #[test]
    fn mcp_options_lead_requires_positive_work_package_id() {
        let missing = McpOptions::from_parts(McpRole::Lead, None, Some("sid".into())).unwrap_err();
        assert!(missing.contains("--role lead"), "{missing}");
        assert!(missing.contains("--work-package-id"), "{missing}");

        let zero = McpOptions::from_parts(McpRole::Lead, Some(0), Some("sid".into())).unwrap_err();
        assert!(zero.contains("positive integer"), "{zero}");

        let options = McpOptions::from_parts(McpRole::Lead, Some(35), Some("  sid-1  ".into()))
            .expect("valid lead options");
        assert_eq!(options.role, McpRole::Lead);
        assert_eq!(options.client_kind(), "mcp-lead");
        assert_eq!(
            options.binding,
            Some(LeadBinding {
                work_package_id: 35,
                session_id: Some("sid-1".into()),
            })
        );

        let blank = McpOptions::from_parts(McpRole::Lead, Some(35), Some("   ".into())).unwrap();
        assert_eq!(
            blank.binding,
            Some(LeadBinding {
                work_package_id: 35,
                session_id: None,
            })
        );
    }

    #[tokio::test]
    async fn mcp_lead_protocol_lists_four_tools_and_denies_review_tool() {
        // Port 1 is never reachable: if a denied tool leaked to HTTP the
        // response would be a tool-level backend error instead of JSON-RPC.
        let client = ApiClient::new("http://127.0.0.1:1").expect("api client");
        let options =
            McpOptions::from_parts(McpRole::Lead, Some(41), Some("sid-1".into())).unwrap();
        let mut state = ServerState::default();

        let init = handle_message(
            &client,
            &options,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .await
        .expect("initialize response");
        assert_eq!(init["result"]["serverInfo"]["name"], "agent-hub");

        let list = handle_message(
            &client,
            &options,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        )
        .await
        .expect("tools/list response");
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(
            names,
            vec![
                "hub_get_context",
                "hub_submit",
                "hub_save_handoff",
                "hub_escalate"
            ]
        );

        let denied = handle_message(
            &client,
            &options,
            &mut state,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "hub_review_work_package",
                    "arguments": {"work_package_id": 41, "decision": "approve", "comment": "ok"}
                }
            }),
        )
        .await
        .expect("denied response");
        assert_eq!(denied["error"]["code"], -32602, "{denied}");
        assert!(denied.get("result").is_none(), "{denied}");
        let message = denied["error"]["message"].as_str().expect("error message");
        assert!(message.contains("not available in lead role"), "{message}");

        let architect =
            McpOptions::from_parts(McpRole::Architect, None, None).expect("architect options");
        let architect_list = handle_message(
            &client,
            &architect,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {}}),
        )
        .await
        .expect("architect tools/list response");
        let architect_tools = architect_list["result"]["tools"]
            .as_array()
            .expect("tools array");
        assert_eq!(architect_tools.len(), 13);
        let architect_names: Vec<&str> = architect_tools
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name"))
            .collect();
        assert!(
            architect_names.contains(&"hub_list_profiles"),
            "architect toolset must expose hub_list_profiles: {architect_names:?}"
        );
    }
}
