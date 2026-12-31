use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use agent_hub::harness::assets::{BRIDGE_RUNTIME_FILE_COUNT, EmbeddedBridge};

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn read_relative(path: &str) -> String {
    fs::read_to_string(manifest_dir().join(path))
        .unwrap_or_else(|error| panic!("read {path}: {error}"))
}

fn collect_runtime_files(dir: &Path, prefix: &str, out: &mut BTreeSet<String>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read dir {}: {error}", dir.display()))
        .map(|entry| entry.expect("dir entry"))
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        if path.is_dir() {
            if name == "test" || name == "test-kit" || name == "node_modules" {
                continue;
            }
            collect_runtime_files(&path, &rel, out);
        } else {
            out.insert(rel);
        }
    }
}

#[test]
fn bridge_runtime_manifest_matches_actual_files_and_embeds_usage_js() {
    let mut actual = BTreeSet::new();
    collect_runtime_files(&manifest_dir().join("dsh-hub-bridge"), "", &mut actual);
    assert_eq!(actual.len(), 17, "actual runtime files: {actual:?}");
    assert_eq!(actual.len(), BRIDGE_RUNTIME_FILE_COUNT);
    assert!(actual.contains("lib/usage.js"));
    assert!(actual.contains("lib/settings-api.js"));
    assert!(
        actual
            .iter()
            .all(|path| !path.starts_with("test/") && !path.starts_with("test-kit/"))
    );

    let embedded: BTreeSet<String> = EmbeddedBridge::iter()
        .map(|name| name.into_owned())
        .collect();
    assert_eq!(
        embedded, actual,
        "embedded bridge manifest must equal the runtime tree"
    );
}

#[test]
fn release_version_is_unified_at_061() {
    let cargo = read_relative("Cargo.toml");
    assert!(
        cargo
            .lines()
            .any(|line| line.trim() == "version = \"0.6.1\"")
    );
    assert!(
        !cargo
            .lines()
            .any(|line| line.trim() == "version = \"0.6.0\"")
    );
    assert!(
        !cargo
            .lines()
            .any(|line| line.trim() == "version = \"0.5.0\"")
    );

    let lock = read_relative("Cargo.lock");
    let lock = lock.replace("\r\n", "\n");
    assert!(
        lock.contains("name = \"agent-hub\"\nversion = \"0.6.1\""),
        "Cargo.lock root package version must be 0.6.1"
    );

    let package: serde_json::Value =
        serde_json::from_str(&read_relative("dsh-hub-bridge/package.json"))
            .expect("package.json must be valid JSON");
    assert_eq!(package["version"], "0.6.1");
    assert_eq!(package["engines"]["dsh"], "^0.4.0-alpha.1");

    let installer = read_relative("scripts/agent-hub.iss");
    assert!(installer.contains("#define MyAppVersion \"0.6.1\""));
    assert!(!installer.contains("\"0.6.0\""));
    assert!(!installer.contains("\"0.5.0\""));
}

#[test]
fn skills_document_two_tier_decisions_and_priority_directive() {
    let architect = read_relative("skills/hub-architect/SKILL.md");
    for needle in [
        "12 个 MCP 工具",
        "hub_handle_technical_decision",
        "retry_with_guidance",
        "escalate_to_human",
        "BLOCKED_ON_ARCHITECT",
        "owner_tier",
        "/api/decisions/:id/resolve",
        "403",
        "收口前同步审阅席 Token",
        "sync-architect",
        "max_architect_interventions",
    ] {
        assert!(architect.contains(needle), "hub-architect missing {needle}");
    }

    let lead = read_relative("skills/hub-tech-lead/SKILL.md");
    for needle in [
        "【最新裁决指令（必须优先执行）】",
        "置顶",
        "/api/config",
        "单一事实来源",
        "BLOCKED_ON_ARCHITECT",
        "decision_resolved",
    ] {
        assert!(lead.contains(needle), "hub-tech-lead missing {needle}");
    }
}

#[test]
fn spec_documents_v040_contract_surfaces() {
    let spec = read_relative("docs/SPEC.md");
    for needle in [
        "两级裁决与权限硬隔离",
        "token_usage_ledger",
        "max_architect_interventions = 2",
        "PATCH /api/config",
        "hub_handle_technical_decision",
        "BLOCKED_ON_ARCHITECT",
        "decision_escalated_to_human",
        "12 个薄代理工具",
        "17 个文件",
        "0.4.0",
    ] {
        assert!(spec.contains(needle), "SPEC missing {needle}");
    }
}
