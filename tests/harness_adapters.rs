use std::fs;
use std::path::{Path, PathBuf};

use agent_hub::harness::adapters::ExtensionStatus;
use agent_hub::harness::adapters::validate_pi_agent_dir;
use agent_hub::harness::assets::{
    BRIDGE_RUNTIME_FILE_COUNT, EmbeddedBridge, EmbeddedSkills, bridge_files, render_bridge_patch,
    skill_source,
};
use agent_hub::harness::env::parse_dsh_install_location;
use agent_hub::harness::{
    ChangeAction, CliTool, DetectOptions, DetectedClis, HarnessEnv, HarnessError, HarnessId,
    RunnerConfig, SeatPrefs, SeatRole, apply, load_prefs, local_timestamp, plan_apply,
    plan_uninstall, probe, probe_all, save_prefs, uninstall, validate_claude_config_dir,
    validate_codex_home, validate_dsh_home,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const HUB_URL: &str = "http://127.0.0.1:7788";
const MCP_HARNESSES: [HarnessId; 3] = [
    HarnessId::Antigravity,
    HarnessId::ClaudeCode,
    HarnessId::CodexCli,
];

fn exe_name() -> String {
    format!("agent-hub{}", std::env::consts::EXE_SUFFIX)
}

fn test_env(temp: &TempDir, hub_url: &str) -> HarnessEnv {
    let root = temp.path();
    HarnessEnv::new(
        root.join("home"),
        root.join("local"),
        Some(root.join("dsh-home")),
        root.join("bin").join(exe_name()),
        hub_url,
        root.join("harness-prefs.json"),
    )
}

fn test_env_with_dsh(temp: &TempDir, hub_url: &str, dsh_home: Option<PathBuf>) -> HarnessEnv {
    let root = temp.path();
    HarnessEnv::new(
        root.join("home"),
        root.join("local"),
        dsh_home,
        root.join("bin").join(exe_name()),
        hub_url,
        root.join("harness-prefs.json"),
    )
}

fn with_hub_url(env: &HarnessEnv, hub_url: &str) -> HarnessEnv {
    HarnessEnv::new(
        &env.home_dir,
        &env.local_appdata,
        env.dsh_home.clone(),
        &env.cli_path,
        hub_url,
        &env.prefs_path,
    )
}

fn mcp_config_path(env: &HarnessEnv, id: HarnessId) -> PathBuf {
    match id {
        HarnessId::Antigravity => env
            .home_dir
            .join(".gemini")
            .join("config")
            .join("mcp_config.json"),
        HarnessId::ClaudeCode => env.home_dir.join(".claude.json"),
        HarnessId::CodexCli => env.home_dir.join(".codex").join("config.toml"),
        HarnessId::DshDesktop | HarnessId::PiAgent => panic!("use the DSH/Pi MCP path helpers"),
    }
}

fn dsh_mcp_path(env: &HarnessEnv) -> PathBuf {
    env.effective_dsh_home(None)
        .expect("test DSH env has dsh_home")
        .join("profiles")
        .join("desktop")
        .join("cordis.patch.yml")
}

fn pi_mcp_path(env: &HarnessEnv) -> PathBuf {
    env.pi_agent_dir.join("mcp.json")
}

fn skill_root(env: &HarnessEnv, id: HarnessId) -> PathBuf {
    match id {
        HarnessId::Antigravity => env.home_dir.join(".gemini").join("config").join("skills"),
        HarnessId::ClaudeCode => env.home_dir.join(".claude").join("skills"),
        HarnessId::CodexCli => env.home_dir.join(".codex").join("skills"),
        HarnessId::DshDesktop => env
            .effective_dsh_home(None)
            .expect("test DSH env has dsh_home")
            .join("skills"),
        HarnessId::PiAgent => env.pi_agent_dir.join("skills"),
    }
}

fn skill_file(env: &HarnessEnv, id: HarnessId, role: SeatRole) -> PathBuf {
    skill_root(env, id).join(role.skill()).join("SKILL.md")
}

fn bridge_dir(env: &HarnessEnv) -> PathBuf {
    env.local_appdata.join("agent-hub").join("dsh-hub-bridge")
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, content).expect("write fixture file");
}

fn collect_entries(root: &Path) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    collect_entries_into(root, &mut entries);
    entries.sort();
    entries
}

fn collect_entries_into(current: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read_dir) = fs::read_dir(current) else {
        return;
    };
    for entry in read_dir {
        let entry = entry.expect("read dir entry");
        let path = entry.path();
        out.push(path.clone());
        if entry.file_type().expect("file type").is_dir() {
            collect_entries_into(&path, out);
        }
    }
}

fn collect_files(root: &Path) -> Vec<PathBuf> {
    collect_entries(root)
        .into_iter()
        .filter(|path| path.is_file())
        .collect()
}

fn config_backups(root: &Path) -> Vec<PathBuf> {
    collect_files(root)
        .into_iter()
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().contains(".bak-"))
                .unwrap_or(false)
        })
        .collect()
}

fn parse_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).expect("read JSON fixture");
    serde_json::from_str(&text).expect("parse JSON fixture")
}

fn cli_path_string(env: &HarnessEnv) -> String {
    env.cli_path.to_string_lossy().into_owned()
}

fn mcp_entry(env: &HarnessEnv, id: HarnessId) -> Value {
    let root = parse_json(&mcp_config_path(env, id));
    root.get("mcpServers")
        .and_then(Value::as_object)
        .and_then(|servers| servers.get("agent-hub"))
        .cloned()
        .unwrap_or_else(|| panic!("missing agent-hub entry for {id:?}"))
}

/// Remove only the injected `[mcp_servers.agent-hub]` header and its body
/// lines, leaving surrounding blank lines and other tables untouched.
fn remove_toml_table_block(applied: &str, header: &str) -> String {
    let mut output = String::new();
    let mut in_block = false;
    for line in applied.split_inclusive('\n') {
        let content = line.trim_end_matches(['\r', '\n']);
        if !in_block {
            if content == header {
                in_block = true;
                continue;
            }
            output.push_str(line);
            continue;
        }
        if content.trim_start().starts_with('[') || content.trim().is_empty() {
            in_block = false;
            output.push_str(line);
        }
    }
    output
}

#[test]
fn model_ids_seats_and_prefs_round_trip() {
    assert_eq!(
        HarnessId::ALL,
        [
            HarnessId::Antigravity,
            HarnessId::DshDesktop,
            HarnessId::ClaudeCode,
            HarnessId::CodexCli,
            HarnessId::PiAgent,
        ]
    );
    let expected = [
        (HarnessId::Antigravity, "antigravity", "Antigravity"),
        (HarnessId::DshDesktop, "dsh_desktop", "DSH Desktop"),
        (HarnessId::ClaudeCode, "claude_code", "Claude Code"),
        (HarnessId::CodexCli, "codex_cli", "Codex（Desktop / CLI）"),
        (HarnessId::PiAgent, "pi_agent", "Pi Agent"),
    ];
    for (id, text, label) in expected {
        assert_eq!(id.as_str(), text);
        assert_eq!(id.label(), label);
        assert_eq!(HarnessId::parse(text), Some(id));
        assert_eq!(HarnessId::parse("unknown"), None);
        assert!(id.supports_mcp(), "all five harnesses support MCP: {id:?}");
        let encoded = serde_json::to_string(&id).expect("serialize id");
        assert_eq!(encoded, format!("\"{text}\""));
        assert_eq!(
            serde_json::from_str::<HarnessId>(&encoded).expect("deserialize id"),
            id
        );
    }
    assert!(
        HarnessId::ALL.iter().all(|id| id.supports_mcp()),
        "every harness id supports MCP"
    );

    assert_eq!(SeatRole::ALL, [SeatRole::Architect, SeatRole::TechLead]);
    let seats = [
        (SeatRole::Architect, "architect", "审阅席", "hub-architect"),
        (SeatRole::TechLead, "tech_lead", "交付席", "hub-tech-lead"),
    ];
    for (seat, text, label, skill) in seats {
        assert_eq!(seat.as_str(), text);
        assert_eq!(seat.label(), label);
        assert_eq!(seat.skill(), skill);
        assert_eq!(SeatRole::parse(text), Some(seat));
        assert_eq!(SeatRole::parse("reviewer"), None);
        let encoded = serde_json::to_string(&seat).expect("serialize seat");
        assert_eq!(encoded, format!("\"{text}\""));
        assert_eq!(
            serde_json::from_str::<SeatRole>(&encoded).expect("deserialize seat"),
            seat
        );
    }

    let defaults = SeatPrefs::default();
    assert_eq!(defaults.architect, HarnessId::Antigravity);
    assert_eq!(defaults.tech_lead, HarnessId::DshDesktop);
    assert_eq!(defaults.tech_leads, vec![HarnessId::DshDesktop]);
    assert_eq!(defaults.dsh_home, None);
    assert_eq!(defaults.pi_agent_dir, None);
    assert_eq!(
        defaults.profiles.len(),
        1,
        "default formation is synthesized"
    );
    let default_profile = &defaults.profiles[0];
    assert_eq!(default_profile.id, "default");
    assert_eq!(default_profile.name, "默认编队");
    assert_eq!(default_profile.architect_harness, HarnessId::Antigravity);
    assert_eq!(
        default_profile.delivery_harnesses,
        vec![HarnessId::DshDesktop]
    );
    assert_eq!(defaults.effective_profiles(), defaults.profiles);
    assert_eq!(defaults.effective_tech_leads(), vec![HarnessId::DshDesktop]);

    let pooled = SeatPrefs::with_tech_leads(
        HarnessId::Antigravity,
        vec![
            HarnessId::DshDesktop,
            HarnessId::PiAgent,
            HarnessId::DshDesktop,
        ],
        None,
        Some(PathBuf::from(r"D:\pi-agent")),
    )
    .expect("valid delivery pool");
    assert_eq!(pooled.tech_lead, HarnessId::DshDesktop);
    assert_eq!(
        pooled.tech_leads,
        vec![HarnessId::DshDesktop, HarnessId::PiAgent],
        "duplicates are dropped while preserving order"
    );
    assert_eq!(pooled.profiles.len(), 1);
    assert_eq!(
        pooled.profiles[0].delivery_harnesses,
        vec![HarnessId::DshDesktop, HarnessId::PiAgent],
        "the default formation mirrors the delivery pool"
    );
    assert_eq!(pooled.profiles[0].architect_harness, HarnessId::Antigravity);
    assert!(SeatPrefs::with_tech_leads(HarnessId::Antigravity, Vec::new(), None, None).is_err());
}

#[test]
fn env_resolve_dsh_home_four_levels() {
    let home = Path::new(r"C:\Users\someone");
    assert_eq!(
        HarnessEnv::resolve_dsh_home(
            Some(PathBuf::from(r"D:\explicit")),
            Some("D:\\env-dsh".into()),
            true,
            home,
        ),
        Some(PathBuf::from(r"D:\explicit"))
    );
    assert_eq!(
        HarnessEnv::resolve_dsh_home(None, Some("D:\\env-dsh".into()), true, home),
        Some(PathBuf::from(r"D:\env-dsh"))
    );
    assert_eq!(
        HarnessEnv::resolve_dsh_home(None, Some("".into()), true, home),
        Some(PathBuf::from(r"D:\dsh_home"))
    );
    assert_eq!(
        HarnessEnv::resolve_dsh_home(None, None, true, home),
        Some(PathBuf::from(r"D:\dsh_home"))
    );
    assert_eq!(
        HarnessEnv::resolve_dsh_home(None, None, false, home),
        Some(home.join(".dsh"))
    );
}

#[test]
fn env_resolve_cli_path_order_and_fallback() {
    let local = Path::new(r"C:\Local\AppData");
    let name = exe_name();
    let current = PathBuf::from(r"C:\tools\bin").join(&name);
    let first = current.parent().unwrap().join(&name);
    let second = local.join("Programs").join("agent-hub").join(&name);

    let only_first = HarnessEnv::resolve_cli_path(Some(current.clone()), local, &|path| {
        path == first.as_path()
    });
    assert_eq!(only_first, (first.clone(), true));

    let both = HarnessEnv::resolve_cli_path(Some(current.clone()), local, &|path| {
        path == first.as_path() || path == second.as_path()
    });
    assert_eq!(both, (first.clone(), true));

    let only_second = HarnessEnv::resolve_cli_path(Some(current.clone()), local, &|path| {
        path == second.as_path()
    });
    assert_eq!(only_second, (second.clone(), true));

    let missing = HarnessEnv::resolve_cli_path(Some(current), local, &|_| false);
    assert_eq!(missing, (second.clone(), false));

    let no_current = HarnessEnv::resolve_cli_path(None, local, &|path| path == second.as_path());
    assert_eq!(no_current, (second.clone(), true));

    let no_current_missing = HarnessEnv::resolve_cli_path(None, local, &|_| false);
    assert_eq!(no_current_missing, (second, false));
}

#[test]
fn env_for_smoke_and_prefs_path() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path();
    let db_path = data_dir.join("agent-hub.sqlite3");
    let env = HarnessEnv::for_smoke(data_dir, &db_path, HUB_URL);
    let root = data_dir.join("smoke-harness");

    assert_eq!(env.home_dir, root.join("home"));
    assert_eq!(
        env.local_appdata,
        root.join("home").join("AppData").join("Local")
    );
    assert_eq!(env.dsh_home, Some(root.join("dsh-home")));
    assert_eq!(
        env.cli_path,
        root.join("home")
            .join("AppData")
            .join("Local")
            .join("Programs")
            .join("agent-hub")
            .join(exe_name())
    );
    assert_eq!(env.prefs_path, HarnessEnv::prefs_path_for(&db_path));
    assert_eq!(env.hub_url, HUB_URL);
    assert!(env.dsh_cli_path.is_none());
    assert_eq!(
        env.pi_agent_dir,
        root.join("home").join(".pi").join("agent")
    );
    assert!(env.pi_cli_path.is_none());
    assert!(env.home_dir.starts_with(&root));
    assert!(env.local_appdata.starts_with(&root));
    assert!(env.cli_path.starts_with(&root));
    assert!(!root.exists(), "for_smoke must not create any directory");

    let prefs = HarnessEnv::prefs_path_for(Path::new(r"C:\data\hub.sqlite3"));
    assert_eq!(prefs, Path::new(r"C:\data\harness-prefs.json"));
    assert_eq!(
        HarnessEnv::resolve_home(Some("C:\\Users\\u".into())),
        PathBuf::from(r"C:\Users\u")
    );
    assert_eq!(HarnessEnv::resolve_home(None), PathBuf::from("."));
    assert_eq!(
        HarnessEnv::resolve_local_appdata(None, Path::new("C:\\Users\\u")),
        PathBuf::from(r"C:\Users\u").join("AppData").join("Local")
    );
    assert_eq!(
        HarnessEnv::resolve_local_appdata(Some("D:\\Local".into()), Path::new("C:\\Users\\u")),
        PathBuf::from(r"D:\Local")
    );
}

#[test]
fn env_resolve_pi_agent_dir_and_pi_cli_path() {
    let home = Path::new(r"C:\Users\someone");
    assert_eq!(
        HarnessEnv::resolve_pi_agent_dir(
            Some(PathBuf::from(r"D:\prefs-pi")),
            Some("D:\\env-pi".into()),
            home,
        ),
        PathBuf::from(r"D:\prefs-pi"),
        "explicit pref wins over PI_CODING_AGENT_DIR"
    );
    assert_eq!(
        HarnessEnv::resolve_pi_agent_dir(None, Some("D:\\env-pi".into()), home),
        PathBuf::from(r"D:\env-pi")
    );
    assert_eq!(
        HarnessEnv::resolve_pi_agent_dir(None, Some("".into()), home),
        home.join(".pi").join("agent")
    );
    assert_eq!(
        HarnessEnv::resolve_pi_agent_dir(None, None, home),
        home.join(".pi").join("agent")
    );

    let first_dir = Path::new(r"D:\tools-a");
    let second_dir = Path::new(r"D:\tools-b");
    let path_value: std::ffi::OsString = std::env::join_paths([first_dir, second_dir]).unwrap();
    let pi_name = if cfg!(windows) { "pi.cmd" } else { "pi" };
    let expected = second_dir.join(pi_name);
    let found = HarnessEnv::resolve_pi_cli_path(Some(path_value.clone()), &|path| {
        path == expected.as_path()
    });
    assert_eq!(found, Some(expected));
    assert_eq!(
        HarnessEnv::resolve_pi_cli_path(Some(path_value.clone()), &|_| false),
        None
    );
    assert_eq!(HarnessEnv::resolve_pi_cli_path(None, &|_| true), None);
    assert_eq!(
        HarnessEnv::resolve_pi_cli_path(Some("".into()), &|_| true),
        None
    );
}

#[test]
fn assets_embed_expected_skills_and_bridge_runtime_files() {
    let mut skill_names: Vec<String> = EmbeddedSkills::iter()
        .map(|name| name.into_owned())
        .collect();
    skill_names.sort();
    assert_eq!(skill_names.len(), 2);
    assert_eq!(
        skill_names,
        vec!["hub-architect/SKILL.md", "hub-tech-lead/SKILL.md"]
    );

    let bridge_names: Vec<String> = EmbeddedBridge::iter()
        .map(|name| name.into_owned())
        .collect();
    assert_eq!(bridge_names.len(), BRIDGE_RUNTIME_FILE_COUNT);
    assert_eq!(bridge_names.len(), 17);
    for name in &bridge_names {
        assert!(!name.starts_with("test/"), "unexpected test asset {name}");
        assert!(
            !name.starts_with("test-kit/"),
            "unexpected test-kit asset {name}"
        );
    }

    let files = bridge_files().expect("bridge files");
    assert_eq!(files.len(), 17);
    let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
    let mut sorted = paths.clone();
    sorted.sort_unstable();
    assert_eq!(paths, sorted);
    assert!(paths.contains(&"cordis.patch.yml"));
    assert!(paths.contains(&"lib/bridge.js"));
    assert!(paths.contains(&"lib/define-tool.js"));
    assert!(paths.contains(&"package.json"));
    assert!(paths.contains(&"client.js"));
    assert!(paths.contains(&"lib/settings-api.js"));
    assert!(paths.contains(&"lib/usage.js"));
    assert!(paths.iter().all(|path| !path.starts_with("test/")));
    assert!(paths.iter().all(|path| !path.starts_with("test-kit/")));

    let embedded_patch = EmbeddedBridge::get("cordis.patch.yml").expect("embedded patch");
    let embedded_text = std::str::from_utf8(&embedded_patch.data).expect("patch is UTF-8");
    let rendered = render_bridge_patch("http://127.0.0.1:7999").expect("render patch");
    let original_lines: Vec<&str> = embedded_text.lines().collect();
    let rendered_lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(original_lines.len(), rendered_lines.len());
    let mut changed = 0;
    for (before, after) in original_lines.iter().zip(rendered_lines.iter()) {
        if before == after {
            continue;
        }
        changed += 1;
        assert!(before.trim_start().starts_with("baseUrl:"));
        assert_eq!(after.trim_start(), "baseUrl: http://127.0.0.1:7999");
    }
    assert_eq!(changed, 1);
    assert!(rendered.contains("http://127.0.0.1:7999"));
    assert!(!rendered.contains("http://127.0.0.1:7788"));
    assert_eq!(
        rendered.matches('\n').count(),
        embedded_text.matches('\n').count()
    );

    // Embedded assets are built from the checkout, which may use git's
    // platform-native CRLF line endings on Windows. YAML front matter markers
    // must be present regardless of line-ending style.
    let tech_lead = skill_source(SeatRole::TechLead).expect("tech lead skill");
    assert!(!tech_lead.is_empty());
    let tech_lead = tech_lead.replace("\r\n", "\n");
    assert!(tech_lead.starts_with("---\n"));
    assert!(tech_lead.contains("\n---\n"));
    let architect = skill_source(SeatRole::Architect).expect("architect skill");
    assert!(!architect.is_empty());
    let architect = architect.replace("\r\n", "\n");
    assert!(architect.starts_with("---\n"));
}

