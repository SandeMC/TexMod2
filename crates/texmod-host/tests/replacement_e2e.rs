//! Reproduces the NFSU2 "car texture replacement" path without the game, in
//! **both** delivery modes, and fails if either crashes/hangs:
//!
//! * drop-in: our DLL staged as `d3d9.dll` (the game imports d3d9 by name).
//! * injected/hook: no local `d3d9.dll`; the harness loads our DLL by path and
//!   calls `TexMod2InstallInjected`, exactly like ASI/injection delivery.
//!
//! The synthetic host creates a 2048x2048 DXT5 texture (like a car texture) and
//! fills it; we push a matching replacement DDS over IPC so the proxy runs the
//! real `D3DXCreateTextureFromFileInMemory` + `SetTexture` substitution.
//!
//!   cargo build --manifest-path tools\d3d9test\Cargo.toml --target i686-pc-windows-msvc --release
//!   cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release
//!   (repeat both with --target x86_64-pc-windows-msvc for 64-bit)
//!   cargo test -p texmod-host --test replacement_e2e -- --nocapture

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use texmod_core::hash::{texmod_checksum, texmod_hash_len};
use texmod_core::protocol::{Replacement, ServerMessage};
use texmod_core::texture::{d3dformat_bits_per_pixel, wrap_dds, DdsFormat};
use texmod_host::{Server, PIPE_NAME};

fn candidate(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

/// Run the harness in one delivery mode; `true` if it exited 0 in time.
fn run_case(mode: &str, exe: &Path, proxy: &Path) -> bool {
    let dir = exe.parent().unwrap();
    let d3d9 = dir.join("d3d9.dll");
    let asi = dir.join("texmod2.asi");
    let _ = std::fs::remove_file(&d3d9);
    let _ = std::fs::remove_file(&asi);

    let mut cmd = Command::new(exe);
    cmd.env("TEXMOD2_BIG_DXT5", "1")
        .env("TEXMOD2_TEST_FRAMES", "80");
    if mode.starts_with("dropin") {
        std::fs::copy(proxy, &d3d9).unwrap();
    } else {
        std::fs::copy(proxy, &asi).unwrap();
        cmd.env("TEXMOD2_INJECTED", "1").env("TEXMOD2_PROXY", &asi);
    }

    let mut child = cmd.spawn().expect("spawn harness");
    let start = Instant::now();
    loop {
        match child.try_wait().expect("try_wait") {
            Some(s) => {
                let ok = s.success();
                eprintln!("[{mode}] exit={s:?}");
                return ok;
            }
            None => {
                if start.elapsed() > Duration::from_secs(40) {
                    let _ = child.kill();
                    let _ = child.wait();
                    eprintln!("[{mode}] did not exit within 40s");
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

const TRIPLES: [&str; 2] = ["i686-pc-windows-msvc", "x86_64-pc-windows-msvc"];

#[test]
fn big_dxt5_replacement_both_deliveries() {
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

    // The harness fills the big DXT5 level-0 surface with 0x5A; the proxy hashes
    // `bpp*w*h/8` bytes of it.
    let size = texmod_hash_len(d3dformat_bits_per_pixel(0x3554_5844), 2048, 2048);
    let hash = texmod_checksum(&vec![0x5A; size]);
    let dds = wrap_dds(2048, 2048, DdsFormat::Bc3, 1, &vec![0x5A; size]);
    eprintln!(
        "replacement hash=0x{hash:08X} size={size} dds={} bytes",
        dds.len()
    );

    let server = match Server::start(PIPE_NAME) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("pipe {PIPE_NAME} unavailable ({e}); skipping (is the GUI running?)");
            return;
        }
    };
    server.set_greeting(vec![ServerMessage::SetReplacements {
        replacements: vec![Replacement {
            hash,
            name: "big.dds".into(),
            dds,
        }],
    }]);

    for triple in archs {
        let exe = candidate(&format!(
            "../../tools/d3d9test/target/{triple}/release/d3d9test.exe"
        ));
        let proxy = candidate(&format!("../../target/{triple}/release/texmod_dx9.dll"));
        let dropin = run_case(&format!("dropin-{triple}"), &exe, &proxy);
        let injected = run_case(&format!("injected-{triple}"), &exe, &proxy);
        assert!(
            dropin,
            "[{triple}] drop-in delivery crashed in the replacement path"
        );
        assert!(
            injected,
            "[{triple}] injected/hook delivery crashed in the replacement path"
        );
    }
}
