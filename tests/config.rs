use std::collections::HashMap;

use agent_hub::cli::{Cli, Command};
use agent_hub::config::{CONFIG_PATH_ENV, ConfigOverrides, ENV_NAMES};
use agent_hub::{HubConfig, HubError};
use clap::Parser;

fn custom_config() -> HubConfig {
    HubConfig {
        max_concurrency: 7,
        max_review_rounds: 8,
        max_gate_retries: 9,
        max_conflict_retries: 2,
        max_architect_interventions: 6,
        handoff_token_threshold: 123_456,
        handoff_round_threshold: 4,
        stall_timeout_minutes: 13,
        architect_rotate_hint_rounds: 5,
    }
}

fn custom_toml() -> String {
    [
        "max_concurrency = 7",
        "max_review_rounds = 8",
        "max_gate_retries = 9",
        "max_conflict_retries = 2",
        "max_architect_interventions = 6",
        "handoff_token_threshold = 123456",
        "handoff_round_threshold = 4",
        "stall_timeout_minutes = 13",
        "architect_rotate_hint_rounds = 5",
    ]
    .join("\n")
}

fn custom_overrides() -> ConfigOverrides {
    ConfigOverrides {
        max_concurrency: Some(7),
        max_review_rounds: Some(8),
        max_gate_retries: Some(9),
        max_conflict_retries: Some(2),
        max_architect_interventions: Some(6),
        handoff_token_threshold: Some(123_456),
        handoff_round_threshold: Some(4),
        stall_timeout_minutes: Some(13),
        architect_rotate_hint_rounds: Some(5),
    }
}

#[test]
fn defaults_match_spec_and_serde_fills_missing_fields() {
    let config = HubConfig::default();
    assert_eq!(config.max_concurrency, 3);
    assert_eq!(config.max_review_rounds, 3);
    assert_eq!(config.max_gate_retries, 3);
    assert_eq!(config.max_conflict_retries, 3);
    assert_eq!(config.max_architect_interventions, 2);
    assert_eq!(config.handoff_token_threshold, 400_000);
    assert_eq!(config.handoff_round_threshold, 3);
    assert_eq!(config.stall_timeout_minutes, 25);
    assert_eq!(config.architect_rotate_hint_rounds, 10);
    assert!(config.validate().is_ok());

    let decoded: HubConfig =
        serde_json::from_str(r#"{"max_concurrency": 5}"#).expect("partial serde config");
    assert_eq!(decoded.max_concurrency, 5);
    assert_eq!(decoded.max_review_rounds, 3);
    assert_eq!(decoded.max_conflict_retries, 3);
    assert_eq!(decoded.max_architect_interventions, 2);
    assert_eq!(decoded.handoff_token_threshold, 400_000);
    assert_eq!(decoded.stall_timeout_minutes, 25);
}

#[test]
fn zero_thresholds_are_rejected() {
    let configs = [
        HubConfig {
            max_concurrency: 0,
            ..HubConfig::default()
        },
        HubConfig {
            max_review_rounds: 0,
            ..HubConfig::default()
        },
        HubConfig {
            max_gate_retries: 0,
            ..HubConfig::default()
        },
        HubConfig {
            max_conflict_retries: 0,
            ..HubConfig::default()
        },
        HubConfig {
            max_architect_interventions: 0,
            ..HubConfig::default()
        },
        HubConfig {
            handoff_token_threshold: 0,
            ..HubConfig::default()
        },
        HubConfig {
            handoff_round_threshold: 0,
            ..HubConfig::default()
        },
        HubConfig {
            stall_timeout_minutes: 0,
            ..HubConfig::default()
        },
        HubConfig {
            architect_rotate_hint_rounds: 0,
            ..HubConfig::default()
        },
    ];
    for config in configs {
        assert!(matches!(config.validate(), Err(HubError::Validation(_))));
    }
}

#[test]
fn config_file_overrides_all_nine_thresholds_in_toml_and_json() {
    let directory = tempfile::tempdir().expect("tempdir");
    let toml_path = directory.path().join("agent-hub.toml");
    std::fs::write(&toml_path, custom_toml()).expect("write toml config");
    let from_toml = HubConfig::resolve(Some(&toml_path), |_| None, &ConfigOverrides::default())
        .expect("resolve toml config");
    assert_eq!(from_toml, custom_config());

    let json_path = directory.path().join("agent-hub.json");
    std::fs::write(
        &json_path,
        r#"{
            "max_concurrency": 7,
            "max_review_rounds": 8,
            "max_gate_retries": 9,
            "max_conflict_retries": 2,
            "max_architect_interventions": 6,
            "handoff_token_threshold": 123456,
            "handoff_round_threshold": 4,
            "stall_timeout_minutes": 13,
            "architect_rotate_hint_rounds": 5
        }"#,
    )
    .expect("write json config");
    let from_json = HubConfig::resolve(Some(&json_path), |_| None, &ConfigOverrides::default())
        .expect("resolve json config");
    assert_eq!(from_json, custom_config());

    let partial_path = directory.path().join("partial.toml");
    std::fs::write(
        &partial_path,
        "max_concurrency = 11\nhandoff_token_threshold = 800000\n",
    )
    .expect("write partial config");
    let partial = HubConfig::resolve(Some(&partial_path), |_| None, &ConfigOverrides::default())
        .expect("resolve partial config");
    assert_eq!(partial.max_concurrency, 11);
    assert_eq!(partial.handoff_token_threshold, 800_000);
    assert_eq!(partial.max_review_rounds, 3);
    assert_eq!(partial.stall_timeout_minutes, 25);
}

