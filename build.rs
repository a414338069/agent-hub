//! Desktop-only distribution support: compile the origami honeycomb icon into
//! `agent-hub-desktop.exe` and place the GNU-linked WebView2 loader beside it.
//! The default `agent-hub` build is untouched.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/agent-hub.rc");
    println!("cargo:rerun-if-changed=assets/agent-hub.ico");
    if env::var_os("CARGO_FEATURE_DESKTOP").is_none() {
        return;
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env != "gnu" && target_env != "msvc" {
        return;
    }

    let out_dir = match env::var_os("OUT_DIR") {
        Some(path) => PathBuf::from(path),
        None => {
            println!(
                "cargo:warning=desktop build: OUT_DIR is unavailable; desktop icon and WebView2Loader.dll were not configured"
            );
            return;
        }
    };
    let icon_artifact = if target_env == "gnu" {
        compile_icon_resource(&out_dir)
    } else {
        write_msvc_icon_res(&out_dir)
    };
    // Scope the resource object/file to the desktop binary only. A global
    // rustc-link-arg would leak the icon section into the dependency-free CLI.
    println!(
        "cargo:rustc-link-arg-bin=agent-hub-desktop={}",
        icon_artifact.display()
    );
    // On MSVC, webview2-com-sys statically links WebView2LoaderStatic.lib, so
    // no sidecar WebView2Loader.dll is required next to the executable.
    if target_env != "gnu" {
        return;
    }
    let Some(profile_dir) = profile_dir(&out_dir) else {
        println!(
            "cargo:warning=desktop build: cannot locate the profile directory from OUT_DIR={}; WebView2Loader.dll was not copied",
            out_dir.display()
        );
        return;
    };

    let Some(source) = locate_loader(&out_dir) else {
        println!(
            "cargo:warning=desktop build: x64 WebView2Loader.dll was not found in the build-dependency OUT_DIR or the Cargo registry cache. agent-hub-desktop will require the loader next to the executable; install/build with the desktop feature after the wry dependency is available."
        );
        return;
    };
    let destination = profile_dir.join("WebView2Loader.dll");
    if same_file_size(&source, &destination) {
        println!("cargo:rerun-if-changed={}", source.display());
        return;
    }
    if let Err(error) = fs::copy(&source, &destination) {
        println!(
            "cargo:warning=desktop build: failed to copy {} to {}: {error}",
            source.display(),
            destination.display()
        );
        return;
    }
    println!("cargo:rerun-if-changed={}", source.display());
}

fn write_msvc_icon_res(out_dir: &Path) -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let assets_dir = manifest_dir.join("assets");
    let rc_path = assets_dir.join("agent-hub.rc");
    let ico_path = assets_dir.join("agent-hub.ico");
    for asset in [&rc_path, &ico_path] {
        assert!(
            asset.is_file(),
            "desktop build: required icon resource is missing: {}",
            asset.display()
        );
    }
    let res_path = out_dir.join("agent-hub-icon.res");
    fs::write(&res_path, encode_res_envelope(&rc_path, &assets_dir)).unwrap_or_else(|error| {
        panic!(
            "desktop build: failed to write {}: {error}",
            res_path.display()
        )
    });
    res_path
}

