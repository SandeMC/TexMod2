//! Delivery-method selection and the ASI drop-in file.
//!
//! Three first-class ways to get TexMod2 into a game, all of which reach the
//! same in-process device hooks (so packages, overlay, capture and mouse
//! takeover behave identically):
//!
//! * **Direct injection** — no files written at all; the game is started and the
//!   DLL is injected before its first frame (see [`crate::injector`]). Preferred
//!   by `Auto`.
//! * **ASI** — if an ASI loader is already present in the game folder, our DLL
//!   is copied in as `texmod2.asi` (adds one file, overwrites nothing). The
//!   loader `LoadLibrary`s every `.asi` in its `DllMain`, early enough to
//!   inline-detour `Direct3DCreate9`.
//! * **Drop-in proxy** — copy our DLL in as `d3d9.dll` (backup/restore). Always
//!   valid and the last resort.
//!
//! `Auto` follows that order — injection, then ASI (only with a real loader),
//! then the proxy — and the caller falls through when a method cannot run; an
//! explicitly chosen method reports its error instead of silently switching.

use std::path::{Path, PathBuf};

/// The user's delivery preference.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Delivery {
    /// Try injection, then ASI (with a real loader), then the proxy.
    #[default]
    Auto,
    /// Direct injection (writes no files).
    Inject,
    /// ASI drop-in (only when a loader is present).
    Asi,
    /// Drop-in `d3d9.dll` proxy.
    DropIn,
}

impl Delivery {
    /// Parse a config string (unknown values mean [`Delivery::Auto`]).
    pub fn parse(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "inject" | "injection" => Delivery::Inject,
            "asi" => Delivery::Asi,
            "dropin" | "drop-in" | "proxy" | "drop_in" => Delivery::DropIn,
            _ => Delivery::Auto,
        }
    }

    /// Stable config string.
    pub fn as_str(self) -> &'static str {
        match self {
            Delivery::Auto => "auto",
            Delivery::Inject => "inject",
            Delivery::Asi => "asi",
            Delivery::DropIn => "dropin",
        }
    }

    /// Human label for the GUI.
    pub fn label(self) -> &'static str {
        match self {
            Delivery::Auto => "Auto (recommended)",
            Delivery::Inject => "Inject (no files)",
            Delivery::Asi => "ASI",
            Delivery::DropIn => "Drop-in proxy",
        }
    }

    /// Short label for a compact selector row.
    pub fn short_label(self) -> &'static str {
        match self {
            Delivery::Auto => "Auto",
            Delivery::Inject => "Inject",
            Delivery::Asi => "ASI",
            Delivery::DropIn => "Drop-in",
        }
    }

    /// The choices in menu order.
    pub const ALL: [Delivery; 4] = [
        Delivery::Auto,
        Delivery::Inject,
        Delivery::Asi,
        Delivery::DropIn,
    ];
}

/// A concrete delivery method actually used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Inject,
    Asi,
    DropIn,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Inject => "inject",
            Method::Asi => "asi",
            Method::DropIn => "dropin",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Method::Inject => "direct injection",
            Method::Asi => "ASI (texmod2.asi)",
            Method::DropIn => "drop-in proxy (d3d9.dll)",
        }
    }
}

/// Resolved plan for a requested delivery.
///
/// `requested` and `method` are kept separate so the host can log both and so an
/// explicit choice is never silently rewritten: when an explicit method's
/// prerequisites are missing, `blocker` carries the reason instead of switching
/// to another method. Only `Auto` substitutes.
#[derive(Clone, Debug)]
pub struct Plan {
    pub requested: Delivery,
    pub method: Method,
    pub note: String,
    pub blocker: Option<String>,
    /// A real ASI loader (or a deliberate override) was available at plan time.
    pub asi_available: bool,
}

impl Plan {
    fn new(requested: Delivery, method: Method, note: impl Into<String>) -> Self {
        Self {
            requested,
            method,
            note: note.into(),
            blocker: None,
            asi_available: false,
        }
    }

    fn blocked(mut self, why: impl Into<String>) -> Self {
        self.blocker = Some(why.into());
        self
    }

    /// One-line "requested vs resolved" description for logs and the status bar.
    pub fn describe(&self) -> String {
        match &self.blocker {
            Some(b) => format!(
                "requested {} -> resolved {} ({b})",
                self.requested.as_str(),
                self.method.as_str()
            ),
            None => format!(
                "requested {} -> resolved {} ({})",
                self.requested.as_str(),
                self.method.as_str(),
                self.note
            ),
        }
    }
}