#[test]
fn mcp_harnesses_probe_plan_apply_and_idempotent_reapply() {
    for id in MCP_HARNESSES {
        let temp = tempfile::tempdir().expect("tempdir");
        let env = test_env(&temp, HUB_URL);
        let config_path = mcp_config_path(&env, id);

        let status = probe(&env, id, None).expect("probe fresh");
        assert_eq!(status.harness, id);
        assert_eq!(status.label, id.label());
        assert_eq!(status.config_path.as_deref(), Some(config_path.as_path()));
        assert!(!status.client_detected);
        assert!(!status.config_exists);
        assert_eq!(status.config_invalid, None);
        let mcp = status.mcp.expect("MCP status");
        assert!(!mcp.configured);
        assert_eq!(mcp.configured_url, None);
        assert!(!mcp.url_mismatch);
        assert_eq!(mcp.configured_command, None);
        assert_eq!(status.skills.len(), 2);
        assert!(status.skills.iter().all(|skill| !skill.installed));
        assert!(status.skills.iter().all(|skill| !skill.matches_embedded));
        assert_eq!(status.bridge, None);

        let plan = plan_apply(&env, id, SeatRole::Architect, None).expect("plan apply");
        assert_eq!(plan.harness, id);
        assert_eq!(plan.seat, Some(SeatRole::Architect));
        assert_eq!(plan.changes.len(), 2);
        assert!(plan.manual_steps.is_empty());
        let planned_mcp = &plan.changes[0];
        assert_eq!(planned_mcp.path, config_path);
        assert_eq!(planned_mcp.action, ChangeAction::Create);
        assert!(!planned_mcp.exists);
        assert!(planned_mcp.changed);
        assert_eq!(planned_mcp.backup, None);
        assert!(
            planned_mcp
                .content
                .as_deref()
                .is_some_and(|text| !text.is_empty())
        );
        assert!(!planned_mcp.summary.is_empty());
        assert_eq!(planned_mcp.files, None);
        let planned_skill = &plan.changes[1];
        let expected_skill = skill_file(&env, id, SeatRole::Architect);
        assert_eq!(planned_skill.path, expected_skill);
        assert_eq!(planned_skill.action, ChangeAction::Create);
        assert!(planned_skill.changed);
        assert_eq!(
            planned_skill.content.as_deref(),
            Some(skill_source(SeatRole::Architect).expect("embedded skill"))
        );

        assert!(
            collect_entries(temp.path()).is_empty(),
            "plan_apply must not touch the filesystem for {id:?}"
        );
        assert!(!config_path.exists());
        assert!(!expected_skill.exists());

        let outcome = apply(&env, id, SeatRole::Architect, None).expect("apply");
        assert_eq!(outcome.applied.len(), 2);
        assert!(outcome.applied.iter().all(|change| change.changed));
        assert!(outcome.applied.iter().all(|change| change.backup.is_none()));
        assert!(outcome.backups.is_empty());
        assert!(outcome.manual_steps.is_empty());
        assert!(config_path.is_file());
        assert_eq!(
            fs::read_to_string(&expected_skill).expect("skill file"),
            skill_source(SeatRole::Architect).expect("embedded skill")
        );

        if id == HarnessId::CodexCli {
            let config = fs::read_to_string(&config_path).expect("read TOML config");
            assert!(config.contains("[mcp_servers.agent-hub]"));
            assert!(config.ends_with('\n'));
        } else {
            let entry = mcp_entry(&env, id);
            assert_eq!(
                entry.get("command").and_then(Value::as_str),
                Some(cli_path_string(&env).as_str())
            );
            let args: Vec<&str> = entry
                .get("args")
                .and_then(Value::as_array)
                .expect("args array")
                .iter()
                .filter_map(Value::as_str)
                .collect();
            assert_eq!(args, vec!["mcp", "--url", HUB_URL]);
            if id == HarnessId::ClaudeCode {
                assert_eq!(entry.get("type").and_then(Value::as_str), Some("stdio"));
            } else {
                assert!(entry.get("type").is_none());
            }
            let text = fs::read_to_string(&config_path).expect("read JSON config");
            assert!(text.ends_with('\n'));
            assert!(text.ends_with("}\n"));
        }

        let status = probe(&env, id, None).expect("probe configured");
        assert!(status.client_detected);
        assert!(status.config_exists);
        assert_eq!(status.config_invalid, None);
        let mcp = status.mcp.expect("MCP status");
        assert!(mcp.configured);
        assert_eq!(mcp.configured_url.as_deref(), Some(HUB_URL));
        assert!(!mcp.url_mismatch);
        assert_eq!(
            mcp.configured_command.as_deref(),
            Some(cli_path_string(&env).as_str())
        );
        let architect = status
            .skills
            .iter()
            .find(|skill| skill.seat == SeatRole::Architect)
            .expect("architect status");
        assert!(architect.installed);
        assert!(architect.matches_embedded);
        let tech_lead = status
            .skills
            .iter()
            .find(|skill| skill.seat == SeatRole::TechLead)
            .expect("tech lead status");
        assert!(!tech_lead.installed);
        assert!(!tech_lead.matches_embedded);

        let config_before = fs::read(&config_path).expect("read config bytes");
        let skill_before = fs::read(&expected_skill).expect("read skill bytes");

        let plan_again = plan_apply(&env, id, SeatRole::Architect, None).expect("plan again");
        assert!(
            plan_again
                .changes
                .iter()
                .all(|change| change.action == ChangeAction::Unchanged && !change.changed)
        );
        assert!(
            plan_again
                .changes
                .iter()
                .all(|change| change.backup.is_none())
        );
        let outcome_again = apply(&env, id, SeatRole::Architect, None).expect("apply again");
        assert!(
            outcome_again
                .applied
                .iter()
                .all(|change| !change.changed && change.backup.is_none())
        );
        assert!(outcome_again.backups.is_empty());
        assert_eq!(fs::read(&config_path).expect("config bytes"), config_before);
        assert_eq!(
            fs::read(&expected_skill).expect("skill bytes"),
            skill_before
        );
        assert!(
            config_backups(temp.path()).is_empty(),
            "idempotent apply must not create backups for {id:?}"
        );
    }
}

#[test]
fn existing_json_config_keeps_other_fields_order_and_backs_up() {
    for id in [HarnessId::Antigravity, HarnessId::ClaudeCode] {
        let temp = tempfile::tempdir().expect("tempdir");
        let env = test_env(&temp, HUB_URL);
        let config_path = mcp_config_path(&env, id);
        let original = concat!(
            "{\n",
            "  \"zeta\": 1,\n",
            "  \"mcpServers\": {\n",
            "    \"other\": {\n",
            "      \"command\": \"other-bin\",\n",
            "      \"args\": [\n",
            "        \"x\"\n",
            "      ]\n",
            "    },\n",
            "    \"second\": {\n",
            "      \"command\": \"two\",\n",
            "      \"args\": []\n",
            "    }\n",
            "  },\n",
            "  \"alpha\": true\n",
            "}\n",
        );
        write_file(&config_path, original);

        let outcome = apply(&env, id, SeatRole::Architect, None).expect("apply existing config");
        assert_eq!(outcome.backups.len(), 1);
        let backup = outcome.backups[0].clone();
        assert!(backup.is_file());
        assert_eq!(
            fs::read(&backup).expect("backup bytes"),
            original.as_bytes()
        );

        let updated = parse_json(&config_path);
        let object = updated.as_object().expect("top-level object");
        let keys: Vec<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["zeta", "mcpServers", "alpha"]);
        assert_eq!(object.get("zeta").and_then(Value::as_i64), Some(1));
        assert_eq!(object.get("alpha").and_then(Value::as_bool), Some(true));

        let servers = object
            .get("mcpServers")
            .and_then(Value::as_object)
            .expect("mcpServers object");
        let server_keys: Vec<&str> = servers.keys().map(String::as_str).collect();
        assert_eq!(server_keys, vec!["other", "second", "agent-hub"]);
        assert_eq!(
            servers
                .get("other")
                .and_then(Value::as_object)
                .unwrap()
                .get("command")
                .and_then(Value::as_str),
            Some("other-bin")
        );
        assert_eq!(
            servers
                .get("other")
                .and_then(Value::as_object)
                .unwrap()
                .get("args"),
            Some(&serde_json::json!(["x"]))
        );
        assert_eq!(
            servers
                .get("second")
                .and_then(Value::as_object)
                .unwrap()
                .get("command")
                .and_then(Value::as_str),
            Some("two")
        );

        let entry = mcp_entry(&env, id);
        assert_eq!(
            entry.get("command").and_then(Value::as_str),
            Some(cli_path_string(&env).as_str())
        );
        let backup_files = config_backups(temp.path());
        assert_eq!(
            backup_files.len(),
            1,
            "expected exactly one backup for {id:?}"
        );
    }
}

#[test]
fn hub_url_change_reports_mismatch_and_updates_with_backup() {
    for id in MCP_HARNESSES {
        let temp = tempfile::tempdir().expect("tempdir");
        let env_a = test_env(&temp, "http://127.0.0.1:7788");
        apply(&env_a, id, SeatRole::Architect, None).expect("initial apply");
        let config_path = mcp_config_path(&env_a, id);
        let old_bytes = fs::read(&config_path).expect("old config bytes");

        let env_b = with_hub_url(&env_a, "http://127.0.0.1:7999");
        let status = probe(&env_b, id, None).expect("probe changed url");
        let mcp = status.mcp.expect("MCP status");
        assert!(mcp.configured);
        assert_eq!(mcp.configured_url.as_deref(), Some("http://127.0.0.1:7788"));
        assert!(mcp.url_mismatch);

        let plan = plan_apply(&env_b, id, SeatRole::Architect, None).expect("plan url change");
        assert_eq!(plan.changes[0].action, ChangeAction::Update);
        assert!(plan.changes[0].changed);
        assert!(
            plan.changes[0]
                .backup
                .as_deref()
                .is_some_and(|name| name.contains(".bak-"))
        );
        assert_eq!(plan.changes[1].action, ChangeAction::Unchanged);

        let outcome = apply(&env_b, id, SeatRole::Architect, None).expect("apply url change");
        assert_eq!(outcome.backups.len(), 1);
        assert_eq!(fs::read(&outcome.backups[0]).expect("backup"), old_bytes);

        let status = probe(&env_b, id, None).expect("probe updated");
        let mcp = status.mcp.expect("MCP status");
        assert!(mcp.configured);
        assert_eq!(mcp.configured_url.as_deref(), Some("http://127.0.0.1:7999"));
        assert!(!mcp.url_mismatch);
        match id {
            HarnessId::CodexCli => {
                let text = fs::read_to_string(&config_path).expect("TOML config");
                assert!(text.contains("http://127.0.0.1:7999"));
                assert!(!text.contains("http://127.0.0.1:7788"));
            }
            _ => {
                let entry = mcp_entry(&env_b, id);
                let args = entry.get("args").and_then(Value::as_array).expect("args");
                assert_eq!(
                    args.last().and_then(Value::as_str),
                    Some("http://127.0.0.1:7999")
                );
            }
        }
        assert_eq!(config_backups(temp.path()).len(), 1);
    }
}

#[test]
fn claude_keeps_extra_fields_and_existing_entry_keys() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp, HUB_URL);
    let config_path = mcp_config_path(&env, HarnessId::ClaudeCode);
    let original = r#"{
  "numStartups": 7,
  "projects": {
    "/work/demo": {
      "allowedTools": []
    }
  },
  "mcpServers": {
    "agent-hub": {
      "type": "sse",
      "command": "old-hub",
      "args": [
        "old"
      ],
      "env": {
        "FOO": "bar"
      }
    },
    "other": {
      "command": "other",
      "args": []
    }
  }
}
"#;
    write_file(&config_path, original);

    let outcome =
        apply(&env, HarnessId::ClaudeCode, SeatRole::Architect, None).expect("apply Claude config");
    assert_eq!(outcome.backups.len(), 1);
    assert_eq!(
        fs::read(&outcome.backups[0]).expect("backup"),
        original.as_bytes()
    );

    let updated = parse_json(&config_path);
    assert_eq!(updated.get("numStartups").and_then(Value::as_i64), Some(7));
    assert_eq!(
        updated
            .get("projects")
            .and_then(Value::as_object)
            .unwrap()
            .get("/work/demo"),
        Some(&serde_json::json!({ "allowedTools": [] }))
    );
    let servers = updated
        .get("mcpServers")
        .and_then(Value::as_object)
        .expect("servers");
    assert_eq!(
        servers
            .get("other")
            .and_then(Value::as_object)
            .unwrap()
            .get("command")
            .and_then(Value::as_str),
        Some("other")
    );

    let entry = mcp_entry(&env, HarnessId::ClaudeCode);
    assert_eq!(entry.get("type").and_then(Value::as_str), Some("stdio"));
    assert_eq!(
        entry.get("command").and_then(Value::as_str),
        Some(cli_path_string(&env).as_str())
    );
    assert_eq!(
        entry.get("args"),
        Some(&serde_json::json!(["mcp", "--url", HUB_URL]))
    );
    assert_eq!(entry.get("env"), Some(&serde_json::json!({ "FOO": "bar" })));
}

#[test]
fn codex_preserves_comments_other_tables_and_uninstall_restores() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp, HUB_URL);
    let config_path = mcp_config_path(&env, HarnessId::CodexCli);
    let original = concat!(
        "# top comment\n",
        "[model]\n",
        "name = \"gpt-5\"\n",
        "\n",
        "# keep other server comment\n",
        "[mcp_servers.other]\n",
        "# leading comment on command\n",
        "command = \"other-bin\" # trailing comment\n",
        "args = [\"a\", \"b\"]\n",
        "\n",
        "[model_settings]\n",
        "temperature = 0.2\n",
    );
    write_file(&config_path, original);

    apply(&env, HarnessId::CodexCli, SeatRole::Architect, None).expect("apply Codex config");
    let applied = fs::read_to_string(&config_path).expect("applied TOML");
    let header = "[mcp_servers.agent-hub]";
    let header_index = applied.find(header).expect("agent-hub table header");
    assert_eq!(
        &applied[..header_index],
        original,
        "everything before the new table must be byte-identical"
    );
    assert_eq!(
        remove_toml_table_block(&applied, header),
        original,
        "removing the new table must leave the original bytes intact"
    );
    let added = &applied[header_index..];
    assert!(added.contains("command = "));
    assert!(added.contains(&cli_path_string(&env)));
    assert!(added.contains("args = [\"mcp\", \"--url\""));
    assert!(added.contains(HUB_URL));

    let status = probe(&env, HarnessId::CodexCli, None).expect("probe Codex");
    let mcp = status.mcp.expect("MCP status");
    assert!(mcp.configured);
    assert_eq!(mcp.configured_url.as_deref(), Some(HUB_URL));
    assert_eq!(
        mcp.configured_command.as_deref(),
        Some(cli_path_string(&env).as_str())
    );

    let outcome = uninstall(&env, HarnessId::CodexCli, Some(SeatRole::Architect), None)
        .expect("uninstall Codex");
    let config_backup = outcome
        .backups
        .iter()
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().contains("config.toml.bak-"))
        })
        .expect("config backup");
    assert_eq!(fs::read_to_string(config_backup).expect("backup"), applied);
    assert_eq!(
        fs::read_to_string(&config_path).expect("restored TOML"),
        original,
        "uninstall must restore the original TOML bytes"
    );

    // Also cover a file that never had an `mcp_servers` table.
    let temp2 = tempfile::tempdir().expect("tempdir");
    let env2 = test_env(&temp2, HUB_URL);
    let config2 = mcp_config_path(&env2, HarnessId::CodexCli);
    let original2 = "# only model\n[model]\nname = \"gpt-5\"\n";
    write_file(&config2, original2);
    apply(&env2, HarnessId::CodexCli, SeatRole::Architect, None).expect("apply fresh Codex");
    let applied2 = fs::read_to_string(&config2).expect("applied TOML 2");
    let index2 = applied2.find(header).expect("agent-hub header 2");
    assert_eq!(&applied2[..index2], original2);
    assert_eq!(remove_toml_table_block(&applied2, header), original2);
    assert!(!applied2.contains("[mcp_servers]\n"));
    uninstall(&env2, HarnessId::CodexCli, Some(SeatRole::Architect), None).expect("uninstall 2");
    assert_eq!(
        fs::read_to_string(&config2).expect("restored TOML 2"),
        original2
    );
}

#[test]
fn codex_updates_existing_entry_in_place_keeping_comments() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp, HUB_URL);
    let config_path = mcp_config_path(&env, HarnessId::CodexCli);
    let original = concat!(
        "# head comment\n",
        "[model]\n",
        "name = \"gpt-5\"\n",
        "\n",
        "# agent-hub table comment\n",
        "[mcp_servers.agent-hub]\n",
        "# command line comment\n",
        "command = \"old-bin\" # trailing command comment\n",
        "# args line comment\n",
        "args = [\"old\", \"--url\", \"http://127.0.0.1:1\"] # trailing args comment\n",
    );
    write_file(&config_path, original);

    let plan = plan_apply(&env, HarnessId::CodexCli, SeatRole::Architect, None)
        .expect("plan existing Codex entry");
    assert_eq!(plan.changes[0].action, ChangeAction::Update);
    assert!(plan.changes[0].backup.is_some());

    let outcome = apply(&env, HarnessId::CodexCli, SeatRole::Architect, None).expect("apply");
    let backup = outcome
        .backups
        .iter()
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().contains("config.toml.bak-"))
        })
        .expect("config backup");
    assert_eq!(fs::read_to_string(backup).expect("backup"), original);

    let updated = fs::read_to_string(&config_path).expect("updated TOML");
    assert!(updated.contains("# head comment"));
    assert!(updated.contains("# agent-hub table comment"));
    assert!(updated.contains("# command line comment"));
    assert!(updated.contains("# trailing command comment"));
    assert!(updated.contains("# args line comment"));
    assert!(updated.contains("# trailing args comment"));
    assert!(updated.contains(&cli_path_string(&env)));
    assert!(updated.contains(HUB_URL));
    assert!(!updated.contains("old-bin"));
    assert!(!updated.contains("http://127.0.0.1:1"));

    let status = probe(&env, HarnessId::CodexCli, None).expect("probe updated");
    let mcp = status.mcp.expect("MCP status");
    assert!(mcp.configured);
    assert_eq!(mcp.configured_url.as_deref(), Some(HUB_URL));
    assert_eq!(
        mcp.configured_command.as_deref(),
        Some(cli_path_string(&env).as_str())
    );
}

#[test]
fn skills_crlf_matches_and_tech_lead_does_not_touch_architect() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp, HUB_URL);
    let architect_path = skill_file(&env, HarnessId::Antigravity, SeatRole::Architect);
    let embedded = skill_source(SeatRole::Architect).expect("embedded skill");
    let embedded_lf = embedded.replace("\r\n", "\n");
    let crlf = embedded_lf.replace('\n', "\r\n");
    write_file(&architect_path, &crlf);
    let crlf_bytes = fs::read(&architect_path).expect("CRLF bytes");

    let status = probe(&env, HarnessId::Antigravity, None).expect("probe CRLF skill");
    let architect = status
        .skills
        .iter()
        .find(|skill| skill.seat == SeatRole::Architect)
        .expect("architect status");
    assert!(architect.installed);
    assert!(architect.matches_embedded);
    assert_eq!(architect.path, architect_path);

    let plan = plan_apply(&env, HarnessId::Antigravity, SeatRole::Architect, None)
        .expect("plan CRLF apply");
    let planned_skill = plan
        .changes
        .iter()
        .find(|change| change.path == architect_path)
        .expect("planned skill");
    assert_eq!(planned_skill.action, ChangeAction::Unchanged);
    assert!(!planned_skill.changed);
    assert_eq!(planned_skill.backup, None);

    let outcome =
        apply(&env, HarnessId::Antigravity, SeatRole::Architect, None).expect("apply CRLF skill");
    assert!(outcome.backups.is_empty());
    assert_eq!(fs::read(&architect_path).expect("skill bytes"), crlf_bytes);

    apply(&env, HarnessId::Antigravity, SeatRole::TechLead, None).expect("apply TechLead");
    assert_eq!(
        fs::read(&architect_path).expect("architect untouched"),
        crlf_bytes
    );
    let tech_lead_path = skill_file(&env, HarnessId::Antigravity, SeatRole::TechLead);
    assert_eq!(
        fs::read_to_string(&tech_lead_path).expect("tech lead skill"),
        skill_source(SeatRole::TechLead).expect("embedded tech lead")
    );
    assert!(config_backups(temp.path()).is_empty());

    let status = probe(&env, HarnessId::Antigravity, None).expect("probe both skills");
    assert!(
        status
            .skills
            .iter()
            .all(|skill| skill.installed && skill.matches_embedded)
    );
}

