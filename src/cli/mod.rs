//! Command-line surface for the local hub. `wait` talks directly to the SSE
//! endpoint; every other command goes through the same public HTTP API.

pub(crate) mod client;
mod sse;
mod wait;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::Value;

use crate::config::{ConfigOverrides, HubConfig};
use crate::server::{ServerOptions, SharedGitEngine};
use crate::{LocalGitEngine, server};
use client::ApiClient;

pub const DEFAULT_URL: &str = "http://127.0.0.1:7788";

#[derive(Debug, Parser)]
#[command(
    name = "agent-hub",
    version,
    about = "Agent Hub local collaboration server, CLI and stdio MCP proxy"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the local REST + SSE server on 127.0.0.1 only.
    Serve(ServeArgs),
    /// Block on SSE and wake when a target state or event arrives.
    Wait(WaitArgs),
    /// Read the global status snapshot from a running server.
    Status(ConnectionArgs),
    /// Activate the global emergency pause.
    Pause(ConnectionArgs),
    /// Resume after a global emergency pause.
    Resume(ConnectionArgs),
    /// Clean temporary worktrees/branches for one or all initiatives.
    Cleanup(CleanupArgs),
    /// Run the standards-compliant stdio MCP server (thin HTTP proxy).
    Mcp(McpArgs),
}

#[derive(Debug, Clone, Args)]
pub struct ConnectionArgs {
    #[arg(long, env = "AGENT_HUB_URL", default_value = DEFAULT_URL)]
    pub url: String,
}

#[derive(Debug, Clone, Args)]
pub struct McpArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,
    /// MCP seat role. `architect` (default) exposes the full 12-tool review
    /// proxy; `lead` exposes only the four hard-bound delivery tools.
    #[arg(long, value_enum, default_value = "architect")]
    pub role: crate::mcp::McpRole,
    /// Work package id bound to a `--role lead` proxy (also AGENT_HUB_WORK_PACKAGE_ID).
    #[arg(long, env = "AGENT_HUB_WORK_PACKAGE_ID")]
    pub work_package_id: Option<u64>,
    /// Delivery session id bound to a `--role lead` proxy (also AGENT_HUB_SESSION_ID).
    #[arg(long, env = "AGENT_HUB_SESSION_ID")]
    pub session_id: Option<String>,
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Loopback host. Only the exact 127.0.0.1 address is accepted.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
    #[arg(long, default_value_t = 7788)]
    pub port: u16,
    #[arg(long, default_value = "agent-hub.db")]
    pub db: PathBuf,
    /// Optional workspace root for LocalGitEngine; defaults to its system temp root.
    #[arg(long)]
    pub worktree_root: Option<PathBuf>,
    /// Optional TOML (or `.json`) file overriding HubConfig thresholds.
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// Per-threshold CLI overrides; highest precedence, above env and config file.
    #[command(flatten)]
    pub thresholds: ThresholdArgs,
}

/// Optional overrides for every `HubConfig` threshold. Omitted flags fall
/// through to `AGENT_HUB_*`, then the config file, then the built-in defaults.
#[derive(Debug, Clone, Default, Args)]
pub struct ThresholdArgs {
    #[arg(long)]
    pub max_concurrency: Option<u32>,
    #[arg(long)]
    pub max_review_rounds: Option<u32>,
    #[arg(long)]
    pub max_gate_retries: Option<u32>,
    #[arg(long)]
    pub max_conflict_retries: Option<u32>,
    #[arg(long)]
    pub max_architect_interventions: Option<u32>,
    #[arg(long)]
    pub handoff_token_threshold: Option<u64>,
    #[arg(long)]
    pub handoff_round_threshold: Option<u32>,
    #[arg(long)]
    pub stall_timeout_minutes: Option<u64>,
    #[arg(long)]
    pub architect_rotate_hint_rounds: Option<u32>,
}

impl ThresholdArgs {
    pub fn overrides(&self) -> ConfigOverrides {
        ConfigOverrides {
            max_concurrency: self.max_concurrency,
            max_review_rounds: self.max_review_rounds,
            max_gate_retries: self.max_gate_retries,
            max_conflict_retries: self.max_conflict_retries,
            max_architect_interventions: self.max_architect_interventions,
            handoff_token_threshold: self.handoff_token_threshold,
            handoff_round_threshold: self.handoff_round_threshold,
            stall_timeout_minutes: self.stall_timeout_minutes,
            architect_rotate_hint_rounds: self.architect_rotate_hint_rounds,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Json,
    Markdown,
}

#[derive(Debug, Args)]
pub struct WaitArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,
    #[arg(long)]
    pub initiative: Option<i64>,
    #[arg(long)]
    pub work_package: Option<i64>,
    /// Comma-separated work package/initiative states or timeline event types.
    #[arg(long, value_delimiter = ',', required = true)]
    pub until: Vec<String>,
    #[arg(long)]
    pub after_id: Option<i64>,
    /// Maximum seconds to wait. Zero means timeout immediately after the snapshot.
    #[arg(long, default_value_t = 3600)]
    pub timeout_secs: u64,
    #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
    pub format: OutputFormat,
}

#[derive(Debug, Args)]
pub struct CleanupArgs {
    #[command(flatten)]
    pub connection: ConnectionArgs,
    /// Restrict cleanup to this initiative; otherwise each initiative is cleaned.
    #[arg(long)]
    pub initiative: Option<i64>,
}

pub async fn run(cli: Cli) -> ExitCode {
    match cli.command {
        Command::Serve(args) => finish(serve(args).await),
        Command::Wait(args) => match wait::run(args).await {
            Ok(code) => ExitCode::from(code),
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::from(1)
            }
        },
        Command::Status(args) => finish(print_status(args).await),
        Command::Pause(args) => finish(print_control(args, "pause").await),
        Command::Resume(args) => finish(print_control(args, "resume").await),
        Command::Cleanup(args) => finish(cleanup(args).await),
        Command::Mcp(args) => finish(run_mcp(args).await),
    }
}

