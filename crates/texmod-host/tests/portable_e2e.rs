//! Portable install: a proxy DLL plus a `.tpf` in the game folder must load and
//! apply replacements with **no desktop host running** (the "send an .asi and a
//! .tpf to someone else" workflow).
//!
//!   cargo build --manifest-path tools\d3d9test\Cargo.toml --target i686-pc-windows-msvc --release
//!   cargo build -p texmod-dx9 --target i686-pc-windows-msvc --release
//!   (repeat both with --target x86_64-pc-windows-msvc for 64-bit)
//!   cargo test -p texmod-host --test portable_e2e -- --nocapture

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use texmod_core::def::DefEntry;
use texmod_core::hash::{texmod_checksum, texmod_hash_len};
use texmod_core::portable::{PortableConfig, PORTABLE_CONFIG_FILE};
use texmod_core::texture::{d3dformat_bits_per_pixel, wrap_dds, DdsFormat};
use texmod_core::tpf;

const TRIPLES: [&str; 2] = ["i686-pc-windows-msvc", "x86_64-pc-windows-msvc"];

fn candidate(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn built_archs() -> Vec<(&'static str, PathBuf, PathBuf)> {
    TRIPLES
        .into_iter()
        .filter_map(|triple| {
            let exe = candidate(&format!(
                "../../tools/d3d9test/target/{triple}/release/d3d9test.exe"
            ));
            let proxy = candidate(&format!("../../target/{triple}/release/texmod_dx9.dll"));
            (exe.exists() && proxy.exists()).then_some((triple, exe, proxy))
        })
        .collect()
}

fn staging_root(triple: &str, case: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "texmod2-portable-e2e-{}-{triple}-{case}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn first_texture_hash() -> u32 {
    let size = texmod_hash_len(d3dformat_bits_per_pixel(21), 64, 64);
    texmod_checksum(&vec![0x11u8; size])
}

fn package_bytes(work: &Path, hash: u32) -> Vec<u8> {
    // The replacement need not share the original's format; BC1 keeps the DDS
    // small and is a path D3DX handles on every driver.
    let dds = wrap_dds(64, 64, DdsFormat::Bc1, 1, &vec![0x22u8; 64 * 64 / 2]);
    let src = work.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let dds_name = format!("0x{hash:08X}.dds");
    std::fs::write(src.join(&dds_name), &dds).unwrap();
    tpf::build_from_def(
        &[DefEntry {
            hash,
            path: dds_name,
        }],
        &src,
        None,
    )
    .unwrap()
}

fn stage_game(root: &Path, exe: &Path, proxy: &Path, marker: bool) -> PathBuf {
    let dir = root.join("game");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(exe, dir.join("d3d9test.exe")).unwrap();
    std::fs::copy(proxy, dir.join("d3d9.dll")).unwrap();
    if marker {
        // Simulate the installer: patch the portable flag inside the proxy
        // itself; no marker file is placed in the game folder.
        texmod_host::delivery::mark_portable(&dir.join("d3d9.dll")).unwrap();
    }
    dir
}

fn game_command(game: &Path, dir: &Path, frames: u32) -> Command {
    let mut cmd = Command::new(game);
    cmd.current_dir(dir)
        .env("TEXMOD2_TEST_FRAMES", frames.to_string())
        .env_remove("TEXMOD2_PORTABLE")
        .env_remove("TEXMOD2_NO_PORTABLE")
        .env_remove("TEXMOD2_PORTABLE_DEBUG")
        .env_remove("TEXMOD2_DEBUG")
        .env_remove("TEXMOD2_HASHLOG")
        .env_remove("TEXMOD2_SURFACEDIR")
        .env_remove("TEXMOD2_CRASHDUMP")
        .env_remove("TEXMOD2_OSD")
        .env_remove("TEXMOD2_NO_OSD");
    cmd
}

fn wait_child(mut child: std::process::Child) -> bool {
    let start = Instant::now();
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => return status.success(),
            None if start.elapsed() > Duration::from_secs(40) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn loaded_packages(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("portable: package "))
        .map(str::to_string)
        .collect()
}

/// Stage a game folder with the proxy, the harness and a package, then run the
/// harness with no host. `marker` chooses the forced path (marker present) or the
/// "no host connected" path (no marker, so the proxy waits before activating).
fn run_case(
    triple: &str,
    exe: &Path,
    proxy: &Path,
    marker: bool,
    frames: u32,
    debug: bool,
    osd: bool,
) -> bool {
    let tag = if marker { "embedded" } else { "no-host" };
    let tag = if debug {
        format!("{tag}-debug")
    } else {
        tag.to_string()
    };
    let root = staging_root(triple, &tag);
    let dir = stage_game(&root, exe, proxy, marker);
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();

    let hash = first_texture_hash();
    std::fs::write(dir.join("portable.tpf"), package_bytes(&root, hash)).unwrap();

    let log = state.join("texmod2_proxy.log");
    let game_log = dir.join("texmod2_proxy.log");
    let mut cmd = game_command(&dir.join("d3d9test.exe"), &dir, frames);
    cmd.env("TEXMOD2_DATA_DIR", &state);
    if osd {
        cmd.env("TEXMOD2_OSD", "1");
    } else {
        cmd.env("TEXMOD2_NO_OSD", "1");
    }
    if debug {
        cmd.env("TEXMOD2_PORTABLE_DEBUG", "1");
    }
    let succeeded = wait_child(cmd.spawn().expect("spawn harness"));
    let log_exists = log.exists();
    let game_log_exists = game_log.exists();
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    eprintln!("[{triple}/{tag}] log:\n{text}");
    let ok = if debug {
        let expected_why = if marker { "embedded" } else { "no host" };
        succeeded
            && log_exists
            && !game_log_exists
            && text.contains(&format!("portable: 1 package(s) loaded ({expected_why})"))
            && text.contains("set_packages files=1 entries=1")
            && text.contains(&format!("repl: applied 0x{hash:08X}"))
            && !text.contains("imgui: overlay initialized")
    } else {
        // Invisible by default: no proxy log anywhere, no dumped textures, no overlay.
        succeeded
            && !log_exists
            && !game_log_exists
            && !dir.join("texmod2_out").exists()
            && !dir.join("texmod2.portable").exists()
            && !text.contains("imgui: overlay initialized")
    };
    eprintln!(
        "[{triple}/{tag}] ok={ok} hash=0x{hash:08X} log_exists={log_exists} game_log_exists={game_log_exists}"
    );
    ok
}

fn run_configured(
    triple: &str,
    case: &str,
    exe: &Path,
    proxy: &Path,
    packages: &[&str],
    config: Option<String>,
    frames: u32,
) -> (bool, String) {
    let root = staging_root(triple, case);
    let dir = stage_game(&root, exe, proxy, true);
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();

    let hash = first_texture_hash();
    let bytes = package_bytes(&root, hash);
    for name in packages {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, &bytes).unwrap();
    }
    if let Some(json) = config {
        std::fs::write(dir.join(PORTABLE_CONFIG_FILE), json).unwrap();
    }

    let mut cmd = game_command(&dir.join("d3d9test.exe"), &dir, frames);
    cmd.env("TEXMOD2_DATA_DIR", &state)
        .env("TEXMOD2_NO_OSD", "1")
        .env("TEXMOD2_PORTABLE_DEBUG", "1");
    let succeeded = wait_child(cmd.spawn().expect("spawn harness"));
    let log = state.join("texmod2_proxy.log");
    let log_exists = log.exists();
    let game_log_exists = dir.join("texmod2_proxy.log").exists();
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    eprintln!(
        "[{triple}/{case}] exit_ok={succeeded} log_exists={log_exists} game_log_exists={game_log_exists}\n{text}"
    );
    let ok = succeeded
        && log_exists
        && !game_log_exists
        && !dir.join("texmod2_out").exists()
        && !dir.join("texmod2.portable").exists();
    (ok, text)
}