#[test]
fn dsh_releases_bridge_ignores_profile_and_manages_skill() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp, HUB_URL);
    let dsh_home = env.dsh_home.clone().expect("dsh home");
    let profile_dir = dsh_home.join("profiles").join("desktop");
    let profile_package = profile_dir.join("package.json");
    let profile_patch = profile_dir.join("cordis.patch.yml");
    let original_package = "{\n  \"name\": \"dsh-desktop-profile\"\n}\n";
    let original_patch =
        "- insert:\n    - id: dsh-hub-bridge\n      config:\n        baseUrl: http://127.0.0.1:1\n";
    write_file(&profile_package, original_package);
    write_file(&profile_patch, original_patch);
    let profile_bytes = fs::read(&profile_package).expect("profile package");
    let patch_bytes = fs::read(&profile_patch).expect("profile patch");

    let status = probe(&env, HarnessId::DshDesktop, None).expect("probe DSH");
    assert_eq!(status.harness, HarnessId::DshDesktop);
    assert_eq!(status.config_path.as_deref(), Some(profile_patch.as_path()));
    assert!(
        status.config_exists,
        "the existing cordis.patch.yml is the DSH MCP config file"
    );
    assert_eq!(status.config_invalid, None);
    assert!(status.mcp_supported);
    let mcp = status.mcp.as_ref().expect("DSH MCP status");
    assert!(!mcp.configured);
    assert_eq!(mcp.configured_url, None);
    assert!(!mcp.url_mismatch);
    assert_eq!(
        status.bridge.as_ref().map(|bridge| bridge.released),
        Some(false)
    );
    assert!(status.client_detected);

    let plan =
        plan_apply(&env, HarnessId::DshDesktop, SeatRole::TechLead, None).expect("plan DSH apply");
    assert_eq!(plan.changes.len(), 2);
    let planned_skill = &plan.changes[0];
    assert_eq!(
        planned_skill.path,
        dsh_home
            .join("skills")
            .join("hub-tech-lead")
            .join("SKILL.md")
    );
    assert_eq!(planned_skill.action, ChangeAction::Create);
    let planned_bridge = &plan.changes[1];
    let release_dir = bridge_dir(&env);
    assert_eq!(planned_bridge.path, release_dir);
    assert_eq!(planned_bridge.action, ChangeAction::Release);
    assert!(planned_bridge.changed);
    assert_eq!(planned_bridge.backup, None);
    assert_eq!(
        planned_bridge.files.as_ref().map(Vec::len),
        Some(BRIDGE_RUNTIME_FILE_COUNT)
    );
    assert_eq!(
        planned_bridge.content.as_deref(),
        Some(
            render_bridge_patch(HUB_URL)
                .expect("rendered patch")
                .as_str()
        )
    );

    assert_eq!(plan.manual_steps.len(), 4);
    let forward_slash_dir = release_dir.to_string_lossy().replace('\\', "/");
    assert!(plan.manual_steps[0].contains(&release_dir.display().to_string()));
    assert!(plan.manual_steps[1].contains("plugin_manager(action=\"install_bundle\", target=\""));
    assert!(plan.manual_steps[1].contains(&format!("target=\"{forward_slash_dir}\"")));
    assert!(!forward_slash_dir.contains('\\'));
    assert!(plan.manual_steps[2].contains(HUB_URL));
    assert!(plan.manual_steps[3].contains("未找到 DSH 官方桌面 CLI"));

    let outcome = apply(&env, HarnessId::DshDesktop, SeatRole::TechLead, None).expect("apply DSH");
    assert_eq!(outcome.applied.len(), 2);
    assert_eq!(outcome.manual_steps, plan.manual_steps);
    let skill_path = dsh_home
        .join("skills")
        .join("hub-tech-lead")
        .join("SKILL.md");
    assert_eq!(
        fs::read_to_string(&skill_path).expect("DSH skill"),
        skill_source(SeatRole::TechLead).expect("embedded tech lead")
    );

    let released_files = collect_files(&release_dir);
    assert_eq!(released_files.len(), BRIDGE_RUNTIME_FILE_COUNT);
    for path in &released_files {
        let relative = path
            .strip_prefix(&release_dir)
            .expect("relative bridge path")
            .to_string_lossy()
            .replace('\\', "/");
        assert!(!relative.starts_with("test/"));
        assert!(!relative.starts_with("test-kit/"));
    }
    for (relative, embedded_bytes) in bridge_files().expect("bridge files") {
        let actual = fs::read(release_dir.join(&relative)).expect("released bridge file");
        if relative == "cordis.patch.yml" {
            assert_eq!(
                actual,
                render_bridge_patch(HUB_URL).expect("patch").as_bytes()
            );
            let text = String::from_utf8(actual).expect("UTF-8 patch");
            assert!(text.contains(&format!("baseUrl: {HUB_URL}")));
        } else {
            assert_eq!(actual, embedded_bytes.as_ref(), "mismatch for {relative}");
        }
    }

    assert_eq!(
        fs::read(&profile_package).expect("profile package"),
        profile_bytes
    );
    assert_eq!(
        fs::read(&profile_patch).expect("profile patch"),
        patch_bytes
    );
    assert_eq!(collect_files(&profile_dir).len(), 2);

    let status = probe(&env, HarnessId::DshDesktop, None).expect("probe DSH released");
    assert_eq!(
        status.bridge.as_ref().map(|bridge| bridge.released),
        Some(true)
    );
    assert_eq!(status.skills.len(), 2);
    assert!(
        status
            .skills
            .iter()
            .find(|skill| skill.seat == SeatRole::TechLead)
            .is_some_and(|skill| skill.installed && skill.matches_embedded)
    );

    // Fresh DSH home: applying the Architect seat writes the managed MCP fence
    // block plus the reviewer Skill, and never touches the profile package.
    let temp_arch = tempfile::tempdir().expect("tempdir arch");
    let env_arch = test_env(&temp_arch, HUB_URL);
    let dsh_home_arch = env_arch.dsh_home.clone().expect("dsh home arch");
    let plan_arch = plan_apply(&env_arch, HarnessId::DshDesktop, SeatRole::Architect, None)
        .expect("plan DSH architect");
    assert_eq!(plan_arch.changes.len(), 2);
    assert_eq!(
        plan_arch.changes[0].path,
        dsh_mcp_path(&env_arch),
        "architect MCP configuration targets the profile patch file"
    );
    assert_eq!(plan_arch.changes[0].action, ChangeAction::Create);
    let planned_block = plan_arch.changes[0]
        .content
        .as_deref()
        .expect("managed DSH MCP block preview");
    assert!(planned_block.contains("# >>> agent-hub-mcp (managed by Agent Hub) >>>"));
    assert!(planned_block.contains("# <<< agent-hub-mcp <<<"));
    assert!(planned_block.contains("@deepseek-ai/dsh-mcp-manager/server"));
    assert!(planned_block.contains("serverName: agent-hub"));
    assert!(planned_block.contains("transport: stdio"));
    assert!(planned_block.contains(&format!(
        "command: '{}'",
        cli_path_string(&env_arch).replace('\'', "''")
    )));
    assert!(planned_block.contains(&format!("- '{HUB_URL}'")));
    assert_eq!(
        plan_arch.changes[1].path,
        dsh_home_arch
            .join("skills")
            .join("hub-architect")
            .join("SKILL.md")
    );
    assert!(plan_arch.manual_steps.is_empty());
    let outcome_arch =
        apply(&env_arch, HarnessId::DshDesktop, SeatRole::Architect, None).expect("apply DSH arch");
    assert_eq!(outcome_arch.applied.len(), 2);
    assert_eq!(outcome_arch.manual_steps.len(), 0);
    assert!(!bridge_dir(&env_arch).exists());
    assert!(
        !dsh_home_arch
            .join("profiles")
            .join("desktop")
            .join("package.json")
            .exists(),
        "architect MCP assembly must not touch package.json"
    );
    let applied_patch = fs::read_to_string(dsh_mcp_path(&env_arch)).expect("DSH patch block");
    assert!(applied_patch.contains("# >>> agent-hub-mcp (managed by Agent Hub) >>>"));
    assert!(applied_patch.contains("# <<< agent-hub-mcp <<<"));
    assert!(applied_patch.contains("@deepseek-ai/dsh-mcp-manager/server"));
    assert!(applied_patch.contains("command: '"));
    assert!(applied_patch.contains(&cli_path_string(&env_arch)));
    assert!(applied_patch.contains(HUB_URL));
    assert!(
        dsh_home_arch
            .join("skills")
            .join("hub-architect")
            .join("SKILL.md")
            .is_file()
    );
    let arch_status = probe(&env_arch, HarnessId::DshDesktop, None).expect("probe DSH architect");
    let arch_mcp = arch_status.mcp.as_ref().expect("DSH MCP status");
    assert!(arch_mcp.configured);
    assert_eq!(arch_mcp.configured_url.as_deref(), Some(HUB_URL));
    assert!(!arch_mcp.url_mismatch);
    assert_eq!(
        arch_mcp.configured_command.as_deref(),
        Some(cli_path_string(&env_arch).as_str())
    );

    // Unknown dsh_home: probe still works, mutations are validation errors.
    let temp_none = tempfile::tempdir().expect("tempdir none");
    let env_none = test_env_with_dsh(&temp_none, HUB_URL, None);
    let status_none =
        probe(&env_none, HarnessId::DshDesktop, None).expect("probe DSH without home");
    assert!(!status_none.client_detected);
    assert!(status_none.skills.is_empty());
    assert!(status_none.bridge.is_some());
    assert_eq!(status_none.mcp, None);
    assert!(matches!(
        plan_apply(&env_none, HarnessId::DshDesktop, SeatRole::TechLead, None),
        Err(HarnessError::Validation(_))
    ));
    assert!(matches!(
        apply(&env_none, HarnessId::DshDesktop, SeatRole::TechLead, None),
        Err(HarnessError::Validation(_))
    ));
    assert!(matches!(
        plan_uninstall(&env_none, HarnessId::DshDesktop, None, None),
        Err(HarnessError::Validation(_))
    ));
    assert!(matches!(
        uninstall(&env_none, HarnessId::DshDesktop, None, None),
        Err(HarnessError::Validation(_))
    ));

    // Uninstall: skill is backed up outside the skill root; bridge and profile stay.
    let pre_uninstall_plan =
        plan_uninstall(&env, HarnessId::DshDesktop, Some(SeatRole::TechLead), None)
            .expect("plan DSH uninstall");
    assert_eq!(pre_uninstall_plan.changes.len(), 1);
    assert_eq!(pre_uninstall_plan.changes[0].action, ChangeAction::Delete);
    assert_eq!(pre_uninstall_plan.manual_steps.len(), 1);
    assert_eq!(
        pre_uninstall_plan.manual_steps[0],
        "在 DSH Desktop 的 Plugins 页面卸载 dsh-hub-bridge 插件（Agent Hub 不修改 DSH profile）"
    );

    let uninstall_outcome =
        uninstall(&env, HarnessId::DshDesktop, None, None).expect("uninstall DSH");
    assert_eq!(uninstall_outcome.removed.len(), 1);
    assert_eq!(uninstall_outcome.removed[0].action, ChangeAction::Delete);
    assert_eq!(
        uninstall_outcome.removed[0].path,
        dsh_home.join("skills").join("hub-tech-lead")
    );
    assert_eq!(uninstall_outcome.manual_steps.len(), 1);
    assert!(!dsh_home.join("skills").join("hub-tech-lead").exists());
    let skill_backup = uninstall_outcome.removed[0]
        .backup
        .clone()
        .expect("skill backup path");
    assert!(skill_backup.is_dir());
    assert!(
        skill_backup.starts_with(
            env.local_appdata
                .join("agent-hub")
                .join("backups")
                .join("skills")
                .join("dsh_desktop")
        )
    );
    assert_eq!(
        fs::read_to_string(skill_backup.join("SKILL.md")).expect("backed up skill"),
        skill_source(SeatRole::TechLead).expect("embedded tech lead")
    );
    assert!(uninstall_outcome.backups.contains(&skill_backup));
    assert_eq!(collect_files(&release_dir).len(), BRIDGE_RUNTIME_FILE_COUNT);
    assert_eq!(
        fs::read(&profile_package).expect("profile package"),
        profile_bytes
    );
    assert_eq!(
        fs::read(&profile_patch).expect("profile patch"),
        patch_bytes
    );
}

#[test]
fn backup_name_collision_uses_numeric_suffix() {
    let mut verified = false;
    for _ in 0..5 {
        let temp = tempfile::tempdir().expect("tempdir");
        let env = test_env(&temp, HUB_URL);
        let config_path = mcp_config_path(&env, HarnessId::Antigravity);
        let original = "{\n  \"old\": true\n}\n";
        write_file(&config_path, original);

        let timestamp = local_timestamp();
        let sentinel = config_path
            .parent()
            .expect("config parent")
            .join(format!("mcp_config.json.bak-{timestamp}"));
        fs::write(&sentinel, b"sentinel").expect("write sentinel");

        let outcome = apply(&env, HarnessId::Antigravity, SeatRole::Architect, None)
            .expect("apply with colliding backup");
        let Some(backup) = outcome
            .backups
            .iter()
            .find(|path| path.to_string_lossy().contains("mcp_config.json.bak-"))
            .cloned()
        else {
            panic!("expected config backup");
        };
        let name = backup
            .file_name()
            .expect("backup file name")
            .to_string_lossy()
            .into_owned();
        if !name.ends_with("-1") {
            // The wall clock advanced; retry in a fresh directory.
            continue;
        }
        assert_eq!(fs::read(&sentinel).expect("sentinel bytes"), b"sentinel");
        assert_eq!(
            fs::read(&backup).expect("backup bytes"),
            original.as_bytes()
        );
        assert_eq!(outcome.backups.len(), 1);
        assert!(backup.is_file());
        verified = true;
        break;
    }
    assert!(verified, "could not observe a same-second backup collision");
}

#[test]
fn invalid_configs_block_apply_and_uninstall() {
    let cases = [
        (HarnessId::Antigravity, "{ definitely not json"),
        (HarnessId::ClaudeCode, "[]"),
        (HarnessId::ClaudeCode, "{\"mcpServers\": []}"),
        (HarnessId::CodexCli, "= not toml ="),
        (HarnessId::CodexCli, "mcp_servers = \"wrong\"\n"),
    ];
    for (id, bad_content) in cases {
        let temp = tempfile::tempdir().expect("tempdir");
        let env = test_env(&temp, HUB_URL);
        let config_path = mcp_config_path(&env, id);
        write_file(&config_path, bad_content);

        let status = probe(&env, id, None).expect("probe invalid");
        assert!(status.config_exists);
        assert!(status.config_invalid.is_some());
        assert!(status.mcp.as_ref().is_some_and(|mcp| !mcp.configured));

        let entries_before = collect_entries(temp.path());
        assert!(matches!(
            plan_apply(&env, id, SeatRole::Architect, None),
            Err(HarnessError::InvalidConfig { .. })
        ));
        assert!(matches!(
            apply(&env, id, SeatRole::Architect, None),
            Err(HarnessError::InvalidConfig { .. })
        ));
        assert!(matches!(
            plan_uninstall(&env, id, Some(SeatRole::Architect), None),
            Err(HarnessError::InvalidConfig { .. })
        ));
        assert!(matches!(
            uninstall(&env, id, Some(SeatRole::Architect), None),
            Err(HarnessError::InvalidConfig { .. })
        ));
        assert_eq!(
            fs::read_to_string(&config_path).expect("invalid config"),
            bad_content
        );
        assert_eq!(collect_entries(temp.path()), entries_before);
        assert!(config_backups(temp.path()).is_empty());
    }
}

#[test]
fn empty_or_whitespace_json_configs_behave_like_empty_objects() {
    for (id, content) in [
        (HarnessId::Antigravity, ""),
        (HarnessId::Antigravity, " \r\n\t "),
        (HarnessId::ClaudeCode, ""),
        (HarnessId::ClaudeCode, "\n\t  \n"),
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let env = test_env(&temp, HUB_URL);
        let config_path = mcp_config_path(&env, id);
        write_file(&config_path, content);

        let status = probe(&env, id, None).expect("probe blank JSON config");
        assert_eq!(status.harness, id);
        assert!(status.config_exists);
        assert_eq!(
            status.config_invalid, None,
            "blank JSON config must not be reported as config_invalid: {id:?} {content:?}"
        );
        let mcp = status.mcp.expect("MCP status");
        assert!(!mcp.configured);
        assert_eq!(mcp.configured_url, None);
        assert!(!mcp.url_mismatch);

        let uninstall_plan =
            plan_uninstall(&env, id, None, None).expect("plan uninstall blank JSON config");
        assert!(
            uninstall_plan.changes.is_empty(),
            "nothing to remove from a blank config: {id:?}"
        );
        let no_op =
            uninstall(&env, id, None, None).expect("uninstall blank JSON config returns Ok(None)");
        assert!(no_op.removed.is_empty());
        assert_eq!(
            fs::read_to_string(&config_path).expect("blank config must stay untouched"),
            content
        );

        let plan = plan_apply(&env, id, SeatRole::Architect, None).expect("plan apply blank JSON");
        let planned_mcp = plan
            .changes
            .iter()
            .find(|change| change.path == config_path)
            .expect("config change");
        assert_eq!(planned_mcp.action, ChangeAction::Update);
        assert!(planned_mcp.exists);
        assert!(planned_mcp.changed);
        assert!(
            planned_mcp.backup.is_some(),
            "replacing a blank file must keep a backup"
        );

        let outcome = apply(&env, id, SeatRole::Architect, None).expect("apply blank JSON config");
        let applied_mcp = outcome
            .applied
            .iter()
            .find(|change| change.path == config_path)
            .expect("applied config");
        assert!(applied_mcp.changed);
        let backup = applied_mcp.backup.clone().expect("config backup");
        assert_eq!(
            fs::read(&backup).expect("read config backup"),
            content.as_bytes()
        );
        let root = parse_json(&config_path);
        assert!(
            root.get("mcpServers").and_then(Value::as_object).is_some(),
            "apply must materialize mcpServers: {root}"
        );
        let entry = mcp_entry(&env, id);
        assert_eq!(
            entry.get("command").and_then(Value::as_str),
            Some(cli_path_string(&env).as_str())
        );
        assert_eq!(entry.get("args"), Some(&json!(["mcp", "--url", HUB_URL])));
        if id == HarnessId::ClaudeCode {
            assert_eq!(entry.get("type").and_then(Value::as_str), Some("stdio"));
        }

        let after = probe(&env, id, None).expect("probe after apply");
        assert_eq!(after.config_invalid, None);
        assert!(after.mcp.expect("MCP status after apply").configured);

        let removed =
            uninstall(&env, id, Some(SeatRole::Architect), None).expect("uninstall after apply");
        assert!(
            removed
                .removed
                .iter()
                .any(|change| change.path == config_path),
            "the MCP entry written over a blank file must be removable"
        );
        let root_after = parse_json(&config_path);
        assert!(root_after["mcpServers"].get("agent-hub").is_none());
    }
}