fn compile_icon_resource(out_dir: &Path) -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let assets_dir = manifest_dir.join("assets");
    let rc_path = assets_dir.join("agent-hub.rc");
    let ico_path = assets_dir.join("agent-hub.ico");
    for asset in [&rc_path, &ico_path] {
        assert!(
            asset.is_file(),
            "desktop build: required icon resource is missing: {}",
            asset.display()
        );
    }
    let windres = locate_windres().unwrap_or_else(|| {
        panic!(
            "desktop build: GNU windres was not found in PATH or at D:\\software\\mingw64\\bin\\windres.exe; it is required to compile assets/agent-hub.rc"
        )
    });
    let object = out_dir.join("agent-hub-icon.o");
    // The direct rc -> COFF path is preferred. On some managed Windows
    // toolchains (including this host) windres/gcc live under a directory that
    // inherited Low Mandatory Level. The low-integrity process cannot create
    // its preprocessor temp file or write a Medium-integrity OUT_DIR. If the
    // direct invocation fails, encode the same rc/generated ICO as the
    // standard binary .res envelope and let a copy of the same windres staged
    // inside OUT_DIR convert it to COFF. windres still does the resource
    // object compilation; no second toolchain or checked-in .o is involved.
    let direct = Command::new(&windres)
        .arg("-O")
        .arg("coff")
        .arg(&rc_path)
        .arg("-o")
        .arg(&object)
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "desktop build: failed to run {}: {error}",
                windres.display()
            )
        });
    if direct.status.success() && object.is_file() {
        return object;
    }

    let res_path = out_dir.join("agent-hub-icon.res");
    fs::write(&res_path, encode_res_envelope(&rc_path, &assets_dir)).unwrap_or_else(|error| {
        panic!(
            "desktop build: failed to write {}: {error}",
            res_path.display()
        )
    });
    let staged_windres = out_dir.join("agent-hub-windres.exe");
    fs::copy(&windres, &staged_windres).unwrap_or_else(|error| {
        panic!(
            "desktop build: failed to stage {} into {}: {error}",
            windres.display(),
            staged_windres.display()
        )
    });
    let fallback = Command::new(&staged_windres)
        .current_dir(out_dir)
        .arg("-J")
        .arg("res")
        .arg("-O")
        .arg("coff")
        .arg("-i")
        .arg("agent-hub-icon.res")
        .arg("-o")
        .arg("agent-hub-icon.o")
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "desktop build: failed to run staged {}: {error}",
                staged_windres.display()
            )
        });
    assert!(
        fallback.status.success(),
        "desktop build: windres failed for both rc and res inputs.\nDirect: {}\nFallback: {}",
        String::from_utf8_lossy(&direct.stderr),
        String::from_utf8_lossy(&fallback.stderr)
    );
    assert!(
        object.is_file(),
        "desktop build: windres did not produce {}",
        object.display()
    );
    object
}

/// Minimal RC support for the icons-only resource script. `ICON` entries are
/// lowered to RT_ICON images plus an RT_GROUP_ICON directory and encoded in
/// the standard 32-bit `.res` envelope accepted by `windres -J res`.
fn encode_res_envelope(rc_path: &Path, assets_dir: &Path) -> Vec<u8> {
    let script = fs::read_to_string(rc_path).unwrap_or_else(|error| {
        panic!("desktop build: cannot read {}: {error}", rc_path.display())
    });
    let mut output = Vec::new();
    push_u32(&mut output, 0);
    push_u32(&mut output, 32);
    push_res_header(&mut output, 0, 0, 0, false);
    let mut resources = 0usize;
    for line in script.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let id = fields
            .next()
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or_else(|| panic!("desktop build: unsupported RC resource id in {line:?}"));
        let kind = fields
            .next()
            .unwrap_or_else(|| panic!("desktop build: incomplete RC line {line:?}"));
        let target = fields
            .next()
            .unwrap_or_else(|| panic!("desktop build: missing RC resource path in {line:?}"));
        assert_eq!(
            fields.next(),
            None,
            "desktop build: unsupported RC line {line:?}"
        );
        assert!(
            kind.eq_ignore_ascii_case("ICON"),
            "desktop build: only ICON resources are supported in {rc_path:?}, got {kind:?}"
        );
        let icon_name = target
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(target);
        let icon = fs::read(assets_dir.join(icon_name)).unwrap_or_else(|error| {
            panic!("desktop build: cannot read icon resource {icon_name:?}: {error}")
        });
        let icon_count = if icon.len() >= 6 && icon[..4] == [0, 0, 1, 0] {
            u16::from_le_bytes([icon[4], icon[5]]) as usize
        } else {
            0
        };
        assert!(
            icon_count > 0,
            "desktop build: {icon_name:?} is not a valid ICO container"
        );
        let mut group = Vec::with_capacity(6 + 14 * icon_count);
        push_u16(&mut group, 0);
        push_u16(&mut group, 1);
        push_u16(&mut group, icon_count as u16);
        for index in 0..icon_count {
            let entry = 6 + index * 16;
            assert!(
                entry + 16 <= icon.len(),
                "desktop build: truncated ICO directory"
            );
            let width = icon[entry];
            let height = icon[entry + 1];
            let colors = icon[entry + 2];
            let reserved = icon[entry + 3];
            let planes = u16::from_le_bytes([icon[entry + 4], icon[entry + 5]]);
            let bits = u16::from_le_bytes([icon[entry + 6], icon[entry + 7]]);
            let size =
                u32::from_le_bytes(icon[entry + 8..entry + 12].try_into().expect("ICO size"));
            let offset =
                u32::from_le_bytes(icon[entry + 12..entry + 16].try_into().expect("ICO offset"))
                    as usize;
            let payload = icon
                .get(offset..offset + size as usize)
                .unwrap_or_else(|| panic!("desktop build: ICO entry {index} is out of bounds"));
            push_res_data(&mut output, 3, index as u16 + 1, payload, 0x1010);
            group.extend_from_slice(&[width, height, colors, reserved]);
            push_u16(&mut group, planes);
            push_u16(&mut group, bits);
            push_u32(&mut group, size);
            push_u16(&mut group, index as u16 + 1);
        }
        push_res_data(&mut output, 14, id, &group, 0x1030);
        resources += 1;
    }
    assert!(
        resources > 0,
        "desktop build: {} contains no supported ICON resources",
        rc_path.display()
    );
    output
}

