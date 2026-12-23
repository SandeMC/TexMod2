//! Portable installation into a game folder: validates/arms the proxy bytes,
//! writes the portable config, optionally copies enabled packages, and removes
//! only verified TexMod2 artifacts.

use std::io;
use std::path::{Path, PathBuf};
use texmod_core::identity::{PORTABLE_FLAG_OFF, PORTABLE_FLAG_ON};
use texmod_core::portable::{PortableConfig, PORTABLE_CONFIG_FILE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    Asi,
    Dll,
}

impl InstallKind {
    pub fn file_name(self) -> &'static str {
        match self {
            InstallKind::Asi => crate::delivery::ASI_FILE,
            InstallKind::Dll => crate::delivery::PROXY_FILE,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            InstallKind::Asi => "texmod2.asi (ASI)",
            InstallKind::Dll => "d3d9.dll (drop-in)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageState {
    AlreadyThere,
    ToCopy,
    Conflict,
    Missing,
}

#[derive(Debug, Clone)]
pub struct PackagePlan {
    pub source: PathBuf,
    /// Relative to the game folder, using forward slashes.
    pub rel: String,
    pub target: PathBuf,
    pub state: PackageState,
}

#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub kind: InstallKind,
    pub target: PathBuf,
    pub backed_up: bool,
    pub copied: usize,
    pub skipped: Vec<String>,
    pub config: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UninstallOutcome {
    Nothing,
    Removed {
        restored_backup: bool,
        removed: Vec<String>,
        left_foreign: Vec<String>,
    },
    Conflict(String),
}

pub fn resolve_kind(dir: &Path, requested: Option<InstallKind>, asi_override: bool) -> InstallKind {
    match requested {
        Some(kind) => kind,
        None => {
            if asi_override || crate::delivery::detect_asi_loader(dir).is_some() {
                InstallKind::Asi
            } else {
                InstallKind::Dll
            }
        }
    }
}

fn is_system_dir(dir: &Path) -> bool {
    if let Some(windir) = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR")) {
        if dir.starts_with(PathBuf::from(windir)) {
            return true;
        }
    }
    false
}

/// Patch exactly one portable flag in memory. Returns the armed bytes.
pub fn arm_portable_bytes(mut bytes: Vec<u8>) -> io::Result<Vec<u8>> {
    let off = bytes
        .windows(PORTABLE_FLAG_OFF.len())
        .filter(|w| *w == PORTABLE_FLAG_OFF)
        .count();
    let on = bytes
        .windows(PORTABLE_FLAG_ON.len())
        .filter(|w| *w == PORTABLE_FLAG_ON)
        .count();
    if off != 1 || on != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected exactly one portable flag (found off={off}, on={on})"),
        ));
    }
    let at = bytes
        .windows(PORTABLE_FLAG_OFF.len())
        .position(|w| w == PORTABLE_FLAG_OFF)
        .unwrap();
    bytes[at..at + PORTABLE_FLAG_ON.len()].copy_from_slice(PORTABLE_FLAG_ON);
    if !bytes
        .windows(PORTABLE_FLAG_ON.len())
        .any(|w| w == PORTABLE_FLAG_ON)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "portable flag missing after patch",
        ));
    }
    Ok(bytes)
}

fn normalized_dir(dir: &Path) -> PathBuf {
    dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
}

fn same_file_contents(a: &Path, b: &Path) -> bool {
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

pub fn plan_packages(game_dir: &Path, sources: &[PathBuf]) -> Vec<PackagePlan> {
    let root = normalized_dir(game_dir);
    let mut out = Vec::new();
    let mut names = std::collections::HashSet::new();
    for source in sources {
        let Some(name) = source.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        if !names.insert(name.to_ascii_lowercase()) {
            continue;
        }
        if !source.is_file() {
            out.push(PackagePlan {
                source: source.clone(),
                rel: format!("texmod2/packages/{name}"),
                target: game_dir.join("texmod2").join("packages").join(&name),
                state: PackageState::Missing,
            });
            continue;
        }
        if let Ok(rel) = source.strip_prefix(&root) {
            out.push(PackagePlan {
                source: source.clone(),
                rel: rel.to_string_lossy().replace('\\', "/"),
                target: source.clone(),
                state: PackageState::AlreadyThere,
            });
            continue;
        }
        let rel = format!("texmod2/packages/{name}");
        let target = game_dir.join("texmod2").join("packages").join(&name);
        let state = if target.is_file() {
            if same_file_contents(source, &target) {
                PackageState::AlreadyThere
            } else {
                PackageState::Conflict
            }
        } else {
            PackageState::ToCopy
        };
        out.push(PackagePlan {
            source: source.clone(),
            rel,
            target,
            state,
        });
    }
    out
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        "{}.texmod2-tmp-{}",
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".into()),
        std::process::id()
    ));
    std::fs::write(&tmp, bytes)?;
    if std::fs::rename(&tmp, path).is_err() {
        // Windows rename does not replace an existing file.
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path)?;
    }
    Ok(())
}