/// What the host can actually supply for a plan.
#[derive(Clone, Copy, Debug)]
pub struct Prerequisites<'a> {
    pub proxy: Option<&'a Path>,
    pub helper: bool,
}

/// Drop-in proxy DLL names an ASI loader may occupy.
const ASI_LOADER_NAMES: &[&str] = &[
    "dinput8.dll",
    "dsound.dll",
    "winmm.dll",
    "d3d9.dll",
    "d3d8.dll",
    "ddraw.dll",
    "msacm32.dll",
    "version.dll",
    "wininet.dll",
    "vorbisfile.dll",
    "bass.dll",
    "bass2.dll",
    "xinput1_3.dll",
    "xinput9_1_0.dll",
];

/// Name of our ASI drop-in file.
pub const ASI_FILE: &str = "texmod2.asi";

/// Marker embedded in our DLL (see the backend); used to tell our files from a
/// game's real ones.
pub const TEXMOD_MARKER: &[u8] = b"TEXMOD2PROXYMARK";

/// True when `path` is a TexMod2 DLL (contains the embedded marker).
pub fn contains_marker(path: &Path) -> bool {
    std::fs::read(path)
        .map(|b| b.windows(TEXMOD_MARKER.len()).any(|w| w == TEXMOD_MARKER))
        .unwrap_or(false)
}

/// Strong identity check used before replacing/removing game files. A PE must
/// export TexMod2's proxy entry points as well as contain the marker, so a
/// foreign DLL (or the bundled GUI image) is never mistaken for a proxy. The
/// non-PE fallback keeps legacy marker-only fixtures/tests working.
pub fn is_texmod_proxy(path: &Path) -> bool {
    crate::identity::is_proxy_file(path)
        || (crate::pe::read(path).is_none() && contains_marker(path))
}

/// Why a file counts as an ASI loader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoaderEvidence {
    /// It exports an ASI-loader entry point (`InitializeASI*`, `*ASILoader*`).
    Export,
    /// It carries a loader product string (`Ultimate ASI Loader`, ...).
    ProductString,
    /// A small module under a proxy name with Silent's loader import signature.
    Shim,
}

impl LoaderEvidence {
    /// Short human-readable reason, shown in the log next to the file name.
    pub fn label(self) -> &'static str {
        match self {
            LoaderEvidence::Export => "ASI entry-point export",
            LoaderEvidence::ProductString => "loader product string",
            LoaderEvidence::Shim => "Silent's ASI Loader signature",
        }
    }
}

/// Whether a DLL exports an ASI-loader marker.
///
/// The API entry point is `InitializeASI` for most ASI loaders, but not all of
/// them export it (Ultimate ASI Loader 9.7 instead exposes
/// `IsUltimateASILoader`). Accept either family: an `InitializeASI*` symbol, or
/// any export whose name contains `ASILoader`.
fn exports_asi_entry(path: &Path) -> bool {
    crate::pe::export_names_of(path).iter().any(|name| {
        let lower = name.to_ascii_lowercase();
        lower.starts_with("initializeasi")
            || lower.contains("asiloader")
            || lower.contains("asi_loader")
            || lower.contains("asi-loader")
    })
}

/// Read up to 8 MiB of a file and test for ASCII/UTF-16 needles.
fn file_contains_any(path: &Path, needles: &[&[u8]]) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut data = Vec::new();
    let _ = f.by_ref().take(8 * 1024 * 1024).read_to_end(&mut data);
    if data.is_empty() {
        return false;
    }
    let has = |needle: &[u8]| {
        if data
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
        {
            return true;
        }
        // UTF-16LE version of the same marker.
        let mut wide = Vec::with_capacity(needle.len() * 2);
        for b in needle {
            wide.push(*b);
            wide.push(0);
        }
        data.windows(wide.len())
            .any(|w| w.eq_ignore_ascii_case(&wide))
    };
    needles.iter().any(|n| has(n))
}

