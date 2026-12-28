//! Current-user login autostart integration for the desktop launcher.
//!
//! Uses HKCU Run key on Windows and `~/Library/LaunchAgents/com.agenthub.desktop.plist`
//! on macOS.

use std::path::{Path, PathBuf};

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const VALUE_NAME: &str = "AgentHubDesktop";
const START_HIDDEN_ARG: &str = "--start-hidden";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartCommand {
    pub executable: PathBuf,
    pub args: Vec<String>,
}

impl AutostartCommand {
    pub fn starts_hidden(&self) -> bool {
        self.args.iter().any(|arg| arg == START_HIDDEN_ARG)
    }
}

pub fn format_command(executable: &Path) -> String {
    format!("\"{}\" {START_HIDDEN_ARG}", executable.display())
}

pub fn parse_command(raw: &str) -> Option<AutostartCommand> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (executable, remainder) = if let Some(rest) = trimmed.strip_prefix('"') {
        let closing = rest.find('"')?;
        (&rest[..closing], &rest[closing + 1..])
    } else {
        let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
        (&trimmed[..end], &trimmed[end..])
    };
    if executable.is_empty() {
        return None;
    }
    Some(AutostartCommand {
        executable: PathBuf::from(executable),
        args: remainder.split_whitespace().map(str::to_owned).collect(),
    })
}

/// Return whether a stored Run command launches this executable hidden.
/// Pure helper used by `is_enabled` and by unit tests without registry access.
pub fn is_enabled_for(raw: &str, executable: &Path) -> bool {
    let Some(command) = parse_command(raw) else {
        return false;
    };
    command.starts_hidden()
        && command
            .executable
            .to_string_lossy()
            .eq_ignore_ascii_case(&executable.to_string_lossy())
}

#[cfg(windows)]
pub fn is_enabled() -> bool {
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    read_command().is_some_and(|raw| is_enabled_for(&raw, &executable))
}

#[cfg(windows)]
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };

    let key = wide(RUN_KEY);
    let value = wide(VALUE_NAME);
    let status = if enabled {
        let executable = std::env::current_exe()
            .map_err(|error| format!("cannot resolve the desktop executable: {error}"))?;
        let command = wide(&format_command(&executable));
        let bytes = (command.len() * size_of::<u16>()) as u32;
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                REG_SZ,
                command.as_ptr().cast::<c_void>(),
                bytes,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) }
    };
    if status == ERROR_SUCCESS || (!enabled && status == ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(format!(
            "cannot update HKCU Run value {VALUE_NAME}: {}",
            std::io::Error::from_raw_os_error(status as i32)
        ))
    }
}

#[cfg(windows)]
fn read_command() -> Option<String> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};

    let key = wide(RUN_KEY);
    let value = wide(VALUE_NAME);
    let mut bytes: u32 = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS || bytes == 0 {
        return None;
    }
    let mut buffer = vec![0u16; (bytes as usize).div_ceil(2) + 1];
    let mut bytes = (buffer.len() * size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast::<c_void>(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let mut units = ((bytes as usize) / 2).min(buffer.len());
    while units > 0 && buffer[units - 1] == 0 {
        units -= 1;
    }
    String::from_utf16(&buffer[..units]).ok()
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(any(target_os = "macos", test))]
pub fn render_launch_agent_plist(executable: &Path) -> String {
    let exe = xml_escape(&executable.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.agenthub.desktop</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>{START_HIDDEN_ARG}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#
    )
}

#[cfg(target_os = "macos")]
fn launch_agent_plist_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty())?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("LaunchAgents")
            .join("com.agenthub.desktop.plist"),
    )
}

#[cfg(target_os = "macos")]
pub fn is_enabled() -> bool {
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    let Some(path) = launch_agent_plist_path() else {
        return false;
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return false;
    };
    let escaped_exe = xml_escape(&executable.to_string_lossy());
    content.contains(&format!("<string>{escaped_exe}</string>"))
        && content.contains(&format!("<string>{START_HIDDEN_ARG}</string>"))
}

#[cfg(target_os = "macos")]
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let path = launch_agent_plist_path()
        .ok_or_else(|| "HOME is not set; cannot locate ~/Library/LaunchAgents".to_owned())?;
    if enabled {
        let executable = std::env::current_exe()
            .map_err(|error| format!("cannot resolve the desktop executable: {error}"))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                format!("cannot create {}: {error}", parent.display())
            })?;
        }
        std::fs::write(&path, render_launch_agent_plist(&executable))
            .map_err(|error| format!("cannot write {}: {error}", path.display()))
    } else {
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn is_enabled() -> bool {
    false
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn set_enabled(_enabled: bool) -> Result<(), String> {
    Err("autostart is not yet implemented on this platform".to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{format_command, is_enabled_for, parse_command};

    #[test]
    fn formats_and_parses_a_quoted_executable_with_start_hidden() {
        let executable = Path::new(r"C:\Program Files\Agent Hub\agent-hub-desktop.exe");
        let raw = format_command(executable);
        assert_eq!(
            raw,
            r#""C:\Program Files\Agent Hub\agent-hub-desktop.exe" --start-hidden"#
        );
        let parsed = parse_command(&raw).expect("valid command");
        assert_eq!(parsed.executable, executable);
        assert_eq!(parsed.args, ["--start-hidden"]);
        assert!(parsed.starts_hidden());
    }

    #[test]
    fn parses_unquoted_paths_and_rejects_empty_or_unclosed_commands() {
        let parsed = parse_command(r"C:\Tools\agent-hub-desktop.exe --start-hidden --smoke")
            .expect("unquoted command");
        assert_eq!(
            parsed.executable,
            Path::new(r"C:\Tools\agent-hub-desktop.exe")
        );
        assert_eq!(parsed.args, ["--start-hidden", "--smoke"]);
        assert!(parse_command("").is_none());
        assert!(parse_command("   ").is_none());
        assert!(parse_command(r#""C:\Tools\agent-hub-desktop.exe --start-hidden"#).is_none());
        assert!(parse_command(r#""""#).is_none());
    }

    #[test]
    fn compares_paths_case_insensitively_and_requires_the_hidden_flag() {
        let executable = Path::new(r"C:\Tools\AgentHub\agent-hub-desktop.exe");
        assert!(is_enabled_for(
            r#""c:\tools\agenthub\agent-hub-desktop.exe" --start-hidden"#,
            executable
        ));
        assert!(!is_enabled_for(
            r#""C:\Tools\AgentHub\agent-hub-desktop.exe""#,
            executable
        ));
        assert!(!is_enabled_for(
            r#""C:\Tools\AgentHub\other.exe" --start-hidden"#,
            executable
        ));
        assert!(!is_enabled_for("not a command", executable));
    }

    #[test]
    fn renders_macos_launch_agent_plist_with_xml_escaping() {
        let plist = super::render_launch_agent_plist(Path::new(
            "/Applications/Agent Hub & Dev/Contents/MacOS/agent-hub-desktop",
        ));
        assert!(plist.contains("<string>com.agenthub.desktop</string>"));
        assert!(plist.contains(
            "<string>/Applications/Agent Hub &amp; Dev/Contents/MacOS/agent-hub-desktop</string>"
        ));
        assert!(plist.contains("<string>--start-hidden</string>"));
        assert!(plist.contains("<true/>"));
    }
}
