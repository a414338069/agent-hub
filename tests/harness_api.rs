mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_hub::LocalGitEngine;
use agent_hub::harness::HarnessId::{ClaudeCode, CodexCli, DshDesktop, PiAgent};
use agent_hub::harness::assets::BRIDGE_RUNTIME_FILE_COUNT;
use agent_hub::harness::{HarnessEnv, HarnessId, SeatRole};
use agent_hub::server::{self, ServerOptions, SharedGitEngine};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use support::{TestHttp, open_sse};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const DISABLED_MESSAGE: &str = "一键写入仅在桌面端内嵌模式下可用；请使用预览功能复制配置手动应用";
const TOKEN_MISMATCH_MESSAGE: &str = "一键写入请求校验失败：桌面端令牌不匹配。";
const ORIGIN_MISMATCH_MESSAGE: &str = "一键写入请求校验失败：请求来源不是本机桌面端主窗口。";

struct Fixture {
    temp: TempDir,
    http: TestHttp,
    port: u16,
    hub_url: String,
    token: Option<String>,
    harness_env: HarnessEnv,
    handle: JoinHandle<()>,
}

impl Fixture {
    async fn start(token: Option<&str>) -> Self {
        Self::start_with(token, |_| None).await
    }

    async fn start_with(
        token: Option<&str>,
        configure: impl FnOnce(&Path) -> Option<PathBuf>,
    ) -> Self {
        Self::start_with_env(token, configure, |env| env).await
    }

    async fn start_with_env(
        token: Option<&str>,
        configure: impl FnOnce(&Path) -> Option<PathBuf>,
        adjust_env: impl FnOnce(HarnessEnv) -> HarnessEnv,
    ) -> Self {
        let temp = tempfile::tempdir().expect("create fixture temp dir");
        let root = temp.path();
        fs::create_dir_all(root.join("db")).expect("create db dir");
        fs::create_dir_all(root.join("cli")).expect("create cli dir");
        fs::write(root.join("cli").join("agent-hub.exe"), b"").expect("write empty cli binary");
        let dsh_cli_path = configure(root);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fixture listener");
        let port = listener.local_addr().expect("fixture listener addr").port();
        let hub_url = format!("http://127.0.0.1:{port}");
        let harness_env = HarnessEnv::new(
            root.join("home"),
            root.join("local"),
            Some(root.join("dsh")),
            root.join("cli").join("agent-hub.exe"),
            &hub_url,
            root.join("db").join("harness-prefs.json"),
        )
        .with_dsh_cli_path(dsh_cli_path);
        let harness_env = adjust_env(harness_env);
        let options = ServerOptions {
            event_capacity: 128,
            keep_alive_interval: Duration::from_millis(60),
            hub_url: hub_url.clone(),
            desktop_write_token: token.map(str::to_owned),
            harness_env: Some(harness_env.clone()),
            hub_config: None,
            antigravity_brain_dir: None,
        };
        let git: SharedGitEngine = Arc::new(LocalGitEngine::new(root.join("worktrees")));
        let router =
            server::app(root.join("hub.sqlite3"), git, options).expect("build test router");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let http = TestHttp::new(hub_url.clone());
        Self {
            temp,
            http,
            port,
            hub_url,
            token: token.map(str::to_owned),
            harness_env,
            handle,
        }
    }