#[test]
fn prefs_round_trip_corrupt_fallback_and_dsh_home_validation() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("harness-prefs.json");
    let prefs = SeatPrefs::with_tech_leads(
        HarnessId::ClaudeCode,
        vec![HarnessId::CodexCli],
        Some(PathBuf::from(r"D:\dsh-home")),
        Some(PathBuf::from(r"D:\pi-agent")),
    )
    .expect("single-seat pool");
    save_prefs(&path, &prefs).expect("save prefs");
    let text = fs::read_to_string(&path).expect("prefs text");
    assert!(text.ends_with('\n'));
    assert!(text.contains("\n  \"architect\": \"claude_code\","));
    assert!(text.contains("\n  \"tech_lead\": \"codex_cli\","));
    assert!(text.contains("\n  \"tech_leads\": ["));
    assert!(text.contains("\n  \"dsh_home\": "));
    assert!(text.contains("\n  \"pi_agent_dir\": "));
    assert_eq!(load_prefs(&path), prefs);

    let defaults = SeatPrefs::default();
    save_prefs(&path, &defaults).expect("save default prefs");
    let text = fs::read_to_string(&path).expect("default prefs text");
    assert!(!text.contains("dsh_home"));
    assert!(!text.contains("pi_agent_dir"));
    assert!(text.contains("\n  \"tech_leads\": ["));
    assert_eq!(load_prefs(&path), defaults);

    fs::write(&path, "not json at all").expect("write corrupt prefs");
    assert_eq!(load_prefs(&path), defaults);

    fs::write(
        &path,
        "{\"architect\":\"nope\",\"tech_lead\":\"codex_cli\"}",
    )
    .expect("write invalid enum prefs");
    assert_eq!(load_prefs(&path), defaults);

    assert_eq!(load_prefs(&temp.path().join("missing.json")), defaults);

    assert_eq!(validate_dsh_home(None).expect("none"), None);
    assert_eq!(validate_dsh_home(Some("")).expect("empty"), None);
    assert_eq!(validate_dsh_home(Some("   ")).expect("blank"), None);
    assert!(matches!(
        validate_dsh_home(Some("relative/dsh")),
        Err(HarnessError::Validation(_))
    ));
    let absolute = temp.path().join("absolute-dsh");
    let absolute_text = absolute.to_string_lossy().into_owned();
    assert_eq!(
        validate_dsh_home(Some(&absolute_text)).expect("absolute path"),
        Some(absolute)
    );

    assert_eq!(validate_pi_agent_dir(None).expect("none"), None);
    assert_eq!(validate_pi_agent_dir(Some("")).expect("empty"), None);
    assert_eq!(validate_pi_agent_dir(Some("   ")).expect("blank"), None);
    assert!(matches!(
        validate_pi_agent_dir(Some("relative/pi")),
        Err(HarnessError::Validation(_))
    ));
    let absolute_pi = temp.path().join("absolute-pi");
    let absolute_pi_text = absolute_pi.to_string_lossy().into_owned();
    assert_eq!(
        validate_pi_agent_dir(Some(&absolute_pi_text)).expect("absolute path"),
        Some(absolute_pi)
    );
}

#[test]
fn prefs_tech_leads_and_legacy_tech_lead_are_bidirectionally_compatible() {
    // A pre-v0.5 prefs file only carries `tech_lead`.
    let legacy =
        serde_json::from_str::<SeatPrefs>(r#"{"architect":"antigravity","tech_lead":"codex_cli"}"#)
            .expect("legacy prefs parse");
    assert_eq!(legacy.tech_lead, HarnessId::CodexCli);
    assert_eq!(legacy.tech_leads, vec![HarnessId::CodexCli]);
    assert_eq!(legacy.dsh_home, None);
    assert_eq!(legacy.pi_agent_dir, None);
    let serialized = serde_json::to_value(&legacy).expect("serialize legacy-loaded prefs");
    assert_eq!(serialized["tech_lead"], json!("codex_cli"));
    assert_eq!(serialized["tech_leads"], json!(["codex_cli"]));

    // A new prefs file only carries `tech_leads`; `tech_lead` mirrors the first.
    let pooled = serde_json::from_str::<SeatPrefs>(
        r#"{"architect":"dsh_desktop","tech_leads":["dsh_desktop","pi_agent"],"pi_agent_dir":"D:/pi"}"#,
    )
    .expect("pooled prefs parse");
    assert_eq!(pooled.architect, HarnessId::DshDesktop);
    assert_eq!(pooled.tech_lead, HarnessId::DshDesktop);
    assert_eq!(
        pooled.tech_leads,
        vec![HarnessId::DshDesktop, HarnessId::PiAgent]
    );
    assert_eq!(pooled.pi_agent_dir, Some(PathBuf::from("D:/pi")));
    let serialized = serde_json::to_value(&pooled).expect("serialize pooled prefs");
    assert_eq!(serialized["tech_lead"], json!("dsh_desktop"));
    assert_eq!(serialized["tech_leads"], json!(["dsh_desktop", "pi_agent"]));
    assert_eq!(serialized["pi_agent_dir"], json!("D:/pi"));

    // Both fields present: `tech_leads` wins and `tech_lead` mirrors its first
    // entry; duplicates are removed.
    let both = serde_json::from_str::<SeatPrefs>(
        r#"{"architect":"antigravity","tech_lead":"codex_cli","tech_leads":["pi_agent","pi_agent","dsh_desktop"]}"#,
    )
    .expect("both fields parse");
    assert_eq!(
        both.tech_leads,
        vec![HarnessId::PiAgent, HarnessId::DshDesktop]
    );
    assert_eq!(both.tech_lead, HarnessId::PiAgent);

    // Empty `tech_leads` is rejected (at least one delivery seat is required);
    // corrupt files fall back to defaults through `load_prefs`.
    assert!(
        serde_json::from_str::<SeatPrefs>(r#"{"architect":"antigravity","tech_leads":[]}"#)
            .is_err()
    );
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("harness-prefs.json");
    fs::write(&path, r#"{"architect":"antigravity","tech_leads":[]}"#)
        .expect("write empty pool prefs");
    assert_eq!(load_prefs(&path), SeatPrefs::default());

    let default_literal = serde_json::from_str::<SeatPrefs>(
        r#"{"architect":"antigravity","tech_lead":"dsh_desktop"}"#,
    )
    .expect("minimal legacy prefs");
    assert_eq!(default_literal.tech_leads, vec![HarnessId::DshDesktop]);
}

#[test]
fn probe_all_order_and_local_timestamp_shape() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp, HUB_URL);
    let statuses = probe_all(&env, None).expect("probe all");
    assert_eq!(statuses.len(), HarnessId::ALL.len());
    for (status, id) in statuses.iter().zip(HarnessId::ALL) {
        assert_eq!(status.harness, id);
        assert_eq!(status.label, id.label());
        assert_eq!(status.mcp_supported, id.supports_mcp());
        assert!(status.mcp_supported);
    }

    let timestamp = local_timestamp();
    assert_eq!(timestamp.len(), 15, "unexpected timestamp {timestamp}");
    let bytes = timestamp.as_bytes();
    assert_eq!(bytes[8], b'-');
    for (index, byte) in bytes.iter().enumerate() {
        if index == 8 {
            continue;
        }
        assert!(byte.is_ascii_digit(), "non-digit in timestamp {timestamp}");
    }
}

#[test]
fn end_to_end_apply_probe_uninstall_all_harnesses() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp, HUB_URL);

    for id in HarnessId::ALL {
        let outcome = apply(&env, id, SeatRole::TechLead, None).expect("apply all");
        assert!(!outcome.applied.is_empty());
        assert!(outcome.applied.iter().all(|change| change.changed));
    }

    let statuses = probe_all(&env, None).expect("probe all after apply");
    for status in &statuses {
        assert!(
            status.client_detected,
            "client not detected for {:?}",
            status.harness
        );
        let tech_lead = status
            .skills
            .iter()
            .find(|skill| skill.seat == SeatRole::TechLead)
            .expect("tech lead status");
        assert!(tech_lead.installed);
        assert!(tech_lead.matches_embedded);
        match status.harness {
            HarnessId::DshDesktop => {
                assert!(status.mcp_supported);
                let mcp = status.mcp.as_ref().expect("DSH MCP status");
                assert!(
                    !mcp.configured,
                    "the delivery seat never writes the reviewer MCP block"
                );
                assert_eq!(
                    status.config_path.as_deref(),
                    Some(dsh_mcp_path(&env).as_path())
                );
                assert_eq!(
                    status.bridge.as_ref().map(|bridge| bridge.released),
                    Some(true)
                );
                assert!(status.extension.is_none());
                assert!(status.worker.is_none());
            }
            HarnessId::PiAgent => {
                assert!(status.mcp_supported);
                let mcp = status.mcp.as_ref().expect("Pi Agent MCP status");
                assert!(!mcp.configured, "the delivery seat never writes mcp.json");
                assert_eq!(
                    status.config_path.as_deref(),
                    Some(pi_mcp_path(&env).as_path())
                );
                assert!(!status.config_exists);
                assert_eq!(status.bridge, None);
                assert!(status.worker.is_none());
                assert!(status.cli_path.is_none());
                let extension = status.extension.as_ref().expect("extension status");
                assert_eq!(
                    extension.dir,
                    env.pi_agent_dir.join("extensions").join("pi-hub-bridge")
                );
                assert!(extension.installed);
                assert_eq!(extension.files, 10, "Pi Agent releases 10 runtime files");
                assert!(
                    extension.released,
                    "embedded pi-hub-bridge matches the release"
                );
            }
            _ => {
                let mcp = status.mcp.as_ref().expect("MCP status");
                assert!(mcp.configured);
                assert_eq!(mcp.configured_url.as_deref(), Some(HUB_URL));
                assert!(!mcp.url_mismatch);
                assert_eq!(status.bridge, None);
                assert!(status.extension.is_none());
                assert!(status.cli_path.is_none());
                if status.harness == HarnessId::CodexCli || status.harness == HarnessId::ClaudeCode
                {
                    let (dir, label) = if status.harness == HarnessId::CodexCli {
                        (
                            env.local_appdata.join("agent-hub").join("codex-hub-bridge"),
                            "Codex CLI",
                        )
                    } else {
                        (
                            env.local_appdata
                                .join("agent-hub")
                                .join("claude-hub-bridge"),
                            "Claude Code",
                        )
                    };
                    let worker = status.worker.as_ref().expect("bridge worker status");
                    assert_eq!(worker.dir, dir);
                    assert!(worker.installed);
                    assert_eq!(worker.files, 9, "{label} releases 9 runtime files");
                    assert!(worker.released, "embedded bridge matches the release");
                } else {
                    assert!(status.worker.is_none());
                }
            }
        }
    }

    for id in HarnessId::ALL {
        let outcome = uninstall(&env, id, None, None).expect("uninstall all");
        assert!(!outcome.removed.is_empty());
        assert!(!outcome.backups.is_empty());
        match id {
            HarnessId::DshDesktop => assert_eq!(outcome.manual_steps.len(), 1),
            HarnessId::PiAgent => {
                assert!(
                    outcome
                        .manual_steps
                        .iter()
                        .any(|step| step.contains("pi-hub-bridge")),
                    "Pi Agent uninstall explains the extension removal: {:?}",
                    outcome.manual_steps
                );
                assert!(
                    outcome
                        .removed
                        .iter()
                        .all(|change| change.action == ChangeAction::Delete),
                    "Pi Agent uninstall removes the seat Skill and extension dir: {:?}",
                    outcome.removed
                );
                assert_eq!(
                    outcome.removed.len(),
                    2,
                    "Pi Agent uninstall removes skill + extension dir: {:?}",
                    outcome.removed
                );
            }
            HarnessId::CodexCli => {
                assert!(
                    outcome
                        .manual_steps
                        .iter()
                        .any(|step| step.contains("codex-hub-bridge")),
                    "Codex CLI uninstall explains the worker removal: {:?}",
                    outcome.manual_steps
                );
                assert_eq!(
                    outcome.removed.len(),
                    3,
                    "Codex CLI uninstall updates MCP config, removes skill + worker dir: {:?}",
                    outcome.removed
                );
                assert!(outcome.removed.iter().any(|change| {
                    change.action == ChangeAction::Delete
                        && change.path
                            == env.local_appdata.join("agent-hub").join("codex-hub-bridge")
                }));
                let worker_backup_root = env
                    .local_appdata
                    .join("agent-hub")
                    .join("backups")
                    .join("bridges")
                    .join("codex_cli");
                assert_eq!(
                    collect_files(&worker_backup_root).len(),
                    9,
                    "Codex CLI uninstall backs up all 9 worker runtime files"
                );
            }
            HarnessId::ClaudeCode => {
                assert!(
                    outcome
                        .manual_steps
                        .iter()
                        .any(|step| step.contains("claude-hub-bridge")),
                    "Claude Code uninstall explains the worker removal: {:?}",
                    outcome.manual_steps
                );
                assert_eq!(
                    outcome.removed.len(),
                    3,
                    "Claude Code uninstall updates MCP config, removes skill + worker dir: {:?}",
                    outcome.removed
                );
                assert!(outcome.removed.iter().any(|change| {
                    change.action == ChangeAction::Delete
                        && change.path
                            == env
                                .local_appdata
                                .join("agent-hub")
                                .join("claude-hub-bridge")
                }));
                let worker_backup_root = env
                    .local_appdata
                    .join("agent-hub")
                    .join("backups")
                    .join("bridges")
                    .join("claude_code");
                assert_eq!(
                    collect_files(&worker_backup_root).len(),
                    9,
                    "Claude Code uninstall backs up all 9 worker runtime files"
                );
            }
            _ => {
                assert!(outcome.manual_steps.is_empty());
                assert!(
                    outcome
                        .removed
                        .iter()
                        .any(|change| change.action == ChangeAction::Update)
                );
            }
        }
        assert!(
            outcome
                .removed
                .iter()
                .any(|change| change.action == ChangeAction::Delete)
        );
        let backup_root = env
            .local_appdata
            .join("agent-hub")
            .join("backups")
            .join("skills")
            .join(id.as_str());
        let backed_up_skills: Vec<PathBuf> = collect_files(&backup_root)
            .into_iter()
            .filter(|path| path.file_name().is_some_and(|name| name == "SKILL.md"))
            .collect();
        assert_eq!(backed_up_skills.len(), 1, "skill backup missing for {id:?}");
    }

    let statuses = probe_all(&env, None).expect("probe all after uninstall");
    for status in &statuses {
        match status.harness {
            HarnessId::DshDesktop => {
                assert_eq!(
                    status.bridge.as_ref().map(|bridge| bridge.released),
                    Some(true)
                );
            }
            HarnessId::PiAgent => {
                let mcp = status.mcp.as_ref().expect("Pi Agent MCP status");
                assert!(!mcp.configured);
                let extension = status.extension.as_ref().expect("extension status");
                assert!(!extension.installed);
                assert_eq!(extension.files, 0);
                assert!(!extension.released);
                assert!(status.worker.is_none());
            }
            _ => {
                let mcp = status.mcp.as_ref().expect("MCP status");
                assert!(!mcp.configured);
                assert_eq!(mcp.configured_url, None);
                let config_path = mcp_config_path(&env, status.harness);
                match status.harness {
                    HarnessId::CodexCli | HarnessId::ClaudeCode => {
                        if status.harness == HarnessId::CodexCli {
                            let text =
                                fs::read_to_string(&config_path).expect("TOML after uninstall");
                            assert!(!text.contains("agent-hub"));
                            assert!(!text.contains("mcp_servers"));
                        } else {
                            let json = parse_json(&config_path);
                            let servers = json
                                .get("mcpServers")
                                .and_then(Value::as_object)
                                .expect("mcpServers object remains");
                            assert!(!servers.contains_key("agent-hub"));
                        }
                        let worker = status.worker.as_ref().expect("bridge worker status");
                        assert!(!worker.installed);
                        assert_eq!(worker.files, 0);
                        assert!(!worker.released);
                    }
                    _ => {
                        assert!(status.worker.is_none());
                        let json = parse_json(&config_path);
                        let servers = json
                            .get("mcpServers")
                            .and_then(Value::as_object)
                            .expect("mcpServers object remains");
                        assert!(!servers.contains_key("agent-hub"));
                    }
                }
            }
        }
        assert!(
            status
                .skills
                .iter()
                .all(|skill| !skill.installed && !skill.matches_embedded),
            "skills remain for {:?}",
            status.harness
        );
    }

    let tmp_residue: Vec<PathBuf> = collect_entries(temp.path())
        .into_iter()
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().contains(".tmp"))
                .unwrap_or(false)
        })
        .collect();
    assert!(
        tmp_residue.is_empty(),
        "temporary files remain: {tmp_residue:?}"
    );
}

