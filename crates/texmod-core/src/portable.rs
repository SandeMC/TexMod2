//! Portable-install config shipped next to an installed proxy.

use serde::{Deserialize, Serialize};
use std::path::{Component, Path};

pub const PORTABLE_CONFIG_FILE: &str = "texmod2.portable.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    /// Also load every `*.tpf` found in the usual game folders.
    #[serde(default)]
    pub auto_discover: bool,
    /// Package paths relative to the game directory, in priority order.
    #[serde(default)]
    pub packages: Vec<String>,
}

fn default_version() -> u32 {
    1
}

impl Default for PortableConfig {
    fn default() -> Self {
        Self {
            version: 1,
            auto_discover: false,
            packages: Vec::new(),
        }
    }
}

impl PortableConfig {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let cfg: Self = serde_json::from_slice(bytes).ok()?;
        (cfg.version == 1).then_some(cfg)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Keep only relative paths that stay inside the game directory.
    pub fn safe_packages(&self) -> Vec<String> {
        self.packages
            .iter()
            .filter_map(|p| safe_relative(p))
            .take(256)
            .collect()
    }
}

pub fn safe_relative(raw: &str) -> Option<String> {
    let p = Path::new(raw);
    if p.as_os_str().is_empty() || p.is_absolute() {
        return None;
    }
    if p.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return None;
    }
    Some(raw.replace('\\', "/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_keeps_safe_relative_paths() {
        let cfg = PortableConfig {
            version: 1,
            auto_discover: false,
            packages: vec![
                "texmod2/packages/a.tpf".into(),
                "../escape.tpf".into(),
                "/abs.tpf".into(),
                "b.tpf".into(),
            ],
        };
        let parsed = PortableConfig::parse(cfg.to_json().as_bytes()).unwrap();
        assert_eq!(
            parsed.safe_packages(),
            vec!["texmod2/packages/a.tpf".to_string(), "b.tpf".to_string()]
        );
        assert!(PortableConfig::parse(br#"{"version":2}"#).is_none());
    }
}
