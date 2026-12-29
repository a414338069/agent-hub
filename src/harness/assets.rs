//! Embedded skills and bridge plugin assets.
//!
//! Four bridge packages are embedded here. The DSH bridge runtime ships 17 files (including
//! `lib/usage.js`); the Pi Agent bridge runtime ships 10 files (`index.js`, `worker.mjs`,
//! `package.json`, `README.md` and six `lib/*.js` modules); the Codex CLI bridge runtime ships
//! 9 files (`worker.mjs`, `package.json`, `README.md` and six `lib/*.js` modules); and the
//! Claude Code bridge runtime ships 9 files (`worker.mjs`, `package.json`, `README.md` and six
//! `lib/*.js` modules). Their `test/` and `test-kit/` trees are development-only and must never
//! be embedded or released.

use std::borrow::Cow;
use std::io::ErrorKind;
use std::path::PathBuf;

use rust_embed::EmbeddedFile;

use crate::harness::adapters::HarnessError;
use crate::harness::model::SeatRole;

#[derive(rust_embed::Embed)]
#[folder = "skills/"]
pub struct EmbeddedSkills;

#[derive(rust_embed::Embed)]
#[folder = "dsh-hub-bridge/"]
#[exclude = "test/*"]
#[exclude = "test-kit/*"]
pub struct EmbeddedBridge;

#[derive(rust_embed::Embed)]
#[folder = "pi-hub-bridge/"]
#[exclude = "test/*"]
#[exclude = "test-kit/*"]
pub struct EmbeddedPiBridge;

#[derive(rust_embed::Embed)]
#[folder = "codex-hub-bridge/"]
#[exclude = "test/*"]
#[exclude = "test-kit/*"]
pub struct EmbeddedCodexBridge;

#[derive(rust_embed::Embed)]
#[folder = "claude-hub-bridge/"]
#[exclude = "test/*"]
#[exclude = "test-kit/*"]
pub struct EmbeddedClaudeBridge;

pub const BRIDGE_RUNTIME_FILE_COUNT: usize = 17;
pub const BRIDGE_DIR_NAME: &str = "dsh-hub-bridge";
pub const PI_BRIDGE_RUNTIME_FILE_COUNT: usize = 10;
pub const PI_BRIDGE_DIR_NAME: &str = "pi-hub-bridge";
pub const CODEX_BRIDGE_RUNTIME_FILE_COUNT: usize = 9;
pub const CODEX_BRIDGE_DIR_NAME: &str = "codex-hub-bridge";
pub const CLAUDE_BRIDGE_RUNTIME_FILE_COUNT: usize = 9;
pub const CLAUDE_BRIDGE_DIR_NAME: &str = "claude-hub-bridge";

const BRIDGE_PATCH_FILE: &str = "cordis.patch.yml";

/// UTF-8 text of the embedded `SKILL.md` for the given seat.
pub fn skill_source(role: SeatRole) -> Result<&'static str, HarnessError> {
    let path = format!("{}/SKILL.md", role.skill());
    let file = EmbeddedSkills::get(&path).ok_or_else(|| HarnessError::Io {
        path: PathBuf::from(&path),
        source: std::io::Error::new(ErrorKind::NotFound, "embedded skill asset is missing"),
    })?;
    bytes_to_static_str(file, &path)
}

/// All embedded bridge runtime files as `(forward-slash relative path, bytes)`,
/// sorted by path.
#[allow(clippy::type_complexity)]
pub fn bridge_files() -> Result<Vec<(String, Cow<'static, [u8]>)>, HarnessError> {
    let mut names: Vec<String> = EmbeddedBridge::iter().map(Cow::into_owned).collect();
    names.sort();
    let mut files = Vec::with_capacity(names.len());
    for name in names {
        if name.starts_with("test/") || name.starts_with("test-kit/") {
            continue;
        }
        let file = EmbeddedBridge::get(&name).ok_or_else(|| HarnessError::Io {
            path: PathBuf::from(&name),
            source: std::io::Error::new(ErrorKind::NotFound, "embedded bridge asset is missing"),
        })?;
        files.push((name, file.data));
    }
    Ok(files)
}

/// All embedded `pi-hub-bridge` runtime files as `(forward-slash relative path, bytes)`,
/// sorted by path. `test/` and `test-kit/` are never returned.
#[allow(clippy::type_complexity)]
pub fn pi_bridge_files() -> Result<Vec<(String, Cow<'static, [u8]>)>, HarnessError> {
    let mut names: Vec<String> = EmbeddedPiBridge::iter().map(Cow::into_owned).collect();
    names.sort();
    let mut files = Vec::with_capacity(names.len());
    for name in names {
        if name.starts_with("test/") || name.starts_with("test-kit/") {
            continue;
        }
        let file = EmbeddedPiBridge::get(&name).ok_or_else(|| HarnessError::Io {
            path: PathBuf::from(&name),
            source: std::io::Error::new(
                ErrorKind::NotFound,
                "embedded pi-hub-bridge asset is missing",
            ),
        })?;
        files.push((name, file.data));
    }
    Ok(files)
}