#[test]
fn pi_agent_probe_apply_uninstall_tracks_skill_cli_and_extension_dir() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let pi_dir = root.join("custom-pi-agent");
    let pi_cli = root
        .join("bin")
        .join(if cfg!(windows) { "pi.cmd" } else { "pi" });
    write_file(&pi_cli, "#!/bin/sh\nexit 0\n");
    let env = test_env(&temp, HUB_URL)
        .with_pi_agent_dir(Some(pi_dir.clone()))
        .with_pi_cli_path(Some(pi_cli.clone()));

    let initial = probe(&env, HarnessId::PiAgent, None).expect("probe fresh Pi Agent");
    assert_eq!(initial.harness, HarnessId::PiAgent);
    assert_eq!(initial.label, "Pi Agent");
    assert!(initial.client_detected, "pi CLI present counts as detected");
    assert_eq!(
        initial.config_path.as_deref(),
        Some(pi_dir.join("mcp.json").as_path())
    );
    assert!(!initial.config_exists);
    let initial_mcp = initial.mcp.as_ref().expect("Pi Agent MCP status");
    assert!(!initial_mcp.configured);
    assert_eq!(initial_mcp.configured_url, None);
    assert!(initial.mcp_supported);
    assert_eq!(initial.bridge, None);
    assert_eq!(initial.cli_path.as_deref(), Some(pi_cli.as_path()));
    let extension = initial.extension.as_ref().expect("extension status");
    let extension_dir = pi_dir.join("extensions").join("pi-hub-bridge");
    assert_eq!(extension.dir, extension_dir);
    assert!(!extension.installed);
    assert_eq!(extension.files, 0);
    assert!(!extension.released);
    assert!(initial.skills.iter().all(|skill| !skill.installed));
    assert!(!pi_dir.exists(), "probing must not create the Pi Agent dir");

    // Files placed under the extension directory are counted recursively and
    // mark the extension installed; an incomplete directory is not "released".
    write_file(&extension_dir.join("package.json"), "{}\n");
    write_file(&extension_dir.join("README.md"), "stale\n");
    let with_extension = probe(&env, HarnessId::PiAgent, None).expect("probe extension");
    let extension = with_extension.extension.as_ref().expect("extension status");
    assert!(extension.installed);
    assert_eq!(extension.files, 2);
    assert!(
        !extension.released,
        "embedded pi-hub-bridge release is wired in WP-V05-04"
    );

    // The delivery-seat Skill and the embedded pi-hub-bridge extension are assembled;
    // no MCP config is written.
    let plan = plan_apply(&env, HarnessId::PiAgent, SeatRole::TechLead, None)
        .expect("plan Pi Agent apply");
    assert_eq!(
        plan.changes.len(),
        2,
        "Pi Agent apply installs the Skill and releases the extension"
    );
    let skill_path = pi_dir.join("skills").join("hub-tech-lead").join("SKILL.md");
    assert_eq!(plan.changes[0].path, skill_path);
    assert_eq!(plan.changes[0].action, ChangeAction::Create);
    assert!(plan.changes[0].content.is_some());
    assert_eq!(plan.changes[1].path, extension_dir);
    assert_eq!(plan.changes[1].action, ChangeAction::Release);
    assert_eq!(
        plan.changes[1].files.as_ref().map(Vec::len),
        Some(10),
        "extension release lists 10 runtime files"
    );
    assert!(
        plan.manual_steps
            .iter()
            .any(|step| step.contains("hub-tech-lead") && step.contains("pi-hub-bridge")),
        "{:?}",
        plan.manual_steps
    );
    assert!(
        !pi_dir.join("skills").exists(),
        "planning must not write the Skill"
    );

    let outcome =
        apply(&env, HarnessId::PiAgent, SeatRole::TechLead, None).expect("apply Pi Agent TechLead");
    assert_eq!(outcome.applied.len(), 2);
    assert!(outcome.applied[0].changed);
    assert_eq!(outcome.applied[0].path, skill_path);
    assert!(outcome.applied[1].changed);
    assert_eq!(outcome.applied[1].path, extension_dir);
    assert_eq!(outcome.backups.len(), 0, "new files create no backups");
    assert!(
        outcome
            .manual_steps
            .iter()
            .any(|step| step.contains("hub-tech-lead"))
    );
    assert!(
        outcome
            .manual_steps
            .iter()
            .any(|step| step.contains("worker.mjs") && step.contains(HUB_URL)),
        "apply prints the Worker start command: {:?}",
        outcome.manual_steps
    );
    let written = fs::read_to_string(&skill_path).expect("read assembled skill");
    let embedded = skill_source(SeatRole::TechLead).expect("embedded tech lead skill");
    assert_eq!(
        written.replace("\r\n", "\n"),
        embedded.replace("\r\n", "\n")
    );
    assert_eq!(
        collect_files(&extension_dir).len(),
        10,
        "apply releases exactly the embedded runtime files"
    );
    assert!(!pi_dir.join("skills").join("hub-architect").exists());
    assert!(
        !pi_dir.join("mcp.json").exists(),
        "Pi Agent TechLead assembly never writes mcp.json"
    );

    let after = probe(&env, HarnessId::PiAgent, None).expect("probe after apply");
    let tech_lead = after
        .skills
        .iter()
        .find(|skill| skill.seat == SeatRole::TechLead)
        .expect("tech lead skill status");
    assert!(tech_lead.installed);
    assert!(tech_lead.matches_embedded);
    let released_extension = after
        .extension
        .as_ref()
        .expect("extension status after apply");
    assert!(released_extension.installed);
    assert_eq!(released_extension.files, 10);
    assert!(released_extension.released);
    let architect = after
        .skills
        .iter()
        .find(|skill| skill.seat == SeatRole::Architect)
        .expect("architect skill status");
    assert!(!architect.installed);
    let after_mcp = after.mcp.as_ref().expect("Pi Agent MCP status");
    assert!(!after_mcp.configured);

    let reapply =
        apply(&env, HarnessId::PiAgent, SeatRole::TechLead, None).expect("idempotent reapply");
    assert!(!reapply.applied[0].changed);
    assert!(
        reapply.applied.iter().all(|change| !change.changed),
        "reapply must not rewrite unchanged extension files: {:?}",
        reapply.applied
    );
    assert_eq!(reapply.backups.len(), 0);

    // Incremental verification: tampering with one runtime file marks the
    // extension as not released and the next apply repairs it.
    let worker_file = extension_dir.join("worker.mjs");
    let mut tampered = fs::read_to_string(&worker_file).expect("read worker");
    tampered.push_str("\n// tampered\n");
    fs::write(&worker_file, tampered).expect("tamper worker");
    let tampered_probe = probe(&env, HarnessId::PiAgent, None).expect("probe tampered extension");
    let extension = tampered_probe.extension.as_ref().expect("extension status");
    assert!(extension.installed);
    assert!(
        !extension.released,
        "one changed byte must fail verification"
    );
    let repair = apply(&env, HarnessId::PiAgent, SeatRole::TechLead, None)
        .expect("repair Pi Agent extension");
    assert!(repair.applied[0].changed == false, "skill stays unchanged");
    assert!(
        repair.applied[1].changed,
        "extension is rewritten after tampering"
    );
    let repaired = probe(&env, HarnessId::PiAgent, None).expect("probe repaired extension");
    assert!(
        repaired
            .extension
            .as_ref()
            .expect("extension status")
            .released
    );

    let uninstall_plan = plan_uninstall(&env, HarnessId::PiAgent, Some(SeatRole::TechLead), None)
        .expect("plan Pi Agent uninstall");
    assert_eq!(uninstall_plan.changes.len(), 2);
    assert_eq!(uninstall_plan.changes[0].action, ChangeAction::Delete);
    assert_eq!(uninstall_plan.changes[1].path, extension_dir);
    assert_eq!(uninstall_plan.changes[1].action, ChangeAction::Delete);
    let removed = uninstall(&env, HarnessId::PiAgent, Some(SeatRole::TechLead), None)
        .expect("uninstall Pi Agent");
    assert_eq!(removed.removed.len(), 2);
    assert!(
        removed
            .removed
            .iter()
            .all(|change| change.action == ChangeAction::Delete)
    );
    assert_eq!(removed.backups.len(), 2);
    assert!(!removed.manual_steps.is_empty());
    assert!(!pi_dir.join("skills").join("hub-tech-lead").exists());
    assert!(
        !extension_dir.exists(),
        "uninstall removes the extension directory"
    );
    assert!(
        !pi_dir.join("mcp.json").exists(),
        "TechLead uninstall leaves mcp.json absent"
    );
    let backup_root = env
        .local_appdata
        .join("agent-hub")
        .join("backups")
        .join("skills")
        .join("pi_agent");
    assert_eq!(collect_files(&backup_root).len(), 1);
    let extension_backup_root = env
        .local_appdata
        .join("agent-hub")
        .join("backups")
        .join("extensions")
        .join("pi_agent");
    assert_eq!(
        collect_files(&extension_backup_root).len(),
        10,
        "extension backup preserves all 10 runtime files"
    );

    // Without a Pi CLI and without an existing agent directory nothing is
    // reported as detected.
    let bare_temp = tempfile::tempdir().expect("bare tempdir");
    let bare_env = test_env(&bare_temp, HUB_URL);
    let undetected = probe(&bare_env, HarnessId::PiAgent, None).expect("probe bare Pi Agent");
    assert!(!undetected.client_detected);
    assert_eq!(undetected.cli_path, None);
    let extension: &ExtensionStatus = undetected.extension.as_ref().expect("extension status");
    assert_eq!(
        extension.dir,
        bare_env
            .pi_agent_dir
            .join("extensions")
            .join("pi-hub-bridge")
    );
    assert!(!extension.installed);
}

#[test]
fn profiles_model_defaults_union_validation_and_roundtrip() {
    use agent_hub::harness::WorkflowProfile;

    // A legacy prefs file without `profiles` synthesizes one default formation.
    let legacy = serde_json::from_str::<SeatPrefs>(
        r#"{"architect":"claude_code","tech_leads":["codex_cli","pi_agent"]}"#,
    )
    .expect("legacy prefs parse");
    assert_eq!(legacy.profiles.len(), 1);
    assert_eq!(legacy.profiles[0].id, "default");
    assert_eq!(legacy.profiles[0].name, "默认编队");
    assert_eq!(legacy.profiles[0].architect_harness, HarnessId::ClaudeCode);
    assert_eq!(
        legacy.profiles[0].delivery_harnesses,
        vec![HarnessId::CodexCli, HarnessId::PiAgent]
    );
    assert_eq!(
        legacy.effective_tech_leads(),
        vec![HarnessId::CodexCli, HarnessId::PiAgent]
    );
    assert_eq!(legacy.effective_architect(), HarnessId::ClaudeCode);
    assert!(legacy.profiles_are_legacy_default());
    let serialized = serde_json::to_value(&legacy).expect("serialize legacy-loaded prefs");
    assert_eq!(serialized["profiles"].as_array().map(Vec::len), Some(1));
    assert_eq!(serialized["profiles"][0]["id"], json!("default"));
    assert_eq!(
        serialized["profiles"][0]["delivery_harnesses"],
        json!(["codex_cli", "pi_agent"])
    );

    // Explicit profiles own the effective seats; `tech_leads` becomes the
    // ordered deduplicated union across every formation.
    let wire = r#"{
        "architect": "antigravity",
        "tech_leads": ["codex_cli"],
        "profiles": [
            {"id": "pure-dsh", "name": "纯 DSH 闭环", "architect_harness": "dsh_desktop", "delivery_harnesses": ["dsh_desktop"]},
            {"id": "pure-pi", "name": "纯 Pi 闭环", "architect_harness": "pi_agent", "delivery_harnesses": ["pi_agent", "dsh_desktop"]},
            {"id": "manual-codex", "name": "Codex 审阅", "architect": "codex_cli", "delivery_harnesses": ["claude_code", "pi_agent", "claude_code"]}
        ]
    }"#;
    let prefs = serde_json::from_str::<SeatPrefs>(wire).expect("profiles prefs parse");
    assert_eq!(prefs.profiles.len(), 3);
    assert_eq!(prefs.profiles[2].architect_harness, HarnessId::CodexCli);
    assert_eq!(
        prefs.profiles[2].delivery_harnesses,
        vec![HarnessId::ClaudeCode, HarnessId::PiAgent],
        "stored delivery lists are deduplicated"
    );
    assert_eq!(
        prefs.effective_tech_leads(),
        vec![
            HarnessId::DshDesktop,
            HarnessId::PiAgent,
            HarnessId::ClaudeCode
        ],
        "effective pool is the ordered deduplicated union of all profiles"
    );
    assert_eq!(
        prefs.tech_leads,
        vec![
            HarnessId::DshDesktop,
            HarnessId::PiAgent,
            HarnessId::ClaudeCode
        ]
    );
    assert_eq!(prefs.effective_architect(), HarnessId::DshDesktop);
    assert_eq!(prefs.architect, HarnessId::DshDesktop);
    assert_eq!(prefs.tech_lead, HarnessId::DshDesktop);
    let serialized = serde_json::to_value(&prefs).expect("serialize profiles prefs");
    assert_eq!(serialized["profiles"].as_array().map(Vec::len), Some(3));
    assert_eq!(serialized["architect"], json!("dsh_desktop"));
    assert_eq!(serialized["tech_lead"], json!("dsh_desktop"));
    assert_eq!(
        serialized["tech_leads"],
        json!(["dsh_desktop", "pi_agent", "claude_code"])
    );
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("harness-prefs.json");
    save_prefs(&path, &prefs).expect("save profiles prefs");
    assert_eq!(load_prefs(&path), prefs, "profiles round-trip losslessly");

    // Normalization trims fields, generates blank ids, dedupes delivery lists
    // and rejects empty lists, empty names, duplicate ids and empty deliveries.
    let normalized = SeatPrefs::normalize_profiles(vec![
        WorkflowProfile {
            id: "   ".to_owned(),
            name: " 纯 DSH 闭环 ".to_owned(),
            architect_harness: HarnessId::DshDesktop,
            delivery_harnesses: vec![HarnessId::DshDesktop, HarnessId::DshDesktop],
        },
        WorkflowProfile {
            id: String::new(),
            name: "纯 Pi 闭环".to_owned(),
            architect_harness: HarnessId::PiAgent,
            delivery_harnesses: vec![HarnessId::PiAgent],
        },
        WorkflowProfile {
            id: "named".to_owned(),
            name: "Named".to_owned(),
            architect_harness: HarnessId::Antigravity,
            delivery_harnesses: vec![HarnessId::CodexCli, HarnessId::CodexCli],
        },
    ])
    .expect("valid profiles");
    assert_eq!(normalized[0].name, "纯 DSH 闭环");
    assert!(!normalized[0].id.is_empty());
    assert_eq!(
        normalized[0].delivery_harnesses,
        vec![HarnessId::DshDesktop]
    );
    assert_ne!(normalized[0].id, normalized[1].id);
    assert_eq!(normalized[2].id, "named");
    assert_eq!(normalized[2].delivery_harnesses, vec![HarnessId::CodexCli]);

    let built = SeatPrefs::default()
        .with_profiles(normalized.clone())
        .expect("valid profiles");
    assert_eq!(built.profiles, normalized);
    assert_eq!(built.effective_architect(), HarnessId::DshDesktop);
    assert_eq!(
        built.effective_tech_leads(),
        vec![
            HarnessId::DshDesktop,
            HarnessId::PiAgent,
            HarnessId::CodexCli
        ]
    );
    assert_eq!(built.architect, HarnessId::DshDesktop);
    assert_eq!(built.tech_lead, HarnessId::DshDesktop);
    assert!(!built.profiles_are_legacy_default());

    assert!(SeatPrefs::normalize_profiles(Vec::new()).is_err());
    assert!(
        SeatPrefs::normalize_profiles(vec![WorkflowProfile {
            id: "blank-name".to_owned(),
            name: "   ".to_owned(),
            architect_harness: HarnessId::Antigravity,
            delivery_harnesses: vec![HarnessId::DshDesktop],
        }])
        .is_err()
    );
    assert!(
        SeatPrefs::normalize_profiles(vec![WorkflowProfile {
            id: "empty-delivery".to_owned(),
            name: "No delivery".to_owned(),
            architect_harness: HarnessId::Antigravity,
            delivery_harnesses: Vec::new(),
        }])
        .is_err()
    );
    assert!(
        SeatPrefs::normalize_profiles(vec![
            WorkflowProfile {
                id: "same".to_owned(),
                name: "One".to_owned(),
                architect_harness: HarnessId::Antigravity,
                delivery_harnesses: vec![HarnessId::DshDesktop],
            },
            WorkflowProfile {
                id: "same".to_owned(),
                name: "Two".to_owned(),
                architect_harness: HarnessId::ClaudeCode,
                delivery_harnesses: vec![HarnessId::PiAgent],
            },
        ])
        .is_err()
    );

    // An explicit empty profiles array also falls back to the synthesized
    // default formation derived from the legacy seats.
    let empty_profiles = serde_json::from_str::<SeatPrefs>(
        r#"{"architect":"pi_agent","tech_leads":["dsh_desktop"],"profiles":[]}"#,
    )
    .expect("empty profiles array parse");
    assert_eq!(empty_profiles.profiles.len(), 1);
    assert_eq!(
        empty_profiles.profiles[0].architect_harness,
        HarnessId::PiAgent
    );
    assert_eq!(
        empty_profiles.profiles[0].delivery_harnesses,
        vec![HarnessId::DshDesktop]
    );
    assert!(
        serde_json::from_str::<SeatPrefs>(
            r#"{"architect":"antigravity","profiles":[{"id":"bad","name":"Bad","architect_harness":"antigravity","delivery_harnesses":[]}]}"#
        )
        .is_err()
    );
}

#[test]
fn dsh_architect_mcp_fence_block_apply_update_probe_uninstall() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp, HUB_URL);
    let patch_path = dsh_mcp_path(&env);
    let original = concat!(
        "# user patch\n",
        "- id: ui-chat\n",
        "  config:\n",
        "    transcriptView: standard\n",
        "\n",
        "- insert:\n",
        "    - id: mcp-server-other\n",
        "      name: '@deepseek-ai/dsh-mcp-manager/server'\n",
        "      config:\n",
        "        serverName: other\n",
        "        transport: stdio\n",
        "        command: 'other-mcp'\n",
    );
    write_file(&patch_path, original);

    let status = probe(&env, HarnessId::DshDesktop, None).expect("probe existing patch");
    assert_eq!(status.config_path.as_deref(), Some(patch_path.as_path()));
    assert!(status.config_exists);
    assert_eq!(status.config_invalid, None);
    assert!(status.mcp_supported);
    let mcp = status.mcp.as_ref().expect("DSH MCP status");
    assert!(!mcp.configured, "unrelated rows are not agent-hub");

    let plan = plan_apply(&env, HarnessId::DshDesktop, SeatRole::Architect, None)
        .expect("plan DSH architect MCP");
    assert_eq!(plan.changes.len(), 2);
    let planned_mcp = &plan.changes[0];
    assert_eq!(planned_mcp.path, patch_path);
    assert_eq!(planned_mcp.action, ChangeAction::Update);
    assert!(planned_mcp.exists);
    assert!(planned_mcp.changed);
    assert!(
        planned_mcp
            .backup
            .as_deref()
            .is_some_and(|name| name.starts_with("cordis.patch.yml.bak-")),
        "update plans a backup next to the patch file"
    );
    let preview = planned_mcp
        .content
        .as_deref()
        .expect("managed block preview");
    assert!(preview.starts_with("# >>> agent-hub-mcp (managed by Agent Hub) >>>\n"));
    assert!(preview.ends_with("# <<< agent-hub-mcp <<<"));
    assert!(preview.contains("    - id: mcp-server-agent-hub"));
    assert!(preview.contains("      name: '@deepseek-ai/dsh-mcp-manager/server'"));
    assert!(preview.contains("        serverName: agent-hub"));
    assert!(preview.contains("        transport: stdio"));
    assert!(preview.contains(&format!(
        "        command: '{}'",
        cli_path_string(&env).replace('\'', "''")
    )));
    assert!(preview.contains(&format!("          - '{HUB_URL}'")));
    assert_eq!(
        plan.changes[1].path,
        env.effective_dsh_home(None)
            .expect("dsh home")
            .join("skills")
            .join("hub-architect")
            .join("SKILL.md")
    );

    let outcome = apply(&env, HarnessId::DshDesktop, SeatRole::Architect, None)
        .expect("apply DSH architect MCP");
    assert_eq!(outcome.applied.len(), 2);
    assert!(outcome.applied.iter().all(|change| change.changed));
    assert_eq!(outcome.backups.len(), 1);
    assert_eq!(
        fs::read(&outcome.backups[0]).expect("patch backup"),
        original.as_bytes()
    );
    assert!(outcome.manual_steps.is_empty());
    let applied_text = fs::read_to_string(&patch_path).expect("applied DSH patch");
    assert!(
        applied_text.starts_with(original),
        "existing patch content stays byte-identical before the fence block"
    );
    assert_eq!(
        applied_text
            .matches("# >>> agent-hub-mcp (managed by Agent Hub) >>>")
            .count(),
        1
    );
    assert_eq!(applied_text.matches("# <<< agent-hub-mcp <<<").count(), 1);
    assert!(applied_text.ends_with("# <<< agent-hub-mcp <<<\n"));
    assert!(
        !env.effective_dsh_home(None)
            .expect("dsh home")
            .join("profiles")
            .join("desktop")
            .join("package.json")
            .exists()
    );

    let configured = probe(&env, HarnessId::DshDesktop, None).expect("probe configured DSH");
    assert_eq!(configured.config_invalid, None);
    let mcp = configured.mcp.as_ref().expect("DSH MCP status");
    assert!(mcp.configured);
    assert_eq!(mcp.configured_url.as_deref(), Some(HUB_URL));
    assert!(!mcp.url_mismatch);
    assert_eq!(
        mcp.configured_command.as_deref(),
        Some(cli_path_string(&env).as_str())
    );

    // Idempotent re-apply writes nothing and creates no backup.
    let backup_count = config_backups(temp.path()).len();
    let again_plan = plan_apply(&env, HarnessId::DshDesktop, SeatRole::Architect, None)
        .expect("plan idempotent DSH apply");
    assert!(
        again_plan
            .changes
            .iter()
            .all(|change| change.action == ChangeAction::Unchanged && !change.changed)
    );
    let again = apply(&env, HarnessId::DshDesktop, SeatRole::Architect, None)
        .expect("idempotent DSH apply");
    assert!(again.applied.iter().all(|change| !change.changed));
    assert!(again.backups.is_empty());
    assert_eq!(config_backups(temp.path()).len(), backup_count);
    assert_eq!(
        fs::read_to_string(&patch_path).expect("unchanged patch"),
        applied_text
    );

    // Hub URL change updates the managed block in place, backs up the old
    // bytes and keeps user content placed after the block untouched.
    let suffix = "\n# trailing user comment\n- id: ui-later\n  disabled: false\n";
    let mut with_suffix = applied_text.clone();
    with_suffix.push_str(suffix);
    write_file(&patch_path, &with_suffix);
    let env_b = with_hub_url(&env, "http://127.0.0.1:7999");
    let mismatch = probe(&env_b, HarnessId::DshDesktop, None).expect("probe URL mismatch");
    let mcp = mismatch.mcp.as_ref().expect("DSH MCP status");
    assert!(mcp.configured);
    assert_eq!(mcp.configured_url.as_deref(), Some(HUB_URL));
    assert!(mcp.url_mismatch);

    let update_plan = plan_apply(&env_b, HarnessId::DshDesktop, SeatRole::Architect, None)
        .expect("plan DSH URL update");
    assert_eq!(update_plan.changes[0].action, ChangeAction::Update);
    assert!(update_plan.changes[0].changed);
    assert!(update_plan.changes[0].backup.is_some());
    assert_eq!(update_plan.changes[1].action, ChangeAction::Unchanged);
    let update = apply(&env_b, HarnessId::DshDesktop, SeatRole::Architect, None)
        .expect("apply DSH URL update");
    assert_eq!(update.backups.len(), 1);
    assert_eq!(
        fs::read(&update.backups[0]).expect("update backup"),
        with_suffix.as_bytes()
    );
    let updated_text = fs::read_to_string(&patch_path).expect("updated DSH patch");
    assert!(updated_text.starts_with(original));
    assert!(updated_text.ends_with(suffix));
    assert!(updated_text.contains("http://127.0.0.1:7999"));
    assert!(!updated_text.contains(HUB_URL));
    assert_eq!(
        updated_text
            .matches("# >>> agent-hub-mcp (managed by Agent Hub) >>>")
            .count(),
        1
    );
    let updated_status = probe(&env_b, HarnessId::DshDesktop, None).expect("probe updated DSH");
    let mcp = updated_status.mcp.as_ref().expect("DSH MCP status");
    assert!(mcp.configured);
    assert_eq!(mcp.configured_url.as_deref(), Some("http://127.0.0.1:7999"));
    assert!(!mcp.url_mismatch);

    // Delivery seat assembly/uninstall never touches the patch file.
    let patch_before_tech_lead = fs::read(&patch_path).expect("patch before tech lead");
    let tech_lead =
        apply(&env_b, HarnessId::DshDesktop, SeatRole::TechLead, None).expect("apply DSH TechLead");
    assert_eq!(tech_lead.applied.len(), 2);
    assert_eq!(
        fs::read(&patch_path).expect("patch after tech lead"),
        patch_before_tech_lead,
        "TechLead apply must not touch cordis.patch.yml"
    );
    let tech_lead_skill = env_b
        .effective_dsh_home(None)
        .expect("dsh home")
        .join("skills")
        .join("hub-tech-lead")
        .join("SKILL.md");
    assert!(tech_lead_skill.is_file());

    // Reviewer uninstall removes only the managed block and reviewer Skill;
    // the delivery Skill and bridge stay installed.
    let uninstall_plan = plan_uninstall(
        &env_b,
        HarnessId::DshDesktop,
        Some(SeatRole::Architect),
        None,
    )
    .expect("plan DSH architect uninstall");
    assert_eq!(uninstall_plan.changes.len(), 2);
    assert_eq!(uninstall_plan.changes[0].path, patch_path);
    assert_eq!(uninstall_plan.changes[0].action, ChangeAction::Update);
    assert_eq!(uninstall_plan.changes[1].action, ChangeAction::Delete);
    assert!(uninstall_plan.manual_steps.is_empty());
    let uninstalled = uninstall(
        &env_b,
        HarnessId::DshDesktop,
        Some(SeatRole::Architect),
        None,
    )
    .expect("uninstall DSH architect");
    assert_eq!(uninstalled.removed.len(), 2);
    assert_eq!(uninstalled.backups.len(), 2);
    assert!(uninstalled.manual_steps.is_empty());
    assert!(tech_lead_skill.is_file(), "delivery skill must remain");
    assert!(bridge_dir(&env_b).is_dir(), "delivery bridge must remain");
    assert!(
        !env_b
            .effective_dsh_home(None)
            .expect("dsh home")
            .join("skills")
            .join("hub-architect")
            .exists()
    );
    let remaining = format!("{original}{suffix}");
    assert_eq!(
        fs::read_to_string(&patch_path).expect("patch after uninstall"),
        remaining,
        "uninstall restores the user's patch bytes around the removed block"
    );
    let after = probe(&env_b, HarnessId::DshDesktop, None).expect("probe after uninstall");
    assert!(!after.mcp.as_ref().expect("DSH MCP status").configured);

    // TechLead uninstall leaves the patch untouched as well.
    let patch_before_tl_uninstall = fs::read_to_string(&patch_path).expect("patch bytes");
    let tl_uninstall = uninstall(
        &env_b,
        HarnessId::DshDesktop,
        Some(SeatRole::TechLead),
        None,
    )
    .expect("uninstall DSH tech lead");
    assert!(
        tl_uninstall
            .removed
            .iter()
            .all(|change| change.path != patch_path)
    );
    assert_eq!(
        fs::read_to_string(&patch_path).expect("patch after TL uninstall"),
        patch_before_tl_uninstall
    );

    // A file that only held the managed block is restored to an empty patch.
    let temp2 = tempfile::tempdir().expect("tempdir 2");
    let env2 = test_env(&temp2, HUB_URL);
    let patch2 = dsh_mcp_path(&env2);
    apply(&env2, HarnessId::DshDesktop, SeatRole::Architect, None).expect("apply fresh DSH");
    assert!(
        fs::read_to_string(&patch2)
            .expect("fresh patch")
            .contains("@deepseek-ai/dsh-mcp-manager/server")
    );
    uninstall(
        &env2,
        HarnessId::DshDesktop,
        Some(SeatRole::Architect),
        None,
    )
    .expect("uninstall fresh DSH");
    assert_eq!(fs::read_to_string(&patch2).expect("empty patch"), "");
    assert!(
        probe(&env2, HarnessId::DshDesktop, None)
            .expect("probe fresh uninstalled")
            .mcp
            .expect("DSH MCP status")
            .configured
            == false
    );
}

