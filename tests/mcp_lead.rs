mod support;

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method as AxumMethod, StatusCode as AxumStatus, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use reqwest::StatusCode;
use serde_json::{Value, json};
use support::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    client_header: Option<String>,
    body: Value,
}

#[derive(Clone, Default)]
struct MockHubState {
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
}

impl MockHubState {
    fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("mock hub state lock").clone()
    }
}

struct MockHub {
    base: String,
    state: MockHubState,
    handle: tokio::task::JoinHandle<()>,
}

impl MockHub {
    async fn start() -> Self {
        let state = MockHubState::default();
        let app = Router::new()
            .fallback(mock_hub_handler)
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock hub listener");
        let address = listener.local_addr().expect("read mock hub address");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base: format!("http://127.0.0.1:{}", address.port()),
            state,
            handle,
        }
    }
}

impl Drop for MockHub {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn mock_hub_handler(
    State(state): State<MockHubState>,
    method: AxumMethod,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let echo: Value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or(Value::Null)
    };
    let path = uri.path().to_owned();
    let client_header = headers
        .get("x-agent-hub-client")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    state
        .requests
        .lock()
        .expect("mock hub state lock")
        .push(RecordedRequest {
            method: method.as_str().to_owned(),
            path: path.clone(),
            client_header,
            body: echo.clone(),
        });

    match (method.as_str(), path.as_str()) {
        ("GET", "/api/harness/profiles") => Json(json!({
            "profiles": [
                {
                    "id": "pure-dsh",
                    "name": "纯 DSH 闭环",
                    "architect_harness": "dsh_desktop",
                    "delivery_harnesses": ["dsh_desktop"]
                },
                {
                    "id": "pure-pi",
                    "name": "纯 Pi 闭环",
                    "architect_harness": "pi_agent",
                    "delivery_harnesses": ["pi_agent", "claude_code"]
                }
            ],
            "seats": {
                "architect": "dsh_desktop",
                "tech_lead": "dsh_desktop",
                "tech_leads": ["dsh_desktop", "pi_agent", "claude_code"],
                "profiles": [
                    {
                        "id": "pure-dsh",
                        "name": "纯 DSH 闭环",
                        "architect_harness": "dsh_desktop",
                        "delivery_harnesses": ["dsh_desktop"]
                    },
                    {
                        "id": "pure-pi",
                        "name": "纯 Pi 闭环",
                        "architect_harness": "pi_agent",
                        "delivery_harnesses": ["pi_agent", "claude_code"]
                    }
                ]
            },
            "prefs_path": "mock://harness-prefs.json"
        }))
        .into_response(),
        ("POST", "/api/initiatives") => Json(json!({
            "id": 8,
            "code": echo.get("code").cloned().unwrap_or(Value::Null),
            "status": "ACTIVE",
            "profile_id": echo.get("profile_id").cloned().unwrap_or(Value::Null),
            "delivery_harnesses": echo.get("delivery_harnesses").cloned().unwrap_or(Value::Null),
            "echo": echo
        }))
        .into_response(),
        ("GET", "/api/work-packages/41") => Json(json!({
            "id": 41,
            "code": "WP-MOCK",
            "initiative_id": 7,
            "title": "Mock bound package",
            "status": "IN_DEV",
            "claimed_harness": "codex_cli",
            "verify_cmd": "echo MOCK-VERIFY-OK"
        }))
        .into_response(),
        ("GET", "/api/initiatives/7") => Json(json!({
            "id": 7,
            "code": "REQ-MOCK",
            "title": "Mock initiative",
            "blueprint_version": 3,
            "blueprint_locked": true,
            "blueprint_markdown": "# Mock blueprint\n\n- stay in scope\n"
        }))
        .into_response(),
        ("GET", "/api/work-packages/41/handoffs/latest") => (
            AxumStatus::NOT_FOUND,
            Json(json!({
                "error": {
                    "code": "not_found",
                    "message": "work package 41 has no handoff"
                }
            })),
        )
            .into_response(),
        ("GET", "/api/work-packages/41/timeline") => Json(json!([
            {"id": 1, "event_type": "work_package_created", "payload": {}},
            {"id": 2, "event_type": "review_rejected", "payload": {"comment": "fix boundary"}},
            {"id": 3, "event_type": "gate_failed", "payload": {"failure_reasons": ["mcp tests"]}},
            {"id": 4, "event_type": "merge_conflict", "payload": {"detail": "conflict"}},
            {"id": 5, "event_type": "decision_created", "payload": {"code": "DEC-001"}},
            {"id": 6, "event_type": "decision_resolved", "payload": {"comment": "continue"}},
            {"id": 7, "event_type": "gate_passed", "payload": {}}
        ]))
        .into_response(),
        ("POST", "/api/work-packages/41/submit") => Json(json!({
            "id": 41,
            "outcome": "passed",
            "status": "IN_REVIEW"
        }))
        .into_response(),
        ("POST", "/api/work-packages/41/handoffs") => Json(json!({
            "id": 1,
            "work_package_id": 41,
            "version": 1,
            "source_session_id": echo
                .get("source_session_id")
                .cloned()
                .unwrap_or(Value::Null)
        }))
        .into_response(),
        ("POST", "/api/work-packages/41/escalate") => Json(json!({
            "id": 1,
            "code": "DEC-001",
            "work_package_id": 41,
            "status": "OPEN"
        }))
        .into_response(),
        ("POST", "/api/work-packages/41/review") => Json(json!({
            "id": 41,
            "action": "approved",
            "status": "DONE"
        }))
        .into_response(),
        _ => (
            AxumStatus::NOT_FOUND,
            Json(json!({
                "error": {
                    "code": "not_found",
                    "message": format!("route not mocked: {} {}", method.as_str(), path)
                }
            })),
        )
            .into_response(),
    }
}

struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl McpSession {
    async fn start(base_url: &str, extra_args: &[&str], envs: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agent-hub"));
        command
            .arg("mcp")
            .arg("--url")
            .arg(base_url)
            .args(extra_args)
            .env_remove("AGENT_HUB_WORK_PACKAGE_ID")
            .env_remove("AGENT_HUB_SESSION_ID")
            .env_remove("AGENT_HUB_URL")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn agent-hub mcp");
        let stdin = child.stdin.take().expect("piped MCP stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped MCP stdout"));
        Self {
            child,
            stdin: Some(stdin),
            stdout,
        }
    }

    async fn send(&mut self, message: Value) {
        let mut line = serde_json::to_string(&message).expect("encode MCP message");
        line.push('\n');
        let stdin = self.stdin.as_mut().expect("MCP stdin is open");
        stdin
            .write_all(line.as_bytes())
            .await
            .expect("write MCP message");
        stdin.flush().await.expect("flush MCP message");
    }

    async fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .await;
    }

    async fn read(&mut self) -> Value {
        let mut line = String::new();
        let bytes = timeout(Duration::from_secs(10), self.stdout.read_line(&mut line))
            .await
            .expect("timed out waiting for MCP stdout")
            .expect("read MCP stdout");
        assert!(bytes > 0, "MCP process closed stdout before responding");
        serde_json::from_str(line.trim_end()).unwrap_or_else(|error| {
            panic!("MCP stdout line is not JSON ({error}): {line:?}");
        })
    }

    async fn request(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .await;
        let response = self.read().await;
        assert_eq!(response["jsonrpc"], "2.0", "{response}");
        assert_eq!(response["id"], id, "{response}");
        response
    }

    async fn initialize(&mut self) {
        let init = self
            .request(
                1,
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "agent-hub-lead-test", "version": "1.0"}
                }),
            )
            .await;
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18", "{init}");
        assert_eq!(init["result"]["serverInfo"]["name"], "agent-hub", "{init}");
        assert!(
            init["result"]["capabilities"]["tools"].is_object(),
            "{init}"
        );
        self.notify("notifications/initialized", json!({})).await;
    }

    async fn list_tools(&mut self) -> Vec<Value> {
        let response = self.request(2, "tools/list", json!({})).await;
        assert!(
            response.get("error").is_none(),
            "tools/list failed: {response}"
        );
        response["result"]["tools"]
            .as_array()
            .cloned()
            .expect("tools array")
    }

    async fn call(&mut self, id: i64, name: &str, arguments: Value) -> Value {
        self.request(
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        )
        .await
    }

    async fn shutdown(&mut self) -> Option<i32> {
        self.stdin.take();
        let status = timeout(Duration::from_secs(8), self.child.wait())
            .await
            .expect("MCP process did not exit after stdin EOF")
            .expect("wait for MCP process");
        status.code()
    }
}

fn tool_success(response: &Value) -> Value {
    assert!(
        response.get("error").is_none(),
        "unexpected JSON-RPC error: {response}"
    );
    let result = &response["result"];
    assert_eq!(result["isError"], false, "tool call failed: {result}");
    let text = result["content"][0]["text"]
        .as_str()
        .expect("MCP tool result content text");
    serde_json::from_str(text).unwrap_or_else(|error| {
        panic!("MCP tool text was not JSON ({error}): {text:?}");
    })
}

fn tool_rpc_error(response: &Value) -> String {
    assert!(
        response.get("error").is_some(),
        "expected JSON-RPC error, got: {response}"
    );
    assert!(
        response.get("result").is_none(),
        "JSON-RPC error must not carry a result: {response}"
    );
    assert_eq!(response["error"]["code"], -32602, "{response}");
    response["error"]["message"]
        .as_str()
        .expect("error message")
        .to_owned()
}

fn tool_names(tools: &[Value]) -> HashSet<String> {
    tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
        .collect()
}