/// All embedded `codex-hub-bridge` runtime files as `(forward-slash relative path, bytes)`,
/// sorted by path. `test/` and `test-kit/` are never returned.
#[allow(clippy::type_complexity)]
pub fn codex_bridge_files() -> Result<Vec<(String, Cow<'static, [u8]>)>, HarnessError> {
    let mut names: Vec<String> = EmbeddedCodexBridge::iter().map(Cow::into_owned).collect();
    names.sort();
    let mut files = Vec::with_capacity(names.len());
    for name in names {
        if name.starts_with("test/") || name.starts_with("test-kit/") {
            continue;
        }
        let file = EmbeddedCodexBridge::get(&name).ok_or_else(|| HarnessError::Io {
            path: PathBuf::from(&name),
            source: std::io::Error::new(
                ErrorKind::NotFound,
                "embedded codex-hub-bridge asset is missing",
            ),
        })?;
        files.push((name, file.data));
    }
    Ok(files)
}

/// All embedded `claude-hub-bridge` runtime files as `(forward-slash relative path, bytes)`,
/// sorted by path. `test/` and `test-kit/` are never returned.
#[allow(clippy::type_complexity)]
pub fn claude_bridge_files() -> Result<Vec<(String, Cow<'static, [u8]>)>, HarnessError> {
    let mut names: Vec<String> = EmbeddedClaudeBridge::iter().map(Cow::into_owned).collect();
    names.sort();
    let mut files = Vec::with_capacity(names.len());
    for name in names {
        if name.starts_with("test/") || name.starts_with("test-kit/") {
            continue;
        }
        let file = EmbeddedClaudeBridge::get(&name).ok_or_else(|| HarnessError::Io {
            path: PathBuf::from(&name),
            source: std::io::Error::new(
                ErrorKind::NotFound,
                "embedded claude-hub-bridge asset is missing",
            ),
        })?;
        files.push((name, file.data));
    }
    Ok(files)
}

/// Embedded `cordis.patch.yml` with the `baseUrl:` value replaced by `hub_url`.
/// Every other byte is preserved.
pub fn render_bridge_patch(hub_url: &str) -> Result<String, HarnessError> {
    let file = EmbeddedBridge::get(BRIDGE_PATCH_FILE).ok_or_else(|| HarnessError::Io {
        path: PathBuf::from(BRIDGE_PATCH_FILE),
        source: std::io::Error::new(ErrorKind::NotFound, "embedded bridge patch is missing"),
    })?;
    let text = bytes_to_string(file, BRIDGE_PATCH_FILE)?;
    let mut output = String::with_capacity(text.len() + hub_url.len());
    let mut replaced = false;
    for line in text.split_inclusive('\n') {
        let (content, ending) = split_line_ending(line);
        let trimmed = content.trim_start();
        if let Some(prefix) = content.strip_suffix(trimmed)
            && trimmed.starts_with("baseUrl:")
        {
            output.push_str(prefix);
            output.push_str("baseUrl: ");
            output.push_str(hub_url);
            output.push_str(ending);
            replaced = true;
            continue;
        }
        output.push_str(line);
    }
    if !replaced {
        return Err(HarnessError::InvalidConfig {
            path: PathBuf::from(BRIDGE_PATCH_FILE),
            detail: "embedded cordis.patch.yml has no baseUrl line".to_owned(),
        });
    }
    Ok(output)
}

fn split_line_ending(line: &str) -> (&str, &str) {
    if let Some(content) = line.strip_suffix("\r\n") {
        (content, "\r\n")
    } else if let Some(content) = line.strip_suffix('\n') {
        (content, "\n")
    } else {
        (line, "")
    }
}

fn bytes_to_string(file: EmbeddedFile, path: &str) -> Result<String, HarnessError> {
    match file.data {
        Cow::Borrowed(bytes) => std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|error| HarnessError::InvalidConfig {
                path: PathBuf::from(path),
                detail: format!("embedded asset is not valid UTF-8: {error}"),
            }),
        Cow::Owned(bytes) => {
            String::from_utf8(bytes).map_err(|error| HarnessError::InvalidConfig {
                path: PathBuf::from(path),
                detail: format!("embedded asset is not valid UTF-8: {error}"),
            })
        }
    }
}

fn bytes_to_static_str(file: EmbeddedFile, path: &str) -> Result<&'static str, HarnessError> {
    match file.data {
        Cow::Borrowed(bytes) => {
            std::str::from_utf8(bytes).map_err(|error| HarnessError::InvalidConfig {
                path: PathBuf::from(path),
                detail: format!("embedded asset is not valid UTF-8: {error}"),
            })
        }
        Cow::Owned(bytes) => {
            let owned = String::from_utf8(bytes).map_err(|error| HarnessError::InvalidConfig {
                path: PathBuf::from(path),
                detail: format!("embedded asset is not valid UTF-8: {error}"),
            })?;
            Ok(Box::leak(owned.into_boxed_str()))
        }
    }
}