#[test]
fn dsh_manual_agent_hub_row_is_recognized_and_preserved() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp, HUB_URL);
    let patch_path = dsh_mcp_path(&env);
    let manual = concat!(
        "- insert:\n",
        "    - id: mcp-server-agent-hub\n",
        "      name: '@deepseek-ai/dsh-mcp-manager/server'\n",
        "      config:\n",
        "        serverName: agent-hub\n",
        "        transport: stdio\n",
        "        command: 'manual-hub'\n",
        "        args: ['mcp', '--url', 'http://127.0.0.1:7788']\n",
        "\n",
        "- insert:\n",
        "    - id: mcp-server-other\n",
        "      name: \"@deepseek-ai/dsh-mcp-manager/server\"\n",
        "      config:\n",
        "        serverName: other\n",
        "        transport: streamable-http\n",
        "        url: https://example.test/mcp\n",
    );
    write_file(&patch_path, &manual);

    let status = probe(&env, HarnessId::DshDesktop, None).expect("probe manual DSH entry");
    assert_eq!(status.config_path.as_deref(), Some(patch_path.as_path()));
    assert!(status.config_exists);
    assert_eq!(status.config_invalid, None);
    let mcp = status.mcp.as_ref().expect("DSH MCP status");
    assert!(mcp.configured, "manual DSH UI agent-hub row is recognized");
    assert_eq!(mcp.configured_url.as_deref(), Some(HUB_URL));
    assert!(!mcp.url_mismatch);
    assert_eq!(mcp.configured_command.as_deref(), Some("manual-hub"));

    // Applying the reviewer seat keeps the manual row and does not add a
    // colliding managed fence block.
    let plan = plan_apply(&env, HarnessId::DshDesktop, SeatRole::Architect, None)
        .expect("plan manual DSH apply");
    assert_eq!(plan.changes.len(), 2);
    assert_eq!(plan.changes[0].action, ChangeAction::Unchanged);
    assert!(!plan.changes[0].changed);
    assert!(plan.changes[0].content.is_none());
    assert!(
        plan.changes[0].summary.contains("手动配置"),
        "{}",
        plan.changes[0].summary
    );
    let outcome =
        apply(&env, HarnessId::DshDesktop, SeatRole::Architect, None).expect("apply manual DSH");
    assert_eq!(outcome.applied.len(), 2);
    assert!(!outcome.applied[0].changed);
    assert!(outcome.applied[1].changed);
    assert_eq!(outcome.backups.len(), 0);
    assert_eq!(
        fs::read_to_string(&patch_path).expect("manual patch preserved"),
        manual,
        "apply must not rewrite or duplicate a manually added row"
    );
    assert!(!config_backups(temp.path()).iter().any(|path| {
        path.file_name()
            .is_some_and(|name| name.to_string_lossy().contains("cordis.patch.yml.bak-"))
    }));

    // Broker uninstall leaves manual config untouched too.
    let removed = uninstall(&env, HarnessId::DshDesktop, Some(SeatRole::Architect), None)
        .expect("uninstall manual DSH");
    assert_eq!(
        removed.removed.len(),
        1,
        "only the architect skill is removed"
    );
    assert_eq!(removed.removed[0].action, ChangeAction::Delete);
    assert_eq!(
        fs::read_to_string(&patch_path).expect("manual patch after uninstall"),
        manual
    );

    // A mismatching manual URL is surfaced by probe; apply still preserves it.
    let mismatching = manual.replace(HUB_URL, "http://127.0.0.1:1");
    write_file(&patch_path, &mismatching);
    let status = probe(&env, HarnessId::DshDesktop, None).expect("probe mismatching manual row");
    let mcp = status.mcp.as_ref().expect("DSH MCP status");
    assert!(mcp.configured);
    assert_eq!(mcp.configured_url.as_deref(), Some("http://127.0.0.1:1"));
    assert!(mcp.url_mismatch);
    apply(&env, HarnessId::DshDesktop, SeatRole::Architect, None)
        .expect("apply with mismatching manual row");
    assert_eq!(
        fs::read_to_string(&patch_path).expect("mismatching manual patch preserved"),
        mismatching
    );
}

#[test]
fn pi_architect_mcp_json_apply_update_probe_uninstall_preserves_tech_lead_extension() {
    let temp = tempfile::tempdir().expect("tempdir");
    let env = test_env(&temp, HUB_URL);
    let mcp_path = pi_mcp_path(&env);
    let original = concat!(
        "{\n",
        "  \"$schema\": \"https://pi.dev/schemas/mcp.schema.json\",\n",
        "  \"mcpServers\": {\n",
        "    \"other\": {\n",
        "      \"command\": \"other-bin\",\n",
        "      \"args\": [\"x\"]\n",
        "    }\n",
        "  }\n",
        "}\n",
    );
    write_file(&mcp_path, original);

    let status = probe(&env, HarnessId::PiAgent, None).expect("probe existing Pi mcp.json");
    assert_eq!(status.config_path.as_deref(), Some(mcp_path.as_path()));
    assert!(status.config_exists);
    assert_eq!(status.config_invalid, None);
    assert!(status.mcp_supported);
    assert!(!status.mcp.as_ref().expect("Pi MCP status").configured);

    let plan = plan_apply(&env, HarnessId::PiAgent, SeatRole::Architect, None)
        .expect("plan Pi architect MCP");
    assert_eq!(plan.changes.len(), 2);
    let planned_mcp = &plan.changes[0];
    assert_eq!(planned_mcp.path, mcp_path);
    assert_eq!(planned_mcp.action, ChangeAction::Update);
    assert!(planned_mcp.changed);
    assert!(
        planned_mcp
            .backup
            .as_deref()
            .is_some_and(|name| name.starts_with("mcp.json.bak-"))
    );
    let preview = planned_mcp.content.as_deref().expect("Pi entry preview");
    assert!(preview.contains("\"command\""));
    assert!(preview.contains("\"exposure\": \"direct\""));
    assert!(preview.contains(HUB_URL));
    assert_eq!(
        plan.changes[1].path,
        pi_dir(&env)
            .join("skills")
            .join("hub-architect")
            .join("SKILL.md")
    );
    assert!(plan.manual_steps.is_empty());

    let outcome =
        apply(&env, HarnessId::PiAgent, SeatRole::Architect, None).expect("apply Pi architect MCP");
    assert_eq!(outcome.applied.len(), 2);
    assert!(outcome.applied.iter().all(|change| change.changed));
    assert_eq!(outcome.backups.len(), 1);
    assert_eq!(
        fs::read(&outcome.backups[0]).expect("mcp.json backup"),
        original.as_bytes()
    );
    assert!(outcome.manual_steps.is_empty());
    assert!(
        !env.pi_agent_dir
            .join("extensions")
            .join("pi-hub-bridge")
            .exists()
    );
    let applied_json = parse_json(&mcp_path);
    assert_eq!(
        applied_json["$schema"],
        json!("https://pi.dev/schemas/mcp.schema.json")
    );
    assert_eq!(
        applied_json["mcpServers"]["other"]["command"],
        json!("other-bin")
    );
    assert_eq!(applied_json["mcpServers"]["other"]["args"], json!(["x"]));
    let entry = &applied_json["mcpServers"]["agent-hub"];
    assert_eq!(entry["command"], json!(cli_path_string(&env)));
    assert_eq!(entry["args"], json!(["mcp", "--url", HUB_URL]));
    assert_eq!(entry["exposure"], json!("direct"));
    assert!(
        entry.get("type").is_none(),
        "Pi stdio entries do not require a type field"
    );
    let applied_text = fs::read_to_string(&mcp_path).expect("applied mcp.json");
    assert!(applied_text.ends_with('\n'));

    let configured = probe(&env, HarnessId::PiAgent, None).expect("probe configured Pi");
    assert_eq!(configured.config_invalid, None);
    let mcp = configured.mcp.as_ref().expect("Pi MCP status");
    assert!(mcp.configured);
    assert_eq!(mcp.configured_url.as_deref(), Some(HUB_URL));
    assert!(!mcp.url_mismatch);
    assert_eq!(
        mcp.configured_command.as_deref(),
        Some(cli_path_string(&env).as_str())
    );

    // Idempotent re-apply writes nothing and creates no backups.
    let backup_count = config_backups(temp.path()).len();
    let again_plan = plan_apply(&env, HarnessId::PiAgent, SeatRole::Architect, None)
        .expect("plan idempotent Pi apply");
    assert!(
        again_plan
            .changes
            .iter()
            .all(|change| change.action == ChangeAction::Unchanged && !change.changed)
    );
    let again =
        apply(&env, HarnessId::PiAgent, SeatRole::Architect, None).expect("idempotent Pi apply");
    assert!(again.applied.iter().all(|change| !change.changed));
    assert!(again.backups.is_empty());
    assert_eq!(config_backups(temp.path()).len(), backup_count);
    assert_eq!(
        fs::read_to_string(&mcp_path).expect("unchanged mcp.json"),
        applied_text
    );

    // Delivery seat assembly manages only its Skill and extension and never
    // touches mcp.json.
    let mcp_before_tech_lead = fs::read(&mcp_path).expect("mcp bytes before tech lead");
    let tech_lead =
        apply(&env, HarnessId::PiAgent, SeatRole::TechLead, None).expect("apply Pi tech lead");
    assert_eq!(tech_lead.applied.len(), 2);
    assert_eq!(
        fs::read(&mcp_path).expect("mcp bytes after tech lead"),
        mcp_before_tech_lead
    );
    let extension_dir = env.pi_agent_dir.join("extensions").join("pi-hub-bridge");
    assert_eq!(collect_files(&extension_dir).len(), 10);

    // Reviewer uninstall removes agent-hub from mcp.json and the reviewer
    // Skill, keeping the delivery Skill, extension and other MCP servers.
    let uninstall_plan = plan_uninstall(&env, HarnessId::PiAgent, Some(SeatRole::Architect), None)
        .expect("plan Pi architect uninstall");
    assert_eq!(uninstall_plan.changes.len(), 2);
    assert_eq!(uninstall_plan.changes[0].path, mcp_path);
    assert_eq!(uninstall_plan.changes[0].action, ChangeAction::Update);
    assert_eq!(uninstall_plan.changes[1].action, ChangeAction::Delete);
    assert!(uninstall_plan.manual_steps.is_empty());
    let removed = uninstall(&env, HarnessId::PiAgent, Some(SeatRole::Architect), None)
        .expect("uninstall Pi architect");
    assert_eq!(removed.removed.len(), 2);
    assert_eq!(removed.backups.len(), 2);
    assert!(removed.manual_steps.is_empty());
    assert_eq!(
        collect_files(&extension_dir).len(),
        10,
        "delivery extension must remain installed"
    );
    assert!(
        env.pi_agent_dir
            .join("skills")
            .join("hub-tech-lead")
            .join("SKILL.md")
            .is_file()
    );
    assert!(
        !env.pi_agent_dir
            .join("skills")
            .join("hub-architect")
            .exists()
    );
    let after = parse_json(&mcp_path);
    assert_eq!(
        after["$schema"],
        json!("https://pi.dev/schemas/mcp.schema.json")
    );
    assert_eq!(after["mcpServers"]["other"]["command"], json!("other-bin"));
    assert!(after["mcpServers"].get("agent-hub").is_none());
    let after_uninstall_probe = probe(&env, HarnessId::PiAgent, None).expect("probe Pi after");
    assert!(!after_uninstall_probe.mcp.expect("Pi MCP status").configured);

    // TechLead uninstall removes the delivery Skill and extension but leaves
    // mcp.json bytes untouched.
    let mcp_before_tl_uninstall = fs::read(&mcp_path).expect("mcp before TL uninstall");
    let tl_removed = uninstall(&env, HarnessId::PiAgent, Some(SeatRole::TechLead), None)
        .expect("uninstall Pi tech lead");
    assert_eq!(tl_removed.removed.len(), 2);
    assert!(
        tl_removed
            .removed
            .iter()
            .all(|change| change.action == ChangeAction::Delete)
    );
    assert!(!extension_dir.exists());
    assert_eq!(
        fs::read(&mcp_path).expect("mcp after TL uninstall"),
        mcp_before_tl_uninstall
    );

    // Existing entries keep extra fields; stale type/exposure are normalized.
    let temp2 = tempfile::tempdir().expect("tempdir 2");
    let env2 = test_env(&temp2, HUB_URL);
    let mcp2 = pi_mcp_path(&env2);
    let existing = concat!(
        "{\n",
        "  \"mcpServers\": {\n",
        "    \"agent-hub\": {\n",
        "      \"type\": \"sse\",\n",
        "      \"command\": \"old-hub\",\n",
        "      \"args\": [\"old\"],\n",
        "      \"exposure\": \"codemode\",\n",
        "      \"env\": {\"KEEP\": \"1\"},\n",
        "      \"description\": \"keep me\"\n",
        "    },\n",
        "    \"other\": {\"command\": \"other\", \"args\": []}\n",
        "  }\n",
        "}\n",
    );
    write_file(&mcp2, existing);
    apply(&env2, HarnessId::PiAgent, SeatRole::Architect, None).expect("apply existing Pi entry");
    let updated = parse_json(&mcp2);
    let entry = &updated["mcpServers"]["agent-hub"];
    assert_eq!(entry["type"], json!("stdio"));
    assert_eq!(entry["exposure"], json!("direct"));
    assert_eq!(entry["command"], json!(cli_path_string(&env2)));
    assert_eq!(entry["args"], json!(["mcp", "--url", HUB_URL]));
    assert_eq!(entry["env"], json!({"KEEP": "1"}));
    assert_eq!(entry["description"], json!("keep me"));
    assert_eq!(updated["mcpServers"]["other"]["command"], json!("other"));

    // Hub URL change updates the entry with a backup and reports mismatch.
    let env_b = with_hub_url(&env2, "http://127.0.0.1:7999");
    let mismatch = probe(&env_b, HarnessId::PiAgent, None).expect("probe Pi mismatch");
    let mcp = mismatch.mcp.expect("Pi MCP status");
    assert!(mcp.configured);
    assert!(mcp.url_mismatch);
    let update =
        apply(&env_b, HarnessId::PiAgent, SeatRole::Architect, None).expect("apply Pi URL change");
    assert_eq!(update.backups.len(), 1);
    let updated = parse_json(&mcp2);
    assert_eq!(
        updated["mcpServers"]["agent-hub"]["args"],
        json!(["mcp", "--url", "http://127.0.0.1:7999"])
    );
    assert_eq!(
        updated["mcpServers"]["agent-hub"]["exposure"],
        json!("direct")
    );
}

