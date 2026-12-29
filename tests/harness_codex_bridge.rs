//! WP-V06-04 · Codex CLI 交付席桥接包内嵌、释放、状态、卸载、托管器接入与双端打包回归。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use agent_hub::harness::assets::{
    CODEX_BRIDGE_RUNTIME_FILE_COUNT, EmbeddedCodexBridge, codex_bridge_files,
};
use agent_hub::harness::adapters::save_prefs;
use agent_hub::harness::{
    ChangeAction, HarnessEnv, HarnessId, RunnerConfig, SeatPrefs, SeatRole, apply, plan_apply,
    plan_uninstall, probe, uninstall,
};
use agent_hub::runner::bridge_worker_candidates;
use tempfile::TempDir;

const HUB_URL: &str = "http://127.0.0.1:7788";
const CODEX_RUNTIME_FILES: [&str; 9] = [
    "README.md",
    "lib/codex-runner.js",
    "lib/config.js",
    "lib/http.js",
    "lib/messages.js",
    "lib/sse.js",
    "lib/usage.js",
    "package.json",
    "worker.mjs",
];

fn test_env(temp: &TempDir) -> HarnessEnv {
    let root = temp.path();
    HarnessEnv::new(
        root.join("home"),
        root.join("local"),
        Some(root.join("dsh-home")),
        root.join("bin").join(format!("agent-hub{}", std::env::consts::EXE_SUFFIX)),
        HUB_URL,
        root.join("harness-prefs.json"),
    )
}

fn worker_dir(env: &HarnessEnv) -> PathBuf {
    env.local_appdata
        .join("agent-hub")
        .join("codex-hub-bridge")
}

fn collect_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    fn walk(path: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                walk(&child, out);
            } else if entry.file_type().map(|kind| kind.is_file()).unwrap_or(false) {
                out.push(child);
            }
        }
    }
    if root.is_dir() {
        walk(root, &mut files);
    }
    files.sort();
    files
}

#[test]
fn embedded_codex_bridge_ships_nine_runtime_files_without_tests() {
    assert_eq!(CODEX_BRIDGE_RUNTIME_FILE_COUNT, 9);
    let files = codex_bridge_files().expect("embedded codex-hub-bridge files");
    let names: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
    let expected: BTreeSet<&str> = CODEX_RUNTIME_FILES.into_iter().collect();
    assert_eq!(names.iter().copied().collect::<BTreeSet<_>>(), expected);
    assert_eq!(files.len(), CODEX_BRIDGE_RUNTIME_FILE_COUNT);
    assert!(names.windows(2).all(|pair| pair[0] < pair[1]), "files are sorted");
    for (path, bytes) in &files {
        assert!(
            !path.starts_with("test/") && !path.starts_with("test-kit/"),
            "test trees must never be embedded: {path}"
        );
        assert!(!bytes.is_empty(), "embedded runtime file must not be empty: {path}");
        if path.ends_with(".json")
            || path.ends_with(".js")
            || path.ends_with(".mjs")
            || path.ends_with(".md")
        {
            std::str::from_utf8(bytes)
                .unwrap_or_else(|error| panic!("embedded {path} is not UTF-8: {error}"));
        }
    }
    assert!(
        EmbeddedCodexBridge::iter()
            .all(|path| !path.starts_with("test/") && !path.starts_with("test-kit/")),
        "the embed derive itself must exclude test trees"
    );
    assert_eq!(EmbeddedCodexBridge::iter().count(), CODEX_BRIDGE_RUNTIME_FILE_COUNT);

    let package = files
        .iter()
        .find(|(path, _)| path == "package.json")
        .expect("embedded package.json");
    let text = std::str::from_utf8(&package.1).expect("package.json is UTF-8");
    assert!(text.contains("\"name\": \"codex-hub-bridge\""), "{text}");
    assert!(text.contains("\"type\": \"module\""), "{text}");
    assert!(text.contains("\"node\": \">=24\""), "{text}");
    assert!(!text.contains("\"dependencies\""), "zero-dependency package: {text}");

    let worker = files
        .iter()
        .find(|(path, _)| path == "worker.mjs")
        .expect("embedded worker.mjs");
    let worker_text = std::str::from_utf8(&worker.1).expect("worker.mjs is UTF-8");
    assert!(worker_text.contains("client: CODEX_SSE_CLIENT"));
    assert!(worker_text.contains("const CODEX_SSE_CLIENT = 'codex_bridge'"));
    assert!(worker_text.contains("harness: CODEX_HARNESS"));
    assert!(worker_text.contains("buildRotationText"));

    let messages = files
        .iter()
        .find(|(path, _)| path == "lib/messages.js")
        .expect("embedded lib/messages.js");
    let messages_text = std::str::from_utf8(&messages.1).expect("messages.js is UTF-8");
    assert!(messages_text.contains("hub_save_handoff"));
    assert!(messages_text.contains("[Agent Hub 水位轮转]"));
    assert!(messages_text.contains("最新裁决指令（必须优先执行）"));

    let runner = files
        .iter()
        .find(|(path, _)| path == "lib/codex-runner.js")
        .expect("embedded lib/codex-runner.js");
    let runner_text = std::str::from_utf8(&runner.1).expect("codex-runner.js is UTF-8");
    assert!(runner_text.contains("approval_policy"));
    assert!(runner_text.contains("sandbox_mode"));
    assert!(runner_text.contains("mcp_servers.agent-hub.command"));
    assert!(runner_text.contains("mcp_servers.agent-hub.args"));
    assert!(runner_text.contains("exec") && runner_text.contains("resume"));
    assert!(runner_text.contains("--skip-git-repo-check"));

    let usage = files
        .iter()
        .find(|(path, _)| path == "lib/usage.js")
        .expect("embedded lib/usage.js");
    let usage_text = std::str::from_utf8(&usage.1).expect("usage.js is UTF-8");
    assert!(usage_text.contains("harness: 'codex_cli'"));
    assert!(usage_text.contains("source: 'exact_events'"));
    assert!(usage_text.contains("cached_input_tokens"));
    assert!(usage_text.contains("cache_write_input_tokens"));
    assert!(usage_text.contains("reasoning_output_tokens"));
}

