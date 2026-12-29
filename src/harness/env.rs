//! Pure environment resolution for harness probing and assembly.
//!
//! Every filesystem question is injected through closures so tests never touch
//! the host's real Agent Hub / harness configuration.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// CLI executables probed from an injected `PATH`-like directory list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DetectedClis {
    pub node: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    pub claude: Option<PathBuf>,
    pub pi: Option<PathBuf>,
}

/// Tool names probed by [`HarnessEnv::probe_clis`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliTool {
    Node,
    Codex,
    Claude,
    Pi,
}

impl CliTool {
    /// Candidate executable names for this tool, in lookup order.
    pub fn file_names(self) -> &'static [&'static str] {
        #[cfg(windows)]
        {
            match self {
                CliTool::Node => &["node.exe", "node.cmd", "node.bat", "node"],
                CliTool::Codex => &["codex.cmd", "codex.exe", "codex.bat", "codex"],
                CliTool::Claude => &["claude.cmd", "claude.exe", "claude.bat", "claude"],
                CliTool::Pi => &["pi.cmd", "pi.exe", "pi.bat", "pi"],
            }
        }
        #[cfg(not(windows))]
        {
            match self {
                CliTool::Node => &["node"],
                CliTool::Codex => &["codex"],
                CliTool::Claude => &["claude"],
                CliTool::Pi => &["pi"],
            }
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            CliTool::Node => "node",
            CliTool::Codex => "codex",
            CliTool::Claude => "claude",
            CliTool::Pi => "pi",
        }
    }
}

/// Directories searched before and after the process `PATH` when probing
/// CLIs. On macOS `preferred` carries the merged login-shell `PATH` entries
/// and `fallback` the well-known tool directories.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProbePath {
    pub preferred: Vec<PathBuf>,
    pub fallback: Vec<PathBuf>,
}

impl ProbePath {
    /// Ordered, deduplicated probe list: preferred entries, then the injected
    /// process `PATH`, then fallback entries.
    pub fn ordered(&self, env_path: Option<OsString>) -> Vec<PathBuf> {
        dedupe_paths(
            self.preferred
                .iter()
                .cloned()
                .chain(split_path_entries(env_path))
                .chain(self.fallback.iter().cloned()),
        )
    }
}

/// Injectable inputs for [`HarnessEnv::detect_with_options`] (everything that
/// is not covered by the legacy [`HarnessEnv::detect`] parameter list).
#[derive(Debug, Clone, Default)]
pub struct DetectOptions {
    pub explicit_codex_home: Option<PathBuf>,
    pub env_codex_home: Option<OsString>,
    pub explicit_claude_config_dir: Option<PathBuf>,
    pub env_claude_config_dir: Option<OsString>,
    pub preferred_probe_dirs: Vec<PathBuf>,
    pub fallback_probe_dirs: Vec<PathBuf>,
}

/// Resolved paths and request metadata for one harness operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessEnv {
    pub home_dir: PathBuf,
    pub local_appdata: PathBuf,
    pub dsh_home: Option<PathBuf>,
    pub cli_path: PathBuf,
    pub hub_url: String,
    pub prefs_path: PathBuf,
    /// Official DSH Desktop CLI (`<install>\\resources\\runtime\\cli\\bin\\dsh.cmd`).
    /// Injected by tests (and smoke runs leave it `None`); production resolves it
    /// from the Windows uninstall registry. Never falls back to a global npm shim.
    pub dsh_cli_path: Option<PathBuf>,
    /// Effective Pi Coding Agent directory: `PI_CODING_AGENT_DIR`, the
    /// `pi_agent_dir` preference (applied by the server through
    /// [`Self::with_pi_agent_dir`]) or `<home>/.pi/agent`.
    pub pi_agent_dir: PathBuf,
    /// Detected `pi` CLI on `PATH`; injected by tests, `None` in smoke runs.
    pub pi_cli_path: Option<PathBuf>,
    /// Effective Codex home: explicit override > `CODEX_HOME` > `<home>/.codex`.
    pub codex_home: PathBuf,
    /// Effective Claude config directory: explicit override >
    /// `CLAUDE_CONFIG_DIR` > `<home>/.claude`.
    pub claude_config_dir: PathBuf,
    /// True when `claude_config_dir` came from an explicit override or a
    /// non-empty `CLAUDE_CONFIG_DIR`; the Claude config file then lives at
    /// `<claude_config_dir>/.claude.json` rather than the legacy
    /// `<home>/.claude.json`.
    pub claude_config_dir_custom: bool,
    /// Detected `codex` CLI on the probe path.
    pub codex_cli_path: Option<PathBuf>,
    /// Detected `claude` CLI on the probe path.
    pub claude_cli_path: Option<PathBuf>,
    /// Detected `node` CLI on the probe path.
    pub node_path: Option<PathBuf>,
}