pub fn execute_install(
    game_dir: &Path,
    kind: InstallKind,
    proxy_bytes: &[u8],
    packages: &[PackagePlan],
    copy_packages: bool,
) -> Result<InstallOutcome, String> {
    if is_system_dir(&normalized_dir(game_dir)) {
        return Err("refusing to install into a system directory".into());
    }
    if !game_dir.is_dir() {
        return Err("game folder does not exist".into());
    }
    let patched = arm_portable_bytes(proxy_bytes.to_vec()).map_err(|e| e.to_string())?;
    if !crate::identity::is_proxy_bytes(&patched) {
        return Err("the selected file is not a TexMod2 proxy".into());
    }
    let target = game_dir.join(kind.file_name());
    let backup = game_dir.join(crate::delivery::PROXY_BACKUP);
    let mut backed_up = false;
    if target.exists() {
        let ours = crate::identity::is_proxy_file(&target);
        if kind == InstallKind::Asi {
            if !ours {
                return Err("texmod2.asi already exists and is not a TexMod2 file".into());
            }
            std::fs::remove_file(&target).map_err(|e| e.to_string())?;
        } else if ours {
            std::fs::remove_file(&target).map_err(|e| e.to_string())?;
        } else if backup.exists() {
            return Err("d3d9.dll is foreign and a backup already exists; refusing".into());
        } else {
            std::fs::rename(&target, &backup).map_err(|e| e.to_string())?;
            backed_up = true;
        }
    }
    // Remove only the other delivery method's artifacts.
    if kind == InstallKind::Asi {
        let _ = crate::delivery::remove_dropin(game_dir);
    } else {
        let _ = crate::delivery::remove_asi(game_dir);
    }

    let mut copied = 0usize;
    let mut skipped = Vec::new();
    let mut included = Vec::new();
    for pkg in packages {
        match pkg.state {
            PackageState::AlreadyThere => included.push(pkg.rel.clone()),
            PackageState::ToCopy if copy_packages => {
                if let Some(parent) = pkg.target.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        return Err(format!("could not create package folder: {e}"));
                    }
                }
                match std::fs::copy(&pkg.source, &pkg.target) {
                    Ok(_) => {
                        copied += 1;
                        included.push(pkg.rel.clone());
                    }
                    Err(e) => skipped.push(format!("{}: {e}", pkg.rel)),
                }
            }
            PackageState::ToCopy => skipped.push(format!("{}: not copied", pkg.rel)),
            PackageState::Conflict => {
                skipped.push(format!("{}: a different file already exists", pkg.rel))
            }
            PackageState::Missing => skipped.push(format!("{}: missing", pkg.rel)),
        }
    }
    write_atomic(&target, &patched).map_err(|e| e.to_string())?;
    let config = PortableConfig {
        version: 1,
        auto_discover: included.is_empty(),
        packages: included,
    };
    let config_path = game_dir.join(PORTABLE_CONFIG_FILE);
    write_atomic(&config_path, config.to_json().as_bytes()).map_err(|e| e.to_string())?;
    Ok(InstallOutcome {
        kind,
        target,
        backed_up,
        copied,
        skipped,
        config: config_path,
    })
}