async fn run_mcp(args: McpArgs) -> Result<(), String> {
    let options =
        crate::mcp::McpOptions::from_parts(args.role, args.work_package_id, args.session_id)?;
    crate::mcp::serve_with_options(&args.connection.url, options).await
}

fn finish(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

fn print_json(value: &Value) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(value)
            .map_err(|error| format!("cannot encode response: {error}"))?
    );
    Ok(())
}

async fn serve(args: ServeArgs) -> Result<(), String> {
    if args.host != "127.0.0.1" {
        return Err(format!(
            "refusing to bind host {:?}; agent-hub only binds 127.0.0.1",
            args.host
        ));
    }
    // Resolve and validate before binding the listener or touching the
    // database: a bad threshold must fail startup, never silently disable a
    // gate or leave a half-started server behind.
    let config = HubConfig::resolve(
        args.config.as_deref(),
        |key| std::env::var(key).ok(),
        &args.thresholds.overrides(),
    )
    .map_err(|error| format!("invalid hub configuration: {error}"))?;
    if let Some(parent) = args.db.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "cannot create database directory {}: {error}",
                parent.display()
            )
        })?;
    }
    let db_path = args.db.clone();
    let database_label = args.db.display().to_string();
    let worktree_root = args.worktree_root.clone();
    let listener = tokio::net::TcpListener::bind((args.host.as_str(), args.port))
        .await
        .map_err(|error| format!("cannot bind {}:{}: {error}", args.host, args.port))?;
    let address = listener
        .local_addr()
        .map_err(|error| format!("cannot read listening address: {error}"))?;
    let listening = format!("http://127.0.0.1:{}", address.port());
    let hub_url = listening.clone();
    let app = tokio::task::spawn_blocking(move || {
        let engine = match worktree_root {
            Some(root) => LocalGitEngine::new(root),
            None => LocalGitEngine::default(),
        };
        let git: SharedGitEngine = Arc::new(engine);
        server::app(
            &db_path,
            git,
            ServerOptions {
                hub_url,
                hub_config: Some(config),
                ..ServerOptions::default()
            },
        )
        .map_err(|error| format!("cannot open database {database_label}: {error}"))
    })
    .await
    .map_err(|error| format!("server initialization task failed: {error}"))??;
    println!(
        "{}",
        serde_json::json!({
            "event": "listening",
            "listening": listening,
            "database": args.db.to_string_lossy(),
        })
    );
    std::io::stdout()
        .flush()
        .map_err(|error| format!("cannot flush startup line: {error}"))?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| format!("HTTP server stopped: {error}"))
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn print_status(args: ConnectionArgs) -> Result<(), String> {
    let client = ApiClient::new(&args.url).map_err(|error| error.to_string())?;
    let status = client
        .get("/api/status")
        .await
        .map_err(|error| error.to_string())?;
    print_json(&status)
}

async fn print_control(args: ConnectionArgs, action: &str) -> Result<(), String> {
    let client = ApiClient::new(&args.url).map_err(|error| error.to_string())?;
    let body = client
        .post(&format!("/api/control/{action}"), None)
        .await
        .map_err(|error| error.to_string())?;
    print_json(&body)
}

async fn cleanup(args: CleanupArgs) -> Result<(), String> {
    let client = ApiClient::new(&args.connection.url).map_err(|error| error.to_string())?;
    if let Some(initiative) = args.initiative {
        let report = client
            .post(&format!("/api/initiatives/{initiative}/cleanup"), None)
            .await
            .map_err(|error| error.to_string())?;
        return print_json(&report);
    }
    let initiatives = client
        .get("/api/initiatives")
        .await
        .map_err(|error| error.to_string())?;
    let mut reports = Vec::new();
    for initiative in initiatives.as_array().into_iter().flatten() {
        let Some(id) = initiative.get("id").and_then(Value::as_i64) else {
            continue;
        };
        let report = client
            .post(&format!("/api/initiatives/{id}/cleanup"), None)
            .await
            .map_err(|error| error.to_string())?;
        reports.push(report);
    }
    print_json(&Value::Array(reports))
}