impl HarnessEnv {
    /// Explicit construction (tests and injections).
    pub fn new(
        home_dir: impl Into<PathBuf>,
        local_appdata: impl Into<PathBuf>,
        dsh_home: Option<PathBuf>,
        cli_path: impl Into<PathBuf>,
        hub_url: impl Into<String>,
        prefs_path: impl Into<PathBuf>,
    ) -> Self {
        let home_dir = home_dir.into();
        let pi_agent_dir = Self::default_pi_agent_dir(&home_dir);
        let codex_home = Self::default_codex_home(&home_dir);
        let claude_config_dir = Self::default_claude_config_dir(&home_dir);
        Self {
            home_dir,
            local_appdata: local_appdata.into(),
            dsh_home,
            cli_path: cli_path.into(),
            hub_url: hub_url.into(),
            prefs_path: prefs_path.into(),
            dsh_cli_path: None,
            pi_agent_dir,
            pi_cli_path: None,
            codex_home,
            claude_config_dir,
            claude_config_dir_custom: false,
            codex_cli_path: None,
            claude_cli_path: None,
            node_path: None,
        }
    }

    /// Override the detected official DSH Desktop CLI (tests and explicit callers).
    pub fn with_dsh_cli_path(mut self, dsh_cli_path: Option<PathBuf>) -> Self {
        self.dsh_cli_path = dsh_cli_path;
        self
    }

    /// Override the effective Pi Agent directory (tests and explicit callers).
    pub fn with_pi_agent_dir(mut self, pi_agent_dir: Option<PathBuf>) -> Self {
        if let Some(dir) = pi_agent_dir {
            self.pi_agent_dir = dir;
        }
        self
    }

    /// Override the detected `pi` CLI path (tests and explicit callers).
    pub fn with_pi_cli_path(mut self, pi_cli_path: Option<PathBuf>) -> Self {
        self.pi_cli_path = pi_cli_path;
        self
    }

    /// Override the effective Codex home (prefs or explicit caller).
    pub fn with_codex_home(mut self, codex_home: Option<PathBuf>) -> Self {
        if let Some(dir) = codex_home {
            self.codex_home = dir;
        }
        self
    }

    /// Override the effective Claude config directory (prefs or explicit
    /// caller). Any explicit override switches the config file to
    /// `<claude_config_dir>/.claude.json`.
    pub fn with_claude_config_dir(mut self, claude_config_dir: Option<PathBuf>) -> Self {
        if let Some(dir) = claude_config_dir {
            self.claude_config_dir = dir;
            self.claude_config_dir_custom = true;
        }
        self
    }

    /// Inject all detected CLI paths at once (tests).
    pub fn with_detected_clis(mut self, clis: DetectedClis) -> Self {
        self.node_path = clis.node;
        self.codex_cli_path = clis.codex;
        self.claude_cli_path = clis.claude;
        self.pi_cli_path = clis.pi;
        self
    }

