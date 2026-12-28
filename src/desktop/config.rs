use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const DEFAULT_PORT: u16 = 7788;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopConfig {
    pub data_dir: PathBuf,
    pub port: u16,
    pub db_path: PathBuf,
    pub worktree_root: PathBuf,
    pub webview2_dir: PathBuf,
    pub log_path: PathBuf,
    pub start_hidden: bool,
    pub smoke: bool,
}

#[derive(Debug, Default)]
struct DesktopOptions {
    port: Option<u16>,
    db: Option<PathBuf>,
    worktree_root: Option<PathBuf>,
    start_hidden: bool,
    smoke: bool,
}

impl DesktopConfig {
    pub fn parse_from_env() -> Result<Self, String> {
        Self::parse_args(env::args_os().skip(1))
    }

    pub fn parse_args<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        Self::parse_args_in_dir(args, &default_data_dir())
    }

    pub fn parse_args_in_dir<I, S>(args: I, data_dir: &Path) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let options = parse_options(args)?;
        Ok(Self::from_options(options, data_dir))
    }

    fn from_options(options: DesktopOptions, data_dir: &Path) -> Self {
        let data_dir = data_dir.to_path_buf();
        Self {
            db_path: options.db.unwrap_or_else(|| data_dir.join("agent-hub.db")),
            worktree_root: options
                .worktree_root
                .unwrap_or_else(|| data_dir.join("worktrees")),
            webview2_dir: data_dir.join("webview2"),
            log_path: data_dir.join("desktop.log"),
            data_dir,
            port: options.port.unwrap_or(DEFAULT_PORT),
            start_hidden: options.start_hidden,
            smoke: options.smoke,
        }
    }

    /// Create every directory needed before logging, opening SQLite, starting
    /// Git worktrees, or creating the WebView2 user-data environment.
    pub fn ensure_directories(&self) -> io::Result<()> {
        for directory in [&self.data_dir, &self.worktree_root, &self.webview2_dir] {
            fs::create_dir_all(directory)?;
        }
        for file in [&self.db_path, &self.log_path] {
            if let Some(parent) = file.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
        }
        Ok(())
    }
}

/// Resolve the default persistent directory without touching the filesystem.
pub fn default_data_dir_from(
    local_appdata: Option<&OsStr>,
    user_profile: Option<&OsStr>,
) -> PathBuf {
    if let Some(local) = local_appdata.filter(|value| !value.is_empty()) {
        PathBuf::from(local).join("agent-hub")
    } else if let Some(profile) = user_profile.filter(|value| !value.is_empty()) {
        PathBuf::from(profile)
            .join("AppData")
            .join("Local")
            .join("agent-hub")
    } else {
        PathBuf::from("agent-hub")
    }
}

pub fn default_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let local = env::var_os("LOCALAPPDATA");
        let profile = env::var_os("USERPROFILE");
        default_data_dir_from(local.as_deref(), profile.as_deref())
    }
    #[cfg(target_os = "macos")]
    {
        env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("agent-hub")
            })
            .unwrap_or_else(|| PathBuf::from("agent-hub"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
            PathBuf::from(xdg).join("agent-hub")
        } else if let Some(home) = env::var_os("HOME").filter(|value| !value.is_empty()) {
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("agent-hub")
        } else {
            PathBuf::from("agent-hub")
        }
    }
}

fn parse_options<I, S>(args: I) -> Result<DesktopOptions, String>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let mut options = DesktopOptions::default();
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index]
            .to_str()
            .ok_or_else(|| "command-line options must be valid Unicode".to_owned())?;
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (arg, None),
        };
        match flag {
            "--port" => {
                let value = option_value("--port", inline, &args, &mut index)?;
                let text = value
                    .to_str()
                    .ok_or_else(|| "--port must be valid Unicode".to_owned())?;
                let port = text
                    .parse::<u16>()
                    .ok()
                    .filter(|port| *port > 0)
                    .ok_or_else(|| {
                        format!("--port must be an integer from 1 to 65535, got {text:?}")
                    })?;
                options.port = Some(port);
            }
            "--db" => {
                options.db = Some(PathBuf::from(option_value(
                    "--db", inline, &args, &mut index,
                )?));
            }
            "--worktree-root" => {
                options.worktree_root = Some(PathBuf::from(option_value(
                    "--worktree-root",
                    inline,
                    &args,
                    &mut index,
                )?));
            }
            "--start-hidden" => {
                reject_inline_value("--start-hidden", inline)?;
                options.start_hidden = true;
            }
            "--smoke" => {
                reject_inline_value("--smoke", inline)?;
                options.smoke = true;
            }
            other => {
                return Err(format!(
                    "unknown argument {other:?}; expected --port, --db, --worktree-root, --start-hidden, or --smoke"
                ));
            }
        }
        index += 1;
    }
    Ok(options)
}