#[test]
fn environment_overrides_all_nine_thresholds_and_config_path() {
    let values = [7_u64, 8, 9, 2, 6, 123_456, 4, 13, 5];
    let env: HashMap<String, String> = ENV_NAMES
        .iter()
        .zip(values)
        .map(|((env_name, _), value)| (env_name.to_string(), value.to_string()))
        .collect();
    let from_env = HubConfig::resolve(
        None,
        |key| env.get(key).cloned(),
        &ConfigOverrides::default(),
    )
    .expect("resolve env config");
    assert_eq!(from_env, custom_config());

    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("from-env.toml");
    std::fs::write(&path, "max_concurrency = 21\n").expect("write config");
    let mut env_with_path = HashMap::new();
    env_with_path.insert(
        CONFIG_PATH_ENV.to_string(),
        path.to_string_lossy().into_owned(),
    );
    let from_env_path = HubConfig::resolve(
        None,
        |key| env_with_path.get(key).cloned(),
        &ConfigOverrides::default(),
    )
    .expect("resolve AGENT_HUB_CONFIG");
    assert_eq!(from_env_path.max_concurrency, 21);
    assert_eq!(from_env_path.max_review_rounds, 3);

    let other = directory.path().join("from-cli.toml");
    std::fs::write(&other, "max_concurrency = 22\n").expect("write second config");
    let from_cli_path = HubConfig::resolve(
        Some(&other),
        |key| env_with_path.get(key).cloned(),
        &ConfigOverrides::default(),
    )
    .expect("CLI config path wins");
    assert_eq!(from_cli_path.max_concurrency, 22);
}

#[test]
fn cli_overrides_win_over_environment_and_file() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("layers.toml");
    std::fs::write(&path, custom_toml()).expect("write config");
    let mut env = HashMap::new();
    env.insert("AGENT_HUB_MAX_CONCURRENCY".to_string(), "11".to_string());
    env.insert(
        "AGENT_HUB_STALL_TIMEOUT_MINUTES".to_string(),
        "44".to_string(),
    );
    let overrides = ConfigOverrides {
        max_concurrency: Some(12),
        handoff_round_threshold: Some(6),
        ..ConfigOverrides::default()
    };
    let merged = HubConfig::resolve(Some(&path), |key| env.get(key).cloned(), &overrides)
        .expect("resolve layered config");
    let mut expected = custom_config();
    expected.stall_timeout_minutes = 44;
    expected.max_concurrency = 12;
    expected.handoff_round_threshold = 6;
    assert_eq!(merged, expected, "CLI > env > file > defaults");
}

#[test]
fn cli_overrides_cover_every_threshold_without_a_file() {
    let resolved =
        HubConfig::resolve(None, |_| None, &custom_overrides()).expect("resolve CLI overrides");
    assert_eq!(resolved, custom_config());
}