fn pi_dir(env: &HarnessEnv) -> PathBuf {
    env.pi_agent_dir.clone()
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
    tag: &str,
    profile_package: &Path,
    add_fixture: Option<&Path>,
    remove_fixture: Option<&Path>,
    fail: bool,
) -> (PathBuf, PathBuf) {
    let cli = root.join(format!(
        "{tag}-dsh{}",
        if cfg!(windows) { ".cmd" } else { ".sh" }
    ));
    let log = root.join(format!("{tag}-dsh.log"));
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

#[test]
fn dsh_registry_output_parser_matches_exact_display_name() {
    let output = concat!(
        "\r\n",
        "HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\other\r\n",
        "    DisplayName    REG_SZ    Antigravity 2.43.1\r\n",
        "    InstallLocation    REG_SZ    C:\\Other\\App\r\n",
        "\r\n",
        "HKEY_LOCAL_MACHINE\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{guid}\r\n",
        "    DisplayName    REG_SZ    DeepSeek Harness\r\n",
        "    InstallLocation    REG_SZ    \"D:\\software\\dsh\"\r\n",
        "    Publisher    REG_SZ    Example\r\n",
        "\r\n",
        "HKEY_LOCAL_MACHINE\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\beta\r\n",
        "    DisplayName    REG_SZ    DeepSeek Harness Beta\r\n",
        "    InstallLocation    REG_SZ    D:\\software\\beta\r\n",
        "\r\n",
        "End of search: 1 match(es) found.\r\n",
    );
    assert_eq!(
        parse_dsh_install_location(output).as_deref(),
        Some(r"D:\software\dsh")
    );

    let reordered = concat!(
        "HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\dsh\r\n",
        "    InstallLocation    REG_SZ    D:\\reordered\\app\r\n",
        "    DisplayName    REG_SZ    DeepSeek Harness\r\n",
    );
    assert_eq!(
        parse_dsh_install_location(reordered).as_deref(),
        Some(r"D:\reordered\app")
    );
    assert_eq!(parse_dsh_install_location("no matches here"), None);
}

#[test]
fn dsh_probe_reads_profile_plugin_status_without_writing() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let cli = root.join("official-cli").join("dsh.cmd");
    write_file(&cli, "mock placeholder");
    let base_env = test_env(&temp, HUB_URL);
    assert_eq!(base_env.dsh_cli_path, None);
    let env = base_env.with_dsh_cli_path(Some(cli.clone()));
    let dsh_home = env.dsh_home.clone().expect("dsh home");
    let profile = dsh_home
        .join("profiles")
        .join("desktop")
        .join("package.json");
    let dev_spec = "link:D:/work/agent-hub/dsh-hub-bridge";
    let content =
        profile_package_json(Some(dev_spec), &["@deepseek-ai/dsh-base", "dsh-hub-bridge"]);
    write_file(&profile, &content);

    let status = probe(&env, HarnessId::DshDesktop, None).expect("probe DSH");
    let bridge = status.bridge.as_ref().expect("DSH bridge status");
    assert!(bridge.plugin_installed);
    assert_eq!(bridge.plugin_spec.as_deref(), Some(dev_spec));
    assert!(bridge.plugin_enabled);
    assert!(bridge.is_dev_link);
    assert_eq!(bridge.dsh_cli_path.as_deref(), Some(cli.as_path()));
    assert!(!bridge.released);
    assert_eq!(fs::read_to_string(&profile).expect("profile"), content);
    assert_eq!(collect_files(&dsh_home), vec![profile.clone()]);

    let not_enabled = profile_package_json(Some(dev_spec), &["@deepseek-ai/dsh-base"]);
    write_file(&profile, &not_enabled);
    let bridge = probe(&env, HarnessId::DshDesktop, None)
        .expect("probe not enabled")
        .bridge
        .expect("bridge");
    assert!(bridge.plugin_installed);
    assert!(!bridge.plugin_enabled);
    assert!(bridge.is_dev_link);

    let managed_spec = format!(
        "link:{}",
        bridge_dir(&env).to_string_lossy().replace('\\', "/")
    );
    write_file(
        &profile,
        &profile_package_json(Some(&managed_spec), &["dsh-hub-bridge"]),
    );
    let bridge = probe(&env, HarnessId::DshDesktop, None)
        .expect("probe managed link")
        .bridge
        .expect("bridge");
    assert!(bridge.plugin_installed);
    assert!(bridge.plugin_enabled);
    assert!(
        !bridge.is_dev_link,
        "released bridge link is not a dev link"
    );

    write_file(
        &profile,
        &profile_package_json(Some("0.1.0"), &["dsh-hub-bridge"]),
    );
    let bridge = probe(&env, HarnessId::DshDesktop, None)
        .expect("probe registry version")
        .bridge
        .expect("bridge");
    assert!(bridge.plugin_installed);
    assert!(bridge.plugin_enabled);
    assert!(!bridge.is_dev_link);

    write_file(&profile, "{ not valid json");
    let bridge = probe(&env, HarnessId::DshDesktop, None)
        .expect("probe malformed profile")
        .bridge
        .expect("bridge");
    assert!(!bridge.plugin_installed);
    assert!(bridge.plugin_spec.is_none());
    assert!(!bridge.plugin_enabled);
    assert!(!bridge.is_dev_link);
    assert_eq!(fs::read_to_string(&profile).unwrap(), "{ not valid json");

    fs::remove_file(&profile).expect("remove profile");
    let bridge = probe(&env, HarnessId::DshDesktop, None)
        .expect("probe missing profile")
        .bridge
        .expect("bridge");
    assert!(!bridge.plugin_installed);
    assert!(bridge.plugin_spec.is_none());
    assert!(!bridge.plugin_enabled);
    assert!(!bridge.is_dev_link);

    let missing_env =
        test_env(&temp, HUB_URL).with_dsh_cli_path(Some(root.join("missing").join("dsh.cmd")));
    let bridge = probe(&missing_env, HarnessId::DshDesktop, None)
        .expect("probe missing CLI")
        .bridge
        .expect("bridge");
    assert_eq!(bridge.dsh_cli_path, None);
}

#[test]
fn dsh_dev_link_is_protected_on_apply_and_uninstall() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let dsh_home = root.join("dsh-home");
    let profile = dsh_home
        .join("profiles")
        .join("desktop")
        .join("package.json");
    let dev_spec = "link:D:/work/agent-hub/dsh-hub-bridge";
    let profile_content =
        profile_package_json(Some(dev_spec), &["@deepseek-ai/dsh-base", "dsh-hub-bridge"]);
    write_file(&profile, &profile_content);
    let added = root.join("fixtures").join("added.json");
    write_file(
        &added,
        &profile_package_json(Some("0.1.0"), &["dsh-hub-bridge"]),
    );
    let (cli, log) = write_mock_dsh_cli(root, "dev-protect", &profile, Some(&added), None, false);
    let env = test_env(&temp, HUB_URL).with_dsh_cli_path(Some(cli));

    let plan = plan_apply(&env, HarnessId::DshDesktop, SeatRole::TechLead, None)
        .expect("plan dev-link apply");
    assert_eq!(plan.changes.len(), 2);
    let plan_steps = plan.manual_steps.join("\n");
    assert!(plan_steps.contains("已保留开发态源码链接"), "{plan_steps}");
    assert!(plan_steps.contains("不执行覆盖安装"), "{plan_steps}");
    assert!(
        !plan_steps.contains("将通过 DSH 官方桌面 CLI"),
        "{plan_steps}"
    );

    let outcome =
        apply(&env, HarnessId::DshDesktop, SeatRole::TechLead, None).expect("apply dev-link");
    assert_eq!(outcome.applied.len(), 2);
    let outcome_steps = outcome.manual_steps.join("\n");
    assert!(
        outcome_steps.contains("已保留开发态源码链接"),
        "{outcome_steps}"
    );
    assert!(outcome_steps.contains("不执行覆盖安装"), "{outcome_steps}");
    assert_eq!(outcome.manual_steps, plan.manual_steps);
    assert_eq!(
        fs::read_to_string(&profile).expect("profile after apply"),
        profile_content
    );
    assert!(!log.exists(), "CLI must not run for a dev link");
    assert_eq!(
        collect_files(&bridge_dir(&env)).len(),
        BRIDGE_RUNTIME_FILE_COUNT
    );
    assert!(
        dsh_home
            .join("skills")
            .join("hub-tech-lead")
            .join("SKILL.md")
            .is_file()
    );

    let uninstall_plan =
        plan_uninstall(&env, HarnessId::DshDesktop, Some(SeatRole::TechLead), None)
            .expect("plan dev-link uninstall");
    assert!(
        uninstall_plan
            .manual_steps
            .join("\n")
            .contains("已保留开发态源码链接")
    );
    let uninstall_outcome = uninstall(&env, HarnessId::DshDesktop, Some(SeatRole::TechLead), None)
        .expect("uninstall dev-link");
    let uninstall_steps = uninstall_outcome.manual_steps.join("\n");
    assert!(
        uninstall_steps.contains("已保留开发态源码链接"),
        "{uninstall_steps}"
    );
    assert!(
        uninstall_steps.contains("不调用官方 CLI 卸载"),
        "{uninstall_steps}"
    );
    assert_eq!(uninstall_outcome.manual_steps, uninstall_plan.manual_steps);
    assert_eq!(
        fs::read_to_string(&profile).expect("profile after uninstall"),
        profile_content
    );
    assert!(
        !log.exists(),
        "CLI must not run on uninstall for a dev link"
    );
    assert!(!dsh_home.join("skills").join("hub-tech-lead").exists());
}

#[test]
fn dsh_mock_cli_success_installs_and_uninstalls_plugin() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let env_base = test_env(&temp, HUB_URL);
    let dsh_home = env_base.dsh_home.clone().expect("dsh home");
    let profile = dsh_home
        .join("profiles")
        .join("desktop")
        .join("package.json");
    let initial = profile_package_json(None, &["@deepseek-ai/dsh-base"]);
    write_file(&profile, &initial);
    let managed_spec = format!(
        "link:{}",
        bridge_dir(&env_base).to_string_lossy().replace('\\', "/")
    );
    let installed_content = profile_package_json(
        Some(&managed_spec),
        &["@deepseek-ai/dsh-base", "dsh-hub-bridge"],
    );
    let installed_fixture = root.join("fixtures").join("installed.json");
    write_file(&installed_fixture, &installed_content);
    let removed_content = profile_package_json(None, &["@deepseek-ai/dsh-base"]);
    let removed_fixture = root.join("fixtures").join("removed.json");
    write_file(&removed_fixture, &removed_content);
    let (cli, log) = write_mock_dsh_cli(
        root,
        "success",
        &profile,
        Some(&installed_fixture),
        Some(&removed_fixture),
        false,
    );
    let env = env_base.with_dsh_cli_path(Some(cli.clone()));

    let bridge = probe(&env, HarnessId::DshDesktop, None)
        .expect("probe initial")
        .bridge
        .expect("bridge");
    assert!(!bridge.plugin_installed);
    assert!(bridge.plugin_spec.is_none());
    assert!(!bridge.plugin_enabled);
    assert!(!bridge.is_dev_link);
    assert_eq!(bridge.dsh_cli_path.as_deref(), Some(cli.as_path()));

    let plan =
        plan_apply(&env, HarnessId::DshDesktop, SeatRole::TechLead, None).expect("plan CLI apply");
    assert!(
        plan.manual_steps
            .join("\n")
            .contains("将通过 DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件")
    );
    let outcome = apply(&env, HarnessId::DshDesktop, SeatRole::TechLead, None).expect("apply CLI");
    assert_eq!(outcome.applied.len(), 2);
    let steps = outcome.manual_steps.join("\n");
    assert!(
        steps.contains("已通过 DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件"),
        "{steps}"
    );
    assert!(
        steps.contains("已回读 profiles/desktop/package.json"),
        "{steps}"
    );
    assert!(steps.contains("重启 DSH Desktop"), "{steps}");
    assert!(steps.contains("已启用"), "{steps}");
    assert!(steps.contains(HUB_URL), "{steps}");
    let log_text = fs::read_to_string(&log).expect("CLI log");
    let bridge_path = bridge_dir(&env);
    assert!(
        log_text.contains(&format!(
            "plugin --profile desktop add link:{}",
            bridge_path.display()
        )),
        "{log_text}"
    );
    assert!(
        log_text.contains(&format!("DSH_HOME {}", dsh_home.display())),
        "{log_text}"
    );
    assert_eq!(
        fs::read_to_string(&profile).expect("profile after CLI add"),
        installed_content
    );
    assert_eq!(collect_files(&bridge_path).len(), BRIDGE_RUNTIME_FILE_COUNT);
    assert!(
        dsh_home
            .join("skills")
            .join("hub-tech-lead")
            .join("SKILL.md")
            .is_file()
    );

    let after = probe(&env, HarnessId::DshDesktop, None)
        .expect("probe installed")
        .bridge
        .expect("bridge installed");
    assert!(after.plugin_installed);
    assert!(after.plugin_enabled);
    assert!(
        !after.is_dev_link,
        "managed link to the released bridge must not count as a dev link"
    );
    assert_eq!(after.plugin_spec.as_deref(), Some(managed_spec.as_str()));

    let uninstall_plan =
        plan_uninstall(&env, HarnessId::DshDesktop, Some(SeatRole::TechLead), None)
            .expect("plan CLI uninstall");
    assert!(
        uninstall_plan
            .manual_steps
            .join("\n")
            .contains("将通过 DSH 官方桌面 CLI 卸载 dsh-hub-bridge 插件")
    );
    let uninstall_outcome = uninstall(&env, HarnessId::DshDesktop, Some(SeatRole::TechLead), None)
        .expect("uninstall CLI");
    let uninstall_steps = uninstall_outcome.manual_steps.join("\n");
    assert!(
        uninstall_steps.contains("已通过 DSH 官方桌面 CLI 卸载 dsh-hub-bridge 插件"),
        "{uninstall_steps}"
    );
    assert!(
        uninstall_steps.contains("请重启 DSH Desktop"),
        "{uninstall_steps}"
    );
    let log_text = fs::read_to_string(&log).expect("CLI log after uninstall");
    assert!(
        log_text.contains("plugin --profile desktop remove dsh-hub-bridge"),
        "{log_text}"
    );
    assert!(
        log_text.contains(&format!("DSH_HOME {}", dsh_home.display())),
        "{log_text}"
    );
    assert_eq!(
        fs::read_to_string(&profile).expect("profile after CLI remove"),
        removed_content
    );
    let after_uninstall = probe(&env, HarnessId::DshDesktop, None)
        .expect("probe removed")
        .bridge
        .expect("bridge removed");
    assert!(!after_uninstall.plugin_installed);
    assert!(after_uninstall.plugin_spec.is_none());
    assert!(!after_uninstall.plugin_enabled);
    assert!(!after_uninstall.is_dev_link);
    assert!(after_uninstall.released);
    assert!(!dsh_home.join("skills").join("hub-tech-lead").exists());
}

#[test]
fn dsh_mock_cli_failure_degrades_and_keeps_released_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let env_base = test_env(&temp, HUB_URL);
    let dsh_home = env_base.dsh_home.clone().expect("dsh home");
    let profile = dsh_home
        .join("profiles")
        .join("desktop")
        .join("package.json");
    let initial = profile_package_json(None, &["@deepseek-ai/dsh-base"]);
    write_file(&profile, &initial);
    let (cli, log) = write_mock_dsh_cli(root, "fail", &profile, None, None, true);
    let env = env_base.with_dsh_cli_path(Some(cli));

    let outcome = apply(&env, HarnessId::DshDesktop, SeatRole::TechLead, None)
        .expect("apply should degrade instead of failing");
    assert_eq!(outcome.applied.len(), 2);
    let steps = outcome.manual_steps.join("\n");
    assert!(
        steps.contains("DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件失败"),
        "{steps}"
    );
    assert!(steps.contains("退出码 7"), "{steps}");
    assert!(steps.contains("mock cli failure"), "{steps}");
    assert!(steps.contains("已保留已释放的桥接文件与 Skill"), "{steps}");
    assert!(
        steps.contains("plugin_manager(action=\"install_bundle\""),
        "{steps}"
    );
    assert!(log.exists(), "CLI should have been attempted");
    assert_eq!(
        fs::read_to_string(&profile).expect("profile unchanged"),
        initial
    );
    assert_eq!(
        collect_files(&bridge_dir(&env)).len(),
        BRIDGE_RUNTIME_FILE_COUNT
    );
    assert!(
        dsh_home
            .join("skills")
            .join("hub-tech-lead")
            .join("SKILL.md")
            .is_file()
    );
    let status = probe(&env, HarnessId::DshDesktop, None).expect("probe after failure");
    assert_eq!(status.bridge.map(|bridge| bridge.released), Some(true));

    let uninstall_outcome = uninstall(&env, HarnessId::DshDesktop, Some(SeatRole::TechLead), None)
        .expect("uninstall should degrade instead of failing");
    let steps = uninstall_outcome.manual_steps.join("\n");
    assert!(
        steps.contains("DSH 官方桌面 CLI 卸载 dsh-hub-bridge 插件失败"),
        "{steps}"
    );
    assert!(steps.contains("退出码 7"), "{steps}");
    assert!(
        steps.contains("在 DSH Desktop 的 Plugins 页面卸载 dsh-hub-bridge 插件"),
        "{steps}"
    );
    assert_eq!(
        fs::read_to_string(&profile).expect("profile still unchanged"),
        initial
    );
    assert_eq!(
        collect_files(&bridge_dir(&env)).len(),
        BRIDGE_RUNTIME_FILE_COUNT
    );
    assert!(!dsh_home.join("skills").join("hub-tech-lead").exists());
}

#[test]
fn dsh_missing_cli_degrades_to_manual_steps() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let env_base = test_env(&temp, HUB_URL);
    let dsh_home = env_base.dsh_home.clone().expect("dsh home");
    let env = env_base.with_dsh_cli_path(Some(root.join("no-such-dir").join("dsh.cmd")));

    let plan = plan_apply(&env, HarnessId::DshDesktop, SeatRole::TechLead, None)
        .expect("plan missing CLI");
    let steps = plan.manual_steps.join("\n");
    assert!(steps.contains("未找到 DSH 官方桌面 CLI"), "{steps}");
    assert!(steps.contains("已保留已释放的桥接文件与 Skill"), "{steps}");
    assert!(steps.contains("Plugins → Add plugin"), "{steps}");
    assert!(
        steps.contains("plugin_manager(action=\"install_bundle\""),
        "{steps}"
    );

    let outcome =
        apply(&env, HarnessId::DshDesktop, SeatRole::TechLead, None).expect("apply missing CLI");
    assert_eq!(outcome.manual_steps, plan.manual_steps);
    assert_eq!(outcome.applied.len(), 2);
    assert_eq!(
        collect_files(&bridge_dir(&env)).len(),
        BRIDGE_RUNTIME_FILE_COUNT
    );
    assert!(
        dsh_home
            .join("skills")
            .join("hub-tech-lead")
            .join("SKILL.md")
            .is_file()
    );
    let status = probe(&env, HarnessId::DshDesktop, None).expect("probe missing CLI");
    let bridge = status.bridge.expect("bridge");
    assert!(bridge.released);
    assert_eq!(bridge.dsh_cli_path, None);

    let uninstall_outcome = uninstall(&env, HarnessId::DshDesktop, Some(SeatRole::TechLead), None)
        .expect("uninstall missing CLI");
    assert_eq!(
        uninstall_outcome.manual_steps,
        vec![
            "在 DSH Desktop 的 Plugins 页面卸载 dsh-hub-bridge 插件（Agent Hub 不修改 DSH profile）"
                .to_owned()
        ]
    );
    assert_eq!(
        collect_files(&bridge_dir(&env)).len(),
        BRIDGE_RUNTIME_FILE_COUNT
    );
}

