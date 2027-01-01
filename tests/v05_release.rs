//! WP-V05-04 · v0.5.0 发布收口回归：
//! 双桥接嵌入式资产、Pi Agent 扩展释放/增量校验/卸载、版本号与打包脚本对齐。

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use agent_hub::harness::assets::{
    BRIDGE_RUNTIME_FILE_COUNT, EmbeddedPiBridge, PI_BRIDGE_RUNTIME_FILE_COUNT, bridge_files,
    pi_bridge_files,
};
use agent_hub::harness::{
    ChangeAction, HarnessEnv, HarnessId, SeatRole, apply, plan_apply, plan_uninstall, probe,
    uninstall,
};
use tempfile::TempDir;

const HUB_URL: &str = "http://127.0.0.1:7788";
const PI_RUNTIME_FILES: [&str; 10] = [
    "README.md",
    "index.js",
    "lib/config.js",
    "lib/http.js",
    "lib/messages.js",
    "lib/rpc-client.js",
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
    .with_pi_agent_dir(Some(root.join("pi-agent")))
}

fn collect_files(root: &PathBuf) -> Vec<PathBuf> {
    let mut files = Vec::new();
    fn walk(path: &PathBuf, out: &mut Vec<PathBuf>) {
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
    walk(root, &mut files);
    files.sort();
    files
}

#[test]
fn embedded_pi_bridge_ships_ten_runtime_files_without_tests() {
    assert_eq!(PI_BRIDGE_RUNTIME_FILE_COUNT, 10);
    assert_eq!(BRIDGE_RUNTIME_FILE_COUNT, 17);

    let pi_files = pi_bridge_files().expect("embedded pi-hub-bridge files");
    let names: Vec<&str> = pi_files.iter().map(|(path, _)| path.as_str()).collect();
    let expected: BTreeSet<&str> = PI_RUNTIME_FILES.into_iter().collect();
    assert_eq!(names.iter().copied().collect::<BTreeSet<_>>(), expected);
    assert_eq!(pi_files.len(), PI_BRIDGE_RUNTIME_FILE_COUNT);
    assert!(names.windows(2).all(|pair| pair[0] < pair[1]), "files are sorted");
    for (path, bytes) in &pi_files {
        assert!(
            !path.starts_with("test/") && !path.starts_with("test-kit/"),
            "test trees must never be embedded: {path}"
        );
        assert!(!bytes.is_empty(), "embedded runtime file must not be empty: {path}");
        if path.ends_with(".json") || path.ends_with(".js") || path.ends_with(".mjs") || path.ends_with(".md") {
            std::str::from_utf8(bytes)
                .unwrap_or_else(|error| panic!("embedded {path} is not UTF-8: {error}"));
        }
    }
    assert!(
        EmbeddedPiBridge::iter().all(|path| !path.starts_with("test/") && !path.starts_with("test-kit/")),
        "the embed derive itself must exclude test trees"
    );
    assert_eq!(EmbeddedPiBridge::iter().count(), PI_BRIDGE_RUNTIME_FILE_COUNT);

    let package = pi_files
        .iter()
        .find(|(path, _)| path == "package.json")
        .expect("embedded package.json");
    let text = std::str::from_utf8(&package.1).expect("package.json is UTF-8");
    assert!(text.contains("\"version\": \"0.7.0\""), "{text}");
    assert!(text.contains("\"extensions\""), "pi extension manifest is preserved: {text}");

    // DSH bridge remains 17 files and never embeds its test trees either.
    let dsh_files = bridge_files().expect("embedded dsh-hub-bridge files");
    assert_eq!(dsh_files.len(), BRIDGE_RUNTIME_FILE_COUNT);
    for (path, _) in &dsh_files {
        assert!(
            !path.starts_with("test/") && !path.starts_with("test-kit/"),
            "DSH test trees must never be embedded: {path}"
        );
    }
}

#[test]
fn pi_agent_releases_verifies_repairs_and_uninstalls_embedded_extension() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp);
    let extension_dir = env.pi_agent_dir.join("extensions").join("pi-hub-bridge");
    let skill_path = env
        .pi_agent_dir
        .join("skills")
        .join("hub-tech-lead")
        .join("SKILL.md");

    // Preview must not touch the filesystem and must plan both the Skill and the extension.
    let plan = plan_apply(&env, HarnessId::PiAgent, SeatRole::TechLead, None)
        .expect("plan Pi Agent apply");
    assert_eq!(plan.changes.len(), 2);
    assert_eq!(plan.changes[0].path, skill_path);
    assert_eq!(plan.changes[0].action, ChangeAction::Create);
    assert_eq!(plan.changes[1].path, extension_dir);
    assert_eq!(plan.changes[1].action, ChangeAction::Release);
    let files = plan.changes[1].files.clone().expect("release file list");
    assert_eq!(files.len(), PI_BRIDGE_RUNTIME_FILE_COUNT);
    assert!(files.iter().any(|file| file == "worker.mjs"));
    assert!(files.iter().any(|file| file == "lib/rpc-client.js"));
    assert!(!files.iter().any(|file| file.starts_with("test/")));
    assert!(!env.pi_agent_dir.exists(), "planning must not write anything");

    let outcome = apply(&env, HarnessId::PiAgent, SeatRole::TechLead, None)
        .expect("apply Pi Agent TechLead");
    assert_eq!(outcome.applied.len(), 2);
    assert!(outcome.applied.iter().all(|change| change.changed));
    assert!(outcome.manual_steps.iter().any(|step| {
        step.contains("worker.mjs") && step.contains(HUB_URL) && step.contains("--base-url")
    }));
    let released = collect_files(&extension_dir);
    assert_eq!(released.len(), PI_BRIDGE_RUNTIME_FILE_COUNT);

    let status = probe(&env, HarnessId::PiAgent, None).expect("probe after apply");
    let extension = status.extension.expect("extension status");
    assert_eq!(extension.dir, extension_dir);
    assert!(extension.installed);
    assert_eq!(extension.files, PI_BRIDGE_RUNTIME_FILE_COUNT);
    assert!(extension.released);

    // Idempotent re-apply writes nothing and creates no backups.
    let again = apply(&env, HarnessId::PiAgent, SeatRole::TechLead, None)
        .expect("reapply Pi Agent TechLead");
    assert!(again.applied.iter().all(|change| !change.changed));
    assert!(again.backups.is_empty());

    // Incremental verification: changing one embedded module invalidates release and
    // the next apply repairs only the needed extension files.
    let sse_path = extension_dir.join("lib").join("sse.js");
    let mut sse = fs::read_to_string(&sse_path).expect("read embedded sse.js");
    sse.push_str("\n// local drift\n");
    fs::write(&sse_path, sse).expect("tamper embedded sse.js");
    let drift = probe(&env, HarnessId::PiAgent, None).expect("probe drifted extension");
    let drift_extension = drift.extension.expect("extension status");
    assert!(drift_extension.installed);
    assert!(!drift_extension.released, "drift must be reported as not released");
    let repaired = apply(&env, HarnessId::PiAgent, SeatRole::TechLead, None)
        .expect("repair Pi Agent TechLead");
    assert!(!repaired.applied[0].changed, "Skill was already current");
    assert!(repaired.applied[1].changed, "extension release rewrites drifted files");
    assert!(repaired.backups.is_empty(), "extension release does not back up on repair");
    let after_repair = probe(&env, HarnessId::PiAgent, None).expect("probe after repair");
    assert!(after_repair.extension.expect("extension status").released);
    let restored = fs::read_to_string(&sse_path).expect("read restored sse.js");
    assert!(!restored.contains("local drift"), "repair restores the embedded bytes");

    // Uninstall backs up and removes both the Skill and the extension directory.
    let uninstall_plan = plan_uninstall(&env, HarnessId::PiAgent, Some(SeatRole::TechLead), None)
        .expect("plan Pi Agent uninstall");
    assert_eq!(uninstall_plan.changes.len(), 2);
    assert_eq!(
        uninstall_plan.changes[0].path,
        skill_path.parent().expect("skill dir"),
        "uninstall removes the whole Seat Skill directory"
    );
    assert_eq!(uninstall_plan.changes[1].path, extension_dir);
    assert!(uninstall_plan.changes.iter().all(|change| change.action == ChangeAction::Delete));

    let removed = uninstall(&env, HarnessId::PiAgent, Some(SeatRole::TechLead), None)
        .expect("uninstall Pi Agent TechLead");
    assert_eq!(removed.removed.len(), 2);
    assert_eq!(removed.backups.len(), 2);
    assert!(!removed.manual_steps.is_empty());
    assert!(!skill_path.exists());
    assert!(!extension_dir.exists());
    let extension_backup_root = env
        .local_appdata
        .join("agent-hub")
        .join("backups")
        .join("extensions")
        .join("pi_agent");
    assert_eq!(
        collect_files(&extension_backup_root).len(),
        PI_BRIDGE_RUNTIME_FILE_COUNT,
        "uninstall must back up every released runtime file"
    );
    let after_uninstall = probe(&env, HarnessId::PiAgent, None).expect("probe after uninstall");
    let extension = after_uninstall.extension.expect("extension status");
    assert!(!extension.installed);
    assert_eq!(extension.files, 0);
    assert!(!extension.released);
}

