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
fn release_version_is_unified_at_070() {
    let cargo = read_relative("Cargo.toml");
    assert!(
        cargo
            .lines()
            .any(|line| line.trim() == "version = \"0.7.1\"")
    );
    assert!(
        !cargo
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
        lock.contains("name = \"agent-hub\"\nversion = \"0.7.1\""),
        "Cargo.lock root package version must be 0.7.1"
    );

    let package: serde_json::Value =
        serde_json::from_str(&read_relative("dsh-hub-bridge/package.json"))
            .expect("package.json must be valid JSON");
    assert_eq!(package["version"], "0.7.1");
    assert_eq!(package["engines"]["dsh"], "^0.4.0-alpha.1");

    let installer = read_relative("scripts/agent-hub.iss");
    assert!(installer.contains("#define MyAppVersion \"0.7.1\""));
    assert!(!installer.contains("\"0.6.1\""));
    assert!(!installer.contains("\"0.6.0\""));
    assert!(!installer.contains("\"0.5.0\""));
}

#[test]
fn skills_document_two_tier_decisions_and_priority_directive() {
    let architect = read_relative("skills/hub-architect/SKILL.md");
    for needle in [
        "13 个 MCP 工具",
        "hub_list_profiles",
        "多套工作流编队识别",
        "开场带口令直接匹配",
        "profile_id",
        "delivery_harnesses",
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

#[test]
fn v070_docs_and_skill_document_profiles_five_end_mcp_and_sidebar() {
    let readme = read_relative("README.md");
    for needle in [
        "v0.7.0 新特性",
        "WorkflowProfile",
        "工作流编队",
        "hub_list_profiles",
        "13 个",
        "12 个",
        "cordis.patch.yml",
        "exposure: \"direct\"",
        "profile_id",
        "delivery_harnesses",
        "initiative_routing_updated",
        "403",
        "Ctrl+B",
        "全部需求",
        "0.7.0",
        "v0.6.1 新特性",
        "v0.6.0 新特性",
        "v0.5.0 新特性",
        "v0.4.0 新特性",
    ] {
        assert!(
            readme.contains(needle),
            "README missing v0.7.0 docs contract: {needle}"
        );
    }

    let spec = read_relative("docs/SPEC.md");
    for needle in [
        "v0.7.0 多套工作流编队",
        "WorkflowProfile",
        "hub_list_profiles",
        "审阅席 MCP 13 工具",
        "cordis.patch.yml",
        "exposure: \"direct\"",
        "initiative_routing_updated",
        "Migration 7",
        "403",
        "Ctrl+B",
        "全部需求",
        "版本号统一为 `0.7.0`",
        "12 个薄代理工具",
        "v0.4.0 变更基线",
        "v0.5.0 变更基线",
        "v0.6.0 变更基线",
        "v0.6.1 变更基线",
        "v0.7.0 变更基线",
    ] {
        assert!(
            spec.contains(needle),
            "SPEC missing v0.7.0 docs contract: {needle}"
        );
    }

    let architect = read_relative("skills/hub-architect/SKILL.md");
    for needle in [
        "13 个 MCP 工具",
        "多套工作流编队识别",
        "开场带口令直接匹配",
        "profile_id",
        "delivery_harnesses",
    ] {
        assert!(
            architect.contains(needle),
            "hub-architect missing v0.7.0 docs contract: {needle}"
        );
    }

    for (label, source) in [
        ("README.md", readme.as_str()),
        ("docs/SPEC.md", spec.as_str()),
        ("skills/hub-architect/SKILL.md", architect.as_str()),
    ] {
        for forbidden in ["C:\\Users\\", "/Users/", "/home/"] {
            assert!(
                !source.contains(forbidden),
                "{label} leaks a machine-local path fragment: {forbidden}"
            );
        }
    }
}

#[test]
fn v070_high_concurrency_wbs_and_conflict_retry_defaults_are_documented() {
    let architect = read_relative("skills/hub-architect/SKILL.md");
    for needle in [
        "契约先行",
        "WBS 并行度自检",
        "RootCount",
        "Waves",
        "默认并行，只加真阻塞边",
        "优先垂直切片",
        "公共强前置极薄化",
        "消灭无扇出的 1→1 串行链",
        "max_conflict_retries=3",
        "13 个 MCP 工具",
        "hub_handle_technical_decision",
    ] {
        assert!(
            architect.contains(needle),
            "hub-architect missing high-concurrency WBS contract: {needle}"
        );
    }
    assert!(
        !architect.contains("max_concurrency=1,"),
        "hub_create_initiative example must not anchor max_concurrency at 1"
    );

    let lead = read_relative("skills/hub-tech-lead/SKILL.md");
    for needle in [
        "git merge <integration>",
        "同步最新集成分支",
        "verify_cmd",
        "max_conflict_retries=3",
    ] {
        assert!(
            lead.contains(needle),
            "hub-tech-lead missing high-concurrency conflict contract: {needle}"
        );
    }
    let sync_mentions = lead.matches("同步最新集成分支").count();
    assert!(
        sync_mentions >= 2,
        "hub-tech-lead must emphasize syncing the integration branch in both delivery self-check and merge-conflict sections, found {sync_mentions}"
    );

    let spec = read_relative("docs/SPEC.md");
    assert!(
        spec.contains("max_conflict_retries = 3"),
        "SPEC must document the max_conflict_retries = 3 default"
    );
    assert!(
        !spec.contains("max_conflict_retries = 1"),
        "SPEC must not keep the old max_conflict_retries = 1 default"
    );

    let guide = read_relative("docs/agent-hub-使用指南.html");
    assert!(
        guide.contains("<div class=\"k\">合入冲突自解上限</div><div class=\"v\">3 轮</div>"),
        "guide must document the 3-round conflict self-resolution default"
    );
    assert!(
        !guide.contains("合入冲突经交付席 1 轮自解"),
        "guide must not keep the 1-round conflict limit"
    );

    let readme = read_relative("README.md");
    for needle in ["RootCount", "Waves", "max_conflict_retries", "3 轮"] {
        assert!(
            readme.contains(needle),
            "README missing high-concurrency WBS or conflict default contract: {needle}"
        );
    }

    for (label, source) in [
        ("skills/hub-tech-lead/SKILL.md", lead.as_str()),
        ("docs/agent-hub-使用指南.html", guide.as_str()),
    ] {
        for forbidden in ["C:\\Users\\", "/Users/", "/home/"] {
            assert!(
                !source.contains(forbidden),
                "{label} leaks a machine-local path fragment: {forbidden}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// REQ-POLISH-01 / WP-POLISH-06 · 跨面联调收口与全量回归门禁（v0.7.0 发布前终验）
// ---------------------------------------------------------------------------

#[test]
fn wp_polish_06_bridge_runtime_keeps_receipt_pipeline_in_seventeen_embedded_files() {
    let mut actual = BTreeSet::new();
    collect_runtime_files(&manifest_dir().join("dsh-hub-bridge"), "", &mut actual);
    assert_eq!(
        actual.len(),
        17,
        "dsh-hub-bridge runtime files must stay at exactly 17: {actual:?}"
    );
    assert_eq!(actual.len(), BRIDGE_RUNTIME_FILE_COUNT);
    assert!(
        actual
            .iter()
            .all(|path| !path.starts_with("test/") && !path.starts_with("test-kit/")),
        "test support must never be counted as runtime files: {actual:?}"
    );
    assert!(
        actual.contains("lib/dsh-sessions.js") && actual.contains("lib/bridge.js"),
        "WP-POLISH-05 cleanup modules must stay in the runtime tree: {actual:?}"
    );
    assert!(
        manifest_dir()
            .join("dsh-hub-bridge/test/dsh-sessions-cleanup.test.js")
            .is_file(),
        "WP-POLISH-05 bridge cleanup node tests must stay in the test suite"
    );

    // WP-POLISH-05 的真实回执链路必须留在嵌入的运行期文件里，不能在集成时被回退。
    let index = read_relative("dsh-hub-bridge/index.js");
    for needle in [
        "import { registerDshHostServiceInjection } from './lib/dsh-sessions.js'",
        "const disposeHostServices = registerDshHostServiceInjection({ ctx, bridge, runtime })",
    ] {
        assert!(
            index.contains(needle),
            "dsh-hub-bridge/index.js lost host service injection: {needle}"
        );
    }
    let sessions = read_relative("dsh-hub-bridge/lib/dsh-sessions.js");
    for needle in [
        "export function registerDshHostServiceInjection({ ctx, bridge, runtime = {} })",
        "ctx.inject([name], (child) => {",
        "bindHostService(name, service)",
        "this.injectedServices = { workspaceRegistry: undefined, sessions: undefined }",
    ] {
        assert!(
            sessions.contains(needle),
            "dsh-hub-bridge/lib/dsh-sessions.js lost Cordis injection contract: {needle}"
        );
    }
    let bridge = read_relative("dsh-hub-bridge/lib/bridge.js");
    for needle in [
        "dsh_sessions_cleanup",
        "/api/dsh-sessions/cleanup-result",
        "request_id",
        "this.sessions.workspaceRegistry()",
    ] {
        assert!(
            bridge.contains(needle),
            "dsh-hub-bridge/lib/bridge.js lost cleanup receipt contract: {needle}"
        );
    }

    // 17 个运行期文件不得夹带本机绝对路径或旧术语。
    for rel in &actual {
        let source = read_relative(&format!("dsh-hub-bridge/{rel}"));
        let lower = source.to_ascii_lowercase();
        assert!(
            !lower.contains("master") && !lower.contains("slave"),
            "dsh-hub-bridge/{rel} contains a forbidden legacy term"
        );
        assert!(
            !source.contains("C:\\Users\\")
                && !source.contains("/Users/")
                && !source.contains("/home/"),
            "dsh-hub-bridge/{rel} leaks a machine-local absolute path"
        );
    }

    let embedded: BTreeSet<String> = EmbeddedBridge::iter()
        .map(|name| name.into_owned())
        .collect();
    assert_eq!(
        embedded, actual,
        "embedded bridge manifest must equal the runtime tree"
    );
}