    pub fn with_node_path(mut self, node_path: Option<PathBuf>) -> Self {
        self.node_path = node_path;
        self
    }

    pub fn with_codex_cli_path(mut self, codex_cli_path: Option<PathBuf>) -> Self {
        self.codex_cli_path = codex_cli_path;
        self
    }

    pub fn with_claude_cli_path(mut self, claude_cli_path: Option<PathBuf>) -> Self {
        self.claude_cli_path = claude_cli_path;
        self
    }

    /// `<codex_home>/config.toml`
    pub fn codex_config_path(&self) -> PathBuf {
        self.codex_home.join("config.toml")
    }

    /// Claude config file: `<claude_config_dir>/.claude.json` when the
    /// directory was explicitly overridden or set through `CLAUDE_CONFIG_DIR`,
    /// otherwise the legacy `<home>/.claude.json`.
    pub fn claude_config_path(&self) -> PathBuf {
        if self.claude_config_dir_custom {
            self.claude_config_dir.join(".claude.json")
        } else {
            self.home_dir.join(".claude.json")
        }
    }

    /// Pure resolution from injected inputs (no filesystem access except through `exists`).
    ///
    /// Resolution order for `dsh_home`: explicit value, `DSH_HOME` value,
    /// `D:\dsh_home` when `exists` reports it, then `<home>/.dsh`.
    /// Resolution order for the CLI binary: `<dir of current_exe>/agent-hub[.exe]`,
    /// then `<local_appdata>/Programs/agent-hub/agent-hub[.exe]`.
    ///
    /// Resolution order for `pi_agent_dir`: `PI_CODING_AGENT_DIR` value, then
    /// `<home>/.pi/agent`. The `pi_agent_dir` preference is layered on top by
    /// the server request resolution. `node`, `codex`, `claude` and `pi` CLIs
    /// are looked up on `PATH`.
    #[allow(clippy::too_many_arguments)]
    pub fn detect(
        hub_url: impl Into<String>,
        db_path: &Path,
        explicit_dsh_home: Option<PathBuf>,
        env_dsh_home: Option<OsString>,
        current_exe: Option<PathBuf>,
        env_home: Option<OsString>,
        env_local_appdata: Option<OsString>,
        env_pi_agent_dir: Option<OsString>,
        env_path: Option<OsString>,
        exists: &dyn Fn(&Path) -> bool,
    ) -> (Self, bool) {
        Self::detect_with_options(
            hub_url,
            db_path,
            explicit_dsh_home,
            env_dsh_home,
            current_exe,
            env_home,
            env_local_appdata,
            env_pi_agent_dir,
            env_path,
            DetectOptions::default(),
            exists,
        )
    }

