//! Direct (no-file) injection.
//!
//! The host (GUI/CLI) is 64-bit, but a process can only `LoadLibrary` a DLL of
//! its own bitness, so the injector that starts the game must match the game.
//! We ship two tiny helpers built from `tools/texmod-inject` — one for 32-bit
//! games and one for 64-bit games — and pick the one whose PE bitness matches
//! the target:
//!
//! 1. `CreateProcessW(.., CREATE_SUSPENDED)`,
//! 2. writes the proxy path into the target and `CreateRemoteThread`s
//!    `LoadLibraryW`,
//! 3. calls the proxy's exported `TexMod2InstallInjected` so the system
//!    `d3d9.dll` detour is installed **before** the game's first frame,
//! 4. resumes the game and waits for it to exit.
//!
//! Nothing is copied into the game folder, so `wait_and_restore` only has to
//! reap the helper.

use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::process::{Child, Stdio};

use crate::pe::{self, Bitness};

/// The helper is a console program; the host GUI has no console in release
/// builds, so without this flag Windows would give the helper its own window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A game launched by injection.
#[derive(Debug)]
pub struct Injected {
    /// The resident injector helper (it waits for the game to exit).
    pub child: Child,
    /// The game's process id (reported by the helper; 0 if unknown).
    pub pid: u32,
    /// The proxy DLL that was injected.
    pub dll: PathBuf,
    /// The game executable's directory.
    pub game_dir: PathBuf,
}

impl Injected {
    /// Wait for the game to exit (the helper exits with it). Injection writes no
    /// files, so there is nothing to restore.
    pub fn wait_and_restore(&mut self) -> io::Result<()> {
        let _ = self.child.wait();
        Ok(())
    }
}