async fn run_mcp_process(args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent-hub"));
    command
        .arg("mcp")
        .args(args)
        .env_remove("AGENT_HUB_WORK_PACKAGE_ID")
        .env_remove("AGENT_HUB_SESSION_ID")
        .env_remove("AGENT_HUB_URL")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for (key, value) in envs {
        command.env(key, value);
    }
    timeout(Duration::from_secs(15), command.output())
        .await
        .expect("agent-hub mcp did not exit promptly")
        .expect("run agent-hub mcp")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_lead_cli_requires_positive_work_package_id_at_startup() {
    let missing = run_mcp_process(&["--url", "http://127.0.0.1:9", "--role", "lead"], &[]).await;
    assert!(
        !missing.status.success(),
        "lead mode without binding must fail at startup"
    );
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("--role lead"), "stderr: {stderr}");
    assert!(stderr.contains("--work-package-id"), "stderr: {stderr}");

    let zero = run_mcp_process(
        &[
            "--url",
            "http://127.0.0.1:9",
            "--role",
            "lead",
            "--work-package-id",
            "0",
        ],
        &[],
    )
    .await;
    assert!(!zero.status.success());
    let stderr = String::from_utf8_lossy(&zero.stderr);
    assert!(stderr.contains("positive integer"), "stderr: {stderr}");

    let zero_env = run_mcp_process(
        &["--url", "http://127.0.0.1:9", "--role", "lead"],
        &[("AGENT_HUB_WORK_PACKAGE_ID", "0")],
    )
    .await;
    assert!(!zero_env.status.success());
    let stderr = String::from_utf8_lossy(&zero_env.stderr);
    assert!(stderr.contains("positive integer"), "stderr: {stderr}");

    let non_numeric = run_mcp_process(
        &[
            "--url",
            "http://127.0.0.1:9",
            "--role",
            "lead",
            "--work-package-id",
            "not-a-number",
        ],
        &[],
    )
    .await;
    assert!(!non_numeric.status.success());
    let stderr = String::from_utf8_lossy(&non_numeric.stderr);
    assert!(
        stderr.contains("work-package-id") || stderr.contains("WORK_PACKAGE_ID"),
        "stderr: {stderr}"
    );
    assert!(
        stderr.contains("invalid value") || stderr.contains("invalid digit"),
        "stderr: {stderr}"
    );

    let invalid_role =
        run_mcp_process(&["--url", "http://127.0.0.1:9", "--role", "reviewer"], &[]).await;
    assert!(!invalid_role.status.success());
    let stderr = String::from_utf8_lossy(&invalid_role.stderr);
    assert!(
        stderr.contains("architect") && stderr.contains("lead"),
        "stderr: {stderr}"
    );

    // Default architect mode needs no binding and exits cleanly on stdin EOF.
    let architect = run_mcp_process(&["--url", "http://127.0.0.1:9"], &[]).await;
    assert!(
        architect.status.success(),
        "architect mode must stay compatible: {}",
        String::from_utf8_lossy(&architect.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_lead_tools_list_is_isolated_from_architect_tools() {
    let mut lead = McpSession::start(
        "http://127.0.0.1:9",
        &[
            "--role",
            "lead",
            "--work-package-id",
            "41",
            "--session-id",
            "sid-bound",
        ],
        &[],
    )
    .await;
    lead.initialize().await;
    let tools = lead.list_tools().await;
    assert_eq!(tools.len(), 4);
    let names: Vec<&str> = tools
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
    for tool in &tools {
        let name = tool["name"].as_str().expect("tool name");
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object", "{name}");
        assert_eq!(schema["additionalProperties"], false, "{name}");
        let properties = schema["properties"].as_object().expect("properties object");
        for forbidden in ["work_package_id", "session_id", "source_session_id", "id"] {
            assert!(
                !properties.contains_key(forbidden),
                "{name} must not expose {forbidden}"
            );
        }
    }
    let submit = tools
        .iter()
        .find(|tool| tool["name"] == "hub_submit")
        .expect("hub_submit definition");
    assert_eq!(submit["inputSchema"]["required"], json!(["summary"]));
    let handoff = tools
        .iter()
        .find(|tool| tool["name"] == "hub_save_handoff")
        .expect("hub_save_handoff definition");
    assert_eq!(
        handoff["inputSchema"]["required"],
        json!(["progress_summary", "next_actions"])
    );
    assert_eq!(lead.shutdown().await, Some(0));

    // Default architect mode still exposes all 13 tools even when binding env vars exist.
    let mut default_architect = McpSession::start(
        "http://127.0.0.1:9",
        &[],
        &[
            ("AGENT_HUB_WORK_PACKAGE_ID", "41"),
            ("AGENT_HUB_SESSION_ID", "sid"),
        ],
    )
    .await;
    default_architect.initialize().await;
    let architect_tools = default_architect.list_tools().await;
    assert_eq!(architect_tools.len(), 13);
    let expected: HashSet<String> = [
        "hub_create_initiative",
        "hub_upsert_work_packages",
        "hub_get_initiative",
        "hub_lock_blueprint",
        "hub_list_work_packages",
        "hub_get_work_package",
        "hub_get_work_package_timeline",
        "hub_review_work_package",
        "hub_create_decision",
        "hub_list_decisions",
        "hub_handle_technical_decision",
        "hub_complete_initiative",
        "hub_list_profiles",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(tool_names(&architect_tools), expected);
    assert_eq!(default_architect.shutdown().await, Some(0));

    // Explicit --role architect with binding flags also keeps the legacy toolset.
    let mut explicit_architect = McpSession::start(
        "http://127.0.0.1:9",
        &[
            "--role",
            "architect",
            "--work-package-id",
            "41",
            "--session-id",
            "sid",
        ],
        &[],
    )
    .await;
    explicit_architect.initialize().await;
    assert_eq!(explicit_architect.list_tools().await.len(), 13);
    assert_eq!(explicit_architect.shutdown().await, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_lead_denies_review_tools_and_forged_ids_without_any_http() {
    let mock = MockHub::start().await;
    let mut mcp = McpSession::start(
        &mock.base,
        &[
            "--role",
            "lead",
            "--work-package-id",
            "41",
            "--session-id",
            "sid-bound",
        ],
        &[],
    )
    .await;
    mcp.initialize().await;

    let forbidden = [
        (
            "hub_review_work_package",
            json!({"work_package_id": 41, "decision": "approve", "comment": "ok"}),
        ),
        (
            "hub_create_initiative",
            json!({
                "title": "forbidden",
                "repo_path": "/tmp/x",
                "base_branch": "main",
                "blueprint_markdown": "# x"
            }),
        ),
        (
            "hub_upsert_work_packages",
            json!({"initiative_id": 1, "work_packages": [{"title": "x"}]}),
        ),
        ("hub_get_initiative", json!({"id": 7})),
        ("hub_lock_blueprint", json!({"id": 7})),
        ("hub_list_work_packages", json!({})),
        ("hub_get_work_package", json!({"id": 41})),
        (
            "hub_get_work_package_timeline",
            json!({"work_package_id": 41}),
        ),
        (
            "hub_create_decision",
            json!({"work_package_id": 41, "background": "x"}),
        ),
        ("hub_list_decisions", json!({})),
        (
            "hub_handle_technical_decision",
            json!({"decision_id": 1, "action": "retry_with_guidance", "comment": "go"}),
        ),
        ("hub_complete_initiative", json!({"id": 7})),
        ("hub_list_profiles", json!({})),
        ("hub_unknown_tool", json!({})),
    ];
    let mut id = 10;
    for (name, arguments) in forbidden {
        let response = mcp.call(id, name, arguments).await;
        id += 1;
        let message = tool_rpc_error(&response);
        assert!(
            message.contains("not available in lead role"),
            "{name}: {message}"
        );
        assert!(message.contains(name), "{name}: {message}");
    }

    let forged = [
        ("hub_get_context", json!({"work_package_id": 999})),
        ("hub_get_context", json!({"session_id": "forged"})),
        (
            "hub_submit",
            json!({"summary": "x", "work_package_id": 999}),
        ),
        (
            "hub_submit",
            json!({"summary": "x", "source_session_id": "forged"}),
        ),
        (
            "hub_save_handoff",
            json!({
                "progress_summary": "p",
                "next_actions": "n",
                "source_session_id": "forged"
            }),
        ),
        (
            "hub_save_handoff",
            json!({
                "progress_summary": "p",
                "next_actions": "n",
                "session_id": "forged"
            }),
        ),
        (
            "hub_escalate",
            json!({"kind": "high_risk", "reason": "r", "work_package_id": 999}),
        ),
        (
            "hub_escalate",
            json!({"kind": "high_risk", "reason": "r", "session_id": "forged"}),
        ),
    ];
    for (name, arguments) in forged {
        let response = mcp.call(id, name, arguments).await;
        id += 1;
        let message = tool_rpc_error(&response);
        assert!(
            message.contains("invalid tool arguments"),
            "{name}: {message}"
        );
    }

    assert!(
        mock.state.recorded().is_empty(),
        "denied/forged calls must never reach HTTP: {:?}",
        mock.state.recorded()
    );

    // The bound context tool still works and only uses host-bound ids.
    let context = tool_success(&mcp.call(id, "hub_get_context", json!({})).await);
    assert_eq!(context["work_package"]["id"], 41);
    assert_eq!(context["work_package"]["initiative_id"], 7);
    assert_eq!(context["blueprint"]["read_only"], true);
    assert_eq!(context["blueprint"]["initiative_id"], 7);
    assert_eq!(context["blueprint"]["initiative_code"], "REQ-MOCK");
    assert_eq!(context["blueprint"]["initiative_title"], "Mock initiative");
    assert_eq!(context["blueprint"]["version"], 3);
    assert_eq!(context["blueprint"]["locked"], true);
    assert_eq!(
        context["blueprint"]["markdown"],
        "# Mock blueprint\n\n- stay in scope\n"
    );
    assert!(context["latest_handoff"].is_null());
    let feedback = context["feedback"].as_array().expect("feedback array");
    let feedback_types: Vec<&str> = feedback
        .iter()
        .map(|event| event["event_type"].as_str().expect("event type"))
        .collect();
    assert_eq!(
        feedback_types,
        vec![
            "review_rejected",
            "gate_failed",
            "merge_conflict",
            "decision_created",
            "decision_resolved"
        ]
    );

    let recorded = mock.state.recorded();
    let route_keys: Vec<(&str, &str)> = recorded
        .iter()
        .map(|request| (request.method.as_str(), request.path.as_str()))
        .collect();
    assert_eq!(
        route_keys,
        vec![
            ("GET", "/api/work-packages/41"),
            ("GET", "/api/initiatives/7"),
            ("GET", "/api/work-packages/41/handoffs/latest"),
            ("GET", "/api/work-packages/41/timeline"),
        ]
    );
    for request in &recorded {
        assert_eq!(
            request.client_header.as_deref(),
            Some("mcp-lead"),
            "{request:?}"
        );
        assert!(
            !request.path.contains("999") && !request.path.contains("forged"),
            "{request:?}"
        );
    }
    assert_eq!(mcp.shutdown().await, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_lead_four_tools_use_bound_ids_and_lead_client_header() {
    let mock = MockHub::start().await;
    let mut mcp = McpSession::start(
        &mock.base,
        &[
            "--role",
            "lead",
            "--work-package-id",
            "41",
            "--session-id",
            "sid-bound",
        ],
        &[],
    )
    .await;
    mcp.initialize().await;

    let submitted = tool_success(
        &mcp.call(
            3,
            "hub_submit",
            json!({"summary": "实现完成并跑过真实检查"}),
        )
        .await,
    );
    assert_eq!(submitted["outcome"], "passed");
    assert_eq!(submitted["status"], "IN_REVIEW");

    let saved = tool_success(
        &mcp.call(
            4,
            "hub_save_handoff",
            json!({
                "progress_summary": "完成一半",
                "changed_files": ["src/mcp/mod.rs", "src/mcp/tools.rs"],
                "key_decisions": "保持与 pi-hub-bridge 同构",
                "remaining_risks": "待补回环测试",
                "next_actions": "补测试并提交"
            }),
        )
        .await,
    );
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["source_session_id"], "sid-bound");

    let saved_defaults = tool_success(
        &mcp.call(
            5,
            "hub_save_handoff",
            json!({
                "progress_summary": "最小接力单",
                "next_actions": "继续"
            }),
        )
        .await,
    );
    assert_eq!(saved_defaults["source_session_id"], "sid-bound");

    let blueprint = tool_success(
        &mcp.call(
            6,
            "hub_escalate",
            json!({
                "kind": "blueprint_boundary",
                "background": "蓝图缺口",
                "options": ["A", "B"],
                "architect_advice": "选 B"
            }),
        )
        .await,
    );
    assert_eq!(blueprint["status"], "OPEN");
    assert_eq!(blueprint["work_package_id"], 41);

    let anomaly = tool_success(
        &mcp.call(
            7,
            "hub_escalate",
            json!({
                "kind": "execution_anomaly",
                "background": "工具崩溃"
            }),
        )
        .await,
    );
    assert_eq!(anomaly["work_package_id"], 41);

    let high_risk = tool_success(
        &mcp.call(
            8,
            "hub_escalate",
            json!({
                "kind": "high_risk",
                "background": "涉及数据库 schema"
            }),
        )
        .await,
    );
    assert_eq!(high_risk["status"], "OPEN");

    let recorded = mock.state.recorded();
    let request_summary: Vec<(&str, &str)> = recorded
        .iter()
        .map(|request| (request.method.as_str(), request.path.as_str()))
        .collect();
    assert_eq!(
        request_summary,
        vec![
            ("POST", "/api/work-packages/41/submit"),
            ("POST", "/api/work-packages/41/handoffs"),
            ("POST", "/api/work-packages/41/handoffs"),
            ("POST", "/api/work-packages/41/escalate"),
            ("POST", "/api/work-packages/41/escalate"),
            ("POST", "/api/work-packages/41/escalate"),
        ]
    );
    assert_eq!(
        recorded[0].body,
        json!({"summary": "实现完成并跑过真实检查"})
    );
    assert_eq!(
        recorded[1].body,
        json!({
            "source_session_id": "sid-bound",
            "progress_summary": "完成一半",
            "changed_files": ["src/mcp/mod.rs", "src/mcp/tools.rs"],
            "key_decisions": "保持与 pi-hub-bridge 同构",
            "remaining_risks": "待补回环测试",
            "next_actions": "补测试并提交"
        })
    );
    assert_eq!(
        recorded[2].body,
        json!({
            "source_session_id": "sid-bound",
            "progress_summary": "最小接力单",
            "changed_files": [],
            "key_decisions": "",
            "remaining_risks": "",
            "next_actions": "继续"
        })
    );
    assert_eq!(
        recorded[3].body,
        json!({
            "kind": "blueprint_boundary",
            "seat": "lead",
            "background": "蓝图缺口",
            "options": ["A", "B"],
            "architect_advice": "选 B"
        })
    );
    assert_eq!(
        recorded[4].body,
        json!({
            "kind": "execution_anomaly",
            "anomaly": "error",
            "detail": "工具崩溃"
        })
    );
    assert_eq!(
        recorded[5].body,
        json!({
            "kind": "high_risk",
            "reason": "涉及数据库 schema"
        })
    );
    for request in &recorded {
        assert_eq!(
            request.client_header.as_deref(),
            Some("mcp-lead"),
            "{request:?}"
        );
        assert!(
            !request.path.contains("999") && !request.path.contains("forged"),
            "{request:?}"
        );
    }
    assert_eq!(mcp.shutdown().await, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_lead_reads_binding_from_environment_variables() {
    let mock = MockHub::start().await;
    let mut mcp = McpSession::start(
        &mock.base,
        &["--role", "lead"],
        &[
            ("AGENT_HUB_WORK_PACKAGE_ID", "41"),
            ("AGENT_HUB_SESSION_ID", "sid-env"),
        ],
    )
    .await;
    mcp.initialize().await;
    assert_eq!(mcp.list_tools().await.len(), 4);

    let saved = tool_success(
        &mcp.call(
            3,
            "hub_save_handoff",
            json!({
                "progress_summary": "来自环境变量绑定",
                "next_actions": "继续推进"
            }),
        )
        .await,
    );
    assert_eq!(saved["source_session_id"], "sid-env");
    let recorded = mock.state.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].path, "/api/work-packages/41/handoffs");
    assert_eq!(recorded[0].body["source_session_id"], "sid-env");
    assert_eq!(recorded[0].body["progress_summary"], "来自环境变量绑定");
    assert_eq!(recorded[0].body["changed_files"], json!([]));
    assert_eq!(recorded[0].client_header.as_deref(), Some("mcp-lead"));
    assert_eq!(mcp.shutdown().await, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_lead_without_session_id_rejects_handoff_before_http() {
    let mock = MockHub::start().await;
    let mut mcp = McpSession::start(
        &mock.base,
        &["--role", "lead", "--work-package-id", "41"],
        &[],
    )
    .await;
    mcp.initialize().await;
    let response = mcp
        .call(
            3,
            "hub_save_handoff",
            json!({
                "progress_summary": "p",
                "next_actions": "n"
            }),
        )
        .await;
    let message = tool_rpc_error(&response);
    assert!(message.contains("no bound session id"), "{message}");
    assert!(message.contains("AGENT_HUB_SESSION_ID"), "{message}");
    assert!(mock.state.recorded().is_empty());

    let submitted = tool_success(
        &mcp.call(4, "hub_submit", json!({"summary": "still bound"}))
            .await,
    );
    assert_eq!(submitted["outcome"], "passed");
    let recorded = mock.state.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].path, "/api/work-packages/41/submit");
    assert_eq!(recorded[0].client_header.as_deref(), Some("mcp-lead"));
    assert_eq!(mcp.shutdown().await, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_architect_mode_keeps_architect_header_and_review_proxy() {
    let mock = MockHub::start().await;
    let mut mcp = McpSession::start(&mock.base, &[], &[]).await;
    mcp.initialize().await;
    assert_eq!(mcp.list_tools().await.len(), 13);

    let package = tool_success(&mcp.call(3, "hub_get_work_package", json!({"id": 41})).await);
    assert_eq!(package["id"], 41);
    assert_eq!(package["code"], "WP-MOCK");

    let reviewed = tool_success(
        &mcp.call(
            4,
            "hub_review_work_package",
            json!({
                "work_package_id": 41,
                "decision": "approve",
                "comment": "architect ok"
            }),
        )
        .await,
    );
    assert_eq!(reviewed["action"], "approved");

    let recorded = mock.state.recorded();
    let request_summary: Vec<(&str, &str)> = recorded
        .iter()
        .map(|request| (request.method.as_str(), request.path.as_str()))
        .collect();
    assert_eq!(
        request_summary,
        vec![
            ("GET", "/api/work-packages/41"),
            ("POST", "/api/work-packages/41/review"),
        ]
    );
    assert_eq!(
        recorded[1].body,
        json!({"decision": "approve", "comment": "architect ok"})
    );
    for request in &recorded {
        assert_eq!(
            request.client_header.as_deref(),
            Some("mcp-architect"),
            "{request:?}"
        );
    }
    assert_eq!(mcp.shutdown().await, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_lead_four_tools_real_http_closed_loop() {
    let repo = GitRepo::new();
    let server = ChildServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().expect("initiative id");
    let (status, packages) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/work-packages"),
            Some(json!({
                "work_packages": [{
                    "code": "MCP-LEAD-WP",
                    "title": "Lead MCP bound package",
                    "description": "Deliver through the restricted lead MCP proxy",
                    "scope": "src/mcp, src/cli",
                    "non_goals": "harness, runner, desktop, web",
                    "verify_cmd": "echo LEAD-MCP-VERIFY-OK"
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{packages}");
    let package = packages[0].clone();
    let work_package_id = package["id"].as_i64().expect("work package id");
    assert_eq!(package["status"], "READY_FOR_DEV", "{package}");
    let claimed = claim_and_commit(http, &repo, &package).await;
    assert_eq!(claimed["status"], "IN_DEV", "{claimed}");

    let session_id = "mcp-lead-session-1";
    let (status, session) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/sessions"),
            Some(json!({
                "action": "register",
                "harness": "codex",
                "session_id": session_id,
                "seat": "lead",
                "token_used": 0
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    assert_eq!(session["status"], "ACTIVE", "{session}");

    let package_arg = work_package_id.to_string();
    let mut mcp = McpSession::start(
        &http.base,
        &[
            "--role",
            "lead",
            "--work-package-id",
            package_arg.as_str(),
            "--session-id",
            session_id,
        ],
        &[],
    )
    .await;
    mcp.initialize().await;
    assert_eq!(mcp.list_tools().await.len(), 4);

    let context = tool_success(&mcp.call(3, "hub_get_context", json!({})).await);
    assert_eq!(context["work_package"]["id"], work_package_id);
    assert_eq!(context["work_package"]["code"], "MCP-LEAD-WP");
    assert_eq!(context["work_package"]["status"], "IN_DEV");
    assert_eq!(context["work_package"]["initiative_id"], initiative_id);
    assert_eq!(context["blueprint"]["read_only"], true);
    assert_eq!(context["blueprint"]["initiative_id"], initiative_id);
    assert_eq!(context["blueprint"]["initiative_code"], initiative["code"]);
    assert_eq!(
        context["blueprint"]["initiative_title"],
        initiative["title"]
    );
    assert_eq!(
        context["blueprint"]["version"],
        initiative["blueprint_version"]
    );
    assert_eq!(context["blueprint"]["locked"], true);
    assert_eq!(
        context["blueprint"]["markdown"],
        initiative["blueprint_markdown"]
    );
    assert!(context["latest_handoff"].is_null());
    assert_eq!(context["feedback"], json!([]));

    let submitted = tool_success(
        &mcp.call(
            4,
            "hub_submit",
            json!({"summary": "lead MCP real gate submission"}),
        )
        .await,
    );
    assert_eq!(submitted["id"], work_package_id);
    assert_eq!(submitted["outcome"], "passed");
    assert_eq!(submitted["status"], "IN_REVIEW");
    assert_eq!(submitted["evidence"]["passed"], true);
    assert_eq!(
        submitted["evidence"]["verify_cmd"],
        "echo LEAD-MCP-VERIFY-OK"
    );
    assert_eq!(submitted["evidence"]["verify_exit_code"], 0);
    let verify_output = submitted["evidence"]["verify_output"]
        .as_str()
        .expect("verify output");
    assert!(
        verify_output.contains("LEAD-MCP-VERIFY-OK"),
        "{verify_output}"
    );
    let diff_stat = submitted["evidence"]["diff_stat"]
        .as_str()
        .unwrap_or_default();
    assert!(diff_stat.contains("MCP-LEAD-WP.txt"), "{diff_stat}");

    let saved = tool_success(
        &mcp.call(
            5,
            "hub_save_handoff",
            json!({
                "progress_summary": "已完成实现并过门禁",
                "changed_files": ["src/mcp/mod.rs", "src/mcp/tools.rs"],
                "key_decisions": "复用 pi-hub-bridge 契约",
                "remaining_risks": "等待审阅",
                "next_actions": "等待审阅席裁定"
            }),
        )
        .await,
    );
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["source_session_id"], session_id);
    assert_eq!(saved["progress_summary"], "已完成实现并过门禁");
    assert_eq!(
        saved["changed_files"],
        json!(["src/mcp/mod.rs", "src/mcp/tools.rs"])
    );
    assert_eq!(saved["key_decisions"], "复用 pi-hub-bridge 契约");
    assert_eq!(saved["remaining_risks"], "等待审阅");
    assert_eq!(saved["next_actions"], "等待审阅席裁定");

    let (status, sessions) = http
        .get(&format!("/api/work-packages/{work_package_id}/sessions"))
        .await;
    assert_eq!(status, StatusCode::OK, "{sessions}");
    let records = sessions["sessions"].as_array().expect("session array");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["session_id"], session_id);
    assert_eq!(records[0]["status"], "ROTATED");

    let after = tool_success(&mcp.call(6, "hub_get_context", json!({})).await);
    assert_eq!(after["work_package"]["status"], "IN_REVIEW");
    assert_eq!(after["latest_handoff"]["version"], 1);
    assert_eq!(after["latest_handoff"]["source_session_id"], session_id);
    assert_eq!(
        after["latest_handoff"]["progress_summary"],
        "已完成实现并过门禁"
    );
    assert_eq!(
        after["latest_handoff"]["changed_files"],
        json!(["src/mcp/mod.rs", "src/mcp/tools.rs"])
    );
    assert_eq!(after["feedback"], json!([]));

    // Second bound package: escalate through lead MCP and read the decision feedback.
    let (status, packages) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/work-packages"),
            Some(json!({
                "work_packages": [{
                    "code": "MCP-LEAD-ESC",
                    "title": "Lead MCP escalation package"
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{packages}");
    let escalation_package = packages[0].clone();
    let escalation_id = escalation_package["id"]
        .as_i64()
        .expect("escalation package id");
    let (status, claimed_escalation) = http
        .post(&format!("/api/work-packages/{escalation_id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed_escalation}");
    assert_eq!(
        claimed_escalation["status"], "IN_DEV",
        "{claimed_escalation}"
    );

    let escalation_arg = escalation_id.to_string();
    let mut escalation_mcp = McpSession::start(
        &http.base,
        &[
            "--role",
            "lead",
            "--work-package-id",
            escalation_arg.as_str(),
            "--session-id",
            "mcp-lead-session-2",
        ],
        &[],
    )
    .await;
    escalation_mcp.initialize().await;
    let decision = tool_success(
        &escalation_mcp
            .call(
                3,
                "hub_escalate",
                json!({
                    "kind": "blueprint_boundary",
                    "background": "Blueprint does not define the retry budget for this package.",
                    "options": ["Clarify the budget", "Continue with defaults"],
                    "architect_advice": "Clarify the budget before continuing."
                }),
            )
            .await,
    );
    assert_eq!(decision["kind"], "BLUEPRINT_BOUNDARY", "{decision}");
    assert_eq!(decision["status"], "OPEN", "{decision}");
    assert_eq!(decision["work_package_id"], escalation_id, "{decision}");
    assert_eq!(
        decision["background"],
        "Blueprint does not define the retry budget for this package."
    );
    assert_eq!(
        decision["options"],
        json!(["Clarify the budget", "Continue with defaults"])
    );
    assert_eq!(
        decision["architect_advice"],
        "Clarify the budget before continuing."
    );

    let (status, blocked) = http
        .get(&format!("/api/work-packages/{escalation_id}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{blocked}");
    assert_eq!(blocked["status"], "BLOCKED_ON_HUMAN", "{blocked}");

    let escalation_context =
        tool_success(&escalation_mcp.call(4, "hub_get_context", json!({})).await);
    assert_eq!(escalation_context["work_package"]["id"], escalation_id);
    assert_eq!(
        escalation_context["work_package"]["status"],
        "BLOCKED_ON_HUMAN"
    );
    let feedback = escalation_context["feedback"]
        .as_array()
        .expect("feedback array");
    let decision_event = feedback
        .iter()
        .find(|event| event["event_type"] == "decision_created")
        .unwrap_or_else(|| panic!("missing decision_created feedback: {feedback:?}"));
    assert_eq!(
        decision_event["actor"], "lead",
        "blueprint escalation must keep the lead seat: {decision_event}"
    );

    assert_eq!(escalation_mcp.shutdown().await, Some(0));
    assert_eq!(mcp.shutdown().await, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_architect_exposes_hub_list_profiles_and_profile_aware_create() {
    let mock = MockHub::start().await;
    let mut mcp = McpSession::start(&mock.base, &[], &[]).await;
    mcp.initialize().await;

    let tools = mcp.list_tools().await;
    assert_eq!(tools.len(), 13);
    assert!(tool_names(&tools).contains("hub_list_profiles"));
    let profiles_tool = tools
        .iter()
        .find(|tool| tool["name"] == "hub_list_profiles")
        .expect("hub_list_profiles definition");
    assert_eq!(profiles_tool["inputSchema"]["required"], json!([]));
    assert_eq!(
        profiles_tool["inputSchema"]["additionalProperties"],
        json!(false)
    );
    let create_tool = tools
        .iter()
        .find(|tool| tool["name"] == "hub_create_initiative")
        .expect("hub_create_initiative definition");
    assert_eq!(
        create_tool["inputSchema"]["properties"]["profile_id"]["type"],
        json!("string")
    );
    assert_eq!(
        create_tool["inputSchema"]["properties"]["delivery_harnesses"]["type"],
        json!("array")
    );
    assert_eq!(
        create_tool["inputSchema"]["properties"]["delivery_harnesses"]["items"]["enum"],
        json!([
            "antigravity",
            "dsh_desktop",
            "claude_code",
            "codex_cli",
            "pi_agent"
        ])
    );

    // hub_list_profiles is a thin proxy of GET /api/harness/profiles.
    let listed = tool_success(&mcp.call(3, "hub_list_profiles", json!({})).await);
    assert_eq!(listed["profiles"].as_array().unwrap().len(), 2);
    assert_eq!(listed["profiles"][0]["id"], json!("pure-dsh"));
    assert_eq!(listed["profiles"][1]["name"], json!("纯 Pi 闭环"));
    assert_eq!(
        listed["profiles"][1]["delivery_harnesses"],
        json!(["pi_agent", "claude_code"])
    );
    assert_eq!(listed["prefs_path"], json!("mock://harness-prefs.json"));

    // hub_create_initiative forwards the optional profile_id / delivery_harnesses.
    let created = tool_success(
        &mcp.call(
            4,
            "hub_create_initiative",
            json!({
                "title": "Routed via MCP",
                "repo_path": "/tmp/routed-repo",
                "base_branch": "main",
                "blueprint_markdown": "# routed\n",
                "profile_id": "纯 DSH 闭环",
                "delivery_harnesses": ["dsh_desktop", "pi_agent"]
            }),
        )
        .await,
    );
    assert_eq!(created["profile_id"], json!("纯 DSH 闭环"));
    assert_eq!(
        created["delivery_harnesses"],
        json!(["dsh_desktop", "pi_agent"])
    );
    assert_eq!(created["echo"]["profile_id"], json!("纯 DSH 闭环"));
    assert_eq!(
        created["echo"]["delivery_harnesses"],
        json!(["dsh_desktop", "pi_agent"])
    );

    // Legacy args without profiles keep null optional fields and still work.
    let legacy = tool_success(
        &mcp.call(
            5,
            "hub_create_initiative",
            json!({
                "title": "Legacy via MCP",
                "repo_path": "/tmp/legacy-repo",
                "base_branch": "main",
                "blueprint_markdown": "# legacy\n"
            }),
        )
        .await,
    );
    assert!(legacy["echo"]["profile_id"].is_null());
    assert!(legacy["echo"]["delivery_harnesses"].is_null());

    let recorded = mock.state.recorded();
    let route_keys: Vec<(&str, &str)> = recorded
        .iter()
        .map(|request| (request.method.as_str(), request.path.as_str()))
        .collect();
    assert_eq!(
        route_keys,
        vec![
            ("GET", "/api/harness/profiles"),
            ("POST", "/api/initiatives"),
            ("POST", "/api/initiatives"),
        ]
    );
    for request in &recorded {
        assert_eq!(
            request.client_header.as_deref(),
            Some("mcp-architect"),
            "{request:?}"
        );
    }

    // Argument validation happens before HTTP: unexpected fields and unknown
    // harness ids are JSON-RPC invalid-params errors.
    let extra = mcp
        .call(6, "hub_list_profiles", json!({"profile_id": "pure-dsh"}))
        .await;
    let message = tool_rpc_error(&extra);
    assert!(message.contains("invalid tool arguments"), "{message}");
    let forged = mcp
        .call(
            7,
            "hub_create_initiative",
            json!({
                "title": "Forged",
                "repo_path": "/tmp/forged",
                "base_branch": "main",
                "blueprint_markdown": "# forged\n",
                "work_package_id": 999
            }),
        )
        .await;
    let forged_message = tool_rpc_error(&forged);
    assert!(
        forged_message.contains("invalid tool arguments"),
        "{forged_message}"
    );
    let bad_harness = mcp
        .call(
            8,
            "hub_create_initiative",
            json!({
                "title": "Bad harness",
                "repo_path": "/tmp/bad",
                "base_branch": "main",
                "blueprint_markdown": "# bad\n",
                "delivery_harnesses": ["bogus"]
            }),
        )
        .await;
    let bad_harness_message = tool_rpc_error(&bad_harness);
    assert!(
        bad_harness_message.contains("invalid tool arguments"),
        "{bad_harness_message}"
    );
    assert_eq!(
        mock.state.recorded().len(),
        recorded.len(),
        "rejected arguments must not reach HTTP"
    );

    assert_eq!(mcp.shutdown().await, Some(0));
}