/// Loader product strings. These are distinctive: only a real ASI loader
/// carries them, so they identify a renamed loader whose exports are packed or
/// ordinal-only.
fn has_loader_product_strings(path: &Path) -> bool {
    const NEEDLES: &[&[u8]] = &[
        b"Silent's ASI Loader",
        b"Silent ASI Loader",
        b"Ultimate ASI Loader",
        b"InitializeASI",
        b"IsUltimateASILoader",
    ];
    file_contains_any(path, NEEDLES)
}

/// Silent's ASI Loader is distributed as a *small* shim under one of the proxy
/// names and deliberately exports the Vorbis API, so it has no loader export or
/// product string. Its import table is the remaining signature: it enumerates
/// files, loads modules and patches them.
///
/// This test must never be applied to a large or arbitrarily named DLL: system
/// DLLs (`dbghelp.dll`) and DRM shims (SecuROM's `ScumLibLEC_Retail.dll`) import
/// the same functions, and treating those as loaders made `Auto` install
/// `texmod2.asi` in folders where nothing would ever load it.
const SILENTS_SHIM_MAX: u64 = 512 * 1024;

fn is_silents_loader_shim(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() == 0 || meta.len() > SILENTS_SHIM_MAX {
        return false;
    }
    const NEEDLES: &[&[u8]] = &[
        b"FindFirstFileA",
        b"FindFirstFileW",
        b"LoadLibraryA",
        b"LoadLibraryW",
        b"VirtualProtect",
        b"GetPrivateProfileIntA",
    ];
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut data = Vec::new();
    let _ = f.by_ref().take(SILENTS_SHIM_MAX).read_to_end(&mut data);
    let has = |needle: &[u8]| {
        data.windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
    };
    let finds_asis = has(NEEDLES[0]) || has(NEEDLES[1]);
    let loads = has(NEEDLES[2]) || has(NEEDLES[3]);
    let patches = has(NEEDLES[4]) || has(NEEDLES[5]);
    finds_asis && loads && patches
}

/// True when `path`'s file name is one of the proxy names a loader is
/// distributed under.
fn is_known_loader_name(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    ASI_LOADER_NAMES
        .iter()
        .any(|known| name.eq_ignore_ascii_case(std::ffi::OsStr::new(known)))
}

/// Evidence that `path` is an ASI loader, if any.
///
/// Export names are read with seeks (cheap even for huge game DLLs). The content
/// checks only run for a file with one of the proxy names loaders ship under, so
/// scanning a game folder never reads every large DLL in it.
pub fn asi_loader_evidence(path: &Path) -> Option<LoaderEvidence> {
    if exports_asi_entry(path) {
        return Some(LoaderEvidence::Export);
    }
    if !is_known_loader_name(path) {
        return None;
    }
    if has_loader_product_strings(path) {
        return Some(LoaderEvidence::ProductString);
    }
    if is_silents_loader_shim(path) {
        return Some(LoaderEvidence::Shim);
    }
    None
}

/// Detect an ASI loader already installed in `dir`.
///
/// The known proxy names are checked first, then every other `.dll` in the
/// folder: a loader renamed to an arbitrary module still exports
/// `InitializeASI` (Ultimate ASI Loader exports `IsUltimateASILoader`), so
/// detection does not depend on a particular product name or version resource.
///
/// Only *real* loader evidence counts. A file that merely imports
/// `FindFirstFile`/`LoadLibrary`/`VirtualProtect` is not a loader — `dbghelp.dll`
/// and SecuROM's `ScumLibLEC_Retail.dll` both look like that.
pub fn detect_asi_loader(dir: &Path) -> Option<PathBuf> {
    let mut known: Vec<PathBuf> = Vec::new();
    for name in ASI_LOADER_NAMES {
        let path = dir.join(name);
        if path.is_file() {
            known.push(path);
        }
    }
    if let Some(path) = known
        .iter()
        .find(|path| asi_loader_evidence(path).is_some())
    {
        return Some(path.clone());
    }
    let mut others: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_file()
                        && !known.contains(path)
                        && path
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
                })
                .collect()
        })
        .unwrap_or_default();
    others.sort();
    if let Some(path) = others
        .into_iter()
        .find(|path| asi_loader_evidence(path).is_some())
    {
        return Some(path);
    }
    None
}

/// File name of the ASI loader in `dir` plus the evidence that identified it,
/// for the UI/status line.
pub fn asi_loader_description(dir: &Path) -> Option<String> {
    let path = detect_asi_loader(dir)?;
    let name = path.file_name()?.to_string_lossy().to_string();
    Some(match asi_loader_evidence(&path) {
        Some(evidence) => format!("{name} ({})", evidence.label()),
        None => name,
    })
}

