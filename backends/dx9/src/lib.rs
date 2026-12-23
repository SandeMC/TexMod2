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
//! Release note: build the proxy for the game's architecture —
//! `i686-pc-windows-msvc` for a 32-bit game or `x86_64-pc-windows-msvc` for a
//! 64-bit one. `Direct3DCreate9`/`Direct3DCreate9Ex` are exported undecorated
//! with `#[export_name]`; x64 has no stdcall name decoration and x86 needs no
//! `.def` because the export names are already undecorated.

#[cfg(windows)]
mod dinput;
#[cfg(windows)]
mod hook;
#[cfg(windows)]
mod imgui_overlay;
#[cfg(windows)]
mod ipc;
#[cfg(windows)]
mod pick;
#[cfg(windows)]
mod proxy;
#[cfg(windows)]
mod win32;

#[cfg(windows)]
pub use proxy::{
    set_packages, set_replacements, Direct3DCreate9, Direct3DCreate9Ex, TexMod2InstallInjected,
    TexMod2Marker,
};

/// Process-attach hook.
///
/// * Patches the game's input imports as early as possible (before it
///   initialises DirectInput), so its devices are intercepted from creation and
///   the overlay can take the mouse over.
/// * Spawns a worker thread that performs the heavier *delivery* setup: when we
///   are **injected** or loaded as an **`.asi`** (our own module is not named
///   `d3d9.dll`), the worker inline-detours the system `d3d9.dll` and starts IPC.
///   In drop-in `d3d9.dll` mode the worker is a no-op (the exported
///   `Direct3DCreate9` path already does this).
///
/// The worker avoids doing `LoadLibrary` under the loader lock. Everything is
/// fail-open: a TexMod2 error must never crash the target game.
#[cfg(windows)]
#[no_mangle]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn DllMain(
    hinst: *mut std::ffi::c_void,
    reason: u32,
    _reserved: *mut std::ffi::c_void,
) -> i32 {
    if reason == 0 {
        proxy::flush_pending_logs();
    }
    if reason == 1 {
        unsafe {
            win32::DisableThreadLibraryCalls(hinst);
        }
        // Only the first TexMod2 module in the process installs hooks; a second
        // (e.g. a leftover drop-in d3d9.dll plus texmod2.asi) becomes a passive
        // pass-through so the device is never double-hooked.
        proxy::init_portable_log_hint();
        if proxy::claim_instance() {
            dinput::install_early();
            unsafe {
                win32::CreateThread(
                    std::ptr::null_mut(),
                    0,
                    delivery_thread as *mut std::ffi::c_void,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                );
            }
        }
    }
    1
}

/// Worker entry: one delivery setup attempt off the loader-lock.
#[cfg(windows)]
extern "system" fn delivery_thread(_param: *mut std::ffi::c_void) -> u32 {
    proxy::delivery_init();
    0
}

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

    /// A re-send of the package list happens on every settings change; if that
    /// re-send cannot read the `.tpf` (transient lock, huge file in a 32-bit
    /// process) it must not wipe a working replacement set — that was the "the
    /// texture pack only works after re-ticking its checkbox" report.
    #[test]
    fn unreadable_package_keeps_the_previous_replacements() {
        crate::proxy::set_replacements(vec![texmod_core::protocol::Replacement {
            hash: 0x1234_5678,
            name: "a.dds".into(),
            dds: vec![1, 2, 3],
        }]);
        assert_eq!(crate::proxy::debug_replacement_count(), 1);

        crate::proxy::set_packages(vec!["Z:/definitely/missing/package.tpf".to_string()]);
        assert_eq!(
            crate::proxy::debug_replacement_count(),
            1,
            "a failed resend must keep the working replacement set"
        );

        // An empty list (all packages unticked) is still honoured.
        crate::proxy::set_packages(Vec::new());
        assert_eq!(crate::proxy::debug_replacement_count(), 0);

        // The same loader accepts uMod ZIP and single hash-named texture mods.
        let dir = std::env::temp_dir().join(format!("texmod2-proxy-pkg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zip_bytes = texmod_core::zip::write(
            &[
                texmod_core::zip::ZipEntry::new("texmod.def", b"0x01020304|car.dds\n".to_vec()),
                texmod_core::zip::ZipEntry::new("car.dds", vec![9u8; 32]),
            ],
            None,
            true,
        )
        .unwrap();
        let zip = dir.join("mod.zip");
        std::fs::write(&zip, zip_bytes).unwrap();
        crate::proxy::set_packages(vec![zip.display().to_string()]);
        assert_eq!(crate::proxy::debug_replacement_count(), 1);

        let single = dir.join("paint_0x0000BEEF.dds");
        std::fs::write(&single, vec![7u8; 16]).unwrap();
        crate::proxy::set_packages(vec![single.display().to_string()]);
        assert_eq!(crate::proxy::debug_replacement_count(), 1);

        crate::proxy::set_packages(Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