#[test]
fn pi_agent_architect_only_assembly_never_releases_or_removes_delivery_extension() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp);
    let extension_dir = env.pi_agent_dir.join("extensions").join("pi-hub-bridge");
    let mcp_path = env.pi_agent_dir.join("mcp.json");
    let skill_path = env
        .pi_agent_dir
        .join("skills")
        .join("hub-architect")
        .join("SKILL.md");

    let plan = plan_apply(&env, HarnessId::PiAgent, SeatRole::Architect, None)
        .expect("plan Pi Agent Architect");
    assert_eq!(
        plan.changes.len(),
        2,
        "architect seat assembles mcp.json and its Skill"
    );
    assert_eq!(plan.changes[0].path, mcp_path);
    assert_eq!(plan.changes[0].action, ChangeAction::Create);
    assert!(
        plan.changes[0]
            .content
            .as_deref()
            .is_some_and(|content| content.contains("\"exposure\": \"direct\"")),
        "Pi Agent reviewer MCP entry uses direct exposure: {:?}",
        plan.changes[0].content
    );
    assert_eq!(plan.changes[1].path, skill_path);
    assert_eq!(plan.changes[1].action, ChangeAction::Create);
    assert!(plan.manual_steps.is_empty());
    let outcome = apply(&env, HarnessId::PiAgent, SeatRole::Architect, None)
        .expect("apply Pi Agent Architect");
    assert_eq!(outcome.applied.len(), 2);
    assert!(outcome.applied.iter().all(|change| change.changed));
    assert!(outcome.manual_steps.is_empty());
    assert!(!extension_dir.exists(), "architect assembly must not release the delivery extension");
    assert!(skill_path.is_file(), "architect Skill is installed");
    let mcp_json: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&mcp_path).expect("read Pi Agent mcp.json"),
    )
    .expect("parse Pi Agent mcp.json");
    let entry = &mcp_json["mcpServers"]["agent-hub"];
    assert_eq!(entry["exposure"], serde_json::json!("direct"));
    assert_eq!(
        entry["args"],
        serde_json::json!(["mcp", "--url", HUB_URL])
    );
    assert_eq!(
        entry["command"],
        serde_json::json!(env.cli_path.to_string_lossy().into_owned())
    );

    // Releasing as TechLead keeps the reviewer mcp.json and then uninstalling
    // only the Architect seat removes mcp.json's agent-hub entry + its Skill
    // while the delivery extension stays released.
    let mcp_bytes = fs::read(&mcp_path).expect("mcp.json bytes before TechLead apply");
    apply(&env, HarnessId::PiAgent, SeatRole::TechLead, None).expect("apply Pi Agent TechLead");
    assert_eq!(
        fs::read(&mcp_path).expect("mcp.json bytes after TechLead apply"),
        mcp_bytes,
        "TechLead assembly must not rewrite the reviewer mcp.json"
    );
    assert_eq!(collect_files(&extension_dir).len(), PI_BRIDGE_RUNTIME_FILE_COUNT);
    let removed = uninstall(&env, HarnessId::PiAgent, Some(SeatRole::Architect), None)
        .expect("uninstall Pi Agent Architect");
    assert_eq!(
        removed.removed.len(),
        2,
        "architect uninstall removes the mcp.json entry and the architect Skill"
    );
    assert!(
        removed
            .removed
            .iter()
            .any(|change| change.path == mcp_path && change.action == ChangeAction::Update),
        "mcp.json is updated to remove the agent-hub entry: {:?}",
        removed.removed
    );
    assert!(removed.manual_steps.is_empty());
    assert!(!skill_path.exists(), "architect Skill is removed");
    let after_mcp: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&mcp_path).expect("read mcp.json after architect uninstall"),
    )
    .expect("parse mcp.json after architect uninstall");
    assert!(
        after_mcp["mcpServers"].get("agent-hub").is_none(),
        "agent-hub entry is removed: {after_mcp}"
    );
    assert!(extension_dir.exists(), "delivery extension must remain");
    assert_eq!(collect_files(&extension_dir).len(), PI_BRIDGE_RUNTIME_FILE_COUNT);
    let status = probe(&env, HarnessId::PiAgent, None).expect("probe after architect uninstall");
    assert!(status.extension.expect("extension status").released);
    assert!(!status.mcp.expect("MCP status").configured);
}