#[test]
fn prefs_legacy_json_stays_compatible_with_new_directory_and_runner_fields() {
    let legacy =
        serde_json::from_str::<SeatPrefs>(r#"{"architect":"antigravity","tech_lead":"codex_cli"}"#)
            .expect("legacy prefs without new fields parse");
    assert_eq!(legacy.codex_home, None);
    assert_eq!(legacy.claude_config_dir, None);
    assert!(legacy.runner_configs.is_empty());
    let serialized = serde_json::to_value(&legacy).expect("serialize legacy prefs");
    assert!(serialized.get("codex_home").is_none());
    assert!(serialized.get("claude_config_dir").is_none());
    assert!(serialized.get("runner_configs").is_none());

    let defaults = SeatPrefs::default();
    assert_eq!(defaults.codex_home, None);
    assert_eq!(defaults.claude_config_dir, None);
    assert!(defaults.runner_configs.is_empty());

    let mut configs = std::collections::BTreeMap::new();
    configs.insert(
        HarnessId::PiAgent,
        RunnerConfig {
            model: Some("  claude-sonnet-4.5  ".to_owned()),
            thinking_effort: Some("high".to_owned()),
            permission_mode: Some("acceptEdits".to_owned()),
            paused: true,
        },
    );
    configs.insert(
        HarnessId::CodexCli,
        RunnerConfig {
            model: Some("gpt-5.2-codex".to_owned()),
            thinking_effort: None,
            permission_mode: Some("workspace-write".to_owned()),
            paused: false,
        },
    );
    let normalized = SeatPrefs::normalize_runner_configs(configs).expect("valid runner configs");
    assert_eq!(
        normalized[&HarnessId::PiAgent].model.as_deref(),
        Some("claude-sonnet-4.5"),
        "model values are trimmed before persistence"
    );
    assert!(normalized[&HarnessId::PiAgent].paused);
    assert_eq!(
        normalized[&HarnessId::CodexCli].permission_mode.as_deref(),
        Some("workspace-write")
    );

    let mut prefs = SeatPrefs::with_tech_leads(
        HarnessId::ClaudeCode,
        vec![HarnessId::CodexCli, HarnessId::PiAgent],
        None,
        None,
    )
    .expect("delivery pool");
    prefs.codex_home = Some(PathBuf::from(r"D:\codex-home"));
    prefs.claude_config_dir = Some(PathBuf::from(r"D:\claude-config"));
    prefs.runner_configs = normalized.clone();

    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("harness-prefs.json");
    save_prefs(&path, &prefs).expect("save prefs");
    assert_eq!(load_prefs(&path), prefs);
    let raw = fs::read_to_string(&path).expect("prefs text");
    assert!(raw.ends_with('\n'));
    assert!(raw.contains("\"codex_home\""));
    assert!(raw.contains("\"claude_config_dir\""));
    assert!(raw.contains("\"runner_configs\""));
    assert!(raw.contains("\"pi_agent\""));
    assert!(raw.contains("\"thinking_effort\": \"high\""));
    assert!(raw.contains("\"paused\": true"));

    // New fields deserialize with per-field defaults; missing `paused` is false.
    let parsed = serde_json::from_str::<SeatPrefs>(
        r#"{
        "architect": "antigravity",
        "tech_lead": "pi_agent",
        "codex_home": "D:/codex",
        "claude_config_dir": "D:/claude",
        "runner_configs": {
            "pi_agent": {"model": "m", "paused": true},
            "claude_code": {"permission_mode": "auto"}
        }
    }"#,
    )
    .expect("new prefs parse");
    assert_eq!(parsed.codex_home, Some(PathBuf::from("D:/codex")));
    assert_eq!(parsed.claude_config_dir, Some(PathBuf::from("D:/claude")));
    assert_eq!(
        parsed.runner_configs[&HarnessId::PiAgent].model.as_deref(),
        Some("m")
    );
    assert_eq!(
        parsed.runner_configs[&HarnessId::PiAgent].thinking_effort,
        None
    );
    assert!(parsed.runner_configs[&HarnessId::PiAgent].paused);
    assert!(!parsed.runner_configs[&HarnessId::ClaudeCode].paused);
    assert_eq!(
        parsed.runner_configs[&HarnessId::ClaudeCode]
            .permission_mode
            .as_deref(),
        Some("auto")
    );

    // Unknown harness keys and invalid field values are rejected.
    assert!(
        serde_json::from_str::<SeatPrefs>(
            r#"{"architect":"antigravity","tech_lead":"pi_agent","runner_configs":{"unknown":{}}}"#
        )
        .is_err()
    );
    let bad_control = std::collections::BTreeMap::from([(
        HarnessId::PiAgent,
        RunnerConfig {
            model: Some("bad\u{0007}model".into()),
            ..RunnerConfig::default()
        },
    )]);
    assert!(SeatPrefs::normalize_runner_configs(bad_control).is_err());
    let blank = std::collections::BTreeMap::from([(
        HarnessId::PiAgent,
        RunnerConfig {
            model: Some("   ".into()),
            thinking_effort: Some(String::new()),
            ..RunnerConfig::default()
        },
    )]);
    let blank = SeatPrefs::normalize_runner_configs(blank).expect("blank normalizes to unset");
    assert_eq!(blank[&HarnessId::PiAgent], RunnerConfig::default());
    let long = std::collections::BTreeMap::from([(
        HarnessId::CodexCli,
        RunnerConfig {
            model: Some("x".repeat(129)),
            ..RunnerConfig::default()
        },
    )]);
    assert!(SeatPrefs::normalize_runner_configs(long).is_err());

    // New directory validators mirror dsh_home / pi_agent_dir validation.
    assert_eq!(validate_codex_home(None).expect("none"), None);
    assert_eq!(validate_codex_home(Some("  ")).expect("blank"), None);
    assert!(matches!(
        validate_codex_home(Some("relative/codex")),
        Err(HarnessError::Validation(_))
    ));
    let abs_codex = temp.path().join("codex");
    assert_eq!(
        validate_codex_home(Some(&abs_codex.to_string_lossy())).expect("absolute codex"),
        Some(abs_codex)
    );
    assert!(matches!(
        validate_claude_config_dir(Some("relative/claude")),
        Err(HarnessError::Validation(_))
    ));
    let abs_claude = temp.path().join("claude");
    assert_eq!(
        validate_claude_config_dir(Some(&abs_claude.to_string_lossy()))
            .expect("absolute claude dir"),
        Some(abs_claude)
    );
}

#[test]
fn env_resolve_codex_and_claude_directories_precedence() {
    let home = Path::new(r"C:\Users\someone");
    assert_eq!(
        HarnessEnv::resolve_codex_home(
            Some(r"D:\explicit-codex".into()),
            Some(r"E:\env-codex".into()),
            home,
        ),
        PathBuf::from(r"D:\explicit-codex")
    );
    assert_eq!(
        HarnessEnv::resolve_codex_home(None, Some(r"E:\env-codex".into()), home),
        PathBuf::from(r"E:\env-codex")
    );
    assert_eq!(
        HarnessEnv::resolve_codex_home(None, Some("".into()), home),
        home.join(".codex")
    );
    assert_eq!(
        HarnessEnv::resolve_codex_home(None, None, home),
        home.join(".codex")
    );

    assert_eq!(
        HarnessEnv::resolve_claude_config_dir(
            Some(r"D:\explicit-claude".into()),
            Some(r"E:\env-claude".into()),
            home,
        ),
        (PathBuf::from(r"D:\explicit-claude"), true)
    );
    assert_eq!(
        HarnessEnv::resolve_claude_config_dir(None, Some(r"E:\env-claude".into()), home),
        (PathBuf::from(r"E:\env-claude"), true)
    );
    assert_eq!(
        HarnessEnv::resolve_claude_config_dir(None, Some("".into()), home),
        (home.join(".claude"), false)
    );
    assert_eq!(
        HarnessEnv::resolve_claude_config_dir(None, None, home),
        (home.join(".claude"), false)
    );
}

#[test]
fn env_probe_clis_uses_preferred_env_and_fallback_dirs() {
    let preferred = Path::new(r"D:\pref");
    let env_dir_a = Path::new(r"D:\env-a");
    let env_dir_b = Path::new(r"D:\env-b");
    let fallback = Path::new(r"D:\fallback");
    let env_path: std::ffi::OsString =
        std::env::join_paths([env_dir_a, env_dir_b]).expect("join fake PATH");
    let name = |tool: CliTool| tool.file_names()[0];
    let node = preferred.join(name(CliTool::Node));
    let codex = env_dir_a.join(name(CliTool::Codex));
    let claude = fallback.join(name(CliTool::Claude));
    let pi = env_dir_b.join(name(CliTool::Pi));
    let expected = [node.clone(), codex.clone(), claude.clone(), pi.clone()];
    let exists = |path: &Path| expected.iter().any(|candidate| candidate == path);
    let clis = HarnessEnv::probe_clis(
        Some(env_path),
        &[preferred.to_path_buf()],
        &[fallback.to_path_buf()],
        &exists,
    );
    assert_eq!(clis.node.as_ref(), Some(&node));
    assert_eq!(clis.codex.as_ref(), Some(&codex));
    assert_eq!(clis.claude.as_ref(), Some(&claude));
    assert_eq!(clis.pi.as_ref(), Some(&pi));

    // Preferred directories win over the process PATH.
    let preferred_codex = preferred.join(name(CliTool::Codex));
    let found = HarnessEnv::resolve_cli_in(
        &[preferred.to_path_buf(), env_dir_a.to_path_buf()],
        CliTool::Codex,
        &|path| path == preferred_codex.as_path() || path == codex.as_path(),
    );
    assert_eq!(found, Some(preferred_codex));

    // Nothing exists: every tool is None; blank directories are ignored.
    let empty = HarnessEnv::probe_clis(None, &[], &[], &|_| true);
    assert_eq!(empty, DetectedClis::default());
    assert_eq!(
        HarnessEnv::resolve_cli_in(&[PathBuf::new()], CliTool::Node, &|_| true),
        None
    );
}

#[test]
fn env_macos_probe_path_merges_login_shell_and_well_known_dirs() {
    let home = Path::new("/Users/tester");
    let login_path: std::ffi::OsString = std::env::join_paths([
        "/opt/homebrew/bin",
        "/Users/tester/.volta/bin",
        "/custom/bin",
    ])
    .expect("join login PATH");
    let nvm_root = home.join(".nvm").join("versions").join("node");
    let list_dir = |dir: &Path| -> Vec<PathBuf> {
        if dir == nvm_root.as_path() {
            vec![dir.join("v24.1.0"), dir.join("v22.0.0")]
        } else {
            Vec::new()
        }
    };
    let probe = HarnessEnv::macos_probe_path(Some(login_path), home, &list_dir);
    assert_eq!(
        probe.preferred,
        vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/Users/tester/.volta/bin"),
            PathBuf::from("/custom/bin"),
        ]
    );
    assert_eq!(
        probe.fallback,
        vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            home.join(".volta").join("bin"),
            home.join(".local").join("bin"),
            nvm_root.join("v22.0.0").join("bin"),
            nvm_root.join("v24.1.0").join("bin"),
        ],
        "nvm version directories are sorted deterministically"
    );

    let env_path: std::ffi::OsString =
        std::env::join_paths(["/usr/bin", "/custom/bin"]).expect("join env PATH");
    assert_eq!(
        probe.ordered(Some(env_path)),
        vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/Users/tester/.volta/bin"),
            PathBuf::from("/custom/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/usr/local/bin"),
            home.join(".local").join("bin"),
            nvm_root.join("v22.0.0").join("bin"),
            nvm_root.join("v24.1.0").join("bin"),
        ],
        "preferred entries first, then process PATH, then fallbacks, deduplicated"
    );
}

#[test]
fn env_detect_with_options_resolves_env_and_explicit_overrides_purely() {
    let home = PathBuf::from(r"C:\Users\someone");
    let temp = tempfile::tempdir().expect("tempdir");
    let tool_dir = temp.path().join("tools");
    let node = tool_dir.join(CliTool::Node.file_names()[0]);
    let codex = tool_dir.join(CliTool::Codex.file_names()[0]);
    let claude = tool_dir.join(CliTool::Claude.file_names()[0]);
    let pi = tool_dir.join(CliTool::Pi.file_names()[0]);
    let expected = [node.clone(), codex.clone(), claude.clone(), pi.clone()];
    let exists = |path: &Path| {
        path == tool_dir.as_path() || expected.iter().any(|candidate| candidate == path)
    };
    let env_path: std::ffi::OsString =
        std::env::join_paths([tool_dir.clone()]).expect("join tool PATH");
    let env_home: std::ffi::OsString = home.clone().into_os_string();
    let (env, _) = HarnessEnv::detect_with_options(
        HUB_URL,
        &temp.path().join("hub.sqlite3"),
        Some(temp.path().join("dsh-home")),
        None,
        None,
        Some(env_home.clone()),
        Some(temp.path().join("local").into_os_string()),
        None,
        Some(env_path),
        DetectOptions {
            env_codex_home: Some(temp.path().join("env-codex").into_os_string()),
            env_claude_config_dir: Some(temp.path().join("env-claude").into_os_string()),
            ..DetectOptions::default()
        },
        &exists,
    );
    assert_eq!(env.codex_home, temp.path().join("env-codex"));
    assert_eq!(
        env.codex_config_path(),
        temp.path().join("env-codex").join("config.toml")
    );
    assert_eq!(env.claude_config_dir, temp.path().join("env-claude"));
    assert!(env.claude_config_dir_custom);
    assert_eq!(
        env.claude_config_path(),
        temp.path().join("env-claude").join(".claude.json")
    );
    assert_eq!(env.node_path.as_ref(), Some(&node));
    assert_eq!(env.codex_cli_path.as_ref(), Some(&codex));
    assert_eq!(env.claude_cli_path.as_ref(), Some(&claude));
    assert_eq!(env.pi_cli_path.as_ref(), Some(&pi));
    assert_eq!(env.pi_agent_dir, home.join(".pi").join("agent"));

    // Explicit directories win over CODEX_HOME / CLAUDE_CONFIG_DIR.
    let explicit_codex = temp.path().join("explicit-codex");
    let explicit_claude = temp.path().join("explicit-claude");
    let (env, _) = HarnessEnv::detect_with_options(
        HUB_URL,
        &temp.path().join("hub.sqlite3"),
        Some(temp.path().join("dsh-home")),
        None,
        None,
        Some(env_home.clone()),
        None,
        None,
        None,
        DetectOptions {
            explicit_codex_home: Some(explicit_codex.clone()),
            env_codex_home: Some(temp.path().join("env-codex").into_os_string()),
            explicit_claude_config_dir: Some(explicit_claude.clone()),
            env_claude_config_dir: Some(temp.path().join("env-claude").into_os_string()),
            ..DetectOptions::default()
        },
        &|_| false,
    );
    assert_eq!(env.codex_home, explicit_codex);
    assert_eq!(env.claude_config_dir, explicit_claude);
    assert!(env.claude_config_dir_custom);
    assert_eq!(
        env.claude_config_path(),
        explicit_claude.join(".claude.json")
    );
    assert!(env.node_path.is_none());
    assert!(env.codex_cli_path.is_none());
    assert!(env.claude_cli_path.is_none());
    assert!(env.pi_cli_path.is_none());

    // No override/env var: legacy Claude config path stays <home>/.claude.json.
    let (env, _) = HarnessEnv::detect_with_options(
        HUB_URL,
        &temp.path().join("hub.sqlite3"),
        Some(temp.path().join("dsh-home")),
        None,
        None,
        Some(env_home),
        None,
        None,
        None,
        DetectOptions::default(),
        &|_| false,
    );
    assert_eq!(env.codex_home, home.join(".codex"));
    assert_eq!(env.claude_config_dir, home.join(".claude"));
    assert!(!env.claude_config_dir_custom);
    assert_eq!(env.claude_config_path(), home.join(".claude.json"));
    assert_eq!(
        env.codex_config_path(),
        home.join(".codex").join("config.toml")
    );
}

#[test]
fn codex_and_claude_custom_directories_and_cli_paths_are_honored() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let codex_dir = root.join("custom-codex");
    let claude_dir = root.join("custom-claude");
    let codex_cli = root.join("bin").join(CliTool::Codex.file_names()[0]);
    let claude_cli = root.join("bin").join(CliTool::Claude.file_names()[0]);
    write_file(&codex_cli, "#!/bin/sh\nexit 0\n");
    write_file(&claude_cli, "#!/bin/sh\nexit 0\n");
    let env = test_env(&temp, HUB_URL)
        .with_codex_home(Some(codex_dir.clone()))
        .with_claude_config_dir(Some(claude_dir.clone()))
        .with_codex_cli_path(Some(codex_cli.clone()))
        .with_claude_cli_path(Some(claude_cli.clone()));

    let codex_initial = probe(&env, HarnessId::CodexCli, None).expect("probe codex");
    assert_eq!(codex_initial.label, HarnessId::CodexCli.label());
    assert_eq!(codex_initial.label, "Codex（Desktop / CLI）");
    assert_eq!(
        codex_initial.config_path,
        Some(codex_dir.join("config.toml"))
    );
    assert_eq!(codex_initial.cli_path.as_deref(), Some(codex_cli.as_path()));
    assert!(!codex_initial.client_detected);
    assert!(
        codex_initial
            .skills
            .iter()
            .all(|skill| skill.path.starts_with(codex_dir.join("skills")))
    );
    apply(&env, HarnessId::CodexCli, SeatRole::Architect, None).expect("apply codex");
    assert!(codex_dir.join("config.toml").is_file());
    assert!(
        codex_dir
            .join("skills")
            .join("hub-architect")
            .join("SKILL.md")
            .is_file()
    );
    assert!(
        !env.home_dir.join(".codex").exists(),
        "default codex dir must stay untouched"
    );
    let codex_after = probe(&env, HarnessId::CodexCli, None).expect("probe codex after");
    assert!(codex_after.client_detected);
    assert!(codex_after.config_exists);

    let claude_initial = probe(&env, HarnessId::ClaudeCode, None).expect("probe claude");
    assert_eq!(
        claude_initial.config_path,
        Some(claude_dir.join(".claude.json"))
    );
    assert_eq!(
        claude_initial.cli_path.as_deref(),
        Some(claude_cli.as_path())
    );
    assert!(!claude_initial.client_detected);
    assert!(
        claude_initial
            .skills
            .iter()
            .all(|skill| skill.path.starts_with(claude_dir.join("skills")))
    );
    apply(&env, HarnessId::ClaudeCode, SeatRole::TechLead, None).expect("apply claude");
    assert!(claude_dir.join(".claude.json").is_file());
    assert!(
        claude_dir
            .join("skills")
            .join("hub-tech-lead")
            .join("SKILL.md")
            .is_file()
    );
    assert!(
        !env.home_dir.join(".claude.json").exists(),
        "legacy config file must stay untouched when overridden"
    );
    assert!(
        !env.home_dir.join(".claude").exists(),
        "default claude dir must stay untouched"
    );
    let claude_after = probe(&env, HarnessId::ClaudeCode, None).expect("probe claude after");
    assert!(claude_after.client_detected);
    assert!(claude_after.config_exists);
    assert_eq!(
        claude_after.config_path,
        Some(claude_dir.join(".claude.json"))
    );

    // Without overrides the legacy paths stay unchanged.
    let bare_temp = tempfile::tempdir().expect("bare tempdir");
    let bare = test_env(&bare_temp, HUB_URL);
    let bare_claude = probe(&bare, HarnessId::ClaudeCode, None).expect("probe bare claude");
    assert_eq!(
        bare_claude.config_path,
        Some(bare.home_dir.join(".claude.json"))
    );
    assert!(bare_claude.skills.iter().all(|skill| {
        skill
            .path
            .starts_with(bare.home_dir.join(".claude").join("skills"))
    }));
    let bare_codex = probe(&bare, HarnessId::CodexCli, None).expect("probe bare codex");
    assert_eq!(
        bare_codex.config_path,
        Some(bare.home_dir.join(".codex").join("config.toml"))
    );
    assert!(bare_codex.skills.iter().all(|skill| {
        skill
            .path
            .starts_with(bare.home_dir.join(".codex").join("skills"))
    }));

    // CODEX_HOME / CLAUDE_CONFIG_DIR resolved by detection are honored too.
    let env_var_root = root.join("envvar");
    let (detected, _) = HarnessEnv::detect_with_options(
        HUB_URL,
        &root.join("hub.sqlite3"),
        Some(root.join("dsh-home")),
        None,
        None,
        Some(env_var_root.join("home").into_os_string()),
        Some(root.join("local").into_os_string()),
        None,
        None,
        DetectOptions {
            env_codex_home: Some(env_var_root.join("codex").into_os_string()),
            env_claude_config_dir: Some(env_var_root.join("claude").into_os_string()),
            ..DetectOptions::default()
        },
        &|path| path == env_var_root.as_path(),
    );
    assert_eq!(
        probe(&detected, HarnessId::CodexCli, None)
            .expect("probe env codex")
            .config_path,
        Some(env_var_root.join("codex").join("config.toml"))
    );
    assert_eq!(
        probe(&detected, HarnessId::ClaudeCode, None)
            .expect("probe env claude")
            .config_path,
        Some(env_var_root.join("claude").join(".claude.json"))
    );
}

#[test]
fn architect_skill_documents_segmented_wait_for_short_timeout_clients() {
    let skill = skill_source(SeatRole::Architect).expect("architect skill");
    let normalized = skill.replace("\r\n", "\n");
    for needle in [
        "## 零 Token 休眠等待",
        "短 shell 超时客户端（如 Codex Desktop / CLI）的分段 wait 约定",
        "超时不等于完成",
        "退出码 `124`",
        "--timeout-secs",
        "300",
        "不得改用定时任务、周期消息或 LLM 轮询",
    ] {
        assert!(
            normalized.contains(needle),
            "hub-architect SKILL missing segmented wait guidance: {needle}"
        );
    }
}