    /// Full pure detection including `CODEX_HOME` / `CLAUDE_CONFIG_DIR` and
    /// the macOS merged probe path, all injected through parameters/closures.
    #[allow(clippy::too_many_arguments)]
    pub fn detect_with_options(
        hub_url: impl Into<String>,
        db_path: &Path,
        explicit_dsh_home: Option<PathBuf>,
        env_dsh_home: Option<OsString>,
        current_exe: Option<PathBuf>,
        env_home: Option<OsString>,
        env_local_appdata: Option<OsString>,
        env_pi_agent_dir: Option<OsString>,
        env_path: Option<OsString>,
        options: DetectOptions,
        exists: &dyn Fn(&Path) -> bool,
    ) -> (Self, bool) {
        let home_dir = Self::resolve_home(env_home);
        let local_appdata = Self::resolve_local_appdata(env_local_appdata, &home_dir);
        let pi_agent_dir = Self::resolve_pi_agent_dir(None, env_pi_agent_dir, &home_dir);
        let codex_home = Self::resolve_codex_home(
            options.explicit_codex_home,
            options.env_codex_home,
            &home_dir,
        );
        let (claude_config_dir, claude_config_dir_custom) = Self::resolve_claude_config_dir(
            options.explicit_claude_config_dir,
            options.env_claude_config_dir,
            &home_dir,
        );
        let clis = Self::probe_clis(
            env_path,
            &options.preferred_probe_dirs,
            &options.fallback_probe_dirs,
            exists,
        );
        // Probe the well-known `D:\dsh_home` location only when neither an
        // explicit value nor the `DSH_HOME` variable decides the result, so
        // callers that pin the directory never touch that host path.
        let d_drive_exists = cfg!(windows)
            && explicit_dsh_home.is_none()
            && env_dsh_home.as_ref().is_none_or(|value| value.is_empty())
            && exists(Path::new(r"D:\dsh_home"));
        let dsh_home =
            Self::resolve_dsh_home(explicit_dsh_home, env_dsh_home, d_drive_exists, &home_dir);
        let (cli_path, cli_exists) = Self::resolve_cli_path(current_exe, &local_appdata, exists);
        let prefs_path = Self::prefs_path_for(db_path);
        let env = Self {
            home_dir,
            local_appdata,
            dsh_home,
            cli_path,
            hub_url: hub_url.into(),
            prefs_path,
            dsh_cli_path: None,
            pi_agent_dir,
            pi_cli_path: clis.pi,
            codex_home,
            claude_config_dir,
            claude_config_dir_custom,
            codex_cli_path: clis.codex,
            claude_cli_path: clis.claude,
            node_path: clis.node,
        };
        (env, cli_exists)
    }

    /// Resolve the DSH home directory from the four precedence levels.
    pub fn resolve_dsh_home(
        explicit: Option<PathBuf>,
        env_var: Option<OsString>,
        d_drive_exists: bool,
        home_dir: &Path,
    ) -> Option<PathBuf> {
        if let Some(explicit) = explicit {
            return Some(explicit);
        }
        if let Some(value) = env_var.filter(|value| !value.is_empty()) {
            return Some(PathBuf::from(value));
        }
        if d_drive_exists {
            return Some(PathBuf::from(r"D:\dsh_home"));
        }
        Some(home_dir.join(".dsh"))
    }

    /// Resolve the `agent-hub` binary path and whether one of the candidates exists.
    pub fn resolve_cli_path(
        current_exe: Option<PathBuf>,
        local_appdata: &Path,
        exists: &dyn Fn(&Path) -> bool,
    ) -> (PathBuf, bool) {
        let exe_name = cli_file_name();
        let mut candidates = Vec::with_capacity(2);
        if let Some(current_exe) = current_exe {
            let parent = current_exe.parent().unwrap_or_else(|| Path::new(""));
            candidates.push(parent.join(&exe_name));
        }
        candidates.push(
            local_appdata
                .join("Programs")
                .join("agent-hub")
                .join(&exe_name),
        );
        for candidate in &candidates {
            if exists(candidate) {
                return (candidate.clone(), true);
            }
        }
        let fallback = candidates
            .pop()
            .expect("resolve_cli_path always has at least one candidate");
        (fallback, false)
    }

    /// Resolve the user home directory from the `USERPROFILE` / `HOME` value.
    pub fn resolve_home(env_home: Option<OsString>) -> PathBuf {
        env_home
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// Resolve `LOCALAPPDATA`, falling back to `<home>/AppData/Local`.
    pub fn resolve_local_appdata(env_local_appdata: Option<OsString>, home_dir: &Path) -> PathBuf {
        env_local_appdata
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir.join("AppData").join("Local"))
    }

    /// Preferences file stored next to the Hub database.
    pub fn prefs_path_for(db_path: &Path) -> PathBuf {
        db_path.with_file_name("harness-prefs.json")
    }

    /// Default Pi Agent directory below the user home (`~/.pi/agent`).
    pub fn default_pi_agent_dir(home_dir: &Path) -> PathBuf {
        home_dir.join(".pi").join("agent")
    }