#[test]
fn v050_versions_and_packaging_scripts_are_aligned() {
    assert_eq!(env!("CARGO_PKG_VERSION"), "0.7.0");

    let cargo_toml = include_str!("../Cargo.toml");
    assert!(cargo_toml.contains("version = \"0.7.0\""), "Cargo.toml must be 0.7.0");
    assert!(!cargo_toml.contains("version = \"0.6.1\""), "Cargo.toml still carries 0.6.1");
    let cargo_lock = include_str!("../Cargo.lock");
    let agent_hub_entry = cargo_lock
        .split("name = \"agent-hub\"")
        .nth(1)
        .expect("Cargo.lock agent-hub entry");
    assert!(
        agent_hub_entry.trim_start().starts_with("version = \"0.7.0\""),
        "Cargo.lock agent-hub must be 0.7.0: {:.120}",
        agent_hub_entry
    );
    let dsh_pkg = include_str!("../dsh-hub-bridge/package.json");
    let pi_pkg = include_str!("../pi-hub-bridge/package.json");
    let codex_pkg = include_str!("../codex-hub-bridge/package.json");
    let claude_pkg = include_str!("../claude-hub-bridge/package.json");
    for (label, source) in [
        ("dsh-hub-bridge/package.json", dsh_pkg),
        ("pi-hub-bridge/package.json", pi_pkg),
        ("codex-hub-bridge/package.json", codex_pkg),
        ("claude-hub-bridge/package.json", claude_pkg),
    ] {
        assert!(source.contains("\"version\": \"0.7.0\""), "{label} must be 0.7.0");
        assert!(!source.contains("\"version\": \"0.6.1\""), "{label} still carries 0.6.1");
        assert!(!source.contains("\"version\": \"0.6.0\""), "{label} still carries 0.6.0");
        assert!(!source.contains("\"version\": \"0.5.0\""), "{label} still carries 0.5.0");
    }
    let iss = include_str!("../scripts/agent-hub.iss");
    assert!(iss.contains("#define MyAppVersion \"0.7.0\""), "installer version must be 0.7.0");
    assert!(!iss.contains("\"0.6.1\""), "installer must not keep the old 0.6.1 version");
    assert!(!iss.contains("\"0.6.0\""), "installer must not keep the old 0.6.0 version");
    assert!(!iss.contains("\"0.5.0\""), "installer must not keep the old version");

    let package_script = include_str!("../scripts/package-desktop.ps1");
    let build_script = include_str!("../scripts/build-installer.ps1");
    for (label, script) in [("package-desktop.ps1", package_script), ("build-installer.ps1", build_script)] {
        assert!(script.contains("pi-hub-bridge"), "{label} must package pi-hub-bridge");
        assert!(script.contains("codex-hub-bridge"), "{label} must package codex-hub-bridge");
        assert!(script.contains("claude-hub-bridge"), "{label} must package claude-hub-bridge");
        assert!(script.contains("dsh-hub-bridge"), "{label} must keep packaging dsh-hub-bridge");
        assert!(script.contains("test-kit"), "{label} must keep excluding test-kit");
        assert!(script.contains("piExcludedPath") || script.contains("pi-hub-bridge\\$excluded") || script.contains("pi-hub-bridge\\$excluded"), "{label} must reject excluded Pi test trees in the output");
    }
    for relative in [
        "package.json",
        "README.md",
        "index.js",
        "worker.mjs",
        "lib/config.js",
        "lib/http.js",
        "lib/messages.js",
        "lib/rpc-client.js",
        "lib/sse.js",
        "lib/usage.js",
    ] {
        assert!(
            package_script.contains(relative) || relative.starts_with("lib/") && package_script.contains("piBridgeLib"),
            "package-desktop.ps1 must include Pi runtime file {relative}"
        );
        assert!(
            build_script.contains(&relative.replace('/', "\\")),
            "build-installer.ps1 required payload must include Pi runtime file {relative}"
        );
    }
    assert!(
        package_script.contains("'package.json', 'README.md', 'index.js', 'worker.mjs'"),
        "package-desktop.ps1 must enumerate the Pi root runtime files"
    );
    assert!(
        build_script.contains("worker.mjs") && build_script.contains("rpc-client.js"),
        "build-installer.ps1 must verify the Pi worker and lib files"
    );

    // Docs and skills touched by this package must not leak machine-local paths.
    let sources: Vec<(&str, String)> = vec![
        ("README.md", include_str!("../README.md").to_owned()),
        ("docs/SPEC.md", include_str!("../docs/SPEC.md").to_owned()),
        ("docs/agent-hub-使用指南.html", include_str!("../docs/agent-hub-使用指南.html").to_owned()),
        ("skills/hub-architect/SKILL.md", include_str!("../skills/hub-architect/SKILL.md").to_owned()),
        ("skills/hub-tech-lead/SKILL.md", include_str!("../skills/hub-tech-lead/SKILL.md").to_owned()),
        ("src/harness/adapters.rs", include_str!("../src/harness/adapters.rs").to_owned()),
        ("src/harness/assets.rs", include_str!("../src/harness/assets.rs").to_owned()),
    ];
    let forbidden = ["C:\\Users\\", "/Users/", "/home/"];
    for (label, source) in &sources {
        for needle in forbidden {
            assert!(
                !source.contains(needle),
                "{label} leaks a machine-local path fragment: {needle}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// WP-SLOP-06 · 审查报告指南 F6：使用指南当前版本号必须随 Cargo.toml 的
// package.version 自动对齐，避免下一次升版只改 Cargo.toml 而指南再次漂移。
// ---------------------------------------------------------------------------

/// 读取 `Cargo.toml` 的 `[package].version`，作为版本一致性断言的单一事实来源。
fn cargo_package_version() -> String {
    let manifest = include_str!("../Cargo.toml");
    let package = manifest
        .split("[package]")
        .nth(1)
        .expect("Cargo.toml must declare a [package] section");
    let package = package
        .split("\n[")
        .next()
        .expect("[package] section body");
    package
        .lines()
        .map(str::trim)
        .find_map(|line| {
            line.strip_prefix("version = \"")
                .and_then(|value| value.strip_suffix('"'))
                .map(str::to_owned)
        })
        .expect("Cargo.toml package.version")
}

#[test]
fn usage_guide_current_version_matches_cargo_package_version() {
    let version = cargo_package_version();
    assert_eq!(
        version,
        env!("CARGO_PKG_VERSION"),
        "Cargo.toml package.version must match the crate version compiled into the binary"
    );

    let guide = include_str!("../docs/agent-hub-使用指南.html");
    let tagged = format!("v{version}");
    for (label, needle) in [
        ("title", format!("<title>Agent Hub 使用指南 · {tagged}</title>")),
        (
            "meta description",
            format!("content=\"Agent Hub {tagged} 主人使用指南："),
        ),
        (
            "topnav version badge",
            format!("<span class=\"ver\">{tagged}</span>"),
        ),
        ("hero tag", format!("<div class=\"tag\">{tagged} · ")),
        ("hero pill", format!("<span class=\"pill ok\">{tagged} · ")),
        (
            "footer",
            format!("Agent Hub 使用指南 · {tagged} · 权威源："),
        ),
    ] {
        assert!(
            guide.contains(&needle),
            "usage guide {label} must carry the current package version {tagged} from Cargo.toml"
        );
    }

    // 英雄区的版本标注必须全部指向当前版本，旧版 0.6.x 的页眉 / 徽标文案不得残留。
    let hero_start = guide
        .find("<div class=\"hero\" id=\"hero\">")
        .expect("usage guide hero section");
    let hero_end = guide[hero_start..]
        .find("<section id=\"s1\"")
        .map(|offset| hero_start + offset)
        .expect("usage guide hero end");
    let hero = &guide[hero_start..hero_end];
    assert!(
        hero.contains(&tagged),
        "usage guide hero must advertise the current version {tagged}"
    );
    for stale in ["0.6.0", "0.6.1"] {
        assert!(
            !hero.contains(stale),
            "usage guide hero still advertises the stale version {stale}"
        );
    }
    for (label, stale) in [
        ("v0.6.0 hero tag", "USER GUIDE · 零外部依赖"),
        ("v0.6.0 hero pill", "0.6.0 本地 Worker 托管器"),
    ] {
        assert!(
            !guide.contains(stale),
            "usage guide still carries the retired {label}: {stale}"
        );
    }
    assert!(
        !guide.contains("Agent Hub 使用指南 · v0.6.0"),
        "usage guide still carries the retired v0.6.0 title / footer label"
    );
}
