//! Loopback-TCP discovery file shared by the native host and the injected
//! proxy.
//!
//! The host writes `texmod2-ipc.json` into the game directory before launching
//! the game. The proxy reads it (and re-reads it on every reconnect), then
//! connects to `127.0.0.1:<port>` and authenticates with `token`.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Name of the per-game discovery file.
pub const DISCOVERY_FILE: &str = "texmod2-ipc.json";

/// Contents of the discovery file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discovery {
    pub port: u16,
    pub token: String,
}

/// Write the discovery file into `dir` and return its path.
pub fn write_discovery(dir: &Path, port: u16, token: &str) -> io::Result<PathBuf> {
    let path = dir.join(DISCOVERY_FILE);
    let discovery = Discovery {
        port,
        token: token.to_string(),
    };
    let body = serde_json::to_vec(&discovery)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    std::fs::write(&path, body)?;
    Ok(path)
}

/// Read the discovery file from `dir`. `Ok(None)` when it does not exist.
pub fn read_discovery(dir: &Path) -> io::Result<Option<Discovery>> {
    let path = dir.join(DISCOVERY_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Remove the discovery file from `dir` (missing file is ignored).
pub fn remove_discovery(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(DISCOVERY_FILE));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_round_trips_and_removes() {
        let dir = std::env::temp_dir().join(format!("texmod2-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_discovery(&dir).unwrap(), None);

        let path = write_discovery(&dir, 45678, "deadbeef").unwrap();
        assert_eq!(path, dir.join(DISCOVERY_FILE));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"port\":45678"), "{text}");
        assert!(text.contains("\"token\":\"deadbeef\""), "{text}");
        assert_eq!(
            read_discovery(&dir).unwrap(),
            Some(Discovery {
                port: 45678,
                token: "deadbeef".into()
            })
        );

        remove_discovery(&dir);
        assert!(!path.exists());
        remove_discovery(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