    /// Default Codex home below the user home (`~/.codex`).
    pub fn default_codex_home(home_dir: &Path) -> PathBuf {
        home_dir.join(".codex")
    }

    /// Default Claude config directory below the user home (`~/.claude`).
    pub fn default_claude_config_dir(home_dir: &Path) -> PathBuf {
        home_dir.join(".claude")
    }

    /// Pure Codex home resolution: explicit override, then `CODEX_HOME`, then
    /// `<home>/.codex`.
    pub fn resolve_codex_home(
        explicit: Option<PathBuf>,
        env_var: Option<OsString>,
        home_dir: &Path,
    ) -> PathBuf {
        if let Some(explicit) = explicit {
            return explicit;
        }
        if let Some(value) = env_var.filter(|value| !value.is_empty()) {
            return PathBuf::from(value);
        }
        Self::default_codex_home(home_dir)
    }

    /// Pure Claude config directory resolution: explicit override, then
    /// `CLAUDE_CONFIG_DIR`, then `<home>/.claude`. The boolean reports whether
    /// an override or non-empty environment variable selected the directory,
    /// which also switches the config file to `<dir>/.claude.json`.
    pub fn resolve_claude_config_dir(
        explicit: Option<PathBuf>,
        env_var: Option<OsString>,
        home_dir: &Path,
    ) -> (PathBuf, bool) {
        if let Some(explicit) = explicit {
            return (explicit, true);
        }
        if let Some(value) = env_var.filter(|value| !value.is_empty()) {
            return (PathBuf::from(value), true);
        }
        (Self::default_claude_config_dir(home_dir), false)
    }

    /// Pure resolution of the Pi Agent directory: explicit override (prefs or
    /// request), then `PI_CODING_AGENT_DIR`, then `<home>/.pi/agent`.
    pub fn resolve_pi_agent_dir(
        explicit: Option<PathBuf>,
        env_var: Option<OsString>,
        home_dir: &Path,
    ) -> PathBuf {
        if let Some(explicit) = explicit {
            return explicit;
        }
        if let Some(value) = env_var.filter(|value| !value.is_empty()) {
            return PathBuf::from(value);
        }
        Self::default_pi_agent_dir(home_dir)
    }

    /// Locate the `pi` CLI by scanning the `PATH` entries for the
    /// platform-appropriate executable names. Only existence is checked.
    pub fn resolve_pi_cli_path(
        env_path: Option<OsString>,
        exists: &dyn Fn(&Path) -> bool,
    ) -> Option<PathBuf> {
        Self::resolve_cli_in(&split_path_entries(env_path), CliTool::Pi, exists)
    }

