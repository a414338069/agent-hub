//! Minimal standards-compliant stdio MCP server.
//!
//! Every tool call is forwarded to the running Hub HTTP API through
//! [`ApiClient`]. This process never opens the SQLite database and therefore
//! cannot diverge from the server's committed state or SSE stream.

mod tools;

use std::io::ErrorKind;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::cli::client::ApiClient;
use tools::{ToolError, call_tool};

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
            Some(rpc_result(id, json!({ "tools": tools::definitions() })))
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
            match call_tool(client, name, arguments).await {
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

async fn handle_line(client: &ApiClient, state: &mut ServerState, line: &str) -> Option<Value> {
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
            if let Some(response) = handle_message(client, state, item).await {
                responses.push(response);
            }
        }
        return if responses.is_empty() {
            None
        } else {
            Some(Value::Array(responses))
        };
    }
    handle_message(client, state, message).await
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

pub async fn serve(url: &str) -> Result<(), String> {
    let client = ApiClient::new(url).map_err(|error| error.to_string())?;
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
        if let Some(response) = handle_line(&client, &mut state, &line).await {
            write_response(&mut stdout, &response).await?;
        }
    }
    Ok(())
}
