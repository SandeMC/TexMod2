//! End-to-end IPC check: the synthetic D3D9 host loads our proxy as `d3d9.dll`,
//! which must connect to the host pipe and appear as a connected game.
//!
//! Runs for every architecture whose harness/proxy has been built. Skips when
//! none is built, or when the pipe name is already taken (e.g. the GUI is
//! running).
//!
//!   cargo build --manifest-path tools\d3d9test\Cargo.toml --target i686-pc-windows-msvc --release
//!   cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release
//!   (repeat both with --target x86_64-pc-windows-msvc for 64-bit)
//!   cargo test -p texmod-host --test ipc_e2e -- --nocapture

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use texmod_host::{Server, PIPE_NAME};

const TRIPLES: [&str; 2] = ["i686-pc-windows-msvc", "x86_64-pc-windows-msvc"];

fn candidate(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

#[test]
fn proxy_connects_over_ipc() {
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
        // Make sure the proxy is the DLL the harness loads.
        let _ = std::fs::copy(&proxy, exe.with_file_name("d3d9.dll"));

        let mut child = std::process::Command::new(&exe)
            .spawn()
            .expect("spawn harness");

        let start = Instant::now();
        let mut connected = false;
        while start.elapsed() < Duration::from_secs(8) {
            if !server.games().is_empty() {
                connected = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            connected,
            "[{triple}] the proxy loaded into the harness but never connected over the IPC pipe"
        );
    }
}