    /// Find one tool in an ordered directory list, trying every platform
    /// executable name per directory. Only the injected `exists` closure is
    /// consulted, so tests never touch the host filesystem.
    pub fn resolve_cli_in(
        dirs: &[PathBuf],
        tool: CliTool,
        exists: &dyn Fn(&Path) -> bool,
    ) -> Option<PathBuf> {
        for directory in dirs {
            if directory.as_os_str().is_empty() {
                continue;
            }
            for name in tool.file_names() {
                let candidate = directory.join(name);
                if exists(&candidate) {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// Pure probe of `node`, `codex`, `claude` and `pi` across the preferred
    /// directories, the injected process `PATH`, then the fallback
    /// directories.
    pub fn probe_clis(
        env_path: Option<OsString>,
        preferred_dirs: &[PathBuf],
        fallback_dirs: &[PathBuf],
        exists: &dyn Fn(&Path) -> bool,
    ) -> DetectedClis {
        let probe = ProbePath {
            preferred: preferred_dirs.to_vec(),
            fallback: fallback_dirs.to_vec(),
        };
        let dirs = probe.ordered(env_path);
        DetectedClis {
            node: Self::resolve_cli_in(&dirs, CliTool::Node, exists),
            codex: Self::resolve_cli_in(&dirs, CliTool::Codex, exists),
            claude: Self::resolve_cli_in(&dirs, CliTool::Claude, exists),
            pi: Self::resolve_cli_in(&dirs, CliTool::Pi, exists),
        }
    }

    /// Pure macOS probe-path construction: the merged login-shell `PATH`
    /// entries are preferred ahead of the process `PATH`; well-known tool
    /// directories (`/opt/homebrew/bin`, `/usr/local/bin`, `~/.volta/bin`,
    /// `~/.local/bin` and every `~/.nvm/versions/node/*/bin` reported by
    /// `list_dir`) follow it as fallbacks.
    pub fn macos_probe_path(
        login_shell_path: Option<OsString>,
        home_dir: &Path,
        list_dir: &dyn Fn(&Path) -> Vec<PathBuf>,
    ) -> ProbePath {
        let preferred = split_path_entries(login_shell_path);
        let mut fallback = vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            home_dir.join(".volta").join("bin"),
            home_dir.join(".local").join("bin"),
        ];
        let nvm_root = home_dir.join(".nvm").join("versions").join("node");
        let mut versions = list_dir(&nvm_root);
        versions.sort();
        for version in versions {
            fallback.push(version.join("bin"));
        }
        ProbePath {
            preferred: dedupe_paths(preferred),
            fallback: dedupe_paths(fallback),
        }
    }

    /// `--smoke` isolated environment rooted under `<data_dir>/smoke-harness/`.
    /// No directories are created.
    pub fn for_smoke(data_dir: &Path, db_path: &Path, hub_url: impl Into<String>) -> Self {
        let root = data_dir.join("smoke-harness");
        let home_dir = root.join("home");
        let local_appdata = home_dir.join("AppData").join("Local");
        let pi_agent_dir = Self::default_pi_agent_dir(&home_dir);
        let codex_home = Self::default_codex_home(&home_dir);
        let claude_config_dir = Self::default_claude_config_dir(&home_dir);
        let cli_path = local_appdata
            .join("Programs")
            .join("agent-hub")
            .join(cli_file_name());
        Self {
            home_dir,
            local_appdata,
            dsh_home: Some(root.join("dsh-home")),
            cli_path,
            hub_url: hub_url.into(),
            prefs_path: Self::prefs_path_for(db_path),
            dsh_cli_path: None,
            pi_agent_dir,
            pi_cli_path: None,
            codex_home,
            claude_config_dir,
            claude_config_dir_custom: false,
            codex_cli_path: None,
            claude_cli_path: None,
            node_path: None,
        }
    }

    /// Production resolution: reads real process environment variables and the
    /// filesystem. Only the server may call this when handling a request;
    /// tests must never call it.
    pub fn detect_production(
        hub_url: impl Into<String>,
        db_path: &Path,
        explicit_dsh_home: Option<PathBuf>,
    ) -> (Self, bool) {
        let env_home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
        #[cfg(target_os = "macos")]
        let env_local_appdata = std::env::var_os("LOCALAPPDATA").or_else(|| {
            env_home.as_ref().map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .into_os_string()
            })
        });
        #[cfg(not(target_os = "macos"))]
        let env_local_appdata = std::env::var_os("LOCALAPPDATA");
        let env_dsh_home = std::env::var_os("DSH_HOME");
        let env_pi_agent_dir = std::env::var_os("PI_CODING_AGENT_DIR");
        let env_codex_home = std::env::var_os("CODEX_HOME");
        let env_claude_config_dir = std::env::var_os("CLAUDE_CONFIG_DIR");
        let env_path = std::env::var_os("PATH");
        let current_exe = std::env::current_exe().ok();
        #[cfg(target_os = "macos")]
        let probe_path = {
            let home_for_dirs = Self::resolve_home(env_home.clone());
            let list_dir = |dir: &Path| -> Vec<PathBuf> {
                let Ok(entries) = std::fs::read_dir(dir) else {
                    return Vec::new();
                };
                entries
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .filter(|path| path.is_dir())
                    .collect()
            };
            Self::macos_probe_path(cached_login_shell_path(), &home_for_dirs, &list_dir)
        };
        #[cfg(not(target_os = "macos"))]
        let probe_path = ProbePath::default();
        let options = DetectOptions {
            explicit_codex_home: None,
            env_codex_home,
            explicit_claude_config_dir: None,
            env_claude_config_dir,
            preferred_probe_dirs: probe_path.preferred,
            fallback_probe_dirs: probe_path.fallback,
        };
        let (mut env, cli_exists) = Self::detect_with_options(
            hub_url,
            db_path,
            explicit_dsh_home,
            env_dsh_home,
            current_exe,
            env_home,
            env_local_appdata,
            env_pi_agent_dir,
            env_path,
            options,
            &|path| path.exists(),
        );
        env.dsh_cli_path = probe_dsh_cli_path();
        (env, cli_exists)
    }

    /// Effective DSH home for this request: explicit override, else the
    /// environment default.
    pub fn effective_dsh_home(&self, override_: Option<&Path>) -> Option<PathBuf> {
        override_
            .map(Path::to_path_buf)
            .or_else(|| self.dsh_home.clone())
    }
}

fn cli_file_name() -> String {
    format!("agent-hub{}", std::env::consts::EXE_SUFFIX)
}

fn split_path_entries(env_path: Option<OsString>) -> Vec<PathBuf> {
    let Some(env_path) = env_path.filter(|value| !value.is_empty()) else {
        return Vec::new();
    };
    std::env::split_paths(&env_path)
        .filter(|directory| !directory.as_os_str().is_empty())
        .collect()
}

fn dedupe_paths(iter: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for directory in iter {
        if directory.as_os_str().is_empty() || dirs.contains(&directory) {
            continue;
        }
        dirs.push(directory);
    }
    dirs
}

#[cfg(target_os = "macos")]
fn cached_login_shell_path() -> Option<OsString> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Option<OsString>> = OnceLock::new();
    CACHE.get_or_init(probe_login_shell_path).clone()
}

