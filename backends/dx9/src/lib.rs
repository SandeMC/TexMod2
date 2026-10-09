//! Windows Direct3D 9 proxy backend (produces `d3d9.dll`).
//!
//! The proxy calls through to the real system `d3d9.dll` and patches the vtable
//! slots it needs (see `proxy.rs`). It uses only private `kernel32` FFI, so the
//! backend pulls in no external crate.
//!
//! * On Windows the real backend is always compiled (also as an `rlib`, so its
//!   unit tests can run).
//! * On other platforms the crate compiles to an empty library so the
//!   cross-platform workspace still builds.
//!
//! Release note: to ship a 32-bit `d3d9.dll` that a 32-bit game can load, build
//! for `i686-pc-windows-msvc` and export `Direct3DCreate9`/`Direct3DCreate9Ex`
//! undecorated (a `.def` file). Building on the host x86_64 target needs no
//! `.def` because x64 has no stdcall name decoration.

#[cfg(windows)]
mod ipc;
#[cfg(windows)]
mod proxy;
#[cfg(windows)]
mod win32;

#[cfg(windows)]
pub use proxy::{
    set_packages, set_replacements, Direct3DCreate9, Direct3DCreate9Ex, TexMod2Marker,
};

/// True when the crate was built without the Windows backend.
#[cfg(not(windows))]
pub fn backend_disabled() -> bool {
    true
}

#[cfg(windows)]
#[cfg(test)]
mod tests {
    #[test]
    fn hashing_uses_core_checksum() {
        // The proxy hashes uploaded texture bytes with the core checksum; check
        // it against a known TexMod vector (all-zero 256x2 A8R8G8B8 surface).
        let data = [0u8; 2048];
        assert_eq!(texmod_core::hash::texmod_checksum(&data), 0x0E17_4561);
    }
}
