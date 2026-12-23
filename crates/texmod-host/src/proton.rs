//! Proton launching for the native Linux host.
//!
//! The host stays native, while Windows executables (games and the Windows
//! injector helper) run through the Steam Proton installation in the game's
//! prefix. This mirrors the Windows direct-launch path: Proton is the "OS"
//! that starts the selected exe or helper.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use crate::steam::{self, SteamApp};

/// Explicit Proton launcher path override.
pub const PROTON_ENV: &str = "TEXMOD2_PROTON";

/// The Proton installation and prefix used for one executable.
#[derive(Clone, Debug)]
pub struct ProtonContext {
    pub proton: PathBuf,
    pub compat_data: PathBuf,
    pub client_install: PathBuf,
    pub app_id: Option<u32>,
}

impl ProtonContext {
    /// Resolve Proton and the prefix for a Windows executable on Linux.
    pub fn for_exe(exe: &Path) -> io::Result<Self> {
        let app = steam::detect(exe);
        let proton = find_proton_for(app.as_ref()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "no Proton installation found; install Proton in Steam, set {PROTON_ENV} \
                     to a Proton `proton` script, or enable \"Launch through Steam\""
                ),
            )
        })?;
        let roots = steam::steam_roots();
        let (compat_data, client_install, app_id) = match &app {
            Some(a) => (
                a.compat_data_dir(),
                roots.first().cloned().unwrap_or_else(|| a.library.clone()),
                Some(a.app_id),
            ),
            None => {
                let client = roots
                    .first()
                    .cloned()
                    .unwrap_or_else(|| crate::data_dir().join("steam-runtime"));
                let id = std::fs::read_to_string(exe.with_file_name("steam_appid.txt"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok());
                (crate::data_dir().join("proton-prefix"), client, id)
            }
        };
        std::fs::create_dir_all(&compat_data)?;
        Ok(Self {
            proton,
            compat_data,
            client_install,
            app_id,
        })
    }

    /// Build `proton run <program> [args...]` for a Windows executable or
    /// helper. `program` is a Linux path; file arguments consumed by Windows
    /// programs should already be Wine paths (`Z:\...`).
    pub fn command(&self, program: &Path, args: &[OsString]) -> Command {
        let mut cmd = Command::new(&self.proton);
        cmd.arg("run").arg(program).args(args);
        cmd.env("STEAM_COMPAT_DATA_PATH", &self.compat_data);
        cmd.env("STEAM_COMPAT_CLIENT_INSTALL_PATH", &self.client_install);
        cmd.env(crate::DATA_DIR_ENV, crate::data_dir());
        if let Some(id) = self.app_id {
            cmd.env("SteamAppId", id.to_string());
            cmd.env("SteamGameId", id.to_string());
            cmd.env("STEAM_COMPAT_APP_ID", id.to_string());
        }
        cmd
    }
}

/// Launch a Windows game executable directly through Proton.
pub fn launch(exe: &Path, args: &[OsString]) -> io::Result<Child> {
    let ctx = ProtonContext::for_exe(exe)?;
    let mut cmd = ctx.command(exe, args);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.spawn()
}

/// Find the Proton launcher for an optional detected Steam app.
pub fn find_proton_for(app: Option<&SteamApp>) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(PROTON_ENV) {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let candidates = proton_candidates();
    if candidates.is_empty() {
        return None;
    }
    if let Some(app) = app {
        if let Some(name) = compat_tool_name(app) {
            if let Some(found) = match_tool_name(&candidates, &name) {
                return Some(found);
            }
        }
    }
    candidates.into_iter().max_by_key(|p| tool_rank(p))
}

fn proton_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut roots = steam::libraries();
    roots.extend(steam::steam_roots());
    let mut seen = std::collections::HashSet::new();
    for root in roots {
        let common = root.join("steamapps").join("common");
        if let Ok(entries) = std::fs::read_dir(&common) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                if !name.contains("proton") {
                    continue;
                }
                let script = e.path().join("proton");
                if script.is_file() && seen.insert(script.clone()) {
                    out.push(script);
                }
            }
        }
        let dir = root.join("compatibilitytools.d");
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let script = e.path().join("proton");
                if script.is_file() && seen.insert(script.clone()) {
                    out.push(script);
                }
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        for dir in [
            PathBuf::from(&home)
                .join(".steam")
                .join("root")
                .join("compatibilitytools.d"),
            PathBuf::from(&home)
                .join(".local")
                .join("share")
                .join("Steam")
                .join("compatibilitytools.d"),
        ] {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for e in entries.flatten() {
                    let script = e.path().join("proton");
                    if script.is_file() && seen.insert(script.clone()) {
                        out.push(script);
                    }
                }
            }
        }
    }
    out
}