#[cfg(target_os = "macos")]
fn probe_login_shell_path() -> Option<OsString> {
    use std::process::{Command, Stdio};
    const START: &str = "__AGENT_HUB_LOGIN_PATH__";
    const END: &str = "__AGENT_HUB_LOGIN_PATH_END__";
    let shell = std::env::var_os("SHELL")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/bin/zsh".into());
    let output = Command::new(shell)
        .args(["-ilc", &format!("printf '{START}%s{END}' \"$PATH\"")])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let start = text.find(START)? + START.len();
    let end = text[start..].find(END)? + start;
    let path = text[start..end].trim();
    if path.is_empty() {
        None
    } else {
        Some(OsString::from(path))
    }
}

/// InstallLocation of the official DSH Desktop entry (`DisplayName` equal to
/// `DeepSeek Harness`) parsed from `reg.exe query ... /s` output. Public so the
/// pure parser can be covered without touching the host registry.
pub fn parse_dsh_install_location(output: &str) -> Option<String> {
    parse_reg_uninstall_entries(output)
        .into_iter()
        .find(|entry| entry.is_dsh)
        .and_then(|entry| entry.install_location)
}

struct RegUninstallEntry {
    key: String,
    install_location: Option<String>,
    is_dsh: bool,
}

fn parse_reg_uninstall_entries(output: &str) -> Vec<RegUninstallEntry> {
    let mut entries: Vec<RegUninstallEntry> = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            if line.starts_with("HKEY_") {
                entries.push(RegUninstallEntry {
                    key: line.trim().to_owned(),
                    install_location: None,
                    is_dsh: false,
                });
            }
            continue;
        }
        let Some(current) = entries.last_mut() else {
            continue;
        };
        let (name, rest) = split_reg_token(line.trim_start());
        let (kind, data) = split_reg_token(rest.trim_start());
        if !kind.eq_ignore_ascii_case("REG_SZ") {
            continue;
        }
        let data = data.trim();
        if name.eq_ignore_ascii_case("DisplayName") {
            current.is_dsh = data.eq_ignore_ascii_case("DeepSeek Harness");
        } else if name.eq_ignore_ascii_case("InstallLocation") {
            current.install_location = Some(strip_reg_quotes(data));
        }
    }
    entries
}

