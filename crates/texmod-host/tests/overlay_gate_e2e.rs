//! The host "Enable overlay" switch must be a true master switch: while it is
//! off the overlay must not be injected *at all* (no ImGui init) and its hotkey
//! must do nothing. With it on (or locally forced), the overlay initialises.
//!
//! Runs for every architecture whose harness/proxy has been built.
//!
//!   cargo build --manifest-path tools\d3d9test\Cargo.toml --target i686-pc-windows-msvc --release
//!   cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release
//!   (repeat both with --target x86_64-pc-windows-msvc for 64-bit)
//!   cargo test -p texmod-host --test overlay_gate_e2e -- --nocapture

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use texmod_core::protocol::ServerMessage;
use texmod_host::{Server, PIPE_NAME};

const TRIPLES: [&str; 2] = ["i686-pc-windows-msvc", "x86_64-pc-windows-msvc"];

fn candidate(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn run(exe: &Path, no_osd: bool, forced: bool, state: &Path) -> bool {
    let mut cmd = std::process::Command::new(exe);
    cmd.env("TEXMOD2_TEST_FRAMES", "60");
    cmd.env("TEXMOD2_DATA_DIR", state);
    if no_osd {
        cmd.env("TEXMOD2_NO_OSD", "1");
    }
    if forced {
        cmd.env("TEXMOD2_OSD", "1");
    }
    let mut child = cmd.spawn().expect("spawn harness");
    let start = Instant::now();
    loop {
        match child.try_wait().expect("try_wait") {
            Some(s) => return s.success(),
            None => {
                if start.elapsed() > Duration::from_secs(40) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn flags(replace_overlay: bool) -> ServerMessage {
    ServerMessage::SetFlags {
        filter_drawn: false,
        opacity: 100,
        replace_overlay,
        rev: 0,
    }
}

#[test]
fn overlay_only_injected_when_enabled() {
    let archs: Vec<&str> = TRIPLES
        .into_iter()
        .filter(|t| {
            candidate(&format!(
                "../../tools/d3d9test/target/{t}/release/d3d9test.exe"
            ))
            .exists()
                && candidate(&format!("../../target/{t}/release/texmod_dx9.dll")).exists()
        })
        .collect();
    if archs.is_empty() {
        eprintln!("harness/proxy not built; skipping");
        return;
    }

    let server = match Server::start(PIPE_NAME) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("pipe {PIPE_NAME} unavailable ({e}); skipping (is the GUI running?)");
            return;
        }
    };

    for triple in archs {
        let exe = candidate(&format!(
            "../../tools/d3d9test/target/{triple}/release/d3d9test.exe"
        ));
        let proxy = candidate(&format!("../../target/{triple}/release/texmod_dx9.dll"));
        let dir = exe.parent().unwrap().to_path_buf();
        let state = dir.join("state");
        let log = state.join("texmod2_proxy.log");
        let _ = std::fs::remove_file(dir.join("texmod2.asi"));
        std::fs::copy(&proxy, dir.join("d3d9.dll")).unwrap();

        // Off: no injection, hotkey ignored.
        server.set_greeting(vec![flags(false)]);
        let _ = std::fs::remove_file(&log);
        assert!(
            run(&exe, true, false, &state),
            "[{triple}] disabled-overlay run crashed"
        );
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            !text.contains("imgui: overlay initialized"),
            "[{triple}] overlay was injected while disabled"
        );
        assert!(
            !text.contains("overlay hotkey -> shown"),
            "[{triple}] hotkey opened the overlay while disabled"
        );

        // On (forced locally so it renders without needing a key press): injected.
        server.set_greeting(vec![flags(true)]);
        let _ = std::fs::remove_file(&log);
        assert!(
            run(&exe, false, true, &state),
            "[{triple}] enabled-overlay run crashed"
        );
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            text.contains("imgui: overlay initialized"),
            "[{triple}] overlay was not injected while enabled"
        );
    }
}