#[test]
fn serve_cli_flags_cover_all_nine_thresholds() {
    let cli = Cli::try_parse_from([
        "agent-hub",
        "serve",
        "--config",
        "thresholds.toml",
        "--max-concurrency",
        "7",
        "--max-review-rounds",
        "8",
        "--max-gate-retries",
        "9",
        "--max-conflict-retries",
        "2",
        "--max-architect-interventions",
        "6",
        "--handoff-token-threshold",
        "123456",
        "--handoff-round-threshold",
        "4",
        "--stall-timeout-minutes",
        "13",
        "--architect-rotate-hint-rounds",
        "5",
    ])
    .expect("parse serve with every threshold flag");
    let Command::Serve(args) = cli.command else {
        panic!("expected serve command");
    };
    assert_eq!(
        args.config.as_deref(),
        Some(std::path::Path::new("thresholds.toml"))
    );
    assert_eq!(args.thresholds.overrides(), custom_overrides());
}

#[test]
fn invalid_config_sources_are_rejected_at_startup_validation() {
    let directory = tempfile::tempdir().expect("tempdir");

    let missing = directory.path().join("missing.toml");
    let error = HubConfig::resolve(Some(&missing), |_| None, &ConfigOverrides::default())
        .expect_err("missing file must fail");
    assert!(matches!(error, HubError::Validation(_)), "{error}");

    let zero_path = directory.path().join("zero.toml");
    std::fs::write(&zero_path, "max_gate_retries = 0\n").expect("write zero config");
    let error = HubConfig::resolve(Some(&zero_path), |_| None, &ConfigOverrides::default())
        .expect_err("zero from file must fail");
    assert!(error.to_string().contains("max_gate_retries"), "{error}");

    let unknown_path = directory.path().join("unknown.toml");
    std::fs::write(&unknown_path, "max_cocnurrency = 4\n").expect("write unknown config");
    let error = HubConfig::resolve(Some(&unknown_path), |_| None, &ConfigOverrides::default())
        .expect_err("unknown field must fail");
    assert!(
        error.to_string().contains("unknown config field"),
        "{error}"
    );

    let negative_path = directory.path().join("negative.toml");
    std::fs::write(&negative_path, "max_concurrency = -1\n").expect("write negative config");
    assert!(
        HubConfig::resolve(Some(&negative_path), |_| None, &ConfigOverrides::default()).is_err()
    );

    let text_path = directory.path().join("text.toml");
    std::fs::write(&text_path, "max_concurrency = \"four\"\n").expect("write text config");
    assert!(HubConfig::resolve(Some(&text_path), |_| None, &ConfigOverrides::default()).is_err());

    let bad_json_path = directory.path().join("bad.json");
    std::fs::write(&bad_json_path, "[1,2,3]").expect("write array json");
    assert!(
        HubConfig::resolve(Some(&bad_json_path), |_| None, &ConfigOverrides::default()).is_err()
    );

    // Every individual environment variable is validated after the merge.
    for (env_name, field) in ENV_NAMES {
        let env = HashMap::from([(env_name.to_string(), "0".to_string())]);
        let error = HubConfig::resolve(
            None,
            |key| env.get(key).cloned(),
            &ConfigOverrides::default(),
        )
        .expect_err("zero env threshold must fail");
        assert!(
            error.to_string().contains(field),
            "{env_name}: expected {field} in {error}"
        );
    }
    let error = HubConfig::resolve(
        None,
        |key| (key == "AGENT_HUB_MAX_REVIEW_ROUNDS").then(|| "many".to_string()),
        &ConfigOverrides::default(),
    )
    .expect_err("non-numeric env threshold must fail");
    assert!(
        error.to_string().contains("AGENT_HUB_MAX_REVIEW_ROUNDS"),
        "{error}"
    );

    let zero_override = ConfigOverrides {
        architect_rotate_hint_rounds: Some(0),
        ..ConfigOverrides::default()
    };
    let error = HubConfig::resolve(None, |_| None, &zero_override)
        .expect_err("zero CLI override must fail");
    assert!(
        error.to_string().contains("architect_rotate_hint_rounds"),
        "{error}"
    );

    // A directory is not a readable config file.
    assert!(HubConfig::from_file(directory.path()).is_err());
}