#[test]
fn portable_install_loads_packages_without_a_host() {
    let archs = built_archs();
    if archs.is_empty() {
        eprintln!("no harness/proxy build found; skipping portable_e2e");
        return;
    }
    for (triple, exe, proxy) in archs {
        assert!(
            run_case(triple, &exe, &proxy, true, 60, true, false),
            "[{triple}] embedded-flag portable install did not load/apply the package"
        );
        assert!(
            run_case(triple, &exe, &proxy, false, 260, true, false),
            "[{triple}] host-less portable discovery did not load/apply the package"
        );
        // Default (non-debug) portable install must leave no trace and keep the
        // overlay off even when the harness forces TEXMOD2_OSD=1.
        assert!(
            run_case(triple, &exe, &proxy, true, 60, false, true),
            "[{triple}] embedded-flag portable install was not invisible"
        );
        assert!(
            run_case(triple, &exe, &proxy, false, 260, false, false),
            "[{triple}] host-less portable install was not invisible"
        );
    }
}

#[test]
fn portable_config_loads_only_listed_packages() {
    let archs = built_archs();
    if archs.is_empty() {
        eprintln!("no harness/proxy build found; skipping portable_e2e");
        return;
    }
    for (triple, exe, proxy) in archs {
        let config = PortableConfig {
            version: 1,
            auto_discover: false,
            packages: vec!["b.tpf".into()],
        };
        let (ok, text) = run_configured(
            triple,
            "config-subset",
            &exe,
            &proxy,
            &["a.tpf", "b.tpf"],
            Some(config.to_json()),
            60,
        );
        let loaded = loaded_packages(&text);
        assert!(ok, "[{triple}] config-subset run failed\n{text}");
        assert!(
            text.contains("portable: 1 package(s) loaded"),
            "[{triple}] config did not limit the package count\n{text}"
        );
        assert!(
            text.contains("proxy: set_packages files=1 entries=1"),
            "[{triple}] exactly one listed package should be loaded\n{text}"
        );
        assert_eq!(loaded.len(), 1, "[{triple}] loaded {loaded:?}\n{text}");
        assert!(
            loaded[0].ends_with("b.tpf"),
            "[{triple}] loaded wrong package: {loaded:?}\n{text}"
        );
    }
}