fn normalized_tool_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn match_tool_name(candidates: &[PathBuf], wanted: &str) -> Option<PathBuf> {
    let want = normalized_tool_name(wanted);
    if want.is_empty() {
        return None;
    }
    candidates
        .iter()
        .find(|p| {
            let folder = p
                .parent()
                .and_then(|d| d.file_name())
                .map(|n| normalized_tool_name(&n.to_string_lossy()))
                .unwrap_or_default();
            folder == want || folder.starts_with(&want) || want.starts_with(&folder)
        })
        .cloned()
}

fn tool_rank(proton: &Path) -> (u32, String) {
    let folder = proton
        .parent()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lower = folder.to_ascii_lowercase();
    if lower.contains("experimental") {
        return (1_000_000, lower);
    }
    let digits: String = lower.chars().filter(|c| c.is_ascii_digit()).collect();
    let version = digits.parse::<u32>().unwrap_or(0);
    (version, lower)
}

/// Ask Steam which compatibility tool this app uses (`config.vdf` or
/// `compatdata/<id>/config_info`).
fn compat_tool_name(app: &SteamApp) -> Option<String> {
    let compat = app.compat_data_dir();
    for name in ["config_info", "config_info.old"] {
        if let Ok(text) = std::fs::read_to_string(compat.join(name)) {
            if let Some(tool) = steam::vdf_value(&text, "tool_name") {
                if !tool.is_empty() {
                    return Some(tool);
                }
            }
        }
    }
    let want = app.app_id.to_string();
    for root in steam::steam_roots() {
        let Ok(text) = std::fs::read_to_string(root.join("config").join("config.vdf")) else {
            continue;
        };
        let tokens = steam::vdf_tokens(&text);
        for (i, token) in tokens.iter().enumerate() {
            if token != &want {
                continue;
            }
            for j in i + 1..(i + 12).min(tokens.len()) {
                if tokens[j].eq_ignore_ascii_case("name") {
                    if let Some(value) = tokens.get(j + 1) {
                        if value.to_ascii_lowercase().contains("proton") {
                            return Some(value.clone());
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_steam_compat_tool_names_to_folders() {
        let candidates = vec![
            PathBuf::from("/steam/steamapps/common/Proton 9.0 (Beta)/proton"),
            PathBuf::from("/steam/steamapps/common/Proton - Experimental/proton"),
        ];
        assert_eq!(
            match_tool_name(&candidates, "proton_9"),
            Some(candidates[0].clone())
        );
        assert_eq!(
            match_tool_name(&candidates, "proton_experimental"),
            Some(candidates[1].clone())
        );
    }

    #[test]
    fn command_runs_through_proton_with_prefix_and_token_env() {
        let ctx = ProtonContext {
            proton: PathBuf::from("/steam/Proton/proton"),
            compat_data: PathBuf::from("/steam/compatdata/123"),
            client_install: PathBuf::from("/steam"),
            app_id: Some(123),
        };
        let args = vec![
            OsString::from("--exe"),
            OsString::from(r"Z:\games\Game.exe"),
        ];
        let cmd = ctx.command(Path::new("/home/u/helper.exe"), &args);
        assert_eq!(cmd.get_program(), "/steam/Proton/proton");
        let argv: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv[0], "run");
        assert_eq!(argv[1], "/home/u/helper.exe");
        assert_eq!(argv[2], "--exe");
        assert_eq!(argv[3], r"Z:\games\Game.exe");
        let envs: std::collections::HashMap<String, Option<String>> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            envs.get("STEAM_COMPAT_DATA_PATH")
                .and_then(|v| v.as_deref()),
            Some("/steam/compatdata/123")
        );
        assert_eq!(
            envs.get("STEAM_COMPAT_CLIENT_INSTALL_PATH")
                .and_then(|v| v.as_deref()),
            Some("/steam")
        );
        assert_eq!(
            envs.get("SteamAppId").and_then(|v| v.as_deref()),
            Some("123")
        );
    }
}
