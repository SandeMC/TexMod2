//! Shared TexMod2 proxy identity constants.

/// Embedded in every TexMod2 proxy image (kept alive by the `TexMod2Marker`
/// export). Older installs use the NUL-terminated form.
pub const PROXY_MARKER: &[u8] = b"TEXMOD2PROXYMARK";
/// Install-time portable flag embedded in the proxy `static`.
pub const PORTABLE_FLAG_OFF: &[u8] = b"TEXMOD2_PORTABLE_OFF";
pub const PORTABLE_FLAG_ON: &[u8] = b"TEXMOD2_PORTABLE_ON!";
/// Exports that identify a real proxy PE (as opposed to a file that merely
/// contains the marker string, such as the bundled GUI executable).
pub const PROXY_EXPORTS: &[&str] = &["Direct3DCreate9", "TexMod2InstallInjected", "TexMod2Marker"];
