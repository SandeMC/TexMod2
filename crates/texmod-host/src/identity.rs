//! Strong identification of TexMod2 proxy files. A file must be a valid PE,
//! export the proxy entry points, and contain the embedded marker; a file that
//! merely embeds marker strings (for example a bundled GUI executable) is not
//! a proxy.

use std::path::Path;
use texmod_core::identity::{PROXY_EXPORTS, PROXY_MARKER};

pub fn is_proxy_bytes(bytes: &[u8]) -> bool {
    if !bytes.windows(PROXY_MARKER.len()).any(|w| w == PROXY_MARKER) {
        return false;
    }
    let Some(info) = crate::pe::parse(bytes) else {
        return false;
    };
    let exports_ok = PROXY_EXPORTS
        .iter()
        .filter(|name| **name != "Direct3DCreate9" && **name != "Direct3DCreate9Ex")
        .any(|name| info.exports.iter().any(|e| e == name))
        && info
            .exports
            .iter()
            .any(|e| e == "Direct3DCreate9" || e == "Direct3DCreate9Ex");
    exports_ok
}

pub fn is_proxy_file(path: &Path) -> bool {
    std::fs::read(path)
        .map(|b| is_proxy_bytes(&b))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_only_non_pe_is_not_a_proxy() {
        let bytes = b"junk TEXMOD2PROXYMARK TexMod2Marker Direct3DCreate9";
        assert!(!is_proxy_bytes(bytes));
    }

    #[test]
    fn gui_like_pe_without_exports_is_not_a_proxy() {
        let mut bytes = vec![0u8; 512];
        bytes[0..2].copy_from_slice(b"MZ");
        let pe = 0x40usize;
        bytes[pe..pe + 4].copy_from_slice(b"PE\0\0");
        bytes[pe + 4..pe + 6].copy_from_slice(&0x014Cu16.to_le_bytes());
        bytes[pe + 20..pe + 22].copy_from_slice(&0x010Bu16.to_le_bytes());
        let opt = pe + 24;
        bytes[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(b"TEXMOD2PROXYMARK");
        assert!(!is_proxy_bytes(&bytes));
    }
}