/// Absolute path in the plain (non-verbatim) form Windows tools expect.
///
/// `Path::canonicalize` returns a `\\?\D:\...` verbatim path. That path is
/// handed to the game three times: as `CreateProcess`'s `lpApplicationName`,
/// as `argv[0]`, and as its working directory. Games that derive their install
/// directory from their own module path (NFSU2 and GTA SA both do, directly and
/// through their ASI/DRM stacks) then build `\\?\...`-prefixed paths and crash
/// seconds after launch with `0xC0000005`. A path that a double-click produces
/// is exactly what they expect, so stay absolute (the injected `LoadLibraryW`
/// runs in the target, whose working directory is the game's, not ours) but
/// plain.
fn absolute_path(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() || has_prefix(path) {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    strip_verbatim(&abs)
}

/// True for a Windows path that starts with a prefix (`C:`, `\\server\share`).
fn has_prefix(path: &Path) -> bool {
    #[cfg(windows)]
    {
        matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(_))
        )
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Drop a `\\?\` (or `\\?\UNC\`) verbatim prefix, keeping the path absolute.
fn strip_verbatim(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        const PREFIX: [u16; 4] = [92, 92, 63, 92]; // \\?\
        const UNC: [u16; 4] = [85, 78, 67, 92]; // UNC\
        if wide.len() > PREFIX.len() && wide[..4] == PREFIX {
            let rest = &wide[4..];
            if rest.len() > UNC.len() && rest[..4] == UNC {
                let mut out = vec![92u16, 92u16];
                out.extend_from_slice(&rest[4..]);
                return PathBuf::from(OsString::from_wide(&out));
            }
            return PathBuf::from(OsString::from_wide(rest));
        }
    }
    path.to_path_buf()
}

/// Cargo target triple for a PE bitness.
pub fn triple(bitness: Bitness) -> Option<&'static str> {
    match bitness {
        Bitness::X86 => Some("i686-pc-windows-msvc"),
        Bitness::X64 => Some("x86_64-pc-windows-msvc"),
        _ => None,
    }
}

/// Shipped helper file names, per target bitness.
fn helper_names(bitness: Bitness) -> &'static [&'static str] {
    match bitness {
        Bitness::X86 => &["texmod-inject.exe"],
        Bitness::X64 => &["texmod-inject_x64.exe", "texmod-inject.exe"],
        _ => &[],
    }
}

/// Locate the injection helper whose bitness matches the target. Search order:
///
/// 1. `TEXMOD2_INJECTOR` (explicit override, still bitness-checked);
/// 2. the shipped names next to the host executable (`dist/` layout);
/// 3. the cargo output under any ancestor of the host exe's folder or the
///    current directory (`target/<triple>/{release,debug}/texmod-inject.exe`,
///    and `<triple>/{release,debug}/...`).
///
/// The ancestor walk is what makes it work when the GUI is launched by
/// double-clicking `target\debug\texmod2-gui.exe` (cwd is not the repo root).
pub fn find_helper(bitness: Bitness) -> Option<PathBuf> {
    let triple = triple(bitness)?;
    let matches = |p: &Path| p.is_file() && pe::bitness(p) == bitness;

    if let Some(p) = std::env::var_os("TEXMOD2_INJECTOR") {
        let p = PathBuf::from(p);
        if matches(&p) {
            return Some(p);
        }
    }

    let mut bases: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            bases.push(d.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        bases.push(cwd);
    }

    let mut cands: Vec<PathBuf> = helper_names(bitness).iter().map(PathBuf::from).collect();
    for base in &bases {
        for name in helper_names(bitness) {
            cands.push(base.join(name));
        }
        let mut cur = Some(base.as_path());
        for _ in 0..4 {
            if let Some(c) = cur {
                for prof in ["release", "debug"] {
                    cands.push(
                        c.join("target")
                            .join(triple)
                            .join(prof)
                            .join("texmod-inject.exe"),
                    );
                    cands.push(c.join(triple).join(prof).join("texmod-inject.exe"));
                    // The helper is a standalone crate, so cargo puts it in
                    // its own target dir (`tools/texmod-inject/target/...`).
                    cands.push(
                        c.join("tools")
                            .join("texmod-inject")
                            .join("target")
                            .join(triple)
                            .join(prof)
                            .join("texmod-inject.exe"),
                    );
                }
                cur = c.parent();
            } else {
                break;
            }
        }
    }
    cands.into_iter().find(|p| matches(p))
}

/// Refuse targets the proxy/injector can never attach to, with an actionable
/// message instead of a silent no-op or a confusing helper error.
///
/// The proxy, the injector and the game must all be the same architecture: a
/// 32-bit process cannot load a 64-bit DLL (and vice versa). Both x86 and x64
/// are supported; only the *pair* has to match.
pub fn validate_target(exe: &Path, dll: &Path) -> io::Result<()> {
    if !exe.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("game executable not found: {}", exe.display()),
        ));
    }
    if !dll.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("proxy DLL not found: {}", dll.display()),
        ));
    }
    let game = pe::bitness(exe);
    let game_triple = match game {
        Bitness::X86 | Bitness::X64 => triple(game).unwrap_or("unknown"),
        Bitness::Other => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "{} is not an x86/x64 executable; the DX9 backend supports only those",
                    exe.display()
                ),
            ))
        }
        Bitness::Unknown => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "cannot determine the bitness of {} (not a readable PE image)",
                    exe.display()
                ),
            ))
        }
    };
    match pe::bitness(dll) {
        b if b == game => Ok(()),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "proxy {} is {} but the game is {}; build texmod_dx9.dll for {game_triple}",
                dll.display(),
                other.label(),
                game.label()
            ),
        )),
    }
}

/// Launch `exe` with `args`, injecting `dll` before it runs.
///
/// Errors (wrong bitness, helper missing, or the helper reporting a failure) are
/// returned so the caller can report them (or fall back, for `Auto` only).
pub fn launch_injected(exe: &Path, args: &[OsString], dll: &Path) -> io::Result<Injected> {
    launch_injected_with_helper(exe, args, dll, None)
}

/// Like [`launch_injected`] with a caller-supplied helper path (used when the
/// helper was extracted from the single-exe bundle).
pub fn launch_injected_with_helper(
    exe: &Path,
    args: &[OsString],
    dll: &Path,
    helper: Option<&Path>,
) -> io::Result<Injected> {
    // `LoadLibraryW` runs in the target process, so a relative path would be
    // resolved against the *game's* working directory, not ours. Always pass an
    // absolute DLL path — but a plain one, never `canonicalize`'s `\\?\` form
    // (see `absolute_path`).
    let dll = absolute_path(dll);
    let exe = absolute_path(exe);
    let dll = dll.as_path();
    let exe = exe.as_path();
    validate_target(exe, dll)?;
    let game_dir = exe
        .parent()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "game executable has no parent directory",
            )
        })?
        .to_path_buf();

    let bitness = pe::bitness(exe);
    let triple = triple(bitness).unwrap_or("i686-pc-windows-msvc");
    let helper = helper
        .filter(|p| p.is_file() && pe::bitness(p) == bitness)
        .map(|p| p.to_path_buf())
        .or_else(|| find_helper(bitness))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "texmod-inject helper for {triple} not found — build it with \
                 `cargo build --manifest-path tools\\texmod-inject\\Cargo.toml \
                 --target {triple} --release`. If it was built and then vanished, Windows \
                 Defender may have quarantined it as `Trojan:Win32/Bearfoos.A!ml` (a false \
                 positive on the remote-thread injector): restore it from quarantine or add \
                 an exclusion for the TexMod2 folder."
                ),
            )
        })?;

    #[cfg(windows)]
    let mut cmd = {
        let mut cmd = Command::new(&helper);
        cmd.arg("--exe").arg(exe).arg("--dll").arg(dll);
        if !args.is_empty() {
            cmd.arg("--");
            cmd.args(args);
        }
        // A Steamworks game started directly (rather than by `steam.exe -applaunch`)
        // only learns its app id from `steam_appid.txt`; without that file
        // `SteamAPI_Init` fails and many games quit during startup, long before
        // Direct3D 9. Steam reads the id from the environment first, so hand the
        // child the values `-applaunch` would have set.
        if let Some(app) = crate::steam::detect(exe) {
            cmd.env("SteamAppId", app.app_id.to_string());
            cmd.env("SteamGameId", app.app_id.to_string());
        }
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    };
    // On Linux the host is native, so the Windows helper runs through Proton in
    // the game's prefix. It starts and injects the game just as it does on Windows.
    #[cfg(not(windows))]
    let mut cmd = {
        let ctx = crate::proton::ProtonContext::for_exe(exe)?;
        let helper_abs = absolute_path(&helper);
        let mut hargs: Vec<OsString> = vec![
            OsString::from("--exe"),
            OsString::from(crate::winepath::linux_to_wine(exe)),
            OsString::from("--dll"),
            OsString::from(crate::winepath::linux_to_wine(dll)),
        ];
        if !args.is_empty() {
            hargs.push(OsString::from("--"));
            hargs.extend(args.iter().cloned());
        }
        let mut cmd = ctx.command(&helper_abs, &hargs);
        cmd.current_dir(exe.parent().unwrap_or(Path::new(".")));
        cmd
    };
    // Keep the proxy's lifecycle log in the portable data dir, not the game
    // folder or %TEMP%.
    cmd.env(crate::DATA_DIR_ENV, crate::data_dir());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::null());

    let mut child = cmd.spawn()?;

    // The helper prints `pid=<n>` once the game exists and has been injected, or
    // an `error=...` line on failure. The game inherits the helper's stdout, so
    // keep draining the pipe afterwards (in the background) — otherwise a chatty
    // game could block on a full pipe once we stop reading.
    let (pid, err) = match child.stdout.take() {
        Some(out) => {
            let mut reader = BufReader::new(out);
            let (pid, err) = read_status(&mut reader);
            if pid != 0 {
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = reader.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                    }
                });
            }
            (pid, err)
        }
        None => (0, String::from("helper produced no output")),
    };
    if pid == 0 {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other(if err.is_empty() {
            "injection helper failed".to_string()
        } else {
            err
        }));
    }

    Ok(Injected {
        child,
        pid,
        dll: dll.to_path_buf(),
        game_dir,
    })
}

/// Launch `launcher` normally, wait for it to start `target_exe`, and inject
/// `dll` into that game process.
pub fn launch_via_launcher(
    launcher: &Path,
    target_exe: &Path,
    args: &[OsString],
    dll: &Path,
    helper: Option<&Path>,
) -> io::Result<Injected> {
    let dll = absolute_path(dll);
    let launcher = absolute_path(launcher);
    let target_exe = absolute_path(target_exe);
    validate_target(&target_exe, &dll)?;
    let bitness = pe::bitness(&target_exe);
    let triple = triple(bitness).unwrap_or("i686-pc-windows-msvc");
    let helper = helper
        .filter(|p| p.is_file() && pe::bitness(p) == bitness)
        .map(|p| p.to_path_buf())
        .or_else(|| find_helper(bitness))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("texmod-inject helper for {triple} not found"),
            )
        })?;
    #[cfg(windows)]
    let mut cmd = {
        let mut cmd = Command::new(&helper);
        cmd.arg("--launcher")
            .arg(&launcher)
            .arg("--exe")
            .arg(&target_exe)
            .arg("--dll")
            .arg(&dll);
        if !args.is_empty() {
            cmd.arg("--");
            cmd.args(args);
        }
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    };
    #[cfg(not(windows))]
    let mut cmd = {
        if crate::pe::bitness(&launcher) == Bitness::Unknown {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is not a Windows launcher executable; on Linux launch the game through \
                     Steam or use the game executable directly",
                    launcher.display()
                ),
            ));
        }
        let ctx = crate::proton::ProtonContext::for_exe(&target_exe)?;
        let helper_abs = absolute_path(&helper);
        let mut hargs: Vec<OsString> = vec![
            OsString::from("--launcher"),
            OsString::from(crate::winepath::linux_to_wine(&launcher)),
            OsString::from("--exe"),
            OsString::from(crate::winepath::linux_to_wine(&target_exe)),
            OsString::from("--dll"),
            OsString::from(crate::winepath::linux_to_wine(&dll)),
        ];
        if !args.is_empty() {
            hargs.push(OsString::from("--"));
            hargs.extend(args.iter().cloned());
        }
        ctx.command(&helper_abs, &hargs)
    };
    cmd.current_dir(launcher.parent().unwrap_or(Path::new(".")));
    cmd.env(crate::DATA_DIR_ENV, crate::data_dir());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::null());
    let mut child = cmd.spawn()?;
    let (pid, err) = match child.stdout.take() {
        Some(out) => {
            let mut reader = BufReader::new(out);
            let (pid, err) = read_status(&mut reader);
            if pid != 0 {
                std::thread::spawn(move || {
                    let mut sink = String::new();
                    let _ = reader.read_to_string(&mut sink);
                });
            }
            (pid, err)
        }
        None => (0, String::from("helper produced no output")),
    };
    if pid == 0 {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other(if err.is_empty() {
            "injection helper failed".to_string()
        } else {
            err
        }));
    }
    Ok(Injected {
        child,
        pid,
        dll: dll.to_path_buf(),
        game_dir: target_exe
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default(),
    })
}

/// Read the helper's status line(s): return `(pid, error)`.
fn read_status<R: io::Read>(reader: &mut BufReader<R>) -> (u32, String) {
    let mut err = String::new();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if let Some(pid) = parse_pid(&line) {
                    return (pid, err);
                }
                let t = line.trim();
                if let Some(e) = t.strip_prefix("error=") {
                    err = e.to_string();
                    break;
                }
                if !t.is_empty() {
                    err = t.to_string();
                }
            }
            Err(_) => break,
        }
    }
    (0, err)
}

fn parse_pid(line: &str) -> Option<u32> {
    line.trim()
        .strip_prefix("pid=")
        .and_then(|v| v.trim().parse().ok())
        .filter(|&p| p != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pid_line() {
        assert_eq!(parse_pid("pid=1234\n"), Some(1234));
        assert_eq!(parse_pid("  pid=42  "), Some(42));
        assert_eq!(parse_pid("pid=0"), None);
        assert_eq!(parse_pid("error=boom"), None);
        assert_eq!(parse_pid(""), None);
    }

    fn fake_pe(machine: u16) -> Vec<u8> {
        let mut b = vec![0u8; 0x80];
        b[0] = b'M';
        b[1] = b'Z';
        let e = 0x40usize;
        b[0x3C..0x40].copy_from_slice(&(e as u32).to_le_bytes());
        b[e..e + 4].copy_from_slice(b"PE\0\0");
        b[e + 4..e + 6].copy_from_slice(&machine.to_le_bytes());
        b
    }

    #[test]
    fn rejects_bitness_mismatch_before_spawning() {
        let dir = std::env::temp_dir().join(format!("texmod2-bits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let x86_exe = dir.join("x86.exe");
        let x64_exe = dir.join("x64.exe");
        let x86_dll = dir.join("x86.dll");
        let x64_dll = dir.join("x64.dll");
        std::fs::write(&x86_exe, fake_pe(0x014C)).unwrap();
        std::fs::write(&x64_exe, fake_pe(0x8664)).unwrap();
        std::fs::write(&x86_dll, fake_pe(0x014C)).unwrap();
        std::fs::write(&x64_dll, fake_pe(0x8664)).unwrap();

        assert!(validate_target(&x86_exe, &x86_dll).is_ok());
        assert!(validate_target(&x64_exe, &x64_dll).is_ok());
        let err = validate_target(&x64_exe, &x86_dll).unwrap_err();
        assert!(err.to_string().contains("x86_64-pc-windows-msvc"), "{err}");
        let err = validate_target(&x86_exe, &x64_dll).unwrap_err();
        assert!(err.to_string().contains("i686-pc-windows-msvc"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_status_from_reader() {
        let (pid, err) = read_status(&mut BufReader::new(&b"pid=99\n"[..]));
        assert_eq!(pid, 99);
        assert!(err.is_empty());

        let (pid, err) = read_status(&mut BufReader::new(&b"error=cannot create\n"[..]));
        assert_eq!(pid, 0);
        assert_eq!(err, "cannot create");
    }

    /// The injected launch must never hand the game a `\\?\` path: exactly that
    /// is what crashed NFSU2 and GTA SA in `RtlInitializeCriticalSection`
    /// seconds after the launch.
    #[cfg(windows)]
    #[test]
    fn injected_paths_are_plain_absolute() {
        let rel = absolute_path(Path::new("game.exe"));
        assert!(rel.is_absolute());
        assert!(!rel.to_string_lossy().starts_with(r"\\?\"));

        let verbatim = absolute_path(Path::new(r"\\?\C:\Games\NFSU2\SPEED2.EXE"));
        assert_eq!(verbatim, PathBuf::from(r"C:\Games\NFSU2\SPEED2.EXE"));

        // Already-plain absolute paths are left alone.
        let plain = PathBuf::from(r"C:\Games\GTA SA\gta-sa.exe");
        assert_eq!(absolute_path(&plain), plain);
    }

    #[cfg(windows)]
    #[test]
    fn strips_verbatim_unc_paths() {
        let unc = strip_verbatim(Path::new(r"\\?\UNC\server\share\game.exe"));
        assert_eq!(unc, PathBuf::from(r"\\server\share\game.exe"));
        let disk = strip_verbatim(Path::new(r"\\?\D:\Games\game.exe"));
        assert_eq!(disk, PathBuf::from(r"D:\Games\game.exe"));
        // Not a verbatim path: untouched.
        let plain = PathBuf::from(r"D:\Games\game.exe");
        assert_eq!(strip_verbatim(&plain), plain);
    }
}
