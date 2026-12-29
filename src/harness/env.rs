//! Pure environment resolution for harness probing and assembly.
//!
//! Every filesystem question is injected through closures so tests never touch
//! the host's real Agent Hub / harness configuration.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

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

    /// Pure resolution from injected inputs (no filesystem access except through `exists`).
    ///
    /// Resolution order for `dsh_home`: explicit value, `DSH_HOME` value,
    /// `D:\dsh_home` when `exists` reports it, then `<home>/.dsh`.
    /// Resolution order for the CLI binary: `<dir of current_exe>/agent-hub[.exe]`,
    /// then `<local_appdata>/Programs/agent-hub/agent-hub[.exe]`.
    ///
    /// Resolution order for `pi_agent_dir`: `PI_CODING_AGENT_DIR` value, then
    /// `<home>/.pi/agent`. The `pi_agent_dir` preference is layered on top by
    /// the server request resolution. The `pi` CLI is looked up on `PATH`.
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
        let home_dir = Self::resolve_home(env_home);
        let local_appdata = Self::resolve_local_appdata(env_local_appdata, &home_dir);
        let pi_agent_dir = Self::resolve_pi_agent_dir(None, env_pi_agent_dir, &home_dir);
        let pi_cli_path = Self::resolve_pi_cli_path(env_path, exists);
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
            pi_cli_path,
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
        let env_path = env_path.filter(|value| !value.is_empty())?;
        for directory in std::env::split_paths(&env_path) {
            if directory.as_os_str().is_empty() {
                continue;
            }
            for name in pi_cli_file_names() {
                let candidate = directory.join(name);
                if exists(&candidate) {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// `--smoke` isolated environment rooted under `<data_dir>/smoke-harness/`.
    /// No directories are created.
    pub fn for_smoke(data_dir: &Path, db_path: &Path, hub_url: impl Into<String>) -> Self {
        let root = data_dir.join("smoke-harness");
        let home_dir = root.join("home");
        let local_appdata = home_dir.join("AppData").join("Local");
        let pi_agent_dir = Self::default_pi_agent_dir(&home_dir);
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
        let env_path = std::env::var_os("PATH");
        let current_exe = std::env::current_exe().ok();
        let (mut env, cli_exists) = Self::detect(
            hub_url,
            db_path,
            explicit_dsh_home,
            env_dsh_home,
            current_exe,
            env_home,
            env_local_appdata,
            env_pi_agent_dir,
            env_path,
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

/// Candidate executable names for the `pi` CLI, in lookup order.
fn pi_cli_file_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["pi.cmd", "pi.exe", "pi.bat", "pi"]
    }
    #[cfg(not(windows))]
    {
        &["pi"]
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