#[test]
fn codex_cli_releases_verifies_repairs_and_uninstalls_embedded_worker() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp);
    let target_dir = worker_dir(&env);
    let config_path = env.codex_config_path();
    let skill_path = env
        .codex_home
        .join("skills")
        .join("hub-tech-lead")
        .join("SKILL.md");
    let embedded: Vec<(String, Vec<u8>)> = codex_bridge_files()
        .expect("embedded codex bridge")
        .into_iter()
        .map(|(path, bytes)| (path, bytes.into_owned()))
        .collect();

    // Preview must not touch the filesystem and must plan MCP + Skill + Worker release.
    let plan = plan_apply(&env, HarnessId::CodexCli, SeatRole::TechLead, None)
        .expect("plan Codex CLI apply");
    assert_eq!(plan.changes.len(), 3);
    assert_eq!(plan.changes[0].path, config_path);
    assert_eq!(plan.changes[0].action, ChangeAction::Create);
    assert_eq!(plan.changes[1].path, skill_path);
    assert_eq!(plan.changes[1].action, ChangeAction::Create);
    assert_eq!(plan.changes[2].path, target_dir);
    assert_eq!(plan.changes[2].action, ChangeAction::Release);
    assert!(plan.changes[2].changed);
    let files = plan.changes[2].files.clone().expect("release file list");
    assert_eq!(files.len(), CODEX_BRIDGE_RUNTIME_FILE_COUNT);
    assert!(files.iter().any(|file| file == "worker.mjs"));
    assert!(files.iter().any(|file| file == "lib/codex-runner.js"));
    assert!(files.iter().any(|file| file == "lib/usage.js"));
    assert!(!files.iter().any(|file| file.starts_with("test/")));
    assert!(
        plan.manual_steps
            .iter()
            .any(|step| step.contains("hub-tech-lead") && step.contains("codex-hub-bridge")),
        "{:?}",
        plan.manual_steps
    );
    assert!(
        plan.manual_steps.iter().any(|step| step.contains("--ignore-user-config")),
        "assembly note explains user config preservation: {:?}",
        plan.manual_steps
    );
    assert!(!env.codex_home.exists(), "planning must not write the Codex home");
    assert!(!target_dir.exists(), "planning must not release the worker");

    // Apply writes the user's Codex config entry, the Skill and the pure worker files.
    let outcome = apply(&env, HarnessId::CodexCli, SeatRole::TechLead, None)
        .expect("apply Codex CLI TechLead");
    assert_eq!(outcome.applied.len(), 3);
    assert!(outcome.applied.iter().all(|change| change.changed));
    assert!(outcome.backups.is_empty(), "fresh assembly creates no file backups");
    assert!(outcome.manual_steps.iter().any(|step| {
        step.contains("worker.mjs") && step.contains(HUB_URL) && step.contains("--base-url")
    }));
    assert_eq!(collect_files(&target_dir).len(), CODEX_BRIDGE_RUNTIME_FILE_COUNT);
    for (relative, bytes) in &embedded {
        let actual = fs::read(target_dir.join(relative)).expect("released worker file");
        assert_eq!(&actual, bytes, "released {relative} must match embedded bytes");
    }

    let status = probe(&env, HarnessId::CodexCli, None).expect("probe after apply");
    assert_eq!(status.bridge, None);
    assert!(status.extension.is_none());
    let worker = status.worker.as_ref().expect("Codex worker status");
    assert_eq!(worker.dir, target_dir);
    assert!(worker.installed);
    assert_eq!(worker.files, CODEX_BRIDGE_RUNTIME_FILE_COUNT);
    assert!(worker.released);
    let mcp = status.mcp.as_ref().expect("Codex MCP status");
    assert!(mcp.configured);
    assert_eq!(mcp.configured_url.as_deref(), Some(HUB_URL));
    assert!(!mcp.url_mismatch);

    // Idempotent re-apply writes nothing and creates no backups.
    let again = apply(&env, HarnessId::CodexCli, SeatRole::TechLead, None)
        .expect("reapply Codex CLI TechLead");
    assert!(again.applied.iter().all(|change| !change.changed));
    assert!(again.backups.is_empty());

    // Incremental verification: one changed byte invalidates release and apply repairs it.
    let runner_file = target_dir.join("lib").join("codex-runner.js");
    let mut tampered = fs::read_to_string(&runner_file).expect("read embedded codex-runner.js");
    tampered.push_str("\n// local drift\n");
    fs::write(&runner_file, &tampered).expect("tamper codex-runner.js");
    let drift = probe(&env, HarnessId::CodexCli, None).expect("probe drifted worker");
    let drift_worker = drift.worker.as_ref().expect("Codex worker status");
    assert!(drift_worker.installed);
    assert_eq!(drift_worker.files, CODEX_BRIDGE_RUNTIME_FILE_COUNT);
    assert!(!drift_worker.released, "drift must be reported as not released");
    let repaired = apply(&env, HarnessId::CodexCli, SeatRole::TechLead, None)
        .expect("repair Codex CLI TechLead");
    assert!(!repaired.applied[0].changed, "MCP config was already current");
    assert!(!repaired.applied[1].changed, "Skill was already current");
    assert!(repaired.applied[2].changed, "worker release rewrites drifted files");
    assert!(repaired.backups.is_empty(), "worker repair does not back up");
    let after_repair = probe(&env, HarnessId::CodexCli, None).expect("probe after repair");
    assert!(after_repair.worker.as_ref().expect("worker status").released);
    let restored = fs::read_to_string(&runner_file).expect("read restored codex-runner.js");
    assert!(!restored.contains("local drift"), "repair restores embedded bytes");

    // Uninstall preview and execution back up then remove the worker directory.
    let uninstall_plan = plan_uninstall(&env, HarnessId::CodexCli, Some(SeatRole::TechLead), None)
        .expect("plan Codex CLI uninstall");
    assert_eq!(uninstall_plan.changes.len(), 3);
    assert_eq!(uninstall_plan.changes[0].path, config_path);
    assert_eq!(uninstall_plan.changes[0].action, ChangeAction::Update);
    assert_eq!(uninstall_plan.changes[1].action, ChangeAction::Delete);
    assert_eq!(uninstall_plan.changes[2].path, target_dir);
    assert_eq!(uninstall_plan.changes[2].action, ChangeAction::Delete);
    assert!(
        uninstall_plan
            .changes
            .iter()
            .any(|change| change.action == ChangeAction::Delete && change.path == target_dir)
    );

    let removed = uninstall(&env, HarnessId::CodexCli, Some(SeatRole::TechLead), None)
        .expect("uninstall Codex CLI TechLead");
    assert_eq!(removed.removed.len(), 3);
    assert!(removed.removed.iter().any(|change| {
        change.action == ChangeAction::Delete && change.path == target_dir
    }));
    assert!(
        removed
            .manual_steps
            .iter()
            .any(|step| step.contains("codex-hub-bridge")),
        "{:?}",
        removed.manual_steps
    );
    assert!(!target_dir.exists(), "uninstall removes the worker directory");
    assert!(!skill_path.exists(), "uninstall removes the seat Skill");
    let backup_root = env
        .local_appdata
        .join("agent-hub")
        .join("backups")
        .join("bridges")
        .join("codex_cli");
    let backed_up = collect_files(&backup_root);
    assert_eq!(
        backed_up.len(),
        CODEX_BRIDGE_RUNTIME_FILE_COUNT,
        "uninstall must back up every worker runtime file"
    );
    for (relative, bytes) in &embedded {
        let backup_file = backed_up
            .iter()
            .find(|path| {
                path.to_string_lossy()
                    .replace('\\', "/")
                    .ends_with(relative.as_str())
            })
            .unwrap_or_else(|| panic!("missing backup for {relative}"));
        assert_eq!(fs::read(backup_file).expect("read worker backup"), *bytes);
    }

    let after_uninstall = probe(&env, HarnessId::CodexCli, None).expect("probe after uninstall");
    let worker = after_uninstall.worker.as_ref().expect("worker status after uninstall");
    assert!(!worker.installed);
    assert_eq!(worker.files, 0);
    assert!(!worker.released);
    assert!(!after_uninstall.mcp.as_ref().expect("MCP status").configured);
}