fn push_res_header(
    output: &mut Vec<u8>,
    resource_type: u16,
    name: u16,
    flags: u16,
    language: bool,
) {
    push_u16(output, 0xffff);
    push_u16(output, resource_type);
    push_u16(output, 0xffff);
    push_u16(output, name);
    push_u32(output, 0);
    push_u16(output, flags);
    push_u16(output, if language { 0x0409 } else { 0 });
    push_u32(output, 0);
    push_u32(output, 0);
}

fn push_res_data(output: &mut Vec<u8>, resource_type: u16, name: u16, payload: &[u8], flags: u16) {
    push_u32(output, payload.len() as u32);
    push_u32(output, 32);
    push_res_header(output, resource_type, name, flags, true);
    output.extend_from_slice(payload);
    while !output.len().is_multiple_of(4) {
        output.push(0);
    }
}

fn push_u16(output: &mut Vec<u8>, value: u16) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(output: &mut Vec<u8>, value: u32) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn locate_windres() -> Option<PathBuf> {
    for candidate in ["windres.exe", "x86_64-w64-mingw32-windres.exe"] {
        let Some(path) = find_on_path(candidate) else {
            continue;
        };
        let found = Command::new(&path)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if found {
            return Some(path);
        }
    }
    let fallback = PathBuf::from(r"D:\software\mingw64\bin\windres.exe");
    fallback.is_file().then_some(fallback)
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

fn locate_loader(out_dir: &Path) -> Option<PathBuf> {
    if let Some(path) = locate_in_profile(out_dir) {
        return Some(path);
    }
    locate_in_cargo_home()
}

fn locate_in_profile(out_dir: &Path) -> Option<PathBuf> {
    let build_dir = build_dir(out_dir)?;
    let mut candidates = Vec::new();
    for entry in fs::read_dir(build_dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with("webview2-com-sys") {
            collect_loaders(&entry.path(), 3, &mut candidates);
        }
    }
    newest(candidates.into_iter())
}

/// Cargo 1.100 nests build-script output as
/// `build/<crate>/<hash>/out`; older Cargo uses `build/<crate>-<hash>/out`.
/// Search either layout below the same profile's `build` directory.
fn collect_loaders(directory: &Path, depth: u8, candidates: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let candidate = path.join("out").join("x64").join("WebView2Loader.dll");
        if candidate.is_file() {
            candidates.push(candidate);
        }
        collect_loaders(&path, depth.saturating_sub(1), candidates);
    }
}

fn build_dir(out_dir: &Path) -> Option<&Path> {
    out_dir
        .ancestors()
        .find(|ancestor| ancestor.file_name() == Some(std::ffi::OsStr::new("build")))
}

fn profile_dir(out_dir: &Path) -> Option<PathBuf> {
    build_dir(out_dir)?.parent().map(Path::to_path_buf)
}

fn locate_in_cargo_home() -> Option<PathBuf> {
    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".cargo")))
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))?;
    let src_dir = cargo_home.join("registry").join("src");
    let mut candidates = Vec::new();
    for index_dir in fs::read_dir(src_dir).ok()? {
        let index_dir = index_dir.ok()?.path();
        let entries = fs::read_dir(index_dir).ok()?;
        for entry in entries.filter_map(Result::ok) {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if name.starts_with("webview2-com-sys-") {
                let path = entry.path().join("x64").join("WebView2Loader.dll");
                if path.is_file() {
                    candidates.push(path);
                }
            }
        }
    }
    newest(candidates.into_iter())
}

fn newest(candidates: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.max_by_key(|path| {
        fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
    })
}

fn same_file_size(source: &Path, destination: &Path) -> bool {
    match (fs::metadata(source), fs::metadata(destination)) {
        (Ok(source), Ok(destination)) => source.len() == destination.len(),
        _ => false,
    }
}