fn parse_reg_value_data(output: &str, value_name: &str) -> Option<String> {
    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        if !line.starts_with(' ') && !line.starts_with('\t') {
            continue;
        }
        let (name, rest) = split_reg_token(line.trim_start());
        let (kind, data) = split_reg_token(rest.trim_start());
        if name.eq_ignore_ascii_case(value_name) && kind.eq_ignore_ascii_case("REG_SZ") {
            return Some(strip_reg_quotes(data.trim()));
        }
    }
    None
}

fn split_reg_token(input: &str) -> (&str, &str) {
    match input.find(char::is_whitespace) {
        Some(index) => (&input[..index], &input[index..]),
        None => (input, ""),
    }
}

fn strip_reg_quotes(value: &str) -> String {
    let trimmed = value.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(trimmed)
        .to_owned()
}

fn decode_reg_output(bytes: &[u8]) -> String {
    // Some Windows builds emit UTF-16LE when redirected; detect it by NUL bytes
    // at odd offsets, otherwise treat the output as UTF-8 (current reg.exe).
    if bytes.len() >= 4 && bytes.len() % 2 == 0 {
        let pairs = bytes.len() / 2;
        let odd_zeroes = bytes.chunks_exact(2).filter(|pair| pair[1] == 0).count();
        if odd_zeroes * 2 >= pairs {
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            return String::from_utf16_lossy(&units)
                .trim_start_matches('\u{feff}')
                .to_owned();
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(windows)]
fn probe_dsh_cli_path() -> Option<PathBuf> {
    const UNINSTALL_ROOTS: [&str; 3] = [
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ];
    for root in UNINSTALL_ROOTS {
        let output = windows_reg_query(&[
            "query",
            root,
            "/s",
            "/f",
            "DeepSeek Harness",
            "/d",
            "/t",
            "REG_SZ",
        ]);
        let Some(output) = output else { continue };
        let entries = parse_reg_uninstall_entries(&decode_reg_output(&output));
        for entry in entries.into_iter().filter(|entry| entry.is_dsh) {
            let location = entry.install_location.or_else(|| {
                let key_output =
                    windows_reg_query(&["query", &entry.key, "/v", "InstallLocation"])?;
                let text = decode_reg_output(&key_output);
                parse_reg_value_data(&text, "InstallLocation")
            });
            let Some(location) = location else { continue };
            let candidate = PathBuf::from(location)
                .join("resources")
                .join("runtime")
                .join("cli")
                .join("bin")
                .join("dsh.cmd");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(windows)]
fn windows_reg_query(args: &[&str]) -> Option<Vec<u8>> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("reg.exe")
        .args(args)
        .stdin(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

#[cfg(target_os = "macos")]
fn probe_dsh_cli_path() -> Option<PathBuf> {
    let mut candidates = vec![PathBuf::from(
        "/Applications/DeepSeek Harness.app/Contents/Resources/runtime/cli/bin/dsh",
    )];
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        candidates.push(
            PathBuf::from(home)
                .join("Applications")
                .join("DeepSeek Harness.app")
                .join("Contents")
                .join("Resources")
                .join("runtime")
                .join("cli")
                .join("bin")
                .join("dsh"),
        );
    }
    candidates.into_iter().find(|path| path.is_file())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn probe_dsh_cli_path() -> Option<PathBuf> {
    None
}
