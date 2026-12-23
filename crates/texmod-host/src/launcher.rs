//! Launch a game with the proxy DLL installed next to its executable, then
//! restore the original files when the game exits.
//!
//! This is the "start through TexMod2" / "drop-in d3d9.dll" delivery method. If
//! the game directory already contains a file with the proxy's name (e.g. a
//! real `d3d9.dll`), it is renamed to `<name>.texmod2-backup` and restored on
//! exit.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

/// A launched game with the proxy installed.
#[derive(Debug)]
pub struct Launched {
    pub child: Child,
    pub game_dir: PathBuf,
    /// The installed proxy path (e.g. `<game>/d3d9.dll`).
    pub target: PathBuf,
    backup: Option<PathBuf>,
}

/// Copy `proxy_src` into the game directory as `proxy_name` and start `exe`.
pub fn launch_with_proxy(
    exe: &Path,
    args: &[OsString],
    proxy_src: &Path,
    proxy_name: &str,
) -> io::Result<Launched> {
    let dir = exe
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "exe has no parent directory"))?
        .to_path_buf();

    // Never install the proxy into a Windows system directory: that would
    // hijack the real d3d9.dll for every game.
    if is_system_dir(&dir) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to install the proxy into a system directory",
        ));
    }

    let target = dir.join(proxy_name);

    let backup = if target.exists() {
        let b = dir.join(format!("{proxy_name}.texmod2-backup"));
        std::fs::rename(&target, &b)?;
        Some(b)
    } else {
        None
    };
    std::fs::copy(proxy_src, &target)?;

    let child = Command::new(exe).args(args).current_dir(&dir).spawn()?;
    Ok(Launched {
        child,
        game_dir: dir,
        target,
        backup,
    })
}

impl Launched {
    /// Wait for the game to exit, then restore the original files.
    pub fn wait_and_restore(&mut self) -> io::Result<()> {
        let _ = self.child.wait();
        self.restore_files()
    }

    fn restore_files(&mut self) -> io::Result<()> {
        match self.backup.take() {
            Some(b) => {
                remove_with_retry(&self.target);
                if std::fs::rename(&b, &self.target).is_err() {
                    // A transient lock on the target can block rename; overwrite
                    // the contents instead so the original is still restored.
                    std::fs::copy(&b, &self.target)?;
                    let _ = std::fs::remove_file(&b);
                }
            }
            None => remove_with_retry(&self.target),
        }
        Ok(())
    }
}

/// True if `dir` is inside the Windows installation directory.
fn is_system_dir(dir: &Path) -> bool {
    if let Some(windir) = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR")) {
        return dir.starts_with(PathBuf::from(windir));
    }
    false
}

/// Best-effort delete that tolerates brief locks (AV scanners, handle release).
fn remove_with_retry(path: &Path) {
    for _ in 0..10 {
        if std::fs::remove_file(path).is_ok() || !path.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

impl Drop for Launched {
    fn drop(&mut self) {
        // Best effort: only restore once the game has actually exited.
        if let Ok(Some(_)) = self.child.try_wait() {
            let _ = self.restore_files();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn installs_proxy_and_restores_original() {
        let dir = std::env::temp_dir().join(format!("texmod2-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // A pre-existing file where the proxy will go.
        let game_dir = dir.join("game");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(game_dir.join("d3d9.dll"), b"original").unwrap();

        let proxy_src = dir.join("proxy-src.dll");
        std::fs::write(&proxy_src, b"texmod2 proxy").unwrap();

        // Use the command processor as a stand-in "game" that exits immediately.
        // Copy it into the game dir so the launcher installs beside it (and never
        // near the real system d3d9.dll).
        let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into());
        let game_exe = game_dir.join("game.exe");
        std::fs::copy(&comspec, &game_exe).unwrap();
        let args = vec![OsString::from("/C"), OsString::from("exit")];

        let mut launched = launch_with_proxy(&game_exe, &args, &proxy_src, "d3d9.dll").unwrap();
        eprintln!(
            "game_dir={:?} target={:?}",
            launched.game_dir, launched.target
        );
        assert_eq!(launched.game_dir, game_dir);
        // Proxy installed, original backed up.
        assert_eq!(
            std::fs::read(game_dir.join("d3d9.dll")).unwrap(),
            b"texmod2 proxy"
        );
        assert_eq!(
            std::fs::read(game_dir.join("d3d9.dll.texmod2-backup")).unwrap(),
            b"original"
        );

        launched.wait_and_restore().unwrap();
        // Original restored, proxy removed.
        assert_eq!(
            std::fs::read(game_dir.join("d3d9.dll")).unwrap(),
            b"original"
        );
        assert!(!game_dir.join("d3d9.dll.texmod2-backup").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(windows)]
    fn refuses_system_directory() {
        let windir = std::env::var("SystemRoot").unwrap();
        let exe = PathBuf::from(&windir).join("System32").join("cmd.exe");
        let proxy = std::env::temp_dir().join("texmod2-nonexistent-proxy.dll");
        let err = launch_with_proxy(&exe, &[], &proxy, "d3d9.dll").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }
}
