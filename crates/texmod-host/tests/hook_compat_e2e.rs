//! Entry-point/delivery compatibility harness tests (no games required).
//!
//! Covers the run that produced `texmod2_proxy.log`'s
//! "Direct3DCreate9 prologue not relocatable":
//!
//! * injected non-Ex-only caller (`Direct3DCreate9`),
//! * injected Ex-only caller (`Direct3DCreate9Ex`),
//! * a game folder with a **local** `d3d9.dll` wrapper, which is the module the
//!   game actually imports (hooking System32 alone would miss it).
//!
//! Every case runs for each architecture whose harness/proxy has been built
//! (32-bit and 64-bit), so the x64 detour path is exercised too.
//!
//! The harness starts in a clean temp folder, so the system d3d9 is used unless a
//! wrapper is deliberately staged. The proxy's log is written to a separate data
//! dir, so the game folder is also checked for "injection writes no files".
//!
//! Build the pieces first:
//!
//! ```text
//! cargo build --manifest-path tools\d3d9test\Cargo.toml --target i686-pc-windows-msvc --release
//! cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release
//! cargo build --manifest-path tools\d3d9test\Cargo.toml --target x86_64-pc-windows-msvc --release
//! cargo build -p texmod-dx9 --target x86_64-pc-windows-msvc --release
//! cargo test -p texmod-host --test hook_compat_e2e -- --nocapture
//! ```

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const TRIPLES: [&str; 2] = ["i686-pc-windows-msvc", "x86_64-pc-windows-msvc"];

fn candidate(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn harness(triple: &str) -> PathBuf {
    candidate(&format!(
        "../../tools/d3d9test/target/{triple}/release/d3d9test.exe"
    ))
}

fn wrapper(triple: &str) -> PathBuf {
    candidate(&format!(
        "../../tools/d3d9test/target/{triple}/release/d3d9wrapper.dll"
    ))
}

fn proxy(triple: &str) -> PathBuf {
    candidate(&format!("../../target/{triple}/release/texmod_dx9.dll"))
}

fn staging(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("texmod2-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Architecture triples whose harness and proxy are both built.
fn built_archs() -> Vec<&'static str> {
    TRIPLES
        .into_iter()
        .filter(|t| harness(t).exists() && proxy(t).exists())
        .collect()
}

/// Run the staged harness with the proxy injected and return `(ok, proxy log)`.
/// `None` means the environment refused to start the staged copy (antivirus).
fn run(name: &str, triple: &str, with_wrapper: bool, call_ex: bool) -> Option<(bool, String)> {
    let exe = harness(triple);
    let proxy = proxy(triple);
    assert!(exe.exists(), "harness not built: {}", exe.display());
    assert!(proxy.exists(), "proxy not built: {}", proxy.display());
    if with_wrapper {
        assert!(
            wrapper(triple).exists(),
            "wrapper not built: {}",
            wrapper(triple).display()
        );
    }

    let dir = staging(name);
    let game = dir.join("game.exe");
    std::fs::copy(&exe, &game).unwrap();
    if with_wrapper {
        std::fs::copy(wrapper(triple), dir.join("d3d9.dll")).unwrap();
    }
    let data = dir.join("data");

    let mut cmd = Command::new(&game);
    cmd.current_dir(&dir)
        .env("TEXMOD2_INJECTED", "1")
        .env("TEXMOD2_PROXY", &proxy)
        .env("TEXMOD2_DATA_DIR", &data)
        .env("TEXMOD2_TEST_FRAMES", "20")
        .env("TEXMOD2_NO_OSD", "1");
    if call_ex {
        cmd.env("TEXMOD2_CALL_EX", "1")
            .env("TEXMOD2_EX_CREATE_DEVICE", "1");
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.raw_os_error() == Some(225) => {
            eprintln!("[{name}] antivirus refused the staged proxy pattern ({e}); skipping");
            return None;
        }
        Err(e) => panic!("spawn harness: {e}"),
    };
    let start = Instant::now();
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(s) => break s,
            None => {
                if start.elapsed() > Duration::from_secs(60) {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("[{name}] harness did not exit within 60s");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    };
    let log = std::fs::read_to_string(data.join("texmod2_proxy.log")).unwrap_or_default();
    eprintln!("[{name}] exit={status:?}\n{log}");

    // Injection must not write anything into the game folder (the wrapper test
    // legitimately contains its staged d3d9.dll, of course).
    assert!(
        !dir.join("texmod2_proxy.log").exists(),
        "[{name}] log leaked into the game folder"
    );
    assert!(
        !dir.join("texmod2.asi").exists(),
        "[{name}] ASI file leaked into the game folder"
    );
    Some((status.success(), log))
}

#[test]
fn injected_non_ex_only_game_is_hooked() {
    let archs = built_archs();
    if archs.is_empty() {
        eprintln!("harness/proxy not built; skipping");
        return;
    }
    for triple in archs {
        let Some((ok, log)) = run(&format!("nonex-{triple}"), triple, false, false) else {
            continue;
        };
        assert!(ok, "[{triple}] harness failed");
        assert!(
            log.contains("hooked Direct3DCreate9 "),
            "[{triple}] non-Ex entry point was not hooked:\n{log}"
        );
        assert!(
            log.contains("create-device-req"),
            "[{triple}] no CreateDevice hook fired (the game called an unhooked non-Ex entry point):\n{log}"
        );
    }
}

#[test]
fn injected_ex_only_game_is_hooked() {
    let archs = built_archs();
    if archs.is_empty() {
        eprintln!("harness/proxy not built; skipping");
        return;
    }
    for triple in archs {
        let Some((ok, log)) = run(&format!("exonly-{triple}"), triple, false, true) else {
            continue;
        };
        assert!(ok, "[{triple}] harness failed");
        assert!(
            log.contains("hooked Direct3DCreate9Ex "),
            "[{triple}] Ex entry point was not hooked:\n{log}"
        );
        assert!(
            log.contains("create-device-ex-req"),
            "[{triple}] no CreateDeviceEx hook fired:\n{log}"
        );
    }
}

#[test]
fn local_d3d9_wrapper_is_the_hooked_module() {
    let archs = built_archs();
    if archs.is_empty() {
        eprintln!("harness/proxy not built; skipping");
        return;
    }
    for triple in archs {
        if !wrapper(triple).exists() {
            eprintln!("[{triple}] wrapper not built; skipping");
            continue;
        }
        let Some((ok, log)) = run(&format!("locald3d9-{triple}"), triple, true, false) else {
            continue;
        };
        assert!(ok, "[{triple}] harness failed");
        assert!(
            log.contains("(local)"),
            "[{triple}] the local d3d9.dll wrapper was not selected as the hook source:\n{log}"
        );
        assert!(
            log.contains("hooked Direct3DCreate9 "),
            "[{triple}] the local wrapper's non-Ex entry point was not hooked:\n{log}"
        );
        assert!(
            log.contains("create-device-req"),
            "[{triple}] the device created through the local wrapper was not hooked:\n{log}"
        );
    }
}