fn option_value(
    flag: &str,
    inline: Option<&str>,
    args: &[OsString],
    index: &mut usize,
) -> Result<OsString, String> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(format!("{flag} requires a non-empty value"));
        }
        return Ok(OsString::from(value));
    }
    *index += 1;
    match args.get(*index) {
        Some(value) if !value.is_empty() => Ok(value.clone()),
        _ => Err(format!("{flag} requires a value")),
    }
}

fn reject_inline_value(flag: &str, inline: Option<&str>) -> Result<(), String> {
    match inline {
        Some(_) => Err(format!("{flag} does not take a value")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::path::Path;

    use super::{DEFAULT_PORT, DesktopConfig, default_data_dir_from};

    #[test]
    fn defaults_include_every_persistent_path_under_the_data_directory() {
        let root = Path::new(r"D:\Data\agent-hub");
        let config = DesktopConfig::parse_args_in_dir(Vec::<&str>::new(), root).unwrap();
        assert_eq!(config.port, DEFAULT_PORT);
        assert_eq!(config.data_dir, root);
        assert_eq!(config.db_path, root.join("agent-hub.db"));
        assert_eq!(config.worktree_root, root.join("worktrees"));
        assert_eq!(config.webview2_dir, root.join("webview2"));
        assert_eq!(config.log_path, root.join("desktop.log"));
        assert!(!config.start_hidden);
        assert!(!config.smoke);
    }

    #[test]
    fn parses_flags_and_overrides_and_supports_equals_syntax() {
        let root = Path::new(r"D:\Data\agent-hub");
        let config = DesktopConfig::parse_args_in_dir(
            [
                "--port=7799",
                "--db",
                r"D:\Staging\hub.db",
                r"--worktree-root=D:\Staging\worktrees",
                "--start-hidden",
                "--smoke",
            ],
            root,
        )
        .unwrap();
        assert_eq!(config.port, 7799);
        assert_eq!(config.db_path, Path::new(r"D:\Staging\hub.db"));
        assert_eq!(config.worktree_root, Path::new(r"D:\Staging\worktrees"));
        assert_eq!(config.webview2_dir, root.join("webview2"));
        assert_eq!(config.log_path, root.join("desktop.log"));
        assert!(config.start_hidden);
        assert!(config.smoke);
    }

    #[test]
    fn rejects_unknown_flags_bad_ports_missing_values_and_boolean_values() {
        let root = Path::new(r"D:\Data\agent-hub");
        for args in [
            vec!["--wat"],
            vec!["--port"],
            vec!["--port", "0"],
            vec!["--port", "65536"],
            vec!["--port", "abc"],
            vec!["--smoke=true"],
            vec!["--db="],
            vec!["positional"],
        ] {
            assert!(
                DesktopConfig::parse_args_in_dir(args.clone(), root).is_err(),
                "args should fail: {args:?}"
            );
        }
    }

    #[test]
    fn local_appdata_wins_over_the_profile_fallback() {
        let local = default_data_dir_from(
            Some(OsStr::new(r"D:\Local")),
            Some(OsStr::new(r"D:\Profile")),
        );
        assert_eq!(local, Path::new(r"D:\Local\agent-hub"));
        let profile = default_data_dir_from(None, Some(OsStr::new(r"D:\Profile")));
        assert_eq!(profile, Path::new(r"D:\Profile\AppData\Local\agent-hub"));
        assert_eq!(
            default_data_dir_from(Some(OsStr::new("")), None),
            Path::new("agent-hub")
        );
    }

    #[test]
    fn ensure_directories_creates_explicit_db_and_worktree_locations() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("data");
        let custom_db = temp.path().join("elsewhere").join("custom.db");
        let custom_wt = temp.path().join("worktrees-custom");
        let config = DesktopConfig::parse_args_in_dir(
            [
                OsStr::new("--db"),
                custom_db.as_os_str(),
                OsStr::new("--worktree-root"),
                custom_wt.as_os_str(),
            ],
            &root,
        )
        .unwrap();
        config.ensure_directories().unwrap();
        assert!(root.join("webview2").is_dir());
        assert!(custom_db.parent().unwrap().is_dir());
        assert!(custom_wt.is_dir());
        assert!(fs::metadata(&config.log_path).is_err());
    }
}
