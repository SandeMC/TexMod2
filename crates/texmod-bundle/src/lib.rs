//! Compile-time embedded proxy/injector assets. Empty slices mean the build
//! did not have that asset available; callers fall back to external files.

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

use std::io;
use std::path::{Path, PathBuf};

pub fn proxy(bitness: bool /* x64 */) -> &'static [u8] {
    if bitness {
        PROXY_X64
    } else {
        PROXY_X86
    }
}

pub fn injector(bitness: bool) -> &'static [u8] {
    if bitness {
        INJECTOR_X64
    } else {
        INJECTOR_X86
    }
}

pub fn is_bundled(bitness: bool) -> bool {
    !proxy(bitness).is_empty() && !injector(bitness).is_empty()
}

fn fnv64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn extract(dir: &Path, stem: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let name = format!(
        "{stem}-{:016X}{}",
        fnv64(bytes),
        if stem.contains("inject") {
            ".exe"
        } else {
            ".dll"
        }
    );
    let path = dir.join(name);
    if std::fs::read(&path).map(|b| b == bytes).unwrap_or(false) {
        return Ok(path);
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&path);
        std::fs::rename(&tmp, &path)?;
    }
    Ok(path)
}

pub fn extract_proxy(data_dir: &Path, x64: bool) -> io::Result<Option<PathBuf>> {
    let bytes = proxy(x64);
    if bytes.is_empty() {
        return Ok(None);
    }
    let stem = if x64 {
        "texmod2-proxy-x64"
    } else {
        "texmod2-proxy-x86"
    };
    extract(&data_dir.join("tools"), stem, bytes).map(Some)
}

pub fn extract_injector(data_dir: &Path, x64: bool) -> io::Result<Option<PathBuf>> {
    let bytes = injector(x64);
    if bytes.is_empty() {
        return Ok(None);
    }
    let stem = if x64 {
        "texmod-inject-x64"
    } else {
        "texmod-inject-x86"
    };
    extract(&data_dir.join("tools"), stem, bytes).map(Some)
}
