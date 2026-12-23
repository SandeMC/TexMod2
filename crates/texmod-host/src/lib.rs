//! Launch/injection orchestration and IPC server, independent of any specific
//! graphics API. A `Backend` is the only seam a new API (DX11, Vulkan, ...)
//! needs to implement.

use std::path::Path;
use texmod_core::package::Package;
use texmod_core::protocol::{encode, Replacement, ServerMessage};
use texmod_core::Result;

pub mod compat;
pub mod connection;
pub mod delivery;
pub mod gameinfo;
pub mod identity;
pub mod injector;
pub mod install;
pub mod ipc;
pub mod launcher;
pub mod net;
pub mod pe;
#[cfg(windows)]
pub mod pipe;
pub mod process;
#[cfg(not(windows))]
pub mod proton;
pub mod server;
pub mod steam;
pub mod winepath;
#[cfg(windows)]
pub mod wininfo;

pub use server::{GameInfo, Server};

pub use compat::{Compatibility, GraphicsApi};
pub use connection::Connection;
pub use delivery::{
    asi_available, asi_loader_description, detect_asi_loader, has_asi_artifacts, install_asi,
    next_auto_method, plan, plan_install, remove_asi, validate, Delivery, Method, Plan,
    Prerequisites,
};
pub use injector::{launch_injected, validate_target, Injected};
pub use launcher::{launch_with_proxy, Launched};
pub use pe::Bitness;
pub use steam::SteamApp;

/// Default named-pipe name shared by the host server and the injected backend.
pub const PIPE_NAME: &str = "TexMod2";

/// Per-user data directory for TexMod2's config, logs and caches:
/// `%LOCALAPPDATA%\TexMod2` on Windows, `$XDG_DATA_HOME/TexMod2` or
/// `~/.local/share/TexMod2` on Linux. `TEXMOD2_DATA_DIR` overrides it.
pub fn data_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os(DATA_DIR_ENV) {
        return std::path::PathBuf::from(dir);
    }
    #[cfg(windows)]
    {
        if let Some(dir) = std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("APPDATA"))
        {
            return std::path::PathBuf::from(dir).join("TexMod2");
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(dir) = std::env::var_os("XDG_DATA_HOME") {
            return std::path::PathBuf::from(dir).join("TexMod2");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("TexMod2");
        }
    }
    std::env::temp_dir().join("TexMod2")
}

/// Environment variable the launcher sets so an injected/ASI proxy writes its
/// lifecycle log into [`data_dir`] instead of the game folder or `%TEMP%`.
pub const DATA_DIR_ENV: &str = "TEXMOD2_DATA_DIR";

/// A graphics backend that can attach to a game and accept replacement sets.
pub trait Backend {
    /// Human-readable backend name (e.g. "dx9").
    fn name(&self) -> &str;

    /// Whether this backend can attach on the current platform/architecture.
    fn available(&self) -> bool;

    /// Attach to (or launch) the target executable.
    fn attach(&mut self, exe: &Path) -> Result<()>;

    /// Send a server message to the attached backend.
    fn send(&mut self, msg: &ServerMessage) -> Result<()>;

    /// Detach from the target.
    fn detach(&mut self) -> Result<()>;
}

/// Convert the currently enabled packages (in priority order, first wins) into
/// the replacement set sent to a backend.
///
/// A hash already claimed by an earlier package is not overridden by a later
/// one, matching TexMod's "top of the list wins" semantics.
pub fn build_replacement_set(packages: &[Package]) -> Vec<Replacement> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for pkg in packages {
        for e in &pkg.entries {
            if seen.insert(e.hash) {
                out.push(Replacement {
                    hash: e.hash,
                    name: e.name.clone(),
                    dds: e.data.clone(),
                });
            }
        }
    }
    out
}

/// Encode a `SetReplacements` message for a backend session.
pub fn replacements_frame(replacements: Vec<Replacement>) -> Vec<u8> {
    encode(&ServerMessage::SetReplacements { replacements })
}

/// Session that owns a backend and the enabled package list.
pub struct Session<B: Backend> {
    pub backend: B,
    pub packages: Vec<Package>,
}

impl<B: Backend> Session<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            packages: Vec::new(),
        }
    }

    /// Recompute and push the replacement set from enabled packages.
    pub fn commit(&mut self) -> Result<()> {
        let set = build_replacement_set(&self.packages);
        self.backend
            .send(&ServerMessage::SetReplacements { replacements: set })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use texmod_core::package::PackageEntry;

    fn entry(hash: u32, name: &str) -> PackageEntry {
        PackageEntry {
            hash,
            name: name.into(),
            data: vec![hash as u8; 4],
        }
    }

    #[test]
    fn first_package_wins_on_hash_conflict() {
        let a = Package {
            entries: vec![entry(1, "a.dds"), entry(2, "b.dds")],
            ..Default::default()
        };
        let b = Package {
            entries: vec![entry(1, "a_other.dds"), entry(3, "c.dds")],
            ..Default::default()
        };
        let set = build_replacement_set(&[a, b]);
        assert_eq!(set.len(), 3);
        assert_eq!(set[0].name, "a.dds");
        assert!(set.iter().any(|r| r.name == "c.dds"));
        assert!(!set.iter().any(|r| r.name == "a_other.dds"));
    }
}