/// A softer signal: a `scripts\` folder or any `.asi` already present.
pub fn has_asi_artifacts(dir: &Path) -> bool {
    if dir.join("scripts").is_dir() {
        return true;
    }
    std::fs::read_dir(dir)
        .map(|it| {
            it.flatten().any(|e| {
                e.path()
                    .extension()
                    .map(|x| x.eq_ignore_ascii_case("asi"))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// Whether ASI delivery is usable for `dir`.
///
/// This deliberately requires a real loader (`InitializeASI` export). A stray
/// `scripts\` folder or some unrelated `.asi` file is **not** proof that our
/// `texmod2.asi` will ever be loaded, and treating it as one made Auto pick ASI
/// in folders where it silently did nothing.
pub fn asi_available(dir: &Path) -> bool {
    detect_asi_loader(dir).is_some()
}

/// Resolve a requested delivery to a concrete method and record why.
///
/// * `Auto` picks direct injection. Its documented order is injection, then ASI
///   (only with a real loader), then the drop-in proxy; the caller walks that
///   chain when injection is unavailable or fails at launch, so `Auto` never
///   silently starts at a lower-priority method.
/// * `Inject`/`Asi`/`DropIn` are honored exactly. If an explicit method cannot
///   run, the plan carries a `blocker`; the caller reports it instead of
///   silently switching.
pub fn plan(dir: &Path, requested: Delivery, asi_override: bool) -> Plan {
    let loader = detect_asi_loader(dir);
    let asi = asi_override || loader.is_some();
    let mut p = match requested {
        Delivery::DropIn => Plan::new(requested, Method::DropIn, "drop-in proxy selected"),
        Delivery::Inject => Plan::new(requested, Method::Inject, "direct injection selected"),
        Delivery::Asi => {
            if asi {
                let note = match &loader {
                    Some(path) => format!("ASI loader detected ({})", path.display()),
                    None => "ASI forced by override (no loader detected)".into(),
                };
                Plan::new(requested, Method::Asi, note)
            } else {
                Plan::new(requested, Method::Asi, "ASI requested")
                    .blocked("no ASI loader (InitializeASI export) in the game folder")
            }
        }
        Delivery::Auto => Plan::new(
            requested,
            Method::Inject,
            "auto: direct injection (falls back to ASI, then the drop-in proxy)",
        ),
    };
    p.asi_available = asi;
    p
}

/// The method `Auto` tries after `failed` could not run, if any.
///
/// This is the `Inject > ASI > DropIn` order: ASI is only eligible with a real
/// loader (or a deliberate override), and the drop-in proxy is represented by
/// `None` because it is the caller's final step.
pub fn next_auto_method(dir: &Path, failed: Method, asi_override: bool) -> Option<Method> {
    match failed {
        Method::Inject if asi_override || asi_available(dir) => Some(Method::Asi),
        _ => None,
    }
}

/// Resolve a requested delivery for a **permanent install**.
///
/// This differs from [`plan`] in one place: an install has to leave a file
/// behind, so `Auto` picks ASI when a real loader is present and the drop-in
/// proxy otherwise (it never resolves to injection, which writes nothing).
/// Explicit choices are still honored exactly.
pub fn plan_install(dir: &Path, requested: Delivery, asi_override: bool) -> Plan {
    if requested != Delivery::Auto {
        return plan(dir, requested, asi_override);
    }
    let loader = detect_asi_loader(dir);
    let asi = asi_override || loader.is_some();
    let mut p = if asi {
        let note = match &loader {
            Some(path) => format!("auto install: ASI loader detected ({})", path.display()),
            None => "auto install: ASI forced by override".into(),
        };
        Plan::new(requested, Method::Asi, note)
    } else {
        Plan::new(
            requested,
            Method::DropIn,
            "auto install: no ASI loader; drop-in proxy",
        )
    };
    p.asi_available = asi;
    p
}

/// Check the prerequisites the chosen method needs beyond the plan itself.
/// Returns a human-readable error; never changes the method.
pub fn validate(plan: &Plan, dir: &Path, prereq: &Prerequisites<'_>) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("game folder not found: {}", dir.display()));
    }
    if let Some(why) = &plan.blocker {
        return Err(why.clone());
    }
    if prereq.proxy.is_none() {
        return Err(
            "proxy DLL not found (build texmod_dx9.dll for the game's architecture: \
             i686-pc-windows-msvc or x86_64-pc-windows-msvc)"
                .into(),
        );
    }
    match plan.method {
        Method::Asi => {
            // `asi_available` is true for a detected loader *or* a deliberate
            // override; either way the plan already refused a plain explicit ASI
            // request without a loader.
            if !plan.asi_available {
                return Err(
                    "ASI requires a loader with an InitializeASI export in the game folder".into(),
                );
            }
        }
        Method::Inject => {
            if !prereq.helper {
                return Err(
                    "texmod-inject.exe for the game's architecture not found (build \
                     tools/texmod-inject for i686-pc-windows-msvc or x86_64-pc-windows-msvc)"
                        .into(),
                );
            }
        }
        Method::DropIn => {}
    }
    Ok(())
}

/// Copy `proxy_src` into `dir` as `texmod2.asi`. Refuses to overwrite a foreign
/// `texmod2.asi` (only our own file is replaced, so nothing is lost).
pub fn install_asi(dir: &Path, proxy_src: &Path) -> std::io::Result<PathBuf> {
    if !is_texmod_proxy(proxy_src) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "proxy source is not a TexMod2 proxy",
        ));
    }
    let target = dir.join(ASI_FILE);
    if target.exists() && !is_texmod_proxy(&target) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "texmod2.asi already exists and is not a TexMod2 file",
        ));
    }
    std::fs::copy(proxy_src, &target)?;
    Ok(target)
}

