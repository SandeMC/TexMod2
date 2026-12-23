//! Embeds version metadata and a manifest into `texmod-inject.exe`.
//!
//! The helper is a deliberate remote-thread injector, so Windows Defender's ML
//! model occasionally flags an unsigned, metadata-free build as
//! `Trojan:Win32/Bearfoos.A!ml` (a false positive on a plain LoadLibrary
//! injector). A normal version resource + `asInvoker` manifest is what any
//! shipped Windows tool has, and it keeps the build looking like the signed
//! software it is meant to resemble. Builds without an `rc.exe` (a plain
//! `cargo build` on a machine without the Windows SDK) still work: the resource
//! is skipped with a warning.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=texmod-inject.rc");
    println!("cargo:rerun-if-changed=texmod-inject.manifest");
    // `rc.exe` is host tooling; the target os check keeps the crate buildable
    // for a non-Windows "cargo check".
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe not found; texmod-inject is built without version metadata");
        return;
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let res = out.join("texmod-inject.res");
    let status = Command::new(&rc)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .arg("/nologo")
        .arg(format!("/fo{}", res.display()))
        .arg("texmod-inject.rc")
        .status();
    match status {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg={}", res.display()),
        _ => {
            println!("cargo:warning=rc.exe failed; texmod-inject is built without version metadata")
        }
    }
}

fn find_rc() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("TEXMOD2_RC").map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
    }
    // A Developer Command Prompt / VS environment already points at the SDK.
    if let Some(dir) = std::env::var_os("WindowsSdkDir") {
        let dir = PathBuf::from(dir);
        let ver = std::env::var("WindowsSDKVersion").unwrap_or_default();
        let p = dir.join("bin").join(&ver).join("x86").join("rc.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(folder) = sdk_install_folder() {
        let bin = folder.join("bin");
        if let Some(p) = newest_rc_under(&bin) {
            return Some(p);
        }
    }
    for env in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(pf) = std::env::var_os(env) {
            let p = PathBuf::from(pf)
                .join("Windows Kits")
                .join("10")
                .join("bin");
            if let Some(p) = newest_rc_under(&p) {
                return Some(p);
            }
        }
    }
    None
}

/// Highest-versioned `bin\<version>\x86\rc.exe` in a Windows SDK layout.
fn newest_rc_under(bin: &Path) -> Option<PathBuf> {
    let mut versions: Vec<PathBuf> = std::fs::read_dir(bin)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions
        .into_iter()
        .rev()
        .map(|v| v.join("x86").join("rc.exe"))
        .find(|p| p.is_file())
}

/// `InstallationFolder` of the Windows 10/11 SDK, via `reg.exe` (no dependency).
fn sdk_install_folder() -> Option<PathBuf> {
    let out = Command::new("reg")
        .args([
            "query",
            r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Microsoft SDKs\Windows\v10.0",
            "/v",
            "InstallationFolder",
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains("InstallationFolder"))?;
    let value = line.split("REG_SZ").nth(1)?.trim();
    let path = PathBuf::from(value);
    path.is_dir().then_some(path)
}
