//! Windows Direct3D 9 proxy backend (produces `d3d9.dll`).
//!
//! The real proxy (COM wrapping of `IDirect3D9`/`IDirect3DDevice9`, texture
//! hashing, replacement, and the in-game overlay) is gated behind the `backend`
//! feature so the cross-platform workspace still builds without the `windows`
//! crate. Build the DLL with:
//!
//! ```sh
//! cargo build -p texmod-dx9 --features backend --release
//! ```
//!
//! See `reference/src/dxproxy` for the proxy skeleton this is modeled on.

#[cfg(not(all(windows, feature = "backend")))]
/// Placeholder so the crate links as an (empty) library elsewhere.
pub fn backend_disabled() -> bool {
    true
}

#[cfg(all(windows, feature = "backend"))]
pub mod proxy {
    //! Real proxy implementation (Windows + `backend` feature).

    /// Entry point wiring will live here: export `Direct3DCreate9`/`Ex`,
    /// return wrapped COM objects, hook texture creation and `SetTexture`, and
    /// connect to the host over the IPC pipe.
    pub fn init() {
        // TODO: implement the d3d9 proxy. Tracked in the plan task list.
    }
}