/// Byte strings embedded in the proxy DLL: the installer patches OFF to ON in
/// its copy so the installed `.asi`/`d3d9.dll` carries portable mode itself.
pub const PORTABLE_FLAG_OFF: &[u8] = texmod_core::identity::PORTABLE_FLAG_OFF;
pub const PORTABLE_FLAG_ON: &[u8] = texmod_core::identity::PORTABLE_FLAG_ON;

/// Patch the embedded portable flag in an installed proxy copy.
pub fn mark_portable(path: &Path) -> std::io::Result<()> {
    let bytes = std::fs::read(path)?;
    let bytes = crate::install::arm_portable_bytes(bytes)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Remove our `texmod2.asi` if present (leaves anything else untouched).
pub fn remove_asi(dir: &Path) -> std::io::Result<()> {
    let target = dir.join(ASI_FILE);
    if target.exists() && is_texmod_proxy(&target) {
        std::fs::remove_file(&target)?;
    }
    Ok(())
}

/// Name of the drop-in proxy and its backup.
pub const PROXY_FILE: &str = "d3d9.dll";
pub const PROXY_BACKUP: &str = "d3d9.dll.texmod2-backup";

/// Remove our drop-in `d3d9.dll`, restoring any backed-up original. Our file is
/// only deleted when it is ours (marker), so a foreign `d3d9.dll` a game shipped
/// with is never destroyed. If both a foreign `d3d9.dll` and one of our backups
/// are present, both are left untouched rather than guessing which is right.
pub fn remove_dropin(dir: &Path) -> std::io::Result<()> {
    let dll = dir.join(PROXY_FILE);
    let bak = dir.join(PROXY_BACKUP);
    let ours = dll.exists() && is_texmod_proxy(&dll);
    if ours {
        let _ = std::fs::remove_file(&dll);
    } else if dll.exists() && bak.exists() {
        return Ok(());
    }
    if bak.exists() && std::fs::rename(&bak, &dll).is_err() {
        std::fs::copy(&bak, &dll)?;
        let _ = std::fs::remove_file(&bak);
    }
    Ok(())
}

/// Make the game folder consistent with `method` by removing the artifacts of
/// the *other* deliveries, so exactly one TexMod2 entry point is ever present.
/// This is what prevents a leftover `d3d9.dll` and a new `texmod2.asi` from
/// double-hooking the same device (which crashed the game).
pub fn deactivate_other(dir: &Path, method: Method) -> std::io::Result<()> {
    if method != Method::DropIn {
        remove_dropin(dir)?;
    }
    if method != Method::Asi {
        remove_asi(dir)?;
    }
    Ok(())
}

/// True when the PE image at `path` exports `name`.
pub fn pe_has_export(path: &Path, name: &str) -> bool {
    crate::pe::has_export(path, name)
}

#[cfg(test)]
mod tests {
    #[test]
    fn mark_portable_patches_the_embedded_flag() {
        let dir = std::env::temp_dir().join(format!("texmod2-mark-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("proxy.dll");
        let mut data = b"junk".to_vec();
        data.extend_from_slice(super::PORTABLE_FLAG_OFF);
        data.extend_from_slice(b"tail");
        std::fs::write(&path, &data).unwrap();
        super::mark_portable(&path).unwrap();
        let patched = std::fs::read(&path).unwrap();
        assert!(patched
            .windows(super::PORTABLE_FLAG_ON.len())
            .any(|w| w == super::PORTABLE_FLAG_ON));
        assert!(!patched
            .windows(super::PORTABLE_FLAG_OFF.len())
            .any(|w| w == super::PORTABLE_FLAG_OFF));
        assert!(super::mark_portable(&path).is_err(), "already patched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    #[test]
    fn parse_round_trips() {
        assert_eq!(Delivery::parse("auto"), Delivery::Auto);
        assert_eq!(Delivery::parse("INJECT"), Delivery::Inject);
        assert_eq!(Delivery::parse("asi"), Delivery::Asi);
        assert_eq!(Delivery::parse("drop-in"), Delivery::DropIn);
        assert_eq!(Delivery::parse("nonsense"), Delivery::Auto);
        for d in Delivery::ALL {
            assert_eq!(Delivery::parse(d.as_str()), d);
        }
    }

    #[test]
    fn auto_prefers_injection_then_asi_then_drop_in() {
        let dir = std::env::temp_dir().join(format!("texmod2-deliv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Auto starts at the top of the order even without a loader: injection
        // writes no files and works for every game the proxy supports.
        assert_eq!(plan(&dir, Delivery::Auto, false).method, Method::Inject);
        assert_eq!(plan(&dir, Delivery::Inject, false).method, Method::Inject);
        assert_eq!(plan(&dir, Delivery::DropIn, false).method, Method::DropIn);
        // ...and remains injection-first when a loader is present.
        std::fs::write(
            dir.join("dinput8.dll"),
            crate::pe::test_pe_with_export("InitializeASI"),
        )
        .unwrap();
        assert_eq!(plan(&dir, Delivery::Auto, false).method, Method::Inject);
        // The chain after a failed injection is ASI (loader present), then proxy.
        assert_eq!(
            next_auto_method(&dir, Method::Inject, false),
            Some(Method::Asi)
        );
        assert_eq!(next_auto_method(&dir, Method::Asi, false), None);
        std::fs::remove_file(dir.join("dinput8.dll")).unwrap();

        // An explicit ASI request is honored, but blocked rather than silently
        // rewritten to injection.
        let explicit = plan(&dir, Delivery::Asi, false);
        assert_eq!(explicit.method, Method::Asi);
        assert!(explicit.blocker.is_some());
        assert!(explicit.describe().contains("requested asi"));
        assert!(explicit.describe().contains("resolved asi"));
        // ...unless the user forces it.
        let forced = plan(&dir, Delivery::Asi, true);
        assert_eq!(forced.method, Method::Asi);
        assert!(forced.blocker.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Injection used to be switched off for GTA SA by file name. It is a
    /// normal game now: `Auto` and an explicit `Inject` both inject it.
    #[test]
    fn gta_sa_is_not_special_cased() {
        let dir = std::env::temp_dir().join(format!("texmod2-gta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["gta_sa.exe", "gta-sa.exe"] {
            std::fs::write(dir.join(name), b"MZ").unwrap();
            assert_eq!(plan(&dir, Delivery::Auto, false).method, Method::Inject);
            assert_eq!(plan(&dir, Delivery::Inject, false).method, Method::Inject);
            assert_eq!(plan(&dir, Delivery::Inject, true).method, Method::Inject);
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_install_prefers_asi_then_drop_in() {
        let dir = std::env::temp_dir().join(format!("texmod2-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Without a loader Auto installs the drop-in proxy (never injection).
        let auto = plan_install(&dir, Delivery::Auto, false);
        assert_eq!(auto.method, Method::DropIn);
        assert!(auto.blocker.is_none());
        assert!(auto.describe().contains("auto install"));
        // A deliberate override still resolves to ASI.
        assert_eq!(plan_install(&dir, Delivery::Auto, true).method, Method::Asi);
        // Explicit choices are untouched.
        assert_eq!(
            plan_install(&dir, Delivery::Inject, false).method,
            Method::Inject
        );
        assert_eq!(
            plan_install(&dir, Delivery::DropIn, false).method,
            Method::DropIn
        );
        assert!(plan_install(&dir, Delivery::Asi, false).blocker.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_dropin_never_destroys_foreign_files() {
        let dir = std::env::temp_dir().join(format!("texmod2-dropin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(PROXY_FILE);
        let bak = dir.join(PROXY_BACKUP);

        // A game's own d3d9.dll is left alone.
        std::fs::write(&dll, b"game dll").unwrap();
        remove_dropin(&dir).unwrap();
        assert_eq!(std::fs::read(&dll).unwrap(), b"game dll");

        // Our file is removed and the original restored.
        let mut ours = TEXMOD_MARKER.to_vec();
        ours.extend_from_slice(b" proxy");
        std::fs::write(&dll, &ours).unwrap();
        std::fs::write(&bak, b"original").unwrap();
        remove_dropin(&dir).unwrap();
        assert_eq!(std::fs::read(&dll).unwrap(), b"original");
        assert!(!bak.exists());

        // If the current file is foreign while a backup exists, keep both.
        std::fs::write(&dll, b"new foreign").unwrap();
        std::fs::write(&bak, b"old original").unwrap();
        remove_dropin(&dir).unwrap();
        assert_eq!(std::fs::read(&dll).unwrap(), b"new foreign");
        assert!(bak.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_a_loader_by_its_export_not_its_name() {
        let dir = std::env::temp_dir().join(format!("texmod2-asi-dll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Renamed loader: not one of the well-known proxy names.
        let loader = dir.join("renamed-proxy.dll");
        std::fs::write(&loader, crate::pe::test_pe_with_export("InitializeASI")).unwrap();
        assert_eq!(detect_asi_loader(&dir), Some(loader.clone()));
        assert_eq!(
            asi_loader_description(&dir).as_deref(),
            Some("renamed-proxy.dll (ASI entry-point export)")
        );
        assert_eq!(asi_loader_evidence(&loader), Some(LoaderEvidence::Export));
        assert!(asi_available(&dir));
        // Ultimate ASI Loader 9.7 does not export InitializeASI; it exports
        // IsUltimateASILoader instead.
        std::fs::write(
            &loader,
            crate::pe::test_pe_with_export("IsUltimateASILoader"),
        )
        .unwrap();
        assert_eq!(detect_asi_loader(&dir), Some(loader.clone()));

        // A DLL exporting something else is not a loader.
        let other = dir.join("other.dll");
        std::fs::write(&other, crate::pe::test_pe_with_export("SomethingElse")).unwrap();
        std::fs::remove_file(&loader).unwrap();
        assert_eq!(detect_asi_loader(&dir), None);
        assert!(!asi_available(&dir));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_silents_loader_renamed_to_vorbisfile() {
        let dir = std::env::temp_dir().join(format!("texmod2-asi-vorbis-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let loader = dir.join("vorbisfile.dll");
        std::fs::write(
            &loader,
            b"MZ packed stub FindFirstFileA FindNextFileA LoadLibraryA GetProcAddress VirtualProtect",
        )
        .unwrap();
        std::fs::write(dir.join("PortableGTA.asi"), b"fake").unwrap();
        assert_eq!(detect_asi_loader(&dir), Some(loader.clone()));
        assert_eq!(asi_loader_evidence(&loader), Some(LoaderEvidence::Shim));
        assert_eq!(
            asi_loader_description(&dir).as_deref(),
            Some("vorbisfile.dll (Silent's ASI Loader signature)")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `dbghelp.dll` and SecuROM's `ScumLibLEC_Retail.dll` import
    /// `FindFirstFile`/`LoadLibrary`/`VirtualProtect` like Silent's loader does.
    /// They are not ASI loaders, and treating them as one made `Auto` install
    /// `texmod2.asi` where nothing would ever load it (and made the delivery
    /// selector look "stuck on ASI").
    #[test]
    fn dbghelp_and_securom_shims_are_not_asi_loaders() {
        let dir = std::env::temp_dir().join(format!("texmod2-asi-false-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["dbghelp.dll", "ScumLibLEC_Retail.dll"] {
            std::fs::write(
                dir.join(name),
                b"MZ FindFirstFileA FindNextFileA LoadLibraryA GetProcAddress VirtualProtect",
            )
            .unwrap();
        }
        assert_eq!(detect_asi_loader(&dir), None);
        assert!(!asi_available(&dir));
        assert_eq!(asi_loader_description(&dir), None);
        // Auto injects and its fallback chain goes straight to the drop-in proxy.
        assert_eq!(plan(&dir, Delivery::Auto, false).method, Method::Inject);
        assert_eq!(next_auto_method(&dir, Method::Inject, false), None);
        // An explicit ASI request is reported as blocked instead of writing a
        // file that would never load.
        let explicit = plan(&dir, Delivery::Asi, false);
        assert_eq!(explicit.method, Method::Asi);
        assert!(explicit.blocker.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A real system `dinput8.dll` / `dsound.dll` is large; only the small shim
    /// Silent's loader ships under those names is accepted by the weak test.
    #[test]
    fn a_large_proxy_named_dll_is_not_silents_shim() {
        let dir = std::env::temp_dir().join(format!("texmod2-asi-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut data = b"MZ FindFirstFileA LoadLibraryA VirtualProtect".to_vec();
        data.resize(600 * 1024, 0);
        std::fs::write(dir.join("vorbisfile.dll"), &data).unwrap();
        assert_eq!(detect_asi_loader(&dir), None);
        assert!(!asi_available(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scripts_dir_alone_does_not_enable_asi() {
        let dir = std::env::temp_dir().join(format!("texmod2-asi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        // A `scripts\` folder is a hint that the user mods the game, not proof
        // that an ASI loader will load texmod2.asi.
        assert!(!asi_available(&dir));
        assert_eq!(plan(&dir, Delivery::Auto, false).method, Method::Inject);
        assert_eq!(next_auto_method(&dir, Method::Inject, false), None);
        assert!(plan(&dir, Delivery::Asi, false).blocker.is_some());
        assert!(validate(
            &plan(&dir, Delivery::Asi, false),
            &dir,
            &Prerequisites {
                proxy: Some(Path::new("proxy.dll")),
                helper: true,
            }
        )
        .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_reports_missing_prerequisites_without_changing_method() {
        let dir = std::env::temp_dir().join(format!("texmod2-val-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let proxy = dir.join("proxy.dll");
        std::fs::write(&proxy, b"x").unwrap();

        let inject = plan(&dir, Delivery::Inject, false);
        let no_proxy = validate(
            &inject,
            &dir,
            &Prerequisites {
                proxy: None,
                helper: true,
            },
        );
        assert!(no_proxy.unwrap_err().contains("proxy"));
        let no_helper = validate(
            &inject,
            &dir,
            &Prerequisites {
                proxy: Some(&proxy),
                helper: false,
            },
        );
        assert!(no_helper.unwrap_err().contains("texmod-inject"));
        assert!(validate(
            &inject,
            &dir,
            &Prerequisites {
                proxy: Some(&proxy),
                helper: true,
            }
        )
        .is_ok());
        assert_eq!(inject.method, Method::Inject);

        // A deliberate override is still honored even without a detected loader.
        let forced = plan(&dir, Delivery::Asi, true);
        assert!(validate(
            &forced,
            &dir,
            &Prerequisites {
                proxy: Some(&proxy),
                helper: false,
            }
        )
        .is_ok());

        let dropin = plan(&dir, Delivery::DropIn, false);
        assert!(validate(
            &dropin,
            &dir,
            &Prerequisites {
                proxy: Some(&proxy),
                helper: false,
            }
        )
        .is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_and_remove_asi_round_trip() {
        let dir = std::env::temp_dir().join(format!("texmod2-asifile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let src = dir.join("proxy-src.dll");
        // Include the marker so our file is recognised.
        let mut fake = TEXMOD_MARKER.to_vec();
        fake.extend_from_slice(b" rest of dll");
        std::fs::write(&src, &fake).unwrap();

        let installed = install_asi(&dir, &src).unwrap();
        assert_eq!(installed, dir.join(ASI_FILE));
        assert!(contains_marker(&installed));
        remove_asi(&dir).unwrap();
        assert!(!installed.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