#[test]
fn codex_cli_architect_assembly_never_releases_or_removes_delivery_worker() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp);
    let target_dir = worker_dir(&env);

    let plan = plan_apply(&env, HarnessId::CodexCli, SeatRole::Architect, None)
        .expect("plan Codex CLI Architect");
    assert_eq!(plan.changes.len(), 2, "architect seat assembles MCP config and its Skill");
    assert!(plan.changes.iter().all(|change| change.path != target_dir));
    let outcome = apply(&env, HarnessId::CodexCli, SeatRole::Architect, None)
        .expect("apply Codex CLI Architect");
    assert_eq!(outcome.applied.len(), 2);
    assert!(!target_dir.exists(), "architect assembly must not release the delivery worker");
    let status = probe(&env, HarnessId::CodexCli, None).expect("probe architect-only");
    let worker = status.worker.as_ref().expect("Codex worker status");
    assert!(!worker.installed);
    assert_eq!(worker.files, 0);
    assert!(!worker.released);

    // Releasing as TechLead and then uninstalling only the Architect seat keeps the worker.
    apply(&env, HarnessId::CodexCli, SeatRole::TechLead, None).expect("apply Codex CLI TechLead");
    assert_eq!(collect_files(&target_dir).len(), CODEX_BRIDGE_RUNTIME_FILE_COUNT);
    let removed = uninstall(&env, HarnessId::CodexCli, Some(SeatRole::Architect), None)
        .expect("uninstall Codex CLI Architect");
    assert!(
        removed
            .removed
            .iter()
            .all(|change| change.path != target_dir),
        "architect uninstall must not remove the delivery worker: {:?}",
        removed.removed
    );
    assert!(target_dir.exists(), "delivery worker must remain");
    let status = probe(&env, HarnessId::CodexCli, None).expect("probe after architect uninstall");
    assert!(status.worker.as_ref().expect("worker status").released);
}

