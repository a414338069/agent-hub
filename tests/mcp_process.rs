mod support;

use std::collections::HashSet;
use std::process::Stdio;
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Value, json};
use support::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl McpSession {
    async fn start(base_url: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_agent-hub"))
            .args(["mcp", "--url", base_url])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn agent-hub mcp");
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
        let bytes = timeout(Duration::from_secs(8), self.stdout.read_line(&mut line))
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

    async fn shutdown(&mut self) -> Option<i32> {
        self.stdin.take();
        let status = timeout(Duration::from_secs(8), self.child.wait())
            .await
            .expect("MCP process did not exit after stdin EOF")
            .expect("wait for MCP process");
        status.code()
    }
}

fn success_text(response: &Value) -> Value {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_stdio_handshake_proxies_all_tools_and_reports_errors() {
    let repo = GitRepo::new();
    let server = ChildServer::start().await;
    let http = &server.http;
    let mut mcp = McpSession::start(&http.base).await;

    let init = mcp
        .request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "agent-hub-wp03-test", "version": "1.0"}
            }),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "agent-hub");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    mcp.notify("notifications/initialized", json!({})).await;

    let list = mcp.request(2, "tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 13);
    let names: HashSet<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    let expected: HashSet<&str> = HashSet::from([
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
    ]);
    assert_eq!(names, expected);
    let profiles_tool = tools
        .iter()
        .find(|tool| tool["name"] == "hub_list_profiles")
        .expect("list profiles tool definition");
    assert_eq!(
        profiles_tool["inputSchema"]["required"],
        json!([])
    );
    assert_eq!(
        profiles_tool["inputSchema"]["additionalProperties"],
        json!(false)
    );
    let create_tool = tools
        .iter()
        .find(|tool| tool["name"] == "hub_create_initiative")
        .expect("create initiative tool definition");
    let create_properties = create_tool["inputSchema"]["properties"]
        .as_object()
        .expect("create initiative properties");
    assert!(create_properties.contains_key("profile_id"));
    assert!(create_properties.contains_key("delivery_harnesses"));
    assert_eq!(
        create_tool["inputSchema"]["required"],
        json!(["title", "repo_path", "base_branch", "blueprint_markdown"])
    );
    let technical_tool = tools
        .iter()
        .find(|tool| tool["name"] == "hub_handle_technical_decision")
        .expect("technical decision tool definition");
    let technical_description = technical_tool["description"].as_str().unwrap();
    assert!(technical_description.contains("retry the work package with guidance"));
    assert!(technical_description.contains("escalate the decision to the owner"));
    assert!(technical_description.contains("HTTP 403"));
    assert_eq!(
        technical_tool["inputSchema"]["required"],
        json!(["decision_id", "action"])
    );
    assert_eq!(
        technical_tool["inputSchema"]["properties"]["action"]["enum"],
        json!(["retry_with_guidance", "escalate_to_human"])
    );
    let upsert_tool = tools
        .iter()
        .find(|tool| tool["name"] == "hub_upsert_work_packages")
        .expect("upsert tool definition");
    let upsert_description = upsert_tool["description"].as_str().unwrap();
    assert!(upsert_description.contains("does not update existing packages"));
    assert!(upsert_description.contains("duplicate codes return HTTP 409"));
    let timeline_tool = tools
        .iter()
        .find(|tool| tool["name"] == "hub_get_work_package_timeline")
        .expect("timeline tool definition");
    assert_eq!(
        timeline_tool["inputSchema"]["required"],
        json!(["work_package_id"])
    );
    assert_eq!(
        timeline_tool["inputSchema"]["properties"]["limit"]["default"],
        20
    );
    assert_eq!(
        timeline_tool["inputSchema"]["properties"]["limit"]["maximum"],
        100
    );
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
    }

    let repo_path = repo.repo.to_string_lossy().into_owned();
    let created = mcp
        .request(
            3,
            "tools/call",
            json!({
                "name": "hub_create_initiative",
                "arguments": {
                    "title": "MCP flow",
                    "repo_path": repo_path,
                    "base_branch": "main",
                    "blueprint_markdown": "# MCP blueprint\n"
                }
            }),
        )
        .await;
    let initiative = success_text(&created);
    let initiative_id = initiative["id"].as_i64().expect("initiative id");
    assert_eq!(initiative["status"], "ACTIVE");
    assert!(initiative["profile_id"].is_null());
    assert!(initiative["profile_name"].is_null());
    assert!(initiative["architect_harness"].is_null());
    assert!(initiative["delivery_harnesses"].is_null());

    // The 13th reviewer tool proxies GET /api/harness/profiles. Without a
    // stored prefs file the synthesized default formation is returned.
    let listed_profiles = mcp
        .request(
            27,
            "tools/call",
            json!({"name": "hub_list_profiles", "arguments": {}}),
        )
        .await;
    let listed_profiles = success_text(&listed_profiles);
    let profiles = listed_profiles["profiles"]
        .as_array()
        .expect("profiles array");
    assert_eq!(profiles.len(), 1, "{listed_profiles}");
    assert_eq!(profiles[0]["id"], json!("default"));
    assert_eq!(profiles[0]["name"], json!("默认编队"));
    assert_eq!(profiles[0]["architect_harness"], json!("antigravity"));
    assert_eq!(profiles[0]["delivery_harnesses"], json!(["dsh_desktop"]));
    assert_eq!(
        listed_profiles["seats"]["profiles"][0]["id"],
        json!("default"),
        "the proxy returns the full GET /api/harness/profiles payload: {listed_profiles}"
    );

    let got_initiative = mcp
        .request(
            4,
            "tools/call",
            json!({
                "name": "hub_get_initiative",
                "arguments": {"id": initiative_id}
            }),
        )
        .await;
    assert_eq!(success_text(&got_initiative)["title"], "MCP flow");

    let upserted = mcp
        .request(
            5,
            "tools/call",
            json!({
                "name": "hub_upsert_work_packages",
                "arguments": {
                    "initiative_id": initiative_id,
                    "work_packages": [{
                        "code": "MCP-WP",
                        "title": "MCP work package",
                        "description": "created through MCP",
                        "verify_cmd": "echo VERIFY-MCP-OK"
                    }]
                }
            }),
        )
        .await;
    let packages = success_text(&upserted);
    let work_package_id = packages[0]["id"].as_i64().expect("work package id");
    assert_eq!(packages[0]["status"], "DRAFT");

    let got_package = mcp
        .request(
            6,
            "tools/call",
            json!({
                "name": "hub_get_work_package",
                "arguments": {"id": work_package_id}
            }),
        )
        .await;
    let package = success_text(&got_package);
    assert_eq!(package["code"], "MCP-WP");
    assert_eq!(package["status"], "DRAFT");

    let listed = mcp
        .request(
            17,
            "tools/call",
            json!({
                "name": "hub_list_work_packages",
                "arguments": {"initiative_id": initiative_id}
            }),
        )
        .await;
    let listed = success_text(&listed);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["id"], work_package_id);
    let listed_by_alias = mcp
        .request(
            18,
            "tools/call",
            json!({
                "name": "hub_list_work_packages",
                "arguments": {"initiative": initiative_id}
            }),
        )
        .await;
    assert_eq!(success_text(&listed_by_alias), listed);
    let listed_all = mcp
        .request(
            19,
            "tools/call",
            json!({"name": "hub_list_work_packages", "arguments": {}}),
        )
        .await;
    assert_eq!(success_text(&listed_all), listed);

    let timeline_before_submit = mcp
        .request(
            20,
            "tools/call",
            json!({
                "name": "hub_get_work_package_timeline",
                "arguments": {"id": work_package_id}
            }),
        )
        .await;
    let timeline_before_submit = success_text(&timeline_before_submit);
    assert_eq!(timeline_before_submit["work_package_id"], work_package_id);
    assert!(timeline_before_submit["latest_submission"].is_null());
    assert!(
        timeline_before_submit["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event_type"] == "work_package_created")
    );

    let locked = mcp
        .request(
            21,
            "tools/call",
            json!({
                "name": "hub_lock_blueprint",
                "arguments": {"id": initiative_id}
            }),
        )
        .await;
    let locked = success_text(&locked);
    assert_eq!(locked["blueprint_locked"], true);
    let _ = claim_and_commit(http, &repo, &package).await;
    let submitted = submit_for_review(http, work_package_id).await;
    assert_eq!(submitted["status"], "IN_REVIEW");

    let timeline_one = mcp
        .request(
            22,
            "tools/call",
            json!({
                "name": "hub_get_work_package_timeline",
                "arguments": {"work_package_id": work_package_id, "limit": 1}
            }),
        )
        .await;
    let timeline_one = success_text(&timeline_one);
    let events_one = timeline_one["events"].as_array().unwrap();
    assert_eq!(events_one.len(), 1);
    assert_eq!(events_one[0]["event_type"], "gate_passed");
    assert_eq!(
        timeline_one["latest_submission"]["diff_stat"],
        submitted["evidence"]["diff_stat"]
    );
    assert_eq!(
        timeline_one["latest_submission"]["verify_output"],
        submitted["evidence"]["verify_output"]
    );
    assert!(
        timeline_one["latest_submission"]["diff_stat"]
            .as_str()
            .unwrap()
            .contains("MCP-WP.txt")
    );
    assert!(
        timeline_one["latest_submission"]["verify_output"]
            .as_str()
            .unwrap()
            .contains("VERIFY-MCP-OK")
    );

    let timeline_default = mcp
        .request(
            23,
            "tools/call",
            json!({
                "name": "hub_get_work_package_timeline",
                "arguments": {"work_package_id": work_package_id}
            }),
        )
        .await;
    let timeline_default = success_text(&timeline_default);
    let (status, raw_timeline) = http
        .get(&format!("/api/work-packages/{work_package_id}/timeline"))
        .await;
    assert_eq!(status, StatusCode::OK);
    let raw_timeline = raw_timeline.as_array().unwrap();
    let default_events = timeline_default["events"].as_array().unwrap();
    assert_eq!(default_events.len(), raw_timeline.len().min(20));
    let expected_tail = raw_timeline[raw_timeline.len() - default_events.len()..].to_vec();
    assert_eq!(default_events.as_slice(), expected_tail.as_slice());
    assert_eq!(
        timeline_default["latest_submission"]["diff_stat"],
        submitted["evidence"]["diff_stat"]
    );
    assert_eq!(
        timeline_default["latest_submission"]["verify_output"],
        submitted["evidence"]["verify_output"]
    );

    let reviewed = mcp
        .request(
            7,
            "tools/call",
            json!({
                "name": "hub_review_work_package",
                "arguments": {
                    "work_package_id": work_package_id,
                    "decision": "approve",
                    "comment": "approved through MCP"
                }
            }),
        )
        .await;
    let reviewed = success_text(&reviewed);
    assert_eq!(reviewed["status"], "DONE");
    assert_eq!(reviewed["action"], "approved");
    assert_eq!(reviewed["merge"]["outcome"], "merged");

    let completed = mcp
        .request(
            8,
            "tools/call",
            json!({
                "name": "hub_complete_initiative",
                "arguments": {"initiative_id": initiative_id}
            }),
        )
        .await;
    assert_eq!(success_text(&completed)["status"], "COMPLETED");

    let invalid_missing = mcp
        .request(
            9,
            "tools/call",
            json!({"name": "hub_create_initiative", "arguments": {}}),
        )
        .await;
    assert_eq!(invalid_missing["error"]["code"], -32602);
    assert!(invalid_missing.get("result").is_none());
    let invalid_type = mcp
        .request(
            10,
            "tools/call",
            json!({
                "name": "hub_upsert_work_packages",
                "arguments": {"initiative_id": "not-an-integer", "work_packages": []}
            }),
        )
        .await;
    assert_eq!(invalid_type["error"]["code"], -32602);
    let unknown_tool = mcp
        .request(
            11,
            "tools/call",
            json!({"name": "not_a_hub_tool", "arguments": {}}),
        )
        .await;
    assert_eq!(unknown_tool["error"]["code"], -32602);
    let backend_error = mcp
        .request(
            12,
            "tools/call",
            json!({"name": "hub_get_initiative", "arguments": {"id": 999999}}),
        )
        .await;
    assert_eq!(backend_error["result"]["isError"], true);
    assert!(backend_error.get("error").is_none());
    let message = backend_error["result"]["content"][0]["text"]
        .as_str()
        .expect("backend error text");
    assert!(message.contains("404"), "{message}");
    assert!(message.contains("not_found"), "{message}");

    let second = mcp
        .request(
            13,
            "tools/call",
            json!({
                "name": "hub_create_initiative",
                "arguments": {
                    "code": "REQ-MCP-DECISION",
                    "title": "MCP decision flow",
                    "repo_path": repo_path,
                    "base_branch": "main",
                    "blueprint_markdown": "# Decision flow\n",
                    "profile_id": "默认编队"
                }
            }),
        )
        .await;
    let second = success_text(&second);
    assert_eq!(second["profile_id"], json!("default"));
    assert_eq!(second["profile_name"], json!("默认编队"));
    assert_eq!(second["architect_harness"], json!("antigravity"));
    assert_eq!(second["delivery_harnesses"], json!(["dsh_desktop"]));
    let second_id = second["id"].as_i64().unwrap();
    let second_locked = mcp
        .request(
            24,
            "tools/call",
            json!({
                "name": "hub_lock_blueprint",
                "arguments": {"initiative_id": second_id}
            }),
        )
        .await;
    assert_eq!(success_text(&second_locked)["blueprint_locked"], true);
    let upserted = mcp
        .request(
            14,
            "tools/call",
            json!({
                "name": "hub_upsert_work_packages",
                "arguments": {
                    "initiative_id": second_id,
                    "work_packages": [{"code": "MCP-DEC-WP", "title": "Decision package"}]
                }
            }),
        )
        .await;
    let second_package = &success_text(&upserted)[0];
    let second_package_id = second_package["id"].as_i64().unwrap();
    assert_eq!(second_package["status"], "READY_FOR_DEV");
    let second_list = mcp
        .request(
            25,
            "tools/call",
            json!({
                "name": "hub_list_work_packages",
                "arguments": {"initiative_id": second_id}
            }),
        )
        .await;
    let second_list = success_text(&second_list);
    assert_eq!(second_list.as_array().unwrap().len(), 1);
    assert_eq!(second_list[0]["code"], "MCP-DEC-WP");
    let all_list = mcp
        .request(
            26,
            "tools/call",
            json!({"name": "hub_list_work_packages", "arguments": {}}),
        )
        .await;
    let all_list = success_text(&all_list);
    assert_eq!(all_list.as_array().unwrap().len(), 2);
    let listed_codes: HashSet<&str> = all_list
        .as_array()
        .unwrap()
        .iter()
        .map(|package| package["code"].as_str().unwrap())
        .collect();
    assert_eq!(listed_codes, HashSet::from(["MCP-WP", "MCP-DEC-WP"]));

    let decision = mcp
        .request(
            15,
            "tools/call",
            json!({
                "name": "hub_create_decision",
                "arguments": {
                    "work_package_id": second_package_id,
                    "kind": "blueprint_boundary",
                    "seat": "architect",
                    "background": "The blueprint is silent on the storage boundary.",
                    "options": ["Clarify scope", "Cancel package"],
                    "architect_advice": "Clarify before continuing."
                }
            }),
        )
        .await;
    let decision = success_text(&decision);
    assert_eq!(decision["kind"], "BLUEPRINT_BOUNDARY");
    assert_eq!(decision["status"], "OPEN");
    assert_eq!(decision["work_package_id"], second_package_id);

    let (status, blocked_package) = http
        .get(&format!("/api/work-packages/{second_package_id}"))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(blocked_package["status"], "BLOCKED_ON_HUMAN");

    let listed = mcp
        .request(
            16,
            "tools/call",
            json!({
                "name": "hub_list_decisions",
                "arguments": {
                    "status": "OPEN",
                    "work_package_id": second_package_id
                }
            }),
        )
        .await;
    let listed = success_text(&listed);
    let decisions = listed.as_array().expect("decisions array");
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0]["id"], decision["id"]);

    // hub_create_initiative accepts profile_id (matched by id or name) and an
    // explicit delivery_harnesses override; the snapshot is persisted.
    let routed = mcp
        .request(
            28,
            "tools/call",
            json!({
                "name": "hub_create_initiative",
                "arguments": {
                    "code": "REQ-MCP-ROUTED",
                    "title": "MCP routed initiative",
                    "repo_path": repo_path,
                    "base_branch": "main",
                    "blueprint_markdown": "# Routed flow\n",
                    "profile_id": "default",
                    "delivery_harnesses": ["pi_agent", "pi_agent"]
                }
            }),
        )
        .await;
    let routed = success_text(&routed);
    assert_eq!(routed["profile_id"], json!("default"));
    assert_eq!(routed["profile_name"], json!("默认编队"));
    assert_eq!(routed["architect_harness"], json!("antigravity"));
    assert_eq!(routed["delivery_harnesses"], json!(["pi_agent"]));
    let (status, fetched_routed) = http
        .get(&format!("/api/initiatives/{}", routed["id"].as_i64().unwrap()))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched_routed["profile_id"], json!("default"));
    assert_eq!(fetched_routed["delivery_harnesses"], json!(["pi_agent"]));

    // Unknown profiles surface as backend tool errors; malformed arguments
    // remain JSON-RPC invalid-params errors before any HTTP call.
    let unknown_profile = mcp
        .request(
            29,
            "tools/call",
            json!({
                "name": "hub_create_initiative",
                "arguments": {
                    "code": "REQ-MCP-BAD-PROFILE",
                    "title": "bad profile",
                    "repo_path": repo_path,
                    "base_branch": "main",
                    "blueprint_markdown": "# Bad\n",
                    "profile_id": "ghost-profile"
                }
            }),
        )
        .await;
    assert_eq!(unknown_profile["result"]["isError"], true, "{unknown_profile}");
    let message = unknown_profile["result"]["content"][0]["text"]
        .as_str()
        .expect("error text");
    assert!(message.contains("400"), "{message}");
    assert!(message.contains("unknown workflow profile"), "{message}");
    let bad_harness = mcp
        .request(
            30,
            "tools/call",
            json!({
                "name": "hub_create_initiative",
                "arguments": {
                    "title": "bad harness",
                    "repo_path": repo_path,
                    "base_branch": "main",
                    "blueprint_markdown": "# Bad\n",
                    "delivery_harnesses": ["not_a_harness"]
                }
            }),
        )
        .await;
    assert_eq!(bad_harness["error"]["code"], -32602, "{bad_harness}");
    let bad_profiles_args = mcp
        .request(
            31,
            "tools/call",
            json!({"name": "hub_list_profiles", "arguments": {"unexpected": true}}),
        )
        .await;
    assert_eq!(bad_profiles_args["error"]["code"], -32602, "{bad_profiles_args}");

    assert_eq!(mcp.shutdown().await, Some(0));
}