    fn root(&self) -> &Path {
        self.temp.path()
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        origin: Option<&str>,
        token: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut request = self.http.client.request(method, self.http.url(path));
        if let Some(origin) = origin {
            request = request.header("Origin", origin);
        }
        if let Some(token) = token {
            request = request.header("X-Agent-Hub-Desktop-Token", token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .unwrap_or_else(|error| panic!("HTTP request to {path} failed: {error}"));
        let status = response.status();
        let text = response.text().await.expect("read test response body");
        let value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
        (status, value)
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.request(Method::GET, path, None, None, None).await
    }

    async fn write(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let token = self
            .token
            .as_deref()
            .expect("fixture has a desktop write token");
        self.request(method, path, Some(body), Some(&self.hub_url), Some(token))
            .await
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn directory_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut snapshot = BTreeMap::new();
    collect_snapshot(root, root, &mut snapshot);
    snapshot
}

fn collect_snapshot(root: &Path, current: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries {
        let entry = entry.expect("read dir entry");
        let path = entry.path();
        if entry.file_type().expect("file type").is_dir() {
            collect_snapshot(root, &path, out);
        } else if path.is_file() {
            let relative = path
                .strip_prefix(root)
                .expect("relative snapshot path")
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(relative, fs::read(&path).expect("read snapshot file"));
        }
    }
}

fn harness_roots_snapshot(server: &Fixture) -> BTreeMap<String, Vec<u8>> {
    let root = server.root();
    let mut snapshot = BTreeMap::new();
    for name in ["home", "dsh", "local", "db"] {
        for (relative, bytes) in directory_snapshot(&root.join(name)) {
            snapshot.insert(format!("{name}/{relative}"), bytes);
        }
    }
    snapshot
}

fn full_snapshot(server: &Fixture) -> BTreeMap<String, Vec<u8>> {
    directory_snapshot(server.root())
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create fixture parent dir");
    }
    fs::write(path, content).expect("write fixture file");
}

fn read_json(path: &Path) -> Value {
    let text =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn apply_body(id: HarnessId, seat: SeatRole, dsh_home: Option<&Path>) -> Value {
    json!({
        "harness": id.as_str(),
        "seat": seat.as_str(),
        "dsh_home": dsh_home.map(|path| path.to_string_lossy().into_owned()),
    })
}

fn uninstall_body(id: HarnessId, seat: Option<SeatRole>, dsh_home: Option<&Path>) -> Value {
    json!({
        "harness": id.as_str(),
        "seat": seat.map(SeatRole::as_str),
        "dsh_home": dsh_home.map(|path| path.to_string_lossy().into_owned()),
    })
}

fn assert_harness_unconfigured(item: &Value) {
    if let Some(mcp) = item.get("mcp").filter(|value| !value.is_null()) {
        assert_eq!(mcp["configured"], json!(false), "{item}");
    }
    let skills = item["skills"].as_array().expect("skills array");
    assert!(
        skills
            .iter()
            .all(|skill| skill["installed"] == json!(false)),
        "{item}"
    );
    if let Some(bridge) = item.get("bridge").filter(|value| !value.is_null()) {
        assert_eq!(bridge["released"], json!(false), "{item}");
        assert_eq!(bridge["plugin_installed"], json!(false), "{item}");
        assert_eq!(bridge["plugin_enabled"], json!(false), "{item}");
        assert!(bridge["plugin_spec"].is_null(), "{item}");
        assert_eq!(bridge["is_dev_link"], json!(false), "{item}");
    }
    if let Some(extension) = item.get("extension").filter(|value| !value.is_null()) {
        assert_eq!(extension["installed"], json!(false), "{item}");
        assert_eq!(extension["files"], json!(0), "{item}");
        assert_eq!(extension["released"], json!(false), "{item}");
    }
    if let Some(worker) = item.get("worker").filter(|value| !value.is_null()) {
        assert_eq!(worker["installed"], json!(false), "{item}");
        assert_eq!(worker["files"], json!(0), "{item}");
        assert_eq!(worker["released"], json!(false), "{item}");
    }
}

fn assert_entry_has_hub_url(entry: &Value, hub_url: &str) {
    assert!(entry.is_object(), "{entry}");
    let args = entry["args"].as_array().expect("args array");
    assert!(
        args.iter().any(|arg| arg.as_str() == Some(hub_url)),
        "expected args to contain {hub_url}: {entry}"
    );
}

#[tokio::test]
async fn writes_are_disabled_without_a_desktop_token() {
    let server = Fixture::start(None).await;
    let before = harness_roots_snapshot(&server);
    let cases = [
        (
            Method::PUT,
            "/api/harness/seats",
            json!({"architect": "antigravity", "tech_lead": "dsh_desktop", "dsh_home": null}),
        ),
        (
            Method::PUT,
            "/api/harness/profiles",
            json!({"profiles": [{
                "id": "pure-dsh",
                "name": "纯 DSH 闭环",
                "architect_harness": "dsh_desktop",
                "delivery_harnesses": ["dsh_desktop"]
            }]}),
        ),
        (
            Method::POST,
            "/api/harness/apply",
            json!({"harness": "antigravity", "seat": "architect", "dsh_home": null}),
        ),
        (
            Method::POST,
            "/api/harness/uninstall",
            json!({"harness": "antigravity", "seat": null, "dsh_home": null}),
        ),
    ];
    for (method, path, body) in cases {
        let (status, response) = server
            .request(
                method,
                path,
                Some(body),
                Some(server.hub_url.as_str()),
                Some(TOKEN),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {response}");
        assert_eq!(
            response["error"]["code"], "desktop_write_disabled",
            "{path}: {response}"
        );
        assert_eq!(
            response["error"]["message"], DISABLED_MESSAGE,
            "{path}: {response}"
        );
    }
    assert_eq!(
        harness_roots_snapshot(&server),
        before,
        "disabled writes must not touch disk"
    );
    assert!(directory_snapshot(&server.root().join("home")).is_empty());
    assert!(directory_snapshot(&server.root().join("dsh")).is_empty());
    assert!(directory_snapshot(&server.root().join("local")).is_empty());

    let (status, body) = server.get("/api/harness/status").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["write_enabled"], json!(false));
}

#[tokio::test]
async fn write_routes_require_matching_token_and_exact_origin() {
    let server = Fixture::start(Some(TOKEN)).await;
    let before = harness_roots_snapshot(&server);
    let other_origin = format!("http://127.0.0.1:{}", server.port.wrapping_add(1));
    let routes = [
        (
            Method::PUT,
            "/api/harness/seats",
            json!({"architect": "antigravity", "tech_lead": "dsh_desktop", "dsh_home": null}),
        ),
        (
            Method::PUT,
            "/api/harness/profiles",
            json!({"profiles": [{
                "id": "pure-pi",
                "name": "纯 Pi 闭环",
                "architect_harness": "pi_agent",
                "delivery_harnesses": ["pi_agent"]
            }]}),
        ),
        (
            Method::POST,
            "/api/harness/apply",
            json!({"harness": "antigravity", "seat": "architect", "dsh_home": null}),
        ),
        (
            Method::POST,
            "/api/harness/uninstall",
            json!({"harness": "antigravity", "seat": null, "dsh_home": null}),
        ),
    ];
    for (method, path, body) in routes {
        let cases: Vec<(&str, Option<&str>, Option<&str>, &str)> = vec![
            (
                "wrong token",
                Some(server.hub_url.as_str()),
                Some("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"),
                TOKEN_MISMATCH_MESSAGE,
            ),
            ("missing origin", None, Some(TOKEN), ORIGIN_MISMATCH_MESSAGE),
            (
                "foreign origin",
                Some("http://evil.test"),
                Some(TOKEN),
                ORIGIN_MISMATCH_MESSAGE,
            ),
            (
                "other port origin",
                Some(other_origin.as_str()),
                Some(TOKEN),
                ORIGIN_MISMATCH_MESSAGE,
            ),
        ];
        for (label, origin, token, expected_message) in cases {
            let (status, response) = server
                .request(method.clone(), path, Some(body.clone()), origin, token)
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path} {label}: {response}");
            assert_eq!(
                response["error"]["code"], "desktop_write_forbidden",
                "{path} {label}: {response}"
            );
            assert_eq!(
                response["error"]["message"], expected_message,
                "{path} {label}: {response}"
            );
        }
    }
    assert_eq!(
        harness_roots_snapshot(&server),
        before,
        "rejected writes must not touch disk"
    );
    assert!(!server.harness_env.prefs_path.exists());
}

#[tokio::test]
async fn harness_full_flow_probe_preview_apply_and_uninstall() {
    let server = Fixture::start(Some(TOKEN)).await;
    let root = server.root();
    let dsh_home = root.join("dsh");

    let (status_code, initial) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{initial}");
    assert_eq!(initial["write_enabled"], json!(true));
    assert_eq!(initial["hub_url"], json!(server.hub_url));
    assert_eq!(
        initial["cli_path"],
        json!(server.harness_env.cli_path.to_string_lossy().into_owned())
    );
    assert_eq!(initial["cli_exists"], json!(true));
    assert_eq!(initial["sse_subscribers"], json!(0));
    assert_eq!(initial["seats"]["architect"], json!("antigravity"));
    assert_eq!(initial["seats"]["tech_lead"], json!("dsh_desktop"));
    assert_eq!(initial["seats"]["tech_leads"], json!(["dsh_desktop"]));
    assert_eq!(
        initial["seats"]["profiles"],
        json!([{
            "id": "default",
            "name": "默认编队",
            "architect_harness": "antigravity",
            "delivery_harnesses": ["dsh_desktop"]
        }])
    );
    assert_eq!(
        initial["seats"]["pi_agent_dir"],
        json!(
            root.join("home")
                .join(".pi")
                .join("agent")
                .to_string_lossy()
                .into_owned()
        )
    );
    assert_eq!(
        initial["seats"]["dsh_home"],
        json!(dsh_home.to_string_lossy().into_owned())
    );
    let harnesses = initial["harnesses"].as_array().expect("harnesses array");
    let order: Vec<&str> = harnesses
        .iter()
        .map(|item| item["harness"].as_str().expect("harness id"))
        .collect();
    assert_eq!(
        order,
        vec![
            "antigravity",
            "dsh_desktop",
            "claude_code",
            "codex_cli",
            "pi_agent"
        ]
    );
    for item in harnesses {
        assert_eq!(item["mcp_supported"], json!(true), "{item}");
        assert_harness_unconfigured(item);
    }

    let claude_config = root.join("home").join(".claude.json");
    write_file(
        &claude_config,
        concat!(
            "{\n",
            "  \"numStartups\": 7,\n",
            "  \"projects\": {\n",
            "    \"/work/demo\": {\n",
            "      \"allowedTools\": []\n",
            "    }\n",
            "  },\n",
            "  \"mcpServers\": {\n",
            "    \"other\": {\n",
            "      \"command\": \"other-bin\",\n",
            "      \"args\": [\n",
            "        \"x\"\n",
            "      ]\n",
            "    }\n",
            "  },\n",
            "  \"alpha\": true\n",
            "}\n",
        ),
    );
    let codex_config = root.join("home").join(".codex").join("config.toml");
    write_file(
        &codex_config,
        concat!(
            "# top comment\n",
            "[model]\n",
            "name = \"gpt-5\"\n",
            "\n",
            "# keep other server comment\n",
            "[mcp_servers.other]\n",
            "command = \"other-bin\"\n",
            "args = [\"a\", \"b\"]\n",
            "\n",
            "[model_settings]\n",
            "temperature = 0.2\n",
        ),
    );

    let dsh_arg = Some(dsh_home.as_path());
    let before_preview = full_snapshot(&server);
    for id in HarnessId::ALL {
        let body = apply_body(id, SeatRole::TechLead, dsh_arg);
        let (status_code, preview) = server
            .request(Method::POST, "/api/harness/preview", Some(body), None, None)
            .await;
        assert_eq!(status_code, StatusCode::OK, "{id:?}: {preview}");
        assert_eq!(preview["harness"], json!(id.as_str()));
        assert_eq!(preview["seat"], json!("tech_lead"));
        assert!(
            !preview["changes"]
                .as_array()
                .expect("changes array")
                .is_empty(),
            "{id:?}: {preview}"
        );
    }
    assert_eq!(
        full_snapshot(&server),
        before_preview,
        "preview must not write to disk"
    );

    for id in HarnessId::ALL {
        let body = apply_body(id, SeatRole::TechLead, dsh_arg);
        let (status_code, applied) = server.write(Method::POST, "/api/harness/apply", body).await;
        assert_eq!(status_code, StatusCode::OK, "{id:?}: {applied}");
        assert!(
            !applied["applied"]
                .as_array()
                .expect("applied array")
                .is_empty(),
            "{id:?}: {applied}"
        );
        let backups = applied["backups"].as_array().expect("backups array");
        let manual_steps = applied["manual_steps"]
            .as_array()
            .expect("manual_steps array");
        if id == DshDesktop || id == PiAgent || id == CodexCli || id == ClaudeCode {
            assert!(!manual_steps.is_empty(), "{id:?}: {applied}");
        } else {
            assert!(manual_steps.is_empty(), "{id:?}: {applied}");
        }
        if id == ClaudeCode {
            assert!(
                backups.iter().any(|backup| backup
                    .as_str()
                    .is_some_and(|path| path.contains(".claude.json.bak-"))),
                "{id:?}: {applied}"
            );
        }
        if id == CodexCli {
            assert!(
                backups.iter().any(|backup| backup
                    .as_str()
                    .is_some_and(|path| path.contains("config.toml.bak-"))),
                "{id:?}: {applied}"
            );
        }
        assert_eq!(applied["status"]["write_enabled"], json!(true));
        assert_eq!(
            applied["status"]["harnesses"]
                .as_array()
                .expect("status harnesses")
                .len(),
            5
        );
    }

    let antigravity_config = root
        .join("home")
        .join(".gemini")
        .join("config")
        .join("mcp_config.json");
    let antigravity = read_json(&antigravity_config);
    assert_entry_has_hub_url(&antigravity["mcpServers"]["agent-hub"], &server.hub_url);

    let claude = read_json(&claude_config);
    assert_eq!(claude["numStartups"], json!(7));
    assert_eq!(claude["alpha"], json!(true));
    assert_eq!(claude["projects"]["/work/demo"]["allowedTools"], json!([]));
    assert_eq!(claude["mcpServers"]["other"]["command"], json!("other-bin"));
    assert_eq!(claude["mcpServers"]["other"]["args"], json!(["x"]));
    assert_entry_has_hub_url(&claude["mcpServers"]["agent-hub"], &server.hub_url);

    let codex_text = fs::read_to_string(&codex_config).expect("read codex config");
    assert!(codex_text.contains("# top comment"), "{codex_text}");
    assert!(codex_text.contains("[model]"), "{codex_text}");
    assert!(
        codex_text.contains("# keep other server comment"),
        "{codex_text}"
    );
    assert!(codex_text.contains("[mcp_servers.other]"), "{codex_text}");
    assert!(
        codex_text.contains("command = \"other-bin\""),
        "{codex_text}"
    );
    assert!(
        codex_text.contains("[mcp_servers.agent-hub]"),
        "{codex_text}"
    );
    assert!(codex_text.contains(&server.hub_url), "{codex_text}");

    let dsh_skill = dsh_home
        .join("skills")
        .join("hub-tech-lead")
        .join("SKILL.md");
    assert!(dsh_skill.is_file(), "missing {}", dsh_skill.display());

    let bridge_dir = root.join("local").join("agent-hub").join("dsh-hub-bridge");
    let bridge_files: Vec<String> = directory_snapshot(&bridge_dir).into_keys().collect();
    assert_eq!(bridge_files.len(), 17, "{bridge_files:?}");
    assert!(
        bridge_files.iter().any(|path| path == "lib/usage.js"),
        "expected lib/usage.js in released runtime files: {bridge_files:?}"
    );
    for relative in &bridge_files {
        assert!(
            !relative
                .split('/')
                .any(|part| part == "test" || part == "test-kit"),
            "unexpected bridge dev file: {relative}"
        );
    }

    let (status_code, configured) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{configured}");
    for item in configured["harnesses"]
        .as_array()
        .expect("configured harnesses")
    {
        let id = HarnessId::parse(item["harness"].as_str().expect("harness id"))
            .expect("known harness id");
        let skills = item["skills"].as_array().expect("skills array");
        assert!(
            skills.iter().any(|skill| skill["installed"] == json!(true)
                && skill["matches_embedded"] == json!(true)),
            "{id:?}: {item}"
        );
        if id == DshDesktop {
            assert_eq!(item["mcp_supported"], json!(true), "{item}");
            assert_eq!(item["mcp"]["configured"], json!(false), "{item}");
            assert_eq!(
                item["config_path"],
                json!(
                    dsh_home
                        .join("profiles")
                        .join("desktop")
                        .join("cordis.patch.yml")
                        .to_string_lossy()
                        .into_owned()
                ),
                "{item}"
            );
            assert_eq!(item["bridge"]["released"], json!(true), "{item}");
        } else if id == PiAgent {
            assert_eq!(item["mcp_supported"], json!(true), "{item}");
            assert_eq!(item["mcp"]["configured"], json!(false), "{item}");
            assert_eq!(
                item["config_path"],
                json!(
                    root.join("home")
                        .join(".pi")
                        .join("agent")
                        .join("mcp.json")
                        .to_string_lossy()
                        .into_owned()
                ),
                "{item}"
            );
            assert!(item["bridge"].is_null(), "{item}");
            assert_eq!(item["extension"]["installed"], json!(true), "{item}");
            assert_eq!(item["extension"]["files"], json!(10), "{item}");
            assert_eq!(item["extension"]["released"], json!(true), "{item}");
        } else {
            assert_eq!(item["mcp_supported"], json!(true), "{id:?}: {item}");
            let mcp = &item["mcp"];
            assert_eq!(mcp["configured"], json!(true), "{id:?}: {item}");
            assert_eq!(mcp["url_mismatch"], json!(false), "{id:?}: {item}");
            assert_eq!(
                mcp["configured_url"],
                json!(server.hub_url),
                "{id:?}: {item}"
            );
            if id == CodexCli || id == ClaudeCode {
                assert_eq!(item["worker"]["installed"], json!(true), "{item}");
                assert_eq!(item["worker"]["files"], json!(9), "{item}");
                assert_eq!(item["worker"]["released"], json!(true), "{item}");
            } else {
                assert!(item["worker"].is_null(), "{item}");
            }
        }
    }

    for id in HarnessId::ALL {
        let body = uninstall_body(id, None, dsh_arg);
        let (status_code, uninstalled) = server
            .write(Method::POST, "/api/harness/uninstall", body)
            .await;
        assert_eq!(status_code, StatusCode::OK, "{id:?}: {uninstalled}");
        assert!(
            !uninstalled["removed"]
                .as_array()
                .expect("removed array")
                .is_empty(),
            "{id:?}: {uninstalled}"
        );
        assert!(
            !uninstalled["backups"]
                .as_array()
                .expect("backups array")
                .is_empty(),
            "{id:?}: {uninstalled}"
        );
        assert_eq!(
            uninstalled["status"]["harnesses"]
                .as_array()
                .expect("status harnesses")
                .len(),
            5
        );
    }

    let antigravity_after = read_json(&antigravity_config);
    assert!(
        antigravity_after["mcpServers"]
            .as_object()
            .is_some_and(|servers| !servers.contains_key("agent-hub")),
        "{antigravity_after}"
    );
    let claude_after = read_json(&claude_config);
    assert_eq!(claude_after["numStartups"], json!(7));
    assert_eq!(claude_after["alpha"], json!(true));
    assert_eq!(
        claude_after["mcpServers"]["other"]["command"],
        json!("other-bin")
    );
    assert_eq!(claude_after["mcpServers"]["other"]["args"], json!(["x"]));
    assert!(
        claude_after["mcpServers"]
            .as_object()
            .is_some_and(|servers| !servers.contains_key("agent-hub")),
        "{claude_after}"
    );
    let codex_after = fs::read_to_string(&codex_config).expect("read codex after uninstall");
    assert!(!codex_after.contains("agent-hub"), "{codex_after}");
    assert!(codex_after.contains("# top comment"), "{codex_after}");
    assert!(codex_after.contains("[model]"), "{codex_after}");
    assert!(codex_after.contains("[mcp_servers.other]"), "{codex_after}");
    assert!(
        codex_after.contains("command = \"other-bin\""),
        "{codex_after}"
    );

    for skill_dir in [
        root.join("home")
            .join(".gemini")
            .join("config")
            .join("skills")
            .join("hub-tech-lead"),
        root.join("home")
            .join(".claude")
            .join("skills")
            .join("hub-tech-lead"),
        root.join("home")
            .join(".codex")
            .join("skills")
            .join("hub-tech-lead"),
        dsh_home.join("skills").join("hub-tech-lead"),
        root.join("home")
            .join(".pi")
            .join("agent")
            .join("skills")
            .join("hub-tech-lead"),
    ] {
        assert!(
            !skill_dir.exists(),
            "uninstall must remove skill directory {}",
            skill_dir.display()
        );
    }

    let (status_code, final_status) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{final_status}");
    for item in final_status["harnesses"]
        .as_array()
        .expect("final harnesses")
    {
        let id = HarnessId::parse(item["harness"].as_str().expect("harness id"))
            .expect("known harness id");
        let skills = item["skills"].as_array().expect("skills array");
        assert!(
            skills
                .iter()
                .all(|skill| skill["installed"] == json!(false)),
            "{id:?}: {item}"
        );
        if id == PiAgent {
            assert_eq!(item["mcp_supported"], json!(true), "{item}");
            assert_eq!(item["mcp"]["configured"], json!(false), "{id:?}: {item}");
            assert_eq!(item["extension"]["installed"], json!(false), "{item}");
        } else if id == DshDesktop {
            assert_eq!(item["mcp_supported"], json!(true), "{item}");
            assert_eq!(item["mcp"]["configured"], json!(false), "{id:?}: {item}");
        } else {
            assert_eq!(item["mcp_supported"], json!(true), "{id:?}: {item}");
            assert_eq!(item["mcp"]["configured"], json!(false), "{id:?}: {item}");
            if id == CodexCli || id == ClaudeCode {
                assert_eq!(item["worker"]["installed"], json!(false), "{item}");
                assert_eq!(item["worker"]["files"], json!(0), "{item}");
                assert_eq!(item["worker"]["released"], json!(false), "{item}");
            }
        }
    }
}

#[tokio::test]
async fn harness_status_reports_sse_subscribers_by_client() {
    let server = Fixture::start(None).await;
    let kinds = [
        "dsh_bridge",
        "pi_bridge",
        "codex_bridge",
        "claude_bridge",
        "dashboard",
        "panel",
        "wait",
        "desktop",
        "other",
    ];

    let (code, initial) = server.get("/api/harness/status").await;
    assert_eq!(code, StatusCode::OK, "{initial}");
    assert_eq!(initial["sse_subscribers"], json!(0));
    let counts = initial["sse_subscribers_by_client"]
        .as_object()
        .expect("harness status by-client object");
    assert_eq!(counts.len(), 9);
    for kind in kinds {
        assert_eq!(counts.get(kind), Some(&json!(0)), "{kind} must start at 0");
    }

    let bridge = open_sse(&server.http, "/api/events?client=dsh_bridge", None).await;
    let panel = open_sse(&server.http, "/api/events?client=panel", None).await;
    let (code, connected) = server.get("/api/harness/status").await;
    assert_eq!(code, StatusCode::OK, "{connected}");
    assert_eq!(connected["sse_subscribers"], json!(2));
    assert_eq!(
        connected["sse_subscribers_by_client"]["dsh_bridge"],
        json!(1)
    );
    assert_eq!(connected["sse_subscribers_by_client"]["panel"], json!(1));
    assert_eq!(connected["sse_subscribers_by_client"]["other"], json!(0));

    drop(bridge);
    drop(panel);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let (code, after) = server.get("/api/harness/status").await;
        assert_eq!(code, StatusCode::OK, "{after}");
        if after["sse_subscribers"] == 0
            && after["sse_subscribers_by_client"]["dsh_bridge"] == 0
            && after["sse_subscribers_by_client"]["panel"] == 0
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "harness status per-client counts must return to zero: {after}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn seats_are_persisted_and_status_reflects_them() {
    let server = Fixture::start(Some(TOKEN)).await;
    let dsh_home = server
        .harness_env
        .dsh_home
        .clone()
        .expect("fixture dsh home");
    let dsh_text = dsh_home.to_string_lossy().into_owned();
    let body = json!({
        "architect": "codex_cli",
        "tech_lead": "claude_code",
        "dsh_home": dsh_text,
    });
    let (status_code, saved) = server.write(Method::PUT, "/api/harness/seats", body).await;
    assert_eq!(status_code, StatusCode::OK, "{saved}");
    assert_eq!(saved["seats"]["architect"], json!("codex_cli"));
    assert_eq!(saved["seats"]["tech_lead"], json!("claude_code"));
    assert_eq!(saved["seats"]["tech_leads"], json!(["claude_code"]));
    assert_eq!(
        saved["seats"]["profiles"],
        json!([{
            "id": "default",
            "name": "默认编队",
            "architect_harness": "codex_cli",
            "delivery_harnesses": ["claude_code"]
        }])
    );
    assert_eq!(saved["seats"]["dsh_home"], json!(dsh_text));
    assert!(saved["seats"]["pi_agent_dir"].is_null());
    assert_eq!(
        saved["prefs_path"],
        json!(server.harness_env.prefs_path.to_string_lossy().into_owned())
    );
    let prefs_path = PathBuf::from(saved["prefs_path"].as_str().expect("prefs path"));
    assert_eq!(prefs_path, server.harness_env.prefs_path);
    let prefs_on_disk = read_json(&prefs_path);
    assert_eq!(prefs_on_disk["architect"], json!("codex_cli"));
    assert_eq!(prefs_on_disk["tech_lead"], json!("claude_code"));
    assert_eq!(prefs_on_disk["tech_leads"], json!(["claude_code"]));
    assert_eq!(
        prefs_on_disk["profiles"], saved["seats"]["profiles"],
        "legacy seat writes persist the synthesized default formation"
    );
    assert_eq!(prefs_on_disk["dsh_home"], json!(dsh_text));
    assert!(prefs_on_disk.get("pi_agent_dir").is_none());

    let (status_code, status) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{status}");
    assert_eq!(status["seats"]["architect"], json!("codex_cli"));
    assert_eq!(status["seats"]["tech_lead"], json!("claude_code"));
    assert_eq!(status["seats"]["tech_leads"], json!(["claude_code"]));
    assert_eq!(status["seats"]["profiles"], saved["seats"]["profiles"]);
    assert_eq!(status["seats"]["dsh_home"], json!(dsh_text));
    assert_eq!(
        status["seats"]["pi_agent_dir"],
        json!(
            server
                .root()
                .join("home")
                .join(".pi")
                .join("agent")
                .to_string_lossy()
                .into_owned()
        ),
        "without a preference the effective PI_CODING_AGENT_DIR fallback is shown"
    );

    let invalid = json!({
        "architect": "antigravity",
        "tech_lead": "dsh_desktop",
        "dsh_home": "relative/dsh",
    });
    let (status_code, error) = server
        .write(Method::PUT, "/api/harness/seats", invalid)
        .await;
    assert_eq!(status_code, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["code"], json!("validation_error"), "{error}");
    let unchanged = read_json(&prefs_path);
    assert_eq!(unchanged["architect"], json!("codex_cli"));
    assert_eq!(unchanged["tech_lead"], json!("claude_code"));
}

#[tokio::test]
async fn seats_accept_tech_leads_pool_and_pi_agent_dir_with_validation() {
    let server = Fixture::start(Some(TOKEN)).await;
    let pi_dir = server.root().join("custom-pi-agent");
    let pi_text = pi_dir.to_string_lossy().into_owned();
    let body = json!({
        "architect": "antigravity",
        "tech_leads": ["dsh_desktop", "pi_agent", "dsh_desktop"],
        "pi_agent_dir": pi_text,
    });
    let (status_code, saved) = server.write(Method::PUT, "/api/harness/seats", body).await;
    assert_eq!(status_code, StatusCode::OK, "{saved}");
    assert_eq!(saved["seats"]["architect"], json!("antigravity"));
    assert_eq!(
        saved["seats"]["tech_leads"],
        json!(["dsh_desktop", "pi_agent"]),
        "duplicates are removed preserving order"
    );
    assert_eq!(
        saved["seats"]["tech_lead"],
        json!("dsh_desktop"),
        "tech_lead mirrors tech_leads[0]"
    );
    assert_eq!(
        saved["seats"]["profiles"],
        json!([{
            "id": "default",
            "name": "默认编队",
            "architect_harness": "antigravity",
            "delivery_harnesses": ["dsh_desktop", "pi_agent"]
        }])
    );
    assert_eq!(saved["seats"]["pi_agent_dir"], json!(pi_text));

    let prefs_on_disk = read_json(&server.harness_env.prefs_path);
    assert_eq!(
        prefs_on_disk["tech_leads"],
        json!(["dsh_desktop", "pi_agent"])
    );
    assert_eq!(prefs_on_disk["tech_lead"], json!("dsh_desktop"));
    assert_eq!(prefs_on_disk["pi_agent_dir"], json!(pi_text));

    let (status_code, status) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{status}");
    assert_eq!(
        status["seats"]["tech_leads"],
        json!(["dsh_desktop", "pi_agent"])
    );
    assert_eq!(status["seats"]["tech_lead"], json!("dsh_desktop"));
    assert_eq!(status["seats"]["pi_agent_dir"], json!(pi_text));
    let pi_agent = find_harness(&status, "pi_agent");
    assert_eq!(
        pi_agent["extension"]["dir"],
        json!(
            pi_dir
                .join("extensions")
                .join("pi-hub-bridge")
                .to_string_lossy()
                .into_owned()
        ),
        "status probes the configured pi_agent_dir preference"
    );
    assert_eq!(pi_agent["extension"]["installed"], json!(false));

    // Previewing/apply for Pi Agent uses the persisted pi_agent_dir too.
    let (status_code, preview) = server
        .request(
            Method::POST,
            "/api/harness/preview",
            Some(json!({"harness": "pi_agent", "seat": "tech_lead", "dsh_home": null})),
            None,
            None,
        )
        .await;
    assert_eq!(status_code, StatusCode::OK, "{preview}");
    assert_eq!(
        preview["changes"][0]["path"],
        json!(
            pi_dir
                .join("skills")
                .join("hub-tech-lead")
                .join("SKILL.md")
                .to_string_lossy()
                .into_owned()
        )
    );
    assert!(
        manual_steps_text(&preview).contains("hub-tech-lead"),
        "{preview}"
    );
    assert!(
        !pi_dir.exists(),
        "preview must not write to the Pi Agent dir"
    );

    // Legacy body (only `tech_lead`) keeps working and clears the pool down to
    // the single legacy seat while preserving the saved pi_agent_dir.
    let (status_code, legacy) = server
        .write(
            Method::PUT,
            "/api/harness/seats",
            json!({
                "architect": "antigravity",
                "tech_lead": "pi_agent",
                "pi_agent_dir": pi_text,
            }),
        )
        .await;
    assert_eq!(status_code, StatusCode::OK, "{legacy}");
    assert_eq!(legacy["seats"]["tech_leads"], json!(["pi_agent"]));
    assert_eq!(legacy["seats"]["tech_lead"], json!("pi_agent"));
    assert_eq!(
        legacy["seats"]["profiles"],
        json!([{
            "id": "default",
            "name": "默认编队",
            "architect_harness": "antigravity",
            "delivery_harnesses": ["pi_agent"]
        }])
    );

    // An empty pool is rejected; the stored prefs stay unchanged.
    let (status_code, error) = server
        .write(
            Method::PUT,
            "/api/harness/seats",
            json!({
                "architect": "antigravity",
                "tech_leads": [],
                "pi_agent_dir": pi_text,
            }),
        )
        .await;
    assert_eq!(status_code, StatusCode::BAD_REQUEST, "{error}");
    assert!(
        error["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("tech_leads")),
        "{error}"
    );

    // Missing both tech_leads and legacy tech_lead is rejected.
    let (status_code, error) = server
        .write(
            Method::PUT,
            "/api/harness/seats",
            json!({"architect": "antigravity"}),
        )
        .await;
    assert_eq!(status_code, StatusCode::BAD_REQUEST, "{error}");

    // Relative pi_agent_dir is rejected; stored prefs stay unchanged.
    let (status_code, error) = server
        .write(
            Method::PUT,
            "/api/harness/seats",
            json!({
                "architect": "antigravity",
                "tech_leads": ["pi_agent"],
                "pi_agent_dir": "relative/pi",
            }),
        )
        .await;
    assert_eq!(status_code, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["code"], json!("validation_error"), "{error}");
    let unchanged = read_json(&server.harness_env.prefs_path);
    assert_eq!(unchanged["tech_leads"], json!(["pi_agent"]));
    assert_eq!(unchanged["tech_lead"], json!("pi_agent"));
    assert_eq!(unchanged["pi_agent_dir"], json!(pi_text));
}

#[tokio::test]
async fn readonly_routes_do_not_require_headers() {
    let server = Fixture::start(Some(TOKEN)).await;
    let (status_code, status) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{status}");
    assert_eq!(status["write_enabled"], json!(true));
    let body = json!({"harness": "antigravity", "seat": "architect", "dsh_home": null});
    let (status_code, preview) = server
        .request(Method::POST, "/api/harness/preview", Some(body), None, None)
        .await;
    assert_eq!(status_code, StatusCode::OK, "{preview}");
    assert!(
        !preview["changes"]
            .as_array()
            .expect("changes array")
            .is_empty(),
        "{preview}"
    );

    let unlocked = Fixture::start(None).await;
    let (status_code, status) = unlocked.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{status}");
    assert_eq!(status["write_enabled"], json!(false));
}

#[tokio::test]
async fn server_options_debug_redacts_desktop_write_token() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let env = HarnessEnv::new(
        root.join("home"),
        root.join("local"),
        Some(root.join("dsh")),
        root.join("cli").join("agent-hub.exe"),
        "http://127.0.0.1:7788",
        root.join("db").join("harness-prefs.json"),
    );
    let secret = "0123456789abcdef".repeat(4);
    let options = ServerOptions {
        desktop_write_token: Some(secret.clone()),
        harness_env: Some(env.clone()),
        ..ServerOptions::default()
    };
    let rendered = format!("{options:?}");
    assert!(rendered.contains("<redacted>"), "{rendered}");
    assert!(!rendered.contains(&secret), "{rendered}");
    assert!(rendered.contains("Some(\"<redacted>\")"), "{rendered}");

    let without_token = ServerOptions {
        harness_env: Some(env),
        ..ServerOptions::default()
    };
    let rendered = format!("{without_token:?}");
    assert!(rendered.contains("desktop_write_token: None"), "{rendered}");
}

#[tokio::test]
async fn harness_status_isolates_unreadable_endpoint_errors() {
    let server = Fixture::start(Some(TOKEN)).await;
    let root = server.root();
    // A directory where a JSON config file is expected makes fs::read fail
    // with a permission-class IO error (os error 5 on Windows), which used to
    // bubble up as HTTP 500 for every harness card.
    let broken_config = root.join("home").join(".claude.json");
    fs::create_dir_all(&broken_config).expect("create unreadable-looking config directory");

    let (status_code, body) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{body}");
    let harnesses = body["harnesses"].as_array().expect("harnesses array");
    assert_eq!(harnesses.len(), 5, "{body}");
    let order: Vec<&str> = harnesses
        .iter()
        .map(|item| item["harness"].as_str().expect("harness id"))
        .collect();
    assert_eq!(
        order,
        vec![
            "antigravity",
            "dsh_desktop",
            "claude_code",
            "codex_cli",
            "pi_agent"
        ]
    );

    let broken = harnesses
        .iter()
        .find(|item| item["harness"] == json!("claude_code"))
        .expect("claude_code entry");
    assert_eq!(broken["status"], json!("error"), "{broken}");
    assert_eq!(broken["label"], json!("Claude Code"), "{broken}");
    let message = broken["message"].as_str().expect("error message");
    assert!(!message.is_empty(), "{broken}");
    assert_eq!(broken["error"], json!(message), "{broken}");
    assert!(message.contains(".claude.json"), "{broken}");
    assert!(
        message.contains("os error 5"),
        "expected access denied detail: {broken}"
    );
    assert!(
        broken.get("skills").is_none(),
        "failed entry is an explicit error: {broken}"
    );

    for item in harnesses
        .iter()
        .filter(|item| item["harness"] != json!("claude_code"))
    {
        assert!(
            item.get("status").is_none(),
            "healthy shape must stay compatible: {item}"
        );
        assert!(
            item.get("error").is_none(),
            "healthy entry has no error: {item}"
        );
        assert_harness_unconfigured(item);
    }
}

fn profile_package_json(plugin_spec: Option<&str>, bundles: &[&str]) -> String {
    let mut dependencies = serde_json::Map::new();
    dependencies.insert("other".to_owned(), json!("1.0.0"));
    if let Some(spec) = plugin_spec {
        dependencies.insert("dsh-hub-bridge".to_owned(), json!(spec));
    }
    let root = json!({
        "name": "dsh-profile-desktop",
        "private": true,
        "dependencies": Value::Object(dependencies),
        "dsh": { "profile": { "bundles": bundles } },
    });
    serde_json::to_string_pretty(&root).expect("serialize profile package") + "\n"
}

fn write_mock_dsh_cli(
    root: &Path,
    profile_package: &Path,
    add_fixture: Option<&Path>,
    remove_fixture: Option<&Path>,
    fail: bool,
) -> (PathBuf, PathBuf) {
    let cli = root.join(if cfg!(windows) {
        "mock-dsh.cmd"
    } else {
        "mock-dsh.sh"
    });
    let log = root.join("mock-dsh.log");
    let copy_command = |source: &Path| -> String {
        if cfg!(windows) {
            format!(
                "copy /Y \"{}\" \"{}\" >nul",
                source.display(),
                profile_package.display()
            )
        } else {
            format!(
                "cp \"{}\" \"{}\"",
                source.display(),
                profile_package.display()
            )
        }
    };
    let add_copy = add_fixture.map(copy_command);
    let remove_copy = remove_fixture.map(copy_command);
    write_mock_dsh_script(
        &cli,
        &log.to_string_lossy(),
        add_copy.as_deref(),
        remove_copy.as_deref(),
        fail,
    );
    (cli, log)
}

#[cfg(windows)]
fn write_mock_dsh_script(
    cli: &Path,
    log: &str,
    add_copy: Option<&str>,
    remove_copy: Option<&str>,
    fail: bool,
) {
    let mut lines = vec![
        "@echo off".to_owned(),
        format!(">>\"{log}\" echo ARGS %*"),
        format!(">>\"{log}\" echo DSH_HOME %DSH_HOME%"),
    ];
    if fail {
        lines.push("echo mock cli failure 1>&2".to_owned());
        lines.push("exit /b 7".to_owned());
    } else {
        if let Some(add_copy) = add_copy {
            lines.push(format!("if \"%4\"==\"add\" {add_copy}"));
        }
        if let Some(remove_copy) = remove_copy {
            lines.push(format!("if \"%4\"==\"remove\" {remove_copy}"));
        }
        lines.push("exit /b 0".to_owned());
    }
    write_file(cli, &(lines.join("\r\n") + "\r\n"));
}

#[cfg(not(windows))]
fn write_mock_dsh_script(
    cli: &Path,
    log: &str,
    add_copy: Option<&str>,
    remove_copy: Option<&str>,
    fail: bool,
) {
    use std::os::unix::fs::PermissionsExt;

    let mut lines = vec![
        "#!/bin/sh".to_owned(),
        format!("printf 'ARGS %s\\n' \"$*\" >> \"{log}\""),
        format!("printf 'DSH_HOME %s\\n' \"$DSH_HOME\" >> \"{log}\""),
    ];
    if fail {
        lines.push("echo mock cli failure >&2".to_owned());
        lines.push("exit 7".to_owned());
    } else {
        if let Some(add_copy) = add_copy {
            lines.push(format!("if [ \"$4\" = \"add\" ]; then {add_copy}; fi"));
        }
        if let Some(remove_copy) = remove_copy {
            lines.push(format!(
                "if [ \"$4\" = \"remove\" ]; then {remove_copy}; fi"
            ));
        }
        lines.push("exit 0".to_owned());
    }
    write_file(cli, &(lines.join("\n") + "\n"));
    let mut permissions = fs::metadata(cli).expect("mock cli metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(cli, permissions).expect("make mock cli executable");
}

fn find_harness<'a>(payload: &'a Value, id: &str) -> &'a Value {
    payload["harnesses"]
        .as_array()
        .unwrap_or_else(|| panic!("missing harnesses array: {payload}"))
        .iter()
        .find(|item| item["harness"] == json!(id))
        .unwrap_or_else(|| panic!("missing harness {id}: {payload}"))
}

fn manual_steps_text(payload: &Value) -> String {
    payload["manual_steps"]
        .as_array()
        .unwrap_or_else(|| panic!("missing manual_steps array: {payload}"))
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn harness_dsh_official_cli_one_click_install_and_uninstall() {
    let server = Fixture::start_with(Some(TOKEN), |root| {
        let dsh_home = root.join("dsh");
        let profile = dsh_home
            .join("profiles")
            .join("desktop")
            .join("package.json");
        write_file(
            &profile,
            &profile_package_json(None, &["@deepseek-ai/dsh-base"]),
        );
        let bridge_dir = root.join("local").join("agent-hub").join("dsh-hub-bridge");
        let managed_spec = format!("link:{}", bridge_dir.to_string_lossy().replace('\\', "/"));
        let installed_fixture = root.join("fixtures").join("installed.json");
        write_file(
            &installed_fixture,
            &profile_package_json(
                Some(&managed_spec),
                &["@deepseek-ai/dsh-base", "dsh-hub-bridge"],
            ),
        );
        let removed_fixture = root.join("fixtures").join("removed.json");
        write_file(
            &removed_fixture,
            &profile_package_json(None, &["@deepseek-ai/dsh-base"]),
        );
        let (cli, _log) = write_mock_dsh_cli(
            root,
            &profile,
            Some(&installed_fixture),
            Some(&removed_fixture),
            false,
        );
        Some(cli)
    })
    .await;
    let root = server.root();
    let dsh_home = root.join("dsh");
    let profile = dsh_home
        .join("profiles")
        .join("desktop")
        .join("package.json");
    let bridge_dir = root.join("local").join("agent-hub").join("dsh-hub-bridge");
    let log = root.join("mock-dsh.log");
    let cli = server
        .harness_env
        .dsh_cli_path
        .clone()
        .expect("fixture injected mock CLI");

    let (status_code, initial) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{initial}");
    let initial_dsh = find_harness(&initial, "dsh_desktop");
    assert_eq!(initial_dsh["bridge"]["released"], json!(false));
    assert_eq!(initial_dsh["bridge"]["plugin_installed"], json!(false));
    assert!(initial_dsh["bridge"]["plugin_spec"].is_null());
    assert_eq!(initial_dsh["bridge"]["plugin_enabled"], json!(false));
    assert_eq!(initial_dsh["bridge"]["is_dev_link"], json!(false));
    assert_eq!(
        initial_dsh["bridge"]["dsh_cli_path"],
        json!(cli.to_string_lossy().into_owned())
    );

    let dsh_arg = Some(dsh_home.as_path());
    let preview_body = apply_body(DshDesktop, SeatRole::TechLead, dsh_arg);
    let (status_code, preview) = server
        .request(
            Method::POST,
            "/api/harness/preview",
            Some(preview_body),
            None,
            None,
        )
        .await;
    assert_eq!(status_code, StatusCode::OK, "{preview}");
    assert!(
        manual_steps_text(&preview).contains("将通过 DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件"),
        "{preview}"
    );
    assert!(!log.exists(), "preview must not run the official CLI");

    let body = apply_body(DshDesktop, SeatRole::TechLead, dsh_arg);
    let (status_code, applied) = server.write(Method::POST, "/api/harness/apply", body).await;
    assert_eq!(status_code, StatusCode::OK, "{applied}");
    let steps = manual_steps_text(&applied);
    assert!(
        steps.contains("已通过 DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件"),
        "{steps}"
    );
    assert!(
        steps.contains("已回读 profiles/desktop/package.json"),
        "{steps}"
    );
    assert!(steps.contains("重启 DSH Desktop"), "{steps}");
    let applied_dsh = find_harness(&applied["status"], "dsh_desktop");
    assert_eq!(applied_dsh["bridge"]["released"], json!(true));
    assert_eq!(applied_dsh["bridge"]["plugin_installed"], json!(true));
    assert_eq!(applied_dsh["bridge"]["plugin_enabled"], json!(true));
    assert_eq!(applied_dsh["bridge"]["is_dev_link"], json!(false));
    assert_eq!(
        applied_dsh["bridge"]["plugin_spec"],
        json!(format!(
            "link:{}",
            bridge_dir.to_string_lossy().replace('\\', "/")
        ))
    );
    assert_eq!(
        applied_dsh["bridge"]["dsh_cli_path"],
        json!(cli.to_string_lossy().into_owned())
    );
    let log_text = fs::read_to_string(&log).expect("mock CLI log");
    assert!(
        log_text.contains("plugin --profile desktop add link:"),
        "{log_text}"
    );
    assert!(
        log_text.contains(&format!("DSH_HOME {}", dsh_home.display())),
        "{log_text}"
    );
    assert_eq!(
        directory_snapshot(&bridge_dir).len(),
        BRIDGE_RUNTIME_FILE_COUNT
    );
    assert!(
        dsh_home
            .join("skills")
            .join("hub-tech-lead")
            .join("SKILL.md")
            .is_file()
    );

    let (status_code, configured) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{configured}");
    let configured_dsh = find_harness(&configured, "dsh_desktop");
    assert_eq!(configured_dsh["bridge"]["plugin_installed"], json!(true));
    assert_eq!(configured_dsh["bridge"]["plugin_enabled"], json!(true));

    let body = uninstall_body(DshDesktop, Some(SeatRole::TechLead), dsh_arg);
    let (status_code, uninstalled) = server
        .write(Method::POST, "/api/harness/uninstall", body)
        .await;
    assert_eq!(status_code, StatusCode::OK, "{uninstalled}");
    let steps = manual_steps_text(&uninstalled);
    assert!(
        steps.contains("已通过 DSH 官方桌面 CLI 卸载 dsh-hub-bridge 插件"),
        "{steps}"
    );
    assert!(steps.contains("请重启 DSH Desktop"), "{steps}");
    let uninstalled_dsh = find_harness(&uninstalled["status"], "dsh_desktop");
    assert_eq!(uninstalled_dsh["bridge"]["released"], json!(true));
    assert_eq!(uninstalled_dsh["bridge"]["plugin_installed"], json!(false));
    assert_eq!(uninstalled_dsh["bridge"]["plugin_enabled"], json!(false));
    assert!(uninstalled_dsh["bridge"]["plugin_spec"].is_null());
    assert_eq!(uninstalled_dsh["bridge"]["is_dev_link"], json!(false));
    let log_text = fs::read_to_string(&log).expect("mock CLI log after uninstall");
    assert!(
        log_text.contains("plugin --profile desktop remove dsh-hub-bridge"),
        "{log_text}"
    );
    let profile_after = read_json(&profile);
    assert!(profile_after["dependencies"]["dsh-hub-bridge"].is_null());
    assert_eq!(profile_after["dependencies"]["other"], json!("1.0.0"));
    assert!(
        profile_after["dsh"]["profile"]["bundles"]
            .as_array()
            .expect("bundles")
            .iter()
            .all(|bundle| bundle != "dsh-hub-bridge")
    );
    assert!(!dsh_home.join("skills").join("hub-tech-lead").exists());
}

#[tokio::test]
async fn harness_dsh_cli_failure_degrades_without_losing_bridge_files() {
    let server = Fixture::start_with(Some(TOKEN), |root| {
        let profile = root
            .join("dsh")
            .join("profiles")
            .join("desktop")
            .join("package.json");
        write_file(
            &profile,
            &profile_package_json(None, &["@deepseek-ai/dsh-base"]),
        );
        let (cli, _log) = write_mock_dsh_cli(root, &profile, None, None, true);
        Some(cli)
    })
    .await;
    let root = server.root();
    let dsh_home = root.join("dsh");
    let bridge_dir = root.join("local").join("agent-hub").join("dsh-hub-bridge");
    let dsh_arg = Some(dsh_home.as_path());

    let body = apply_body(DshDesktop, SeatRole::TechLead, dsh_arg);
    let (status_code, applied) = server.write(Method::POST, "/api/harness/apply", body).await;
    assert_eq!(status_code, StatusCode::OK, "{applied}");
    let steps = manual_steps_text(&applied);
    assert!(
        steps.contains("DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件失败"),
        "{steps}"
    );
    assert!(steps.contains("退出码 7"), "{steps}");
    assert!(steps.contains("mock cli failure"), "{steps}");
    assert!(steps.contains("已保留已释放的桥接文件与 Skill"), "{steps}");
    assert!(steps.contains("Plugins → Add plugin"), "{steps}");
    assert!(
        steps.contains("plugin_manager(action=\"install_bundle\""),
        "{steps}"
    );
    assert_eq!(
        directory_snapshot(&bridge_dir).len(),
        BRIDGE_RUNTIME_FILE_COUNT
    );
    assert!(
        dsh_home
            .join("skills")
            .join("hub-tech-lead")
            .join("SKILL.md")
            .is_file()
    );
    let applied_dsh = find_harness(&applied["status"], "dsh_desktop");
    assert_eq!(applied_dsh["bridge"]["released"], json!(true));
    assert_eq!(applied_dsh["bridge"]["plugin_installed"], json!(false));

    let body = uninstall_body(DshDesktop, Some(SeatRole::TechLead), dsh_arg);
    let (status_code, uninstalled) = server
        .write(Method::POST, "/api/harness/uninstall", body)
        .await;
    assert_eq!(status_code, StatusCode::OK, "{uninstalled}");
    let steps = manual_steps_text(&uninstalled);
    assert!(
        steps.contains("DSH 官方桌面 CLI 卸载 dsh-hub-bridge 插件失败"),
        "{steps}"
    );
    assert!(steps.contains("退出码 7"), "{steps}");
    assert!(
        steps.contains(
            "在 DSH Desktop 的 Plugins 页面卸载 dsh-hub-bridge 插件（Agent Hub 不修改 DSH profile）"
        ),
        "{steps}"
    );
    assert_eq!(
        directory_snapshot(&bridge_dir).len(),
        BRIDGE_RUNTIME_FILE_COUNT
    );
    assert!(!dsh_home.join("skills").join("hub-tech-lead").exists());
}

#[tokio::test]
async fn harness_status_reports_detected_cli_paths_and_effective_directories() {
    let server = Fixture::start_with_env(
        Some(TOKEN),
        |_| None,
        |env| {
            let root = env
                .home_dir
                .parent()
                .expect("fixture root is above home")
                .to_path_buf();
            let bin = root.join("bin");
            fs::create_dir_all(&bin).expect("create fake cli bin dir");
            let node = bin.join("node.exe");
            let codex = bin.join("codex.exe");
            let claude = bin.join("claude.exe");
            let pi = bin.join("pi.exe");
            for path in [&node, &codex, &claude, &pi] {
                fs::write(path, b"").expect("write fake cli binary");
            }
            env.with_node_path(Some(node))
                .with_codex_cli_path(Some(codex))
                .with_claude_cli_path(Some(claude))
                .with_pi_cli_path(Some(pi))
        },
    )
    .await;
    let root = server.root();
    let (status_code, status) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{status}");
    let path_json = |path: &Path| json!(path.to_string_lossy().into_owned());
    assert_eq!(
        status["node_path"],
        path_json(
            server
                .harness_env
                .node_path
                .as_deref()
                .expect("injected node path")
        )
    );
    assert_eq!(
        status["codex_home"],
        path_json(&root.join("home").join(".codex"))
    );
    assert_eq!(
        status["claude_config_dir"],
        path_json(&root.join("home").join(".claude"))
    );
    assert_eq!(
        status["seats"]["codex_home"],
        path_json(&root.join("home").join(".codex"))
    );
    assert_eq!(
        status["seats"]["claude_config_dir"],
        path_json(&root.join("home").join(".claude"))
    );
    assert_eq!(status["seats"]["runner_configs"], json!({}));

    let codex = find_harness(&status, "codex_cli");
    assert_eq!(codex["label"], json!("Codex（Desktop / CLI）"), "{codex}");
    assert_eq!(
        codex["cli_path"],
        path_json(
            server
                .harness_env
                .codex_cli_path
                .as_deref()
                .expect("injected codex cli")
        ),
        "{codex}"
    );
    let claude = find_harness(&status, "claude_code");
    assert_eq!(
        claude["cli_path"],
        path_json(
            server
                .harness_env
                .claude_cli_path
                .as_deref()
                .expect("injected claude cli")
        ),
        "{claude}"
    );
    let pi = find_harness(&status, "pi_agent");
    assert_eq!(
        pi["cli_path"],
        path_json(
            server
                .harness_env
                .pi_cli_path
                .as_deref()
                .expect("injected pi cli")
        ),
        "{pi}"
    );
    assert_eq!(
        claude["config_path"],
        path_json(&root.join("home").join(".claude.json")),
        "default Claude config stays at <home>/.claude.json"
    );
    assert_eq!(
        codex["config_path"],
        path_json(&root.join("home").join(".codex").join("config.toml"))
    );
}

#[tokio::test]
async fn seats_persist_directories_and_runner_configs_and_apply_uses_them() {
    let server = Fixture::start(Some(TOKEN)).await;
    let root = server.root();
    let codex_dir = root.join("custom-codex");
    let claude_dir = root.join("custom-claude");
    let codex_text = codex_dir.to_string_lossy().into_owned();
    let claude_text = claude_dir.to_string_lossy().into_owned();
    let body = json!({
        "architect": "antigravity",
        "tech_leads": ["pi_agent", "codex_cli", "claude_code"],
        "codex_home": codex_text,
        "claude_config_dir": claude_text,
        "runner_configs": {
            "pi_agent": {
                "model": "  claude-sonnet-4.5 ",
                "thinking_effort": "high",
                "permission_mode": "acceptEdits",
                "paused": true
            },
            "codex_cli": {
                "model": "gpt-5.2-codex",
                "permission_mode": "workspace-write"
            },
            "claude_code": {
                "thinking_effort": "  ",
                "permission_mode": "bypassPermissions",
                "paused": false
            }
        }
    });
    let (status_code, saved) = server.write(Method::PUT, "/api/harness/seats", body).await;
    assert_eq!(status_code, StatusCode::OK, "{saved}");
    assert_eq!(saved["seats"]["codex_home"], json!(codex_text));
    assert_eq!(saved["seats"]["claude_config_dir"], json!(claude_text));
    assert_eq!(
        saved["seats"]["runner_configs"]["pi_agent"]["model"],
        json!("claude-sonnet-4.5"),
        "runner config values are trimmed before persistence"
    );
    assert_eq!(
        saved["seats"]["runner_configs"]["pi_agent"]["thinking_effort"],
        json!("high")
    );
    assert_eq!(
        saved["seats"]["runner_configs"]["pi_agent"]["permission_mode"],
        json!("acceptEdits")
    );
    assert_eq!(
        saved["seats"]["runner_configs"]["pi_agent"]["paused"],
        json!(true)
    );
    assert_eq!(
        saved["seats"]["runner_configs"]["codex_cli"]["paused"],
        json!(false),
        "missing paused defaults to false"
    );
    assert_eq!(
        saved["seats"]["runner_configs"]["claude_code"]["thinking_effort"],
        Value::Null,
        "blank runner config values normalize to null"
    );

    let prefs_path = server.harness_env.prefs_path.clone();
    let prefs = read_json(&prefs_path);
    assert_eq!(prefs["codex_home"], json!(codex_text));
    assert_eq!(prefs["claude_config_dir"], json!(claude_text));
    assert_eq!(prefs["runner_configs"]["pi_agent"]["paused"], json!(true));
    assert_eq!(
        prefs["runner_configs"]["codex_cli"]["model"],
        json!("gpt-5.2-codex")
    );
    assert_eq!(
        prefs["runner_configs"]["claude_code"]["permission_mode"],
        json!("bypassPermissions")
    );

    // GET /api/harness/seats returns the persisted preferences.
    let (status_code, fetched) = server.get("/api/harness/seats").await;
    assert_eq!(status_code, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["seats"], saved["seats"]);
    assert_eq!(fetched["prefs_path"], saved["prefs_path"]);

    // /api/harness/status resolves effective directories and exposes runner configs.
    let (status_code, status) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{status}");
    assert_eq!(status["codex_home"], json!(codex_text));
    assert_eq!(status["claude_config_dir"], json!(claude_text));
    assert_eq!(status["seats"]["codex_home"], json!(codex_text));
    assert_eq!(status["seats"]["claude_config_dir"], json!(claude_text));
    assert_eq!(
        status["seats"]["runner_configs"],
        saved["seats"]["runner_configs"]
    );
    let codex = find_harness(&status, "codex_cli");
    assert_eq!(
        codex["config_path"],
        json!(codex_dir.join("config.toml").to_string_lossy().into_owned())
    );
    assert!(
        codex["skills"]
            .as_array()
            .expect("codex skills")
            .iter()
            .all(|skill| skill["path"]
                .as_str()
                .is_some_and(|path| path
                    .starts_with(&codex_dir.join("skills").to_string_lossy().into_owned()))),
        "{codex}"
    );
    let claude = find_harness(&status, "claude_code");
    assert_eq!(
        claude["config_path"],
        json!(
            claude_dir
                .join(".claude.json")
                .to_string_lossy()
                .into_owned()
        )
    );
    assert!(
        claude["skills"]
            .as_array()
            .expect("claude skills")
            .iter()
            .all(|skill| skill["path"]
                .as_str()
                .is_some_and(|path| path
                    .starts_with(&claude_dir.join("skills").to_string_lossy().into_owned()))),
        "{claude}"
    );

    // One-click assembly uses the persisted directories.
    let (status_code, applied) = server
        .write(
            Method::POST,
            "/api/harness/apply",
            apply_body(CodexCli, SeatRole::Architect, None),
        )
        .await;
    assert_eq!(status_code, StatusCode::OK, "{applied}");
    assert!(codex_dir.join("config.toml").is_file());
    assert!(
        codex_dir
            .join("skills")
            .join("hub-architect")
            .join("SKILL.md")
            .is_file()
    );
    assert!(!root.join("home").join(".codex").exists());
    let (status_code, applied) = server
        .write(
            Method::POST,
            "/api/harness/apply",
            apply_body(ClaudeCode, SeatRole::Architect, None),
        )
        .await;
    assert_eq!(status_code, StatusCode::OK, "{applied}");
    assert!(claude_dir.join(".claude.json").is_file());
    assert!(
        claude_dir
            .join("skills")
            .join("hub-architect")
            .join("SKILL.md")
            .is_file()
    );
    assert!(
        !root.join("home").join(".claude.json").exists(),
        "legacy Claude config path must stay untouched"
    );
    let (status_code, status) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{status}");
    assert_eq!(
        find_harness(&status, "codex_cli")["mcp"]["configured"],
        json!(true)
    );
    assert_eq!(
        find_harness(&status, "claude_code")["mcp"]["configured"],
        json!(true)
    );

    // Invalid requests are rejected without touching the stored preferences.
    for invalid in [
        json!({
            "architect": "antigravity",
            "tech_leads": ["pi_agent"],
            "codex_home": "relative/codex"
        }),
        json!({
            "architect": "antigravity",
            "tech_leads": ["pi_agent"],
            "claude_config_dir": "relative/claude"
        }),
        json!({
            "architect": "antigravity",
            "tech_leads": ["pi_agent"],
            "runner_configs": {"unknown_harness": {}}
        }),
        json!({
            "architect": "antigravity",
            "tech_leads": ["pi_agent"],
            "runner_configs": {"pi_agent": {"model": "bad\u{0007}model"}}
        }),
        json!({
            "architect": "antigravity",
            "tech_leads": ["pi_agent"],
            "runner_configs": {"pi_agent": {"permission_mode": "x".repeat(65)}}
        }),
    ] {
        let (status_code, error) = server
            .write(Method::PUT, "/api/harness/seats", invalid)
            .await;
        assert_eq!(status_code, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"]["code"], json!("validation_error"), "{error}");
    }
    let unchanged = read_json(&prefs_path);
    assert_eq!(unchanged["codex_home"], json!(codex_text));
    assert_eq!(unchanged["claude_config_dir"], json!(claude_text));
    assert_eq!(
        unchanged["runner_configs"]["pi_agent"]["model"],
        json!("claude-sonnet-4.5")
    );
    assert_eq!(
        unchanged["runner_configs"]["pi_agent"]["paused"],
        json!(true)
    );
}

#[tokio::test]
async fn legacy_harness_prefs_without_new_fields_reload_cleanly() {
    let server = Fixture::start(Some(TOKEN)).await;
    let prefs_path = server.harness_env.prefs_path.clone();
    fs::write(
        &prefs_path,
        "{\n  \"architect\": \"claude_code\",\n  \"tech_lead\": \"codex_cli\"\n}\n",
    )
    .expect("write legacy prefs file");

    let (status_code, fetched) = server.get("/api/harness/seats").await;
    assert_eq!(status_code, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["seats"]["architect"], json!("claude_code"));
    assert_eq!(fetched["seats"]["tech_lead"], json!("codex_cli"));
    assert_eq!(fetched["seats"]["tech_leads"], json!(["codex_cli"]));
    assert_eq!(fetched["seats"]["codex_home"], Value::Null);
    assert_eq!(fetched["seats"]["claude_config_dir"], Value::Null);
    assert_eq!(fetched["seats"]["runner_configs"], json!({}));
    assert_eq!(
        fetched["seats"]["profiles"],
        json!([{
            "id": "default",
            "name": "默认编队",
            "architect_harness": "claude_code",
            "delivery_harnesses": ["codex_cli"]
        }]),
        "a legacy prefs file without profiles exposes one synthesized default formation"
    );

    let (status_code, status) = server.get("/api/harness/status").await;
    assert_eq!(status_code, StatusCode::OK, "{status}");
    assert_eq!(status["seats"]["architect"], json!("claude_code"));
    assert_eq!(status["seats"]["tech_lead"], json!("codex_cli"));
    assert_eq!(status["seats"]["runner_configs"], json!({}));
    assert_eq!(status["seats"]["profiles"], fetched["seats"]["profiles"]);
    let home = server.root().join("home");
    assert_eq!(
        status["codex_home"],
        json!(home.join(".codex").to_string_lossy().into_owned())
    );
    assert_eq!(
        status["claude_config_dir"],
        json!(home.join(".claude").to_string_lossy().into_owned())
    );
    assert_eq!(
        find_harness(&status, "claude_code")["config_path"],
        json!(home.join(".claude.json").to_string_lossy().into_owned()),
        "legacy prefs keep the legacy Claude config path"
    );

    // Existing full-replacement PUT semantics are preserved: omitting the new
    // fields clears the overrides and serializes a legacy-shaped prefs file.
    let (status_code, saved) = server
        .write(
            Method::PUT,
            "/api/harness/seats",
            json!({"architect": "antigravity", "tech_lead": "dsh_desktop"}),
        )
        .await;
    assert_eq!(status_code, StatusCode::OK, "{saved}");
    assert!(saved["seats"]["codex_home"].is_null());
    assert!(saved["seats"]["claude_config_dir"].is_null());
    assert_eq!(saved["seats"]["runner_configs"], json!({}));
    assert_eq!(
        saved["seats"]["profiles"],
        json!([{
            "id": "default",
            "name": "默认编队",
            "architect_harness": "antigravity",
            "delivery_harnesses": ["dsh_desktop"]
        }])
    );
    let raw = fs::read_to_string(&prefs_path).expect("read rewritten prefs");
    assert!(!raw.contains("codex_home"));
    assert!(!raw.contains("claude_config_dir"));
    assert!(!raw.contains("runner_configs"));
}

#[tokio::test]
async fn profiles_endpoint_persists_multi_formations_and_preserves_them_on_seat_save() {
    let server = Fixture::start(Some(TOKEN)).await;
    let (status_code, initial) = server.get("/api/harness/profiles").await;
    assert_eq!(status_code, StatusCode::OK, "{initial}");
    assert_eq!(initial["profiles"].as_array().map(Vec::len), Some(1));
    assert_eq!(initial["profiles"][0]["id"], json!("default"));
    assert_eq!(initial["profiles"][0]["name"], json!("默认编队"));
    assert_eq!(
        initial["profiles"][0]["architect_harness"],
        json!("antigravity")
    );
    assert_eq!(
        initial["profiles"][0]["delivery_harnesses"],
        json!(["dsh_desktop"])
    );
    assert_eq!(initial["seats"]["profiles"], initial["profiles"]);
    assert_eq!(
        initial["prefs_path"],
        json!(server.harness_env.prefs_path.to_string_lossy().into_owned())
    );

    let body = json!({
        "profiles": [
            {"id": "pure-dsh", "name": "纯 DSH 闭环", "architect_harness": "dsh_desktop", "delivery_harnesses": ["dsh_desktop"]},
            {"id": "pure-pi", "name": "纯 Pi 闭环", "architect_harness": "pi_agent", "delivery_harnesses": ["pi_agent", "dsh_desktop"]},
            {"name": " Codex 审阅 + Claude 交付 ", "architect_harness": "codex_cli", "delivery_harnesses": ["claude_code", "pi_agent", "claude_code"]}
        ]
    });
    let (status_code, saved) = server
        .write(Method::PUT, "/api/harness/profiles", body)
        .await;
    assert_eq!(status_code, StatusCode::OK, "{saved}");
    let profiles = saved["profiles"].as_array().expect("profiles array");
    assert_eq!(profiles.len(), 3);
    assert_eq!(profiles[0]["id"], json!("pure-dsh"));
    assert_eq!(profiles[0]["architect_harness"], json!("dsh_desktop"));
    assert_eq!(profiles[0]["delivery_harnesses"], json!(["dsh_desktop"]));
    assert_eq!(profiles[1]["architect_harness"], json!("pi_agent"));
    assert_eq!(
        profiles[1]["delivery_harnesses"],
        json!(["pi_agent", "dsh_desktop"])
    );
    assert_eq!(profiles[2]["name"], json!("Codex 审阅 + Claude 交付"));
    assert_eq!(
        profiles[2]["delivery_harnesses"],
        json!(["claude_code", "pi_agent"]),
        "delivery lists are deduplicated preserving order"
    );
    assert!(
        profiles[2]["id"].as_str().is_some_and(|id| !id.is_empty()),
        "blank ids are generated: {saved}"
    );
    let union = json!(["dsh_desktop", "pi_agent", "claude_code"]);
    assert_eq!(saved["seats"]["architect"], json!("dsh_desktop"));
    assert_eq!(saved["seats"]["tech_lead"], json!("dsh_desktop"));
    assert_eq!(
        saved["seats"]["tech_leads"], union,
        "tech_leads mirrors the ordered deduplicated union"
    );
    assert_eq!(saved["seats"]["profiles"], saved["profiles"]);
    let prefs_on_disk = read_json(&server.harness_env.prefs_path);
    assert_eq!(prefs_on_disk["profiles"], saved["profiles"]);
    assert_eq!(prefs_on_disk["tech_leads"], union);
    assert_eq!(prefs_on_disk["tech_lead"], json!("dsh_desktop"));
    assert_eq!(prefs_on_disk["architect"], json!("dsh_desktop"));

    let (status_code, fetched) = server.get("/api/harness/profiles").await;
    assert_eq!(status_code, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["profiles"], saved["profiles"]);
    let (_, seats) = server.get("/api/harness/seats").await;
    assert_eq!(seats["seats"]["profiles"], saved["profiles"]);
    assert_eq!(seats["seats"]["tech_leads"], union);
    let (_, status) = server.get("/api/harness/status").await;
    assert_eq!(status["seats"]["profiles"], saved["profiles"]);
    assert_eq!(status["seats"]["tech_leads"], union);
    assert_eq!(status["seats"]["architect"], json!("dsh_desktop"));
    assert_eq!(status["seats"]["tech_lead"], json!("dsh_desktop"));
    for item in status["harnesses"].as_array().expect("harnesses") {
        assert_eq!(item["mcp_supported"], json!(true), "{item}");
    }

    // Saving base assembly without `profiles` preserves custom formations.
    let pi_dir = server.root().join("custom-pi");
    let pi_text = pi_dir.to_string_lossy().into_owned();
    let (status_code, saved_seats) = server
        .write(
            Method::PUT,
            "/api/harness/seats",
            json!({
                "architect": "antigravity",
                "tech_lead": "dsh_desktop",
                "pi_agent_dir": pi_text,
                "runner_configs": {"pi_agent": {"model": "  gpt-5.2  ", "paused": true}}
            }),
        )
        .await;
    assert_eq!(status_code, StatusCode::OK, "{saved_seats}");
    assert_eq!(saved_seats["seats"]["profiles"], saved["profiles"]);
    assert_eq!(
        saved_seats["seats"]["architect"],
        json!("dsh_desktop"),
        "custom profiles own the effective seats while preserved"
    );
    assert_eq!(saved_seats["seats"]["tech_leads"], union);
    assert_eq!(saved_seats["seats"]["pi_agent_dir"], json!(pi_text));
    assert_eq!(
        saved_seats["seats"]["runner_configs"]["pi_agent"]["model"],
        json!("gpt-5.2")
    );
    let prefs_after_seats = read_json(&server.harness_env.prefs_path);
    assert_eq!(prefs_after_seats["profiles"], saved["profiles"]);

    // A bare JSON array replaces the formation list and keeps other prefs.
    let (status_code, replaced) = server
        .write(
            Method::PUT,
            "/api/harness/profiles",
            json!([{
                "id": "solo-pi",
                "name": "纯 Pi 闭环",
                "architect_harness": "pi_agent",
                "delivery_harnesses": ["pi_agent"]
            }]),
        )
        .await;
    assert_eq!(status_code, StatusCode::OK, "{replaced}");
    assert_eq!(replaced["profiles"].as_array().map(Vec::len), Some(1));
    assert_eq!(replaced["seats"]["architect"], json!("pi_agent"));
    assert_eq!(replaced["seats"]["tech_leads"], json!(["pi_agent"]));
    let prefs_after_replace = read_json(&server.harness_env.prefs_path);
    assert_eq!(prefs_after_replace["profiles"], replaced["profiles"]);
    assert_eq!(
        prefs_after_replace["pi_agent_dir"],
        json!(pi_text),
        "non-profile preferences survive profile saves"
    );
    assert_eq!(
        prefs_after_replace["runner_configs"]["pi_agent"]["paused"],
        json!(true)
    );

    // Invalid profile lists are rejected without touching stored prefs.
    let unchanged = read_json(&server.harness_env.prefs_path);
    let invalid_bodies = [
        json!({"profiles": []}),
        json!({"profiles": [{"id": "a", "name": "  ", "architect_harness": "antigravity", "delivery_harnesses": ["dsh_desktop"]}]}),
        json!({"profiles": [{"id": "a", "name": "A", "architect_harness": "antigravity", "delivery_harnesses": []}]}),
        json!({"profiles": [
            {"id": "dup", "name": "A", "architect_harness": "antigravity", "delivery_harnesses": ["dsh_desktop"]},
            {"id": "dup", "name": "B", "architect_harness": "pi_agent", "delivery_harnesses": ["pi_agent"]}
        ]}),
        json!({"profiles": [{"id": "bad", "name": "Bad", "architect_harness": "unknown", "delivery_harnesses": ["dsh_desktop"]}]}),
        json!({"profiles": [{"id": "bad", "name": "Bad", "architect_harness": "antigravity"}]}),
        json!({}),
    ];
    for invalid in invalid_bodies {
        let (status_code, error) = server
            .write(Method::PUT, "/api/harness/profiles", invalid.clone())
            .await;
        assert_eq!(status_code, StatusCode::BAD_REQUEST, "{invalid}: {error}");
        assert_eq!(
            error["error"]["code"],
            json!("validation_error"),
            "{invalid}: {error}"
        );
        assert_eq!(
            read_json(&server.harness_env.prefs_path),
            unchanged,
            "invalid profile body changed prefs: {invalid}"
        );
    }
}