#[test]
fn runner_registry_and_packaging_scripts_cover_the_codex_bridge() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp);
    let candidates = bridge_worker_candidates(&env, HarnessId::CodexCli);
    assert_eq!(
        candidates.first(),
        Some(&worker_dir(&env).join("worker.mjs")),
        "the released <local_appdata>/agent-hub/codex-hub-bridge worker is preferred"
    );
    assert!(candidates.iter().all(|path| path.ends_with("worker.mjs")));

    let package_script = include_str!("../scripts/package-desktop.ps1");
    assert!(package_script.contains("codex-hub-bridge"));
    assert!(package_script.contains("codexBridgeLib"));
    assert!(package_script.contains("codexExcludedPath"));
    assert!(package_script.contains("codex-hub-bridge\\$excluded"));
    assert!(package_script.contains("'package.json', 'README.md', 'worker.mjs'"));
    assert!(package_script.contains("test-kit"));
    for required in ["package.json", "README.md", "worker.mjs"] {
        assert!(
            package_script.contains(required),
            "package-desktop.ps1 must include Codex runtime file {required}"
        );
    }

    let mac_script = include_str!("../scripts/package-macos.sh");
    assert!(mac_script.contains("CODEX_BRIDGE_SRC=\"$REPO_ROOT/codex-hub-bridge\""));
    assert!(mac_script.contains("CODEX_BRIDGE_DST="));
    assert!(mac_script.contains("CODEX_BRIDGE_DST/test"));
    assert!(mac_script.contains("test-kit"));
    for required in CODEX_RUNTIME_FILES {
        assert!(
            mac_script.contains(required),
            "package-macos.sh must verify/package Codex runtime file {required}"
        );
    }
    assert!(
        !package_script.contains("codex-hub-bridge\\test") &&
            !mac_script.contains("cp \"$CODEX_BRIDGE_SRC/test"),
        "packaging never copies test trees"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervisor_starts_released_codex_worker_with_runtime_parameters() {
    use std::time::{Duration, Instant};

    use agent_hub::runner::{
        RunnerSettings, RunnerState, RunnerSupervisor, RunnerSupervisorConfig,
    };
    use serde_json::Value;

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let node = HarnessEnv::probe_clis(
        std::env::var_os("PATH"),
        &[],
        &[],
        &|path| path.exists(),
    )
    .node
    .expect("node executable must be available on PATH");

    let mut env = test_env(&temp);
    fs::create_dir_all(&env.home_dir).expect("create home dir for managed worker cwd");
    env.node_path = Some(node.clone());
    let fake_codex = root.join("bin").join(if cfg!(windows) { "codex.cmd" } else { "codex" });
    fs::create_dir_all(fake_codex.parent().unwrap()).expect("create bin dir");
    fs::write(&fake_codex, "@echo off\r\n").expect("write fake codex cli");
    env.codex_cli_path = Some(fake_codex.clone());

    let info_path = root.join("codex-worker-info.json");
    let worker = worker_dir(&env).join("worker.mjs");
    fs::create_dir_all(worker.parent().unwrap()).expect("create released worker dir");
    let info_js =
        serde_json::to_string(&info_path.to_string_lossy().into_owned()).expect("encode info path");
    let script = format!(
        r#"import {{ appendFileSync }} from 'node:fs'
const pick = (name) => process.env[name] ?? null
appendFileSync({info_js}, JSON.stringify({{
  script: process.argv[1],
  argv: process.argv.slice(2),
  managed: pick('AGENT_HUB_MANAGED_BY_HUB'),
  runner: pick('AGENT_HUB_RUNNER_ID'),
  base: pick('AGENT_HUB_BASE_URL'),
  cliPath: pick('AGENT_HUB_CLI_PATH'),
  codexCmd: pick('AGENT_HUB_CODEX_CMD'),
  codexModel: pick('AGENT_HUB_CODEX_MODEL'),
  codexThinking: pick('AGENT_HUB_CODEX_THINKING'),
  codexSandbox: pick('AGENT_HUB_CODEX_SANDBOX_MODE'),
  model: pick('AGENT_HUB_MODEL'),
  thinking: pick('AGENT_HUB_THINKING_EFFORT'),
  permission: pick('AGENT_HUB_PERMISSION_MODE'),
  piModel: pick('AGENT_HUB_PI_MODEL'),
}}))
process.stdin.resume()
process.stdin.on('end', () => process.exit(0))
setInterval(() => {{}}, 1000)
"#
    );
    fs::write(&worker, script).expect("write fake released codex worker");
    assert!(
        worker.is_file(),
        "the supervisor must resolve the released Codex worker path"
    );

    let prefs = SeatPrefs::with_tech_leads(
        HarnessId::Antigravity,
        vec![HarnessId::CodexCli],
        None,
        None,
    )
    .expect("build prefs");
    let mut prefs = prefs;
    prefs.runner_configs.insert(
        HarnessId::CodexCli,
        RunnerConfig {
            model: Some("gpt-5-codex".to_owned()),
            thinking_effort: Some("high".to_owned()),
            permission_mode: Some("workspace-write".to_owned()),
            paused: false,
        },
    );
    save_prefs(&env.prefs_path, &prefs).expect("save prefs");

    let supervisor = RunnerSupervisor::start(RunnerSupervisorConfig {
        hub_url: HUB_URL.to_owned(),
        db_path: root.join("hub.sqlite3"),
        harness_env: Some(env.clone()),
        settings: RunnerSettings {
            backoff: [
                Duration::from_millis(60),
                Duration::from_millis(120),
                Duration::from_millis(200),
            ],
            stable_after: Duration::from_secs(5),
            max_failures: 5,
            stop_grace: Duration::from_millis(400),
            force_kill_wait: Duration::from_millis(400),
            log_capacity: 100,
        },
    });
    assert!(supervisor.is_enabled(), "supervisor must start inside the Tokio runtime");

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        let payload = supervisor.status().await.expect("runner status");
        let codex = payload
            .runners
            .iter()
            .find(|runner| runner.id == HarnessId::CodexCli)
            .expect("codex runner listed");
        if codex.status == RunnerState::Running {
            break codex.clone();
        }
        if Instant::now() > deadline {
            panic!("codex_cli runner never reached running: {codex:?}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(
        status.effective_config.model.as_deref(),
        Some("gpt-5-codex")
    );
    assert_eq!(
        status.effective_config.thinking_effort.as_deref(),
        Some("high")
    );
    assert_eq!(
        status.effective_config.permission_mode.as_deref(),
        Some("workspace-write")
    );
    assert_eq!(status.effective_config.cli_path.as_deref(), Some(fake_codex.as_path()));

    let deadline = Instant::now() + Duration::from_secs(10);
    let recorded: Value = loop {
        if let Ok(text) = fs::read_to_string(&info_path) {
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                break value;
            }
        }
        if Instant::now() > deadline {
            panic!("released codex worker did not record its launch environment");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(recorded["managed"], Value::String("1".to_owned()));
    assert_eq!(recorded["runner"], Value::String("codex_cli".to_owned()));
    assert_eq!(recorded["base"], Value::String(HUB_URL.to_owned()));
    assert_eq!(
        recorded["cliPath"],
        Value::String(env.cli_path.to_string_lossy().into_owned())
    );
    assert_eq!(
        recorded["codexCmd"],
        Value::String(fake_codex.to_string_lossy().into_owned())
    );
    assert_eq!(recorded["codexModel"], Value::String("gpt-5-codex".to_owned()));
    assert_eq!(recorded["codexThinking"], Value::String("high".to_owned()));
    assert_eq!(
        recorded["codexSandbox"],
        Value::String("workspace-write".to_owned())
    );
    assert_eq!(recorded["model"], Value::String("gpt-5-codex".to_owned()));
    assert_eq!(recorded["thinking"], Value::String("high".to_owned()));
    assert_eq!(recorded["permission"], Value::String("workspace-write".to_owned()));
    assert!(recorded["piModel"].is_null(), "Pi-specific env must not leak: {recorded}");
    let script = recorded["script"].as_str().expect("worker script path");
    assert!(
        script.ends_with("codex-hub-bridge/worker.mjs")
            || script.ends_with("codex-hub-bridge\\worker.mjs"),
        "unexpected worker script path: {script}"
    );
    let args: Vec<String> = serde_json::from_value(recorded["argv"].clone()).expect("argv");
    assert_eq!(args, vec!["--base-url".to_owned(), HUB_URL.to_owned()]);
    supervisor.shutdown().await;
}
