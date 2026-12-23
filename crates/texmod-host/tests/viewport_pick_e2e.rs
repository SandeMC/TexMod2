//! Viewport picker: freeze the harness frame and resolve clicks to the textures
//! drawn at those pixels (two overlapping quads + clear background).
//!
//!   cargo build --manifest-path tools\d3d9test\Cargo.toml --target i686-pc-windows-msvc --release
//!   cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release
//!   (repeat both with --target x86_64-pc-windows-msvc for 64-bit)
//!   cargo test -p texmod-host --test viewport_pick_e2e -- --nocapture

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use texmod_core::hash::{texmod_checksum, texmod_hash_len};
use texmod_core::texture::d3dformat_bits_per_pixel;

fn candidate(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn run_case(triple: &str, exe: &Path, proxy: &Path) -> bool {
    let dir = candidate(&format!("../../target/pick-e2e/{triple}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let game = dir.join("d3d9test.exe");
    std::fs::copy(exe, &game).unwrap();
    std::fs::copy(proxy, dir.join("d3d9.dll")).unwrap();

    let hash_a = texmod_checksum(&vec![
        0x11u8;
        texmod_hash_len(d3dformat_bits_per_pixel(21), 64, 64)
    ]);
    let hash_b = texmod_checksum(&vec![
        0x22u8;
        texmod_hash_len(d3dformat_bits_per_pixel(21), 128, 64)
    ]);

    let out_path = dir.join("out.txt");
    let out_file = std::fs::File::create(&out_path).unwrap();
    let state = dir.join("state");
    let log = state.join("texmod2_proxy.log");
    let _ = std::fs::remove_file(&log);
    let mut child = Command::new(&game)
        .current_dir(&dir)
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::null())
        .env("TEXMOD2_TEST_FRAMES", "60")
        .env("TEXMOD2_QUADS", "1")
        .env("TEXMOD2_OSD", "1")
        .env("TEXMOD2_PICK_AT", "120,120;380,300;250,250;900,700")
        .env("TEXMOD2_PORTABLE_DEBUG", "1")
        .env("TEXMOD2_DATA_DIR", &state)
        .spawn()
        .expect("spawn harness");
    let start = Instant::now();
    let exited = loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => break Some(status),
            None if start.elapsed() > Duration::from_secs(30) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let out = std::fs::read_to_string(&out_path).unwrap_or_default();
    let log_text = std::fs::read_to_string(&log).unwrap_or_default();
    eprintln!("[{triple}] harness output:\n{out}\n[{triple}] proxy log:\n{log_text}");
    let ok = matches!(exited, Some(s) if s.success())
        && out.contains(&format!("pick 120,120 -> 0x{hash_a:08X}"))
        && out.contains(&format!("pick 380,300 -> 0x{hash_b:08X}"))
        && out.contains(&format!("pick 250,250 -> 0x{hash_b:08X}"))
        && out.contains("pick 900,700 -> 0x00000000")
        && out.contains("pick -1,-1 -> 0x00000000")
        && out.contains("pick: state=2")
        && log_text.contains("pick: ready");
    ok
}

#[test]
fn viewport_picking_resolves_quads_in_both_bitnesses() {
    let mut ran = 0usize;
    for triple in ["i686-pc-windows-msvc", "x86_64-pc-windows-msvc"] {
        let exe = candidate(&format!(
            "../../tools/d3d9test/target/{triple}/release/d3d9test.exe"
        ));
        let proxy = candidate(&format!("../../target/{triple}/release/texmod_dx9.dll"));
        if !exe.exists() || !proxy.exists() {
            eprintln!("[{triple}] harness/proxy not built; skipping");
            continue;
        }
        ran += 1;
        assert!(
            run_case(triple, &exe, &proxy),
            "[{triple}] viewport picking did not resolve the harness quads"
        );
    }
    if ran == 0 {
        eprintln!("no harness/proxy build found; skipping viewport_pick_e2e");
    }
}