pub fn uninstall(game_dir: &Path) -> UninstallOutcome {
    let dll = game_dir.join(crate::delivery::PROXY_FILE);
    let bak = game_dir.join(crate::delivery::PROXY_BACKUP);
    let asi = game_dir.join(crate::delivery::ASI_FILE);
    let mut removed = Vec::new();
    let mut left_foreign = Vec::new();
    let mut restored_backup = false;
    let mut conflict = None;
    if dll.exists() {
        if crate::identity::is_proxy_file(&dll) {
            let _ = std::fs::remove_file(&dll);
            removed.push(crate::delivery::PROXY_FILE.to_string());
            if bak.exists() {
                if crate::identity::is_proxy_file(&bak) {
                    let _ = std::fs::remove_file(&bak);
                } else if std::fs::rename(&bak, &dll).is_err() {
                    let _ = std::fs::copy(&bak, &dll);
                    let _ = std::fs::remove_file(&bak);
                }
                restored_backup = true;
            }
        } else if bak.exists() {
            conflict = Some(
                "d3d9.dll was replaced by another file while a TexMod2 backup exists; \
                 leaving both untouched"
                    .to_string(),
            );
            left_foreign.push(crate::delivery::PROXY_FILE.to_string());
        } else {
            left_foreign.push(crate::delivery::PROXY_FILE.to_string());
        }
    } else if bak.exists() {
        if crate::identity::is_proxy_file(&bak) {
            let _ = std::fs::remove_file(&bak);
        } else if std::fs::rename(&bak, &dll).is_err() {
            let _ = std::fs::copy(&bak, &dll);
            let _ = std::fs::remove_file(&bak);
        }
        restored_backup = true;
    }
    if asi.exists() {
        if crate::identity::is_proxy_file(&asi) {
            let _ = std::fs::remove_file(&asi);
            removed.push(crate::delivery::ASI_FILE.to_string());
        } else {
            left_foreign.push(crate::delivery::ASI_FILE.to_string());
        }
    }
    let cfg = game_dir.join(PORTABLE_CONFIG_FILE);
    if cfg.is_file()
        && std::fs::read(&cfg)
            .ok()
            .and_then(|b| PortableConfig::parse(&b))
            .is_some()
        && std::fs::remove_file(&cfg).is_ok()
    {
        removed.push(PORTABLE_CONFIG_FILE.to_string());
    }
    for legacy in ["texmod2.portable", "texmod2-portable.txt"] {
        let _ = std::fs::remove_file(game_dir.join(legacy));
    }
    if let Some(why) = conflict {
        return UninstallOutcome::Conflict(why);
    }
    if removed.is_empty() && !restored_backup && left_foreign.is_empty() {
        return UninstallOutcome::Nothing;
    }
    UninstallOutcome::Removed {
        restored_backup,
        removed,
        left_foreign,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("texmod2-inst-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn portable_flag_is_patched_strictly() {
        let mut b = b"x".to_vec();
        b.extend_from_slice(PORTABLE_FLAG_OFF);
        let armed = arm_portable_bytes(b).unwrap();
        assert!(armed
            .windows(PORTABLE_FLAG_ON.len())
            .any(|w| w == PORTABLE_FLAG_ON));
        assert!(arm_portable_bytes(b"no flag".to_vec()).is_err());
        let mut two = Vec::new();
        two.extend_from_slice(PORTABLE_FLAG_OFF);
        two.extend_from_slice(PORTABLE_FLAG_OFF);
        assert!(arm_portable_bytes(two).is_err());
    }

    #[test]
    fn package_plan_detects_duplicate_and_conflict() {
        let dir = temp_dir("plan");
        let src_dir = temp_dir("plan-src");
        std::fs::write(dir.join("game.exe"), b"x").unwrap();
        let src = src_dir.join("outside.tpf");
        std::fs::write(&src, b"aaa").unwrap();
        let plan = plan_packages(&dir, std::slice::from_ref(&src));
        assert_eq!(plan[0].state, PackageState::ToCopy);
        let target = dir.join("texmod2").join("packages").join("outside.tpf");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"bbb").unwrap();
        let plan = plan_packages(&dir, std::slice::from_ref(&src));
        assert_eq!(plan[0].state, PackageState::Conflict);
        std::fs::write(&target, b"aaa").unwrap();
        let plan = plan_packages(&dir, std::slice::from_ref(&src));
        assert_eq!(plan[0].state, PackageState::AlreadyThere);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&src_dir);
    }

    #[test]
    fn installs_real_proxy_as_asi_and_dll_then_uninstalls() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let proxy = [
            root.join("target/i686-pc-windows-msvc/release/texmod_dx9.dll"),
            root.join("target/x86_64-pc-windows-msvc/release/texmod_dx9.dll"),
        ]
        .into_iter()
        .find(|p| p.is_file());
        let Some(proxy) = proxy else {
            return;
        };
        let bytes = std::fs::read(&proxy).unwrap();
        for kind in [InstallKind::Asi, InstallKind::Dll] {
            let dir = temp_dir(if kind == InstallKind::Asi {
                "asi"
            } else {
                "dll"
            });
            std::fs::write(dir.join("game.exe"), b"x").unwrap();
            let out = execute_install(&dir, kind, &bytes, &[], false).unwrap();
            assert!(crate::identity::is_proxy_file(&out.target));
            assert!(std::fs::read(&out.target)
                .unwrap()
                .windows(PORTABLE_FLAG_ON.len())
                .any(|w| w == PORTABLE_FLAG_ON));
            let cfg = std::fs::read_to_string(out.config).unwrap();
            let parsed = PortableConfig::parse(cfg.as_bytes()).unwrap();
            assert!(parsed.auto_discover);
            let removed = uninstall(&dir);
            assert!(matches!(removed, UninstallOutcome::Removed { .. }));
            assert!(!out.target.exists());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