#[test]
fn portable_config_auto_discover_appends_glob() {
    let archs = built_archs();
    if archs.is_empty() {
        eprintln!("no harness/proxy build found; skipping portable_e2e");
        return;
    }
    for (triple, exe, proxy) in archs {
        let config = PortableConfig {
            version: 1,
            auto_discover: true,
            packages: vec!["a.tpf".into()],
        };
        let (ok, text) = run_configured(
            triple,
            "config-auto",
            &exe,
            &proxy,
            &["a.tpf", "b.tpf", "texmod2/packages/c.tpf", "packages/d.tpf"],
            Some(config.to_json()),
            60,
        );
        let loaded = loaded_packages(&text);
        assert!(ok, "[{triple}] config-auto run failed\n{text}");
        assert!(
            text.contains("portable: 4 package(s) loaded"),
            "[{triple}] auto_discover did not append the glob packages\n{text}"
        );
        assert!(
            text.contains("proxy: set_packages files=4 entries=1"),
            "[{triple}] expected four package files to load\n{text}"
        );
        assert_eq!(loaded.len(), 4, "[{triple}] loaded {loaded:?}\n{text}");
        assert!(
            loaded[0].ends_with("a.tpf"),
            "[{triple}] the listed package must load first: {loaded:?}\n{text}"
        );
        for suffix in ["b.tpf", "c.tpf", "d.tpf"] {
            assert!(
                loaded.iter().any(|path| path.ends_with(suffix)),
                "[{triple}] auto-discovered {suffix} missing: {loaded:?}\n{text}"
            );
        }
    }
}

#[test]
fn portable_config_invalid_falls_back_to_glob() {
    let archs = built_archs();
    if archs.is_empty() {
        eprintln!("no harness/proxy build found; skipping portable_e2e");
        return;
    }
    for (triple, exe, proxy) in archs {
        let (ok, text) = run_configured(
            triple,
            "config-invalid",
            &exe,
            &proxy,
            &["a.tpf", "b.tpf", "texmod2/packages/c.tpf"],
            Some(r#"{"version":2,"auto_discover":false,"packages":["a.tpf"]}"#.to_string()),
            60,
        );
        let loaded = loaded_packages(&text);
        assert!(ok, "[{triple}] config-invalid run failed\n{text}");
        assert!(
            text.contains("portable: 3 package(s) loaded"),
            "[{triple}] invalid config did not fall back to glob discovery\n{text}"
        );
        assert!(
            text.contains("proxy: set_packages files=3 entries=1"),
            "[{triple}] expected all glob packages to load\n{text}"
        );
        assert_eq!(loaded.len(), 3, "[{triple}] loaded {loaded:?}\n{text}");
        for suffix in ["a.tpf", "b.tpf", "c.tpf"] {
            assert!(
                loaded.iter().any(|path| path.ends_with(suffix)),
                "[{triple}] glob package {suffix} missing: {loaded:?}\n{text}"
            );
        }
    }
}

#[test]
fn portable_debug_log_defaults_to_localappdata_not_game_dir() {
    let archs = built_archs();
    if archs.is_empty() {
        eprintln!("no harness/proxy build found; skipping portable_e2e");
        return;
    }
    for (triple, exe, proxy) in archs {
        let case = "log-localappdata";
        let root = staging_root(triple, case);
        let dir = stage_game(&root, &exe, &proxy, true);
        let local = root.join("localappdata");
        std::fs::create_dir_all(&local).unwrap();
        let hash = first_texture_hash();
        std::fs::write(dir.join("portable.tpf"), package_bytes(&root, hash)).unwrap();

        let mut cmd = game_command(&dir.join("d3d9test.exe"), &dir, 60);
        cmd.env_remove("TEXMOD2_DATA_DIR")
            .env("LOCALAPPDATA", &local)
            .env_remove("APPDATA")
            .env("TEXMOD2_NO_OSD", "1")
            .env("TEXMOD2_PORTABLE_DEBUG", "1");
        let succeeded = wait_child(cmd.spawn().expect("spawn harness"));
        let log = local.join("TexMod2").join("texmod2_proxy.log");
        let log_exists = log.exists();
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let game_log_exists = dir.join("texmod2_proxy.log").exists();
        eprintln!(
            "[{triple}/{case}] exit_ok={succeeded} log_exists={log_exists} game_log_exists={game_log_exists}\n{text}"
        );
        assert!(succeeded, "[{triple}] log-localappdata run failed\n{text}");
        assert!(
            log_exists,
            "[{triple}] log was not created under LOCALAPPDATA\\TexMod2\n{text}"
        );
        assert!(
            !game_log_exists,
            "[{triple}] log leaked into the game folder\n{text}"
        );
        assert!(
            text.contains("portable: 1 package(s) loaded (embedded)"),
            "[{triple}] portable package did not load\n{text}"
        );
    }
}
