//! Direct3D 9 proxy: `d3d9.dll` that wraps the system implementation.
//!
//! Strategy: rather than wrapping every COM method, we call through to the real
//! `d3d9.dll` and patch only the vtable slots we care about:
//!
//! * `IDirect3D9::CreateDevice` / `IDirect3D9Ex::CreateDeviceEx` — to acquire the
//!   device and hook its vtable.
//! * `IDirect3DDevice9::CreateTexture` — to record the (width, height) of each
//!   texture.
//! * `IDirect3DDevice9::SetTexture` — to substitute a replacement when one is
//!   registered for the texture's hash.
//! * `IDirect3DDevice9::EndScene` — reserved for the in-game overlay.
//! * `IDirect3DTexture9::LockRect` / `UnlockRect` — to capture the bytes the game
//!   uploads and compute the texture hash.
//!
//! Everything is fail-open: any failure logs and falls through to the original.
//! The texture hash is TexMod's CRC-32 over `bits_per_pixel * w * h / 8` bytes
//! of the locked level-0 surface; see `docs/re/hash.md`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use texmod_core::hash::texmod_checksum;
use texmod_core::protocol::{ClientMessage, Replacement};
use texmod_core::texture::{
    d3dformat_bits_per_pixel, decode_rgba8, parse_header, wrap_dds, DdsFormat,
};

use crate::win32::{self, DWORD, HRESULT, S_OK, UINT};

// --- vtable slot indices ---------------------------------------------------

const ID3D9_CREATE_DEVICE: usize = 16;
// IDirect3D9Ex adds GetAdapterLUID, GetAdapterModeCountEx, EnumAdapterModesEx,
// CreateDeviceEx, GetAdapterDisplayModeEx. CreateDeviceEx is the 4th of those.
const ID3D9EX_CREATE_DEVICE_EX: usize = 20;

const D3DDEV_RESET: usize = 16;
const D3DDEV_CREATE_TEXTURE: usize = 23;
const D3DDEV_SET_TEXTURE: usize = 65;
const D3DDEV_END_SCENE: usize = 42;
const D3DDEV_PRESENT: usize = 17;
const D3DDEV_UPDATE_SURFACE: usize = 30;
const D3DDEV_UPDATE_TEXTURE: usize = 31;
/// `IDirect3DDevice9::GetSwapChain`.
const D3DDEV_GET_SWAPCHAIN: usize = 14;
/// `IDirect3DSwapChain9::Present`.
const SWAPCHAIN_PRESENT: usize = 3;

const D3DTEX_GET_LEVEL_DESC: usize = 17;
const D3DTEX_GET_SURFACE_LEVEL: usize = 18;
const D3DTEX_LOCK_RECT: usize = 19;
const D3DTEX_UNLOCK_RECT: usize = 20;
/// `IDirect3DResource9::GetType` and the 2D-texture resource type.
const D3DRES_GET_TYPE: usize = 10;
const D3DRTYPE_TEXTURE: u32 = 3;
// IDirect3DSurface9 vtable (after IUnknown): GetContainer=11, GetDesc=12,
// LockRect=13, UnlockRect=14.
const D3DSURF_GET_CONTAINER: usize = 11;
const D3DSURF_GET_DESC: usize = 12;
const D3DSURF_LOCK_RECT: usize = 13;
const D3DSURF_UNLOCK_RECT: usize = 14;

// IID_IDirect3DTexture9 = {85C31227-3DE5-4F00-9B3A-F11AC38C18B5}.
const IID_IDIRECT3DTEXTURE9: [u8; 16] = [
    0x27, 0x12, 0xC3, 0x85, 0xE5, 0x3D, 0x00, 0x4F, 0x9B, 0x3A, 0xF1, 0x1A, 0xC3, 0x8C, 0x18, 0xB5,
];

const D3DLOCK_READONLY: u32 = 0x10;

#[repr(C)]
pub struct D3DLockedRect {
    pub pitch: i32,
    pub bits: *mut c_void,
}

#[repr(C)]
pub struct D3DSurfaceDesc {
    pub format: u32,
    pub resource_type: u32,
    pub usage: u32,
    pub pool: u32,
    pub multi_sample_type: u32,
    pub multi_sample_quality: u32,
    pub width: u32,
    pub height: u32,
}

// The original (system) methods our hooks chain to. Published lock-free so the
// hot hooks (`SetTexture`, `EndScene`, ...) never take the state mutex.
static ORIG_CREATE_DEVICE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_CREATE_DEVICE_EX: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_CREATE_TEXTURE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_SET_TEXTURE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_END_SCENE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_PRESENT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// `IDirect3DSwapChain9::Present` as it was before we patched it.
static ORIG_SWAPCHAIN_PRESENT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_UPDATE_SURFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_UPDATE_TEXTURE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_LOCK_RECT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_UNLOCK_RECT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_GET_SURFACE_LEVEL: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_SURF_LOCK_RECT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_SURF_UNLOCK_RECT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_RESET: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Load an original method pointer (lock-free). A corrupted pointer is logged
/// (once per original) so we can see exactly which one went bad.
macro_rules! orig {
    ($slot:ident) => {{
        let p: *mut c_void = $slot.load(Ordering::Acquire);
        if !is_callable(p) {
            log_bad_orig(stringify!($slot), p as usize);
        }
        p
    }};
}

/// Logs the first time a given original pointer is unusable.
fn log_bad_orig(name: &str, addr: usize) {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    let seen = SEEN.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    let mut g = seen.lock().unwrap_or_else(|e| e.into_inner());
    if g.insert(name.to_string()) {
        append_log(&format!(
            "proxy: {name} is not callable ({addr:#010x}); hook fails open"
        ));
    }
}

/// A function pointer is only safe to call inside the user address space above
/// the null page. A corrupted original, or a vtable slot clobbered by another
/// mod (or a freed object), can read as a bogus value like `0x80000000`; calling
/// it is an instant crash. Every `ORIG_*` call is gated on this and simply skips
/// when the pointer is bad — the "hooks must fail open" rule.
fn is_callable(p: *mut c_void) -> bool {
    let a = p as usize;
    // User-mode code lives in the low half of the address space on both
    // architectures; x64 system DLLs are at 0x7FF... so the old 2 GiB ceiling
    // rejected every real method pointer in a 64-bit process.
    let plausible = if cfg!(target_pointer_width = "64") {
        (0x1000u64..=0x0000_7FFF_FFFF_FFFF).contains(&(a as u64))
    } else {
        (0x1000..0x8000_0000).contains(&a)
    };
    if plausible {
        return true;
    }
    // Log once so we can see which original/vtable slot went bad.
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::AcqRel) {
        append_log(&format!(
            "proxy: refused bad function pointer {a:#010x} (fail-open)"
        ));
    }
    false
}

/// Embedded marker so the host GUI can tell our proxy apart from a game's real
/// `d3d9.dll` before backing anything up.
pub static TEXMOD2_MARKER: [u8; 17] = *b"TEXMOD2PROXYMARK\0";

/// Hash currently associated with a texture pointer (viewport picking).
pub(crate) fn hash_for_texture(ptr: usize) -> Option<u32> {
    state_lock().hashes.get(&ptr).copied()
}

/// Create an A8R8G8B8 texture from BGRA bytes for the viewport picker, with
/// texture capture suspended so the explorer never lists our own UI images.
pub(crate) unsafe fn create_pick_texture(
    device: *mut c_void,
    w: u32,
    h: u32,
    bgra: &[u8],
) -> Option<*mut c_void> {
    let previous = capture_suspended();
    set_capture_suspend(true);
    let texture = create_rgba_texture(device, w, h, bgra);
    set_capture_suspend(previous);
    texture
}

/// Exported only to keep [`TEXMOD2_MARKER`] in the image (a cdylib keeps its
/// exported symbols, so the marker bytes can't be stripped).
#[export_name = "TexMod2Marker"]
#[allow(non_snake_case)]
pub extern "system" fn TexMod2Marker() -> *const u8 {
    TEXMOD2_MARKER.as_ptr()
}

struct LockRec {
    bits: usize,
    pitch: i32,
    /// Whether the lock covered the whole surface (`pRect == NULL`). Only then is
    /// `bits` the surface start and `pitch * rows` fully mapped, so only then can
    /// the bytes be hashed the way TexMod does.
    full_surface: bool,
    /// For a *surface* lock: `(owning texture ptr, width, height, format)`. The
    /// dims come from the surface itself and the owner from `GetContainer` at lock
    /// time, so we never rely on a pointer map that can go stale. The texture is
    /// AddRef'd by `GetContainer` and released on unlock.
    surface: Option<(usize, u32, u32, u32)>,
}

struct State {
    device: *mut c_void,
    /// texture pointer -> (width, height, D3DFORMAT)
    dims: HashMap<usize, (u32, u32, u32)>,
    /// texture pointer -> hash
    hashes: HashMap<usize, u32>,
    /// texture pointer -> captured lock (level 0)
    locks: HashMap<usize, LockRec>,
    /// texture pointer -> uploaded bytes for level 0 (before hashing)
    uploads: HashMap<usize, Vec<u8>>,
    /// When enabled, the first upload for each hash is also written into
    /// `cache_dir` (one DDS per hash) so comparisons can be made without a
    /// running game and without reintroducing replacement data.
    cache_all: bool,
    cache_dir: String,
    /// hash -> replacement DDS bytes
    replacements: HashMap<u32, Arc<Vec<u8>>>,
    /// hash -> created replacement texture
    cache: HashMap<u32, *mut c_void>,
    /// hash -> wall-clock capture time (Unix seconds), for the explorer.
    times: HashMap<u32, u64>,
    hooked_device_vt: usize,
    hooked_texture_vt: usize,
    /// Shared IDirect3DSurface9 vtable we hooked for surface-level uploads.
    hooked_surface_vt: usize,
    /// Textures we have already tried to capture on bind (once each).
    probe_tries: std::collections::HashMap<usize, u32>,
    /// Whether the overlay window is currently shown (toggled by the hotkey / X button).
    osd_visible: bool,
    /// Master switch from the host ("Enable overlay"). When false the overlay is
    /// never injected, never rendered, and the hotkey is ignored.
    overlay_enabled: bool,
    /// In-game key (VK code) that shows/hides the overlay; 0 disables it.
    osd_key: u32,
    /// In-game keys (VK codes) that step the selection; held keys auto-repeat.
    prev_key: u32,
    next_key: u32,
    /// In-game key that re-reads edited packages (`0` disables it).
    reload_key: u32,
    /// Auto-repeat timer per polled control index.
    repeat_next: [Option<std::time::Instant>; 10],
    /// Multi-selection of hashes (explorer), and the primary/last one.
    selected: std::collections::HashSet<u32>,
    primary: u32,
    /// Logging state.
    log_enabled: bool,
    log_save_all: bool,
    log_out_dir: String,
    /// Extraction format shared with the overlay (dds/png/...).
    format: String,
    /// Overlay background opacity percent (100 = fully opaque, lower = more see-through).
    opacity: u32,
    saved: std::collections::HashSet<u32>,
    /// In-game selection: texture pointers in first-seen order, the current
    /// index, and the hashes bound this frame (for the `*` filter).
    order: Vec<usize>,
    seen: std::collections::HashSet<usize>,
    sent_hashes: std::collections::HashSet<u32>,
    drawn: std::collections::HashSet<u32>,
    sel: usize,
    filter_drawn: bool,
    /// Revision of the last accepted filter flag (see `SetFlags.rev`).
    filter_rev: u32,
    /// Configurable log key (0 = VK_RETURN).
    log_key: u32,
    prev_keys: [bool; 10],
    /// Last selection reported to the host over IPC.
    last_sent: Option<(u32, u32, u32)>,
    /// Test-pattern textures cached by (width, height).
    test_cache: HashMap<(u32, u32), *mut c_void>,
    /// Overlay thumbnail textures (our own), cached by hash with (tex, w, h).
    ovl_tex: HashMap<u32, (*mut c_void, u32, u32)>,
    /// Full-resolution preview textures for the selected texture.
    ovl_preview: HashMap<u32, (*mut c_void, u32, u32)>,
    /// Green highlight textures, cached by (original texture pointer, hash).
    tint_cache: HashMap<(usize, u32), *mut c_void>,
    /// Textures we deliberately do not capture: render targets, depth-stencil
    /// surfaces and formats the explorer cannot decode (video luminance
    /// buffers, depth formats, `D3DFMT_NULL`). Streaming games create thousands
    /// of these per session; capturing them filled the list with blank cells
    /// and grew the captured-bytes map without bound.
    junk: std::collections::HashSet<usize>,
}

#[allow(dead_code)]
#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

unsafe impl Send for State {}

/// Poison-tolerant lock: a panic in another thread must never wedge or crash
/// the game, so we recover the inner guard instead of unwrapping.
fn state_lock() -> std::sync::MutexGuard<'static, State> {
    state().lock().unwrap_or_else(|e| e.into_inner())
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(State {
            device: std::ptr::null_mut(),
            dims: HashMap::new(),
            hashes: HashMap::new(),
            locks: HashMap::new(),
            uploads: HashMap::new(),
            cache_all: false,
            cache_dir: String::new(),
            replacements: HashMap::new(),
            cache: HashMap::new(),
            times: HashMap::new(),
            hooked_device_vt: 0,
            hooked_texture_vt: 0,
            hooked_surface_vt: 0,
            probe_tries: std::collections::HashMap::new(),
            osd_visible: false,
            overlay_enabled: false,
            osd_key: texmod_core::protocol::DEFAULT_OVERLAY_KEY,
            prev_key: texmod_core::protocol::DEFAULT_PREV_KEY,
            next_key: texmod_core::protocol::DEFAULT_NEXT_KEY,
            reload_key: texmod_core::protocol::DEFAULT_RELOAD_KEY,
            repeat_next: [None; 10],
            selected: std::collections::HashSet::new(),
            primary: 0,
            log_enabled: false,
            log_save_all: false,
            log_out_dir: String::new(),
            format: "dds".to_string(),
            opacity: 100,
            saved: std::collections::HashSet::new(),
            order: Vec::new(),
            seen: std::collections::HashSet::new(),
            sent_hashes: std::collections::HashSet::new(),
            drawn: std::collections::HashSet::new(),
            sel: 0,
            filter_drawn: false,
            filter_rev: 0,
            log_key: 0,
            prev_keys: [false; 10],
            last_sent: None,
            test_cache: HashMap::new(),
            ovl_tex: HashMap::new(),
            ovl_preview: HashMap::new(),
            tint_cache: HashMap::new(),
            junk: std::collections::HashSet::new(),
        })
    })
}

/// Register/replace the replacement set. `dds` bytes are stored keyed by hash.
pub fn set_replacements(replacements: Vec<Replacement>) {
    if let Ok(mut st) = state().lock() {
        st.replacements.clear();
        for r in replacements {
            st.replacements.insert(r.hash, Arc::new(r.dds));
        }
        // Drop cached textures so they are recreated from the new data.
        st.cache.clear();
        HAS_REPLACEMENTS.store(!st.replacements.is_empty(), Ordering::Release);
        append_log(&format!(
            "proxy: set_replacements n={}",
            st.replacements.len()
        ));
    }
}

/// Identity of the package list last loaded successfully. The host resends
/// `SetPackages` on every greeting refresh (a settings change, a texture pick),
/// and re-reading a multi-hundred-MB `.tpf` in a 32-bit game on each resend is
/// both slow and a real out-of-memory risk, so identical input is a no-op.
static LOADED_PACKAGES: Mutex<Vec<PackageStamp>> = Mutex::new(Vec::new());

/// Paths of the last successfully requested package list, so the in-game
/// reload key / host `Reload` can re-read edited packages without a restart.
static LAST_PACKAGES: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[derive(Clone, PartialEq, Eq)]
struct PackageStamp {
    path: String,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

fn package_stamps(paths: &[String]) -> Vec<PackageStamp> {
    paths
        .iter()
        .map(|p| {
            let meta = std::fs::metadata(p).ok();
            PackageStamp {
                path: p.clone(),
                len: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: meta.and_then(|m| m.modified().ok()),
            }
        })
        .collect()
}

/// Read the given `.tpf` packages and build the replacement map locally, so the
/// texture bytes never cross the IPC pipe. Runs on the IPC thread; the first
/// package wins on hash conflicts.
pub fn set_packages(mut paths: Vec<String>) {
    for path in &mut paths {
        *path = host_path(std::mem::take(path));
    }
    if state_lock().cache_all {
        if !paths.is_empty() {
            append_log(&format!(
                "proxy: cache-originals mode ignores {} package(s)",
                paths.len()
            ));
        }
        paths.clear();
    }
    *LAST_PACKAGES.lock().unwrap_or_else(|e| e.into_inner()) = paths.clone();
    let stamps = package_stamps(&paths);
    let mut loaded = LOADED_PACKAGES.lock().unwrap_or_else(|e| e.into_inner());
    if !stamps.is_empty() && *loaded == stamps && HAS_REPLACEMENTS.load(Ordering::Acquire) {
        append_log(&format!(
            "proxy: set_packages unchanged ({} path(s)); keeping the loaded replacements",
            stamps.len()
        ));
        return;
    }

    let mut map: HashMap<u32, Arc<Vec<u8>>> = HashMap::new();
    let mut failed: Vec<String> = Vec::new();
    for p in &paths {
        let pkg = match texmod_core::package::Package::from_path(std::path::Path::new(p)) {
            Ok(pkg) => pkg,
            Err(e) => {
                append_log(&format!("proxy: set_packages cannot read {p}: {e}"));
                failed.push(p.clone());
                continue;
            }
        };
        for entry in pkg.entries {
            map.entry(entry.hash)
                .or_insert_with(|| Arc::new(entry.data));
        }
    }

    let mut st = state_lock();
    // A resend that read nothing (a transient lock, an out-of-memory read of a
    // huge .tpf) must not throw away a working replacement set.
    if !paths.is_empty()
        && map.is_empty()
        && failed.len() == paths.len()
        && !st.replacements.is_empty()
    {
        let kept = st.replacements.len();
        drop(st);
        append_log(&format!(
            "proxy: set_packages read none of the {} package(s); keeping the previous {} replacement(s)",
            paths.len(),
            kept
        ));
        return;
    }
    st.replacements = map;
    st.cache.clear();
    HAS_REPLACEMENTS.store(!st.replacements.is_empty(), Ordering::Release);
    let entries = st.replacements.len();
    drop(st);
    *loaded = stamps;
    drop(loaded);
    if failed.is_empty() {
        append_log(&format!(
            "proxy: set_packages files={} entries={entries}",
            paths.len()
        ));
    } else {
        append_log(&format!(
            "proxy: set_packages files={} entries={entries} unreadable={}",
            paths.len(),
            failed.len()
        ));
    }
}

/// Force the current package list to be re-read from disk. This is the live
/// "reload edited textures" feature (the original TexMod's comma key): only the
/// changed files are read again, and cached replacement textures are dropped.
pub fn reload_packages() {
    let paths = LAST_PACKAGES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if paths.is_empty() {
        append_log("proxy: reload requested but no packages are loaded");
        return;
    }
    LOADED_PACKAGES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    append_log(&format!("proxy: reloading {} package(s)", paths.len()));
    set_packages(paths);
}

/// Directory of the running executable (the game folder), used for portable
/// package discovery and the default texture export folder.
fn game_dir() -> Option<String> {
    let mut buf = [0u8; 260];
    let n = unsafe { win32::GetModuleFileNameA(std::ptr::null_mut(), buf.as_mut_ptr(), 260) };
    if n == 0 {
        return None;
    }
    let path = String::from_utf8_lossy(&buf[..n as usize]).into_owned();
    std::path::Path::new(&path)
        .parent()
        .map(|p| p.display().to_string())
}

// --- Portable mode ---------------------------------------------------------
//
// An install can be handed to someone else: the proxy DLL plus one or more
// `.tpf` packages in the game folder, with no desktop host running. When no host
// connects shortly after attach (or the installer embedded the portable flag / `TEXMOD2_PORTABLE=1` is
// present) the proxy loads the local packages itself. Portable mode is a pure
// mod applier: no overlay, no hotkeys, no texture capture/preview/dumping and no
// proxy log files unless `TEXMOD2_PORTABLE_DEBUG=1` asks for diagnostics. A
// connected host always wins: it sends its own `SetPackages`/`SetFlags`.

static PORTABLE: AtomicBool = AtomicBool::new(false);
/// Install-time flag embedded in the proxy file itself (the installer patches
/// `TEXMOD2_PORTABLE_OFF` to `TEXMOD2_PORTABLE_ON!` in its copy), so a portable
/// install needs no extra marker file in the game folder.
#[no_mangle]
static mut TEXMOD2_PORTABLE_FLAG: [u8; 20] = *b"TEXMOD2_PORTABLE_OFF";

fn embedded_portable() -> bool {
    let flag = std::ptr::addr_of!(TEXMOD2_PORTABLE_FLAG);
    let current = unsafe { std::ptr::read_volatile(flag) };
    // The installer only swaps the trailing `OFF` for `ON!` (bytes 18..20).
    // Checking just those bytes keeps either 20-byte flag from being embedded a
    // second time in the image (the installer requires exactly one copy).
    current[18] == b'N' && current[19] == b'!'
}
/// Set very early (DllMain) when a portable install is configured, so even
/// pre-delivery log lines (input hook setup) do not create a visible log file.
static PORTABLE_LOG_HINT: AtomicBool = AtomicBool::new(false);
/// Log sink state: 0 = buffering until a host connects or portable activates,
/// 1 = writing to the log file, 2 = dropped (portable quiet install).
static LOG_MODE: AtomicU8 = AtomicU8::new(0);
static LOG_PENDING: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn log_pending() -> &'static Mutex<Vec<String>> {
    LOG_PENDING.get_or_init(|| Mutex::new(Vec::new()))
}

fn logs_quiet() -> bool {
    if std::env::var_os("TEXMOD2_PORTABLE_DEBUG").is_some() {
        return false;
    }
    !crate::ipc::connected() && (PORTABLE_LOG_HINT.load(Ordering::Acquire) || portable_quiet())
}

/// Flush buffered diagnostics when the host connects; drop them for portable.
pub fn flush_pending_logs() {
    if LOG_MODE.load(Ordering::Acquire) != 0 || logs_quiet() {
        return;
    }
    LOG_MODE.store(1, Ordering::Release);
    let lines: Vec<String> =
        std::mem::take(&mut *log_pending().lock().unwrap_or_else(|e| e.into_inner()));
    for line in lines {
        write_log_line(&line);
    }
}

fn drop_pending_logs() {
    if std::env::var_os("TEXMOD2_PORTABLE_DEBUG").is_some() {
        flush_pending_logs();
        return;
    }
    LOG_MODE.store(2, Ordering::Release);
    log_pending()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Portable mode with no host connected: everything user-visible is disabled.
pub(crate) fn portable_quiet() -> bool {
    PORTABLE.load(Ordering::Acquire) && !crate::ipc::connected()
}

fn is_tpf(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tpf"))
}

/// `*.tpf` files found in the usual package folders, sorted for a deterministic
/// load order.
fn discover_tpf(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found: Vec<std::path::PathBuf> = Vec::new();
    for sub in ["", "texmod2\\packages", "packages"] {
        let folder = if sub.is_empty() {
            dir.to_path_buf()
        } else {
            dir.join(sub)
        };
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if is_tpf(&path) {
                found.push(path);
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a
            .display()
            .to_string()
            .eq_ignore_ascii_case(&b.display().to_string()),
    }
}

/// `*.tpf` files the portable install should load. A valid
/// `texmod2.portable.json` next to the game selects the listed relative
/// packages in order (and optionally appends the glob-discovered ones); a
/// missing or invalid config preserves the glob discovery.
pub(crate) fn portable_packages(dir: &std::path::Path) -> Vec<String> {
    let config = std::fs::read(dir.join(texmod_core::portable::PORTABLE_CONFIG_FILE))
        .ok()
        .and_then(|bytes| texmod_core::portable::PortableConfig::parse(&bytes));
    let mut found: Vec<std::path::PathBuf> = Vec::new();
    match config {
        Some(cfg) => {
            for rel in cfg.safe_packages() {
                let path = dir.join(&rel);
                if is_tpf(&path) && path.is_file() && !found.iter().any(|p| same_file(p, &path)) {
                    found.push(path);
                }
            }
            if cfg.auto_discover {
                for path in discover_tpf(dir) {
                    if !found.iter().any(|p| same_file(p, &path)) {
                        found.push(path);
                    }
                }
            }
        }
        None => found = discover_tpf(dir),
    }
    found.into_iter().map(|p| p.display().to_string()).collect()
}

/// Cheap, loader-safe check used from `DllMain` before the delivery worker:
/// suppress proxy logs if this is an embedded/env portable install.
pub fn init_portable_log_hint() {
    if std::env::var_os("TEXMOD2_PORTABLE_DEBUG").is_some()
        || std::env::var_os("TEXMOD2_NO_PORTABLE").is_some()
    {
        return;
    }
    if std::env::var_os("TEXMOD2_PORTABLE").is_some() || embedded_portable() {
        PORTABLE_LOG_HINT.store(true, Ordering::Release);
    }
}

fn activate_portable(dir: &std::path::Path, why: &str) {
    let paths = portable_packages(dir);
    PORTABLE.store(true, Ordering::Release);
    drop_pending_logs();
    // Portable is a mod-only install: make sure nothing user-visible is on.
    if let Ok(mut st) = state().lock() {
        st.overlay_enabled = false;
        st.osd_visible = false;
        st.log_enabled = false;
        st.log_save_all = false;
        st.cache_all = false;
        st.selected.clear();
        st.primary = 0;
    }
    OVERLAY_ACTIVE.store(false, Ordering::Release);
    crate::pick::cancel_scan();
    if !paths.is_empty() {
        set_packages(paths.clone());
    }
    append_log(&format!(
        "portable: {} package(s) loaded ({why})",
        paths.len()
    ));
    for path in &paths {
        append_log(&format!("portable: package {path}"));
    }
}

/// Forced portable installs (embedded flag / env) take effect synchronously,
/// before any log file, overlay or input hook work; called from delivery paths.
pub fn init_portable_early() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        if std::env::var_os("TEXMOD2_NO_PORTABLE").is_some() {
            return;
        }
        let Some(dir) = game_dir() else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        if std::env::var_os("TEXMOD2_PORTABLE").is_some() || embedded_portable() {
            activate_portable(&dir, "embedded");
        }
    });
}

/// Start portable discovery once. Without a marker or env override it waits a
/// moment for a host (the normal GUI/CLI launch) and does nothing if one shows up.
fn start_portable() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        init_portable_early();
        if PORTABLE.load(Ordering::Acquire) {
            return;
        }
        if std::env::var_os("TEXMOD2_NO_PORTABLE").is_some() {
            return;
        }
        let Some(dir) = game_dir() else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::thread::spawn(move || {
            for _ in 0..15 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if crate::ipc::connected() {
                    // The host drives packages and settings from here.
                    return;
                }
            }
            activate_portable(&dir, "no host");
        });
    });
}

/// Default folder the in-game explorer extracts textures into (next to the
/// game executable, matching the desktop UI's "just works" default).
pub fn default_out_dir() -> String {
    match game_dir() {
        Some(d) => format!("{d}\\texmod2_out"),
        None => ".".to_string(),
    }
}

/// Paths sent by a native Linux host use POSIX syntax; under Wine those live
/// on drive `Z:`. Leave Windows paths untouched.
fn host_path(p: String) -> String {
    if p.starts_with('/') {
        format!("Z:{}", p.replace('/', "\\"))
    } else {
        p
    }
}

/// Per-user state directory for the proxy's log and diagnostics:
/// `TEXMOD2_DATA_DIR`, else `%LOCALAPPDATA%\TexMod2` (or `%APPDATA%`), else
/// `%TEMP%\TexMod2`. Never the game folder; created on demand.
fn state_dir() -> std::path::PathBuf {
    let env_dir = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
    };
    let dir = env_dir("TEXMOD2_DATA_DIR")
        .or_else(|| {
            env_dir("LOCALAPPDATA")
                .or_else(|| env_dir("APPDATA"))
                .map(|d| d.join("TexMod2"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("TexMod2"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Directory where opt-in diagnostics (`TEXMOD2_HASHLOG` default) are written:
/// the per-user state dir, never the game folder.
fn diag_dirs() -> &'static Vec<String> {
    static DIRS: OnceLock<Vec<String>> = OnceLock::new();
    DIRS.get_or_init(|| vec![state_dir().display().to_string()])
}

/// Whether diagnostics are enabled (opt-in, so normal modded play does no I/O).
fn debug_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("TEXMOD2_DEBUG").is_some() || std::env::var_os("TEXMOD2_HASHLOG").is_some()
    })
}

/// Force the overlay on regardless of the host flag (for local testing).
fn osd_forced() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if std::env::var_os("TEXMOD2_OSD").is_some() {
            return true;
        }
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("texmod2_osd").exists()))
            .unwrap_or(false)
    })
}

/// Always-on, bounded lifecycle log (`texmod2_proxy.log`) in the per-user state
/// directory (`TEXMOD2_DATA_DIR`, else `%LOCALAPPDATA%\TexMod2`, else
/// `%TEMP%\TexMod2`). Drop-in, ASI and injected deliveries all use the same
/// place, so a normal run never writes into the game folder.
fn log_path() -> Option<&'static str> {
    static PATH: OnceLock<String> = OnceLock::new();
    Some(
        PATH.get_or_init(|| state_dir().join("texmod2_proxy.log").display().to_string())
            .as_str(),
    )
}

static LOG_LINES: AtomicU32 = AtomicU32::new(0);

fn write_log_line(line: &str) {
    use std::io::Write;
    if let Some(path) = log_path() {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn append_log(line: &str) {
    if LOG_LINES.fetch_add(1, Ordering::Relaxed) > 4000 {
        return;
    }
    if logs_quiet() {
        drop_pending_logs();
        return;
    }
    match LOG_MODE.load(Ordering::Acquire) {
        2 => {}
        1 => write_log_line(line),
        _ => {
            let immediate =
                std::env::var_os("TEXMOD2_PORTABLE_DEBUG").is_some() || crate::ipc::connected();
            if immediate {
                LOG_MODE.store(1, Ordering::Release);
                let lines: Vec<String> =
                    std::mem::take(&mut *log_pending().lock().unwrap_or_else(|e| e.into_inner()));
                for buffered in lines {
                    write_log_line(&buffered);
                }
                write_log_line(line);
            } else {
                let mut pending = log_pending().lock().unwrap_or_else(|e| e.into_inner());
                if pending.len() < 400 {
                    pending.push(line.to_string());
                }
            }
        }
    }
}

/// Lifecycle logger used by other proxy modules (e.g. the IPC client).
pub fn log_event(tag: &str) {
    append_log(tag);
}

fn append_hashlog(line: &str) {
    use std::io::Write;
    if !debug_on() {
        return;
    }
    let paths: Vec<String> = match std::env::var("TEXMOD2_HASHLOG").ok() {
        Some(p) => vec![p],
        None => diag_dirs()
            .iter()
            .map(|d| format!("{d}\\texmod2_hashes.txt"))
            .collect(),
    };
    // Build one buffer and issue a single write so concurrent threads (hooks and
    // the vtable monitor) do not interleave partial lines.
    let mut buf = String::with_capacity(line.len() + 1);
    buf.push_str(line);
    buf.push('\n');
    for path in paths {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = f.write_all(buf.as_bytes());
        }
    }
}

/// Record a computed texture hash for validation: `0xHASH|WxH|fmt`.
fn record_hash(hash: u32, w: u32, h: u32, fmt: u32) {
    append_hashlog(&format!("0x{hash:08X}|{w}x{h}|{fmt:#010X}"));
}

/// Record a lifecycle event (e.g. that the proxy loaded into the game).
fn record_event(tag: &str) {
    append_log(&format!("# {tag}"));
}

static EV_DEV: AtomicU32 = AtomicU32::new(0);
static EV_TEX: AtomicU32 = AtomicU32::new(0);
static EV_LOCK: AtomicU32 = AtomicU32::new(0);
static EV_UNLOCK: AtomicU32 = AtomicU32::new(0);
static EV_SETTEX: AtomicU32 = AtomicU32::new(0);
static EV_ENDSCENE: AtomicU32 = AtomicU32::new(0);

/// Fast-path flags read on the `SetTexture` hot path without locking.
static HAS_REPLACEMENTS: AtomicBool = AtomicBool::new(false);
static FILTER_DRAWN: AtomicBool = AtomicBool::new(false);
static TEST_PATTERN: AtomicBool = AtomicBool::new(false);
/// While the in-game overlay renders, ImGui and our own thumbnail textures also
/// call `CreateTexture`/`LockRect` through the hooked vtable. We must not hash
/// those, so capture is suspended for the duration of the overlay frame.
static CAPTURE_SUSPEND: AtomicBool = AtomicBool::new(false);
/// In-world green highlight of the selected texture (see `tint_for`).
static TINT_ON: AtomicBool = AtomicBool::new(true);
/// Hash currently highlighted in-world (0 = none). Read on the SetTexture path.
static TINT_HASH: AtomicU32 = AtomicU32::new(0);
/// Whether the overlay is currently open (read on the DirectInput hot path).
static OVERLAY_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Previous overlay-open state, so DirectInput is (un)grabbed only on change.
static PREV_OSD: AtomicBool = AtomicBool::new(false);
/// Explorer grid cell scale, in percent (50..=200). Overlay-only, not persisted.
static GRID_SCALE: AtomicU32 = AtomicU32::new(100);
static EV_PRESENT: AtomicU32 = AtomicU32::new(0);
static EV_CDEV: AtomicU32 = AtomicU32::new(0);
static EV_TEXREQ: AtomicU32 = AtomicU32::new(0);
static EV_TEST: AtomicU32 = AtomicU32::new(0);
static EV_REPL_NOMATCH: AtomicU32 = AtomicU32::new(0);
static EV_REPL_NOHASH: AtomicU32 = AtomicU32::new(0);
static EV_REPL_OK: AtomicU32 = AtomicU32::new(0);
static EV_REPL_FAIL: AtomicU32 = AtomicU32::new(0);

/// `IID_IDirect3DDevice9Ex`.
#[repr(C)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}
const IID_ID3DDEVICE9EX: Guid = Guid {
    d1: 0xB18B_10CE,
    d2: 0x2649,
    d3: 0x405A,
    d4: [0x87, 0x0F, 0x95, 0xF7, 0x77, 0xD4, 0x31, 0x3A],
};

/// Log the first few occurrences of an event (progress markers).
fn count_event(slot: &AtomicU32, tag: &str, limit: u32) {
    let n = slot.fetch_add(1, Ordering::Relaxed);
    if n < limit {
        append_log(&format!("# {tag} #{n}"));
    }
}

/// Log limit for the per-texture events. A handful is enough to see the shape of
/// a game's texture creation; a streaming game creates thousands. Set
/// `TEXMOD2_LOG_TEXTURES=<n>` to raise it while diagnosing capture problems.
fn tex_log_limit() -> u32 {
    static LIMIT: OnceLock<u32> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("TEXMOD2_LOG_TEXTURES")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(20)
    })
}

// --- In-game controls (parity with TexMod) --------------------------------

const VK_RETURN: i32 = 0x0D;
const VK_NUMPAD_MULTIPLY: i32 = 0x6A;
const VK_NUMPAD_DIVIDE: i32 = 0x6F;
const VK_DECIMAL: i32 = 0x6E;

fn key_down(vk: i32) -> bool {
    (unsafe { win32::GetAsyncKeyState(vk) } as u16 & 0x8000) != 0
}

/// Edge-triggered key check (true once per press).
fn edge(st: &mut State, idx: usize, vk: i32) -> bool {
    let down = key_down(vk);
    let was = st.prev_keys[idx];
    st.prev_keys[idx] = down;
    down && !was
}

/// Auto-repeating key: true on press, then every `PERIOD` while held (after
/// `DELAY`). Used so +/- can be held instead of tapped.
fn key_repeat(st: &mut State, idx: usize, vk: i32) -> bool {
    const DELAY: std::time::Duration = std::time::Duration::from_millis(350);
    const PERIOD: std::time::Duration = std::time::Duration::from_millis(70);
    let down = key_down(vk);
    let was = st.prev_keys[idx];
    st.prev_keys[idx] = down;
    if !down {
        st.repeat_next[idx] = None;
        return false;
    }
    let now = std::time::Instant::now();
    if !was {
        st.repeat_next[idx] = Some(now + DELAY);
        return true;
    }
    match st.repeat_next[idx] {
        Some(t) if now >= t => {
            st.repeat_next[idx] = Some(now + PERIOD);
            true
        }
        _ => false,
    }
}

fn select_step(st: &mut State, dir: i32) {
    let n = st.order.len();
    if n == 0 {
        return;
    }
    let mut i = st.sel.min(n - 1);
    for _ in 0..n {
        i = (i as i32 + dir).rem_euclid(n as i32) as usize;
        let drawn = st
            .order
            .get(i)
            .and_then(|p| st.hashes.get(p))
            .is_some_and(|h| st.drawn.contains(h));
        if !st.filter_drawn || drawn {
            break;
        }
    }
    st.sel = i;
    // Numpad stepping also makes the stepped texture the (single) selection.
    if let Some(&h) = st.order.get(i).and_then(|p| st.hashes.get(p)) {
        st.primary = h;
        st.selected.clear();
        st.selected.insert(h);
    }
}

/// Save the currently selected texture as a DDS (logging mode).
fn save_selected(st: &State) {
    if portable_quiet() || !st.log_enabled || st.log_out_dir.is_empty() {
        return;
    }
    let Some(&ptr) = st.order.get(st.sel) else {
        return;
    };
    let (Some(&hash), Some(&(w, h, fmt)), Some(bytes)) =
        (st.hashes.get(&ptr), st.dims.get(&ptr), st.uploads.get(&ptr))
    else {
        return;
    };
    if let Some(df) = d3dfmt_to_dds(fmt) {
        let _ = save_captured_texture(&st.log_out_dir, hash, w, h, df, bytes);
    }
}

/// Poll the in-game controls once per frame (numpad +/-/*///, log key).
fn handle_input() {
    if portable_quiet() {
        let mut st = state_lock();
        st.osd_visible = false;
        return;
    }
    let mut st = state_lock();
    let mut nav = false;
    let mut filter_changed = false;
    // Configurable +/- keys; holding them auto-repeats.
    let next_key = st.next_key as i32;
    let prev_key = st.prev_key as i32;
    if next_key != 0 && key_repeat(&mut st, 0, next_key) {
        select_step(&mut st, 1);
        nav = true;
    }
    if prev_key != 0 && key_repeat(&mut st, 1, prev_key) {
        select_step(&mut st, -1);
        nav = true;
    }
    if edge(&mut st, 2, VK_NUMPAD_MULTIPLY) {
        let enabled = !st.filter_drawn;
        st.filter_drawn = enabled;
        if enabled {
            st.drawn.clear();
        }
        st.filter_rev = st.filter_rev.saturating_add(1);
        FILTER_DRAWN.store(enabled, Ordering::Release);
        filter_changed = true;
    }
    if edge(&mut st, 3, VK_NUMPAD_DIVIDE) {
        st.sel = 0;
        st.cache.clear();
        st.selected.clear();
        let primary = st
            .order
            .first()
            .and_then(|p| st.hashes.get(p))
            .copied()
            .unwrap_or(0);
        st.primary = primary;
        if primary != 0 {
            st.selected.insert(primary);
        }
        nav = true;
    }
    if edge(&mut st, 4, VK_DECIMAL) {
        st.cache.clear();
    }
    // The original TexMod's comma key: re-read the package list so edited
    // textures appear without restarting the game. Deferred until the state lock
    // is released (reloading takes the same lock).
    let reload_key = st.reload_key as i32;
    let reload = reload_key != 0 && edge(&mut st, 7, reload_key);
    let log_key = if st.log_key == 0 {
        VK_RETURN
    } else {
        st.log_key as i32
    };
    if edge(&mut st, 5, log_key) {
        save_selected(&st);
    }

    // Configurable hotkey shows/hides the explorer overlay. Only when the host
    // has enabled the overlay (or a local test forces it) — otherwise the overlay
    // is not injected and cannot be opened.
    if st.overlay_enabled || osd_forced() {
        let osd_key = st.osd_key as i32;
        if osd_key != 0 && edge(&mut st, 6, osd_key) {
            st.osd_visible = !st.osd_visible;
            if !st.osd_visible {
                drop(st);
                crate::pick::cancel_scan();
                st = state_lock();
            }
            // Keep the selection (and the in-world highlight) across open/close:
            // the user selected a texture to work on, and closing the overlay to
            // look at it in-game then reopening must not lose it.
            append_log(&format!(
                "proxy: overlay hotkey -> {}",
                if st.osd_visible { "shown" } else { "hidden" }
            ));
        }
    } else {
        st.osd_visible = false;
    }

    // Report the selection to the host when it changes.
    let total = st.order.len();
    let sel = if total == 0 { 0 } else { st.sel.min(total - 1) };
    let hash = st
        .order
        .get(sel)
        .and_then(|p| st.hashes.get(p))
        .copied()
        .unwrap_or(0);
    let cur = (
        hash,
        if total == 0 { 0 } else { (sel + 1) as u32 },
        total as u32,
    );
    if nav {
        // Numpad navigation also highlights the selected texture in-world.
        TINT_HASH.store(hash, Ordering::Release);
    }
    if st.last_sent != Some(cur) {
        st.last_sent = Some(cur);
        crate::ipc::send(ClientMessage::Selection {
            hash: cur.0,
            index: cur.1,
            count: cur.2,
        });
    }
    drop(st);
    if filter_changed {
        push_overlay_settings();
    }
    if reload {
        // Re-reading a large package must not stall the render thread.
        std::thread::spawn(reload_packages);
    }
}

/// Dump the exact bytes we hashed (level-0 LockRect surface) for offline
/// validation. Off unless `TEXMOD2_SURFACEDIR` is set, so normal play does no
/// per-texture disk I/O.
fn dump_surface(hash: u32, w: u32, h: u32, fmt: u32, data: &[u8]) {
    if portable_quiet() {
        return;
    }
    let Ok(dir) = std::env::var("TEXMOD2_SURFACEDIR") else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(format!("{dir}\\{hash:08X}_{w}x{h}_{fmt:08X}.bin"), data);
}

/// Toggle the overlay `*` filter and the replace overlay.
///
/// Enabling the overlay does **not** open it: it stays hidden until the in-game
/// hotkey is pressed (or the GUI asks to highlight something). Disabling it
/// force-hides the window.
pub fn set_flags(filter_drawn: bool, opacity: u32, replace_overlay: bool, rev: u32) {
    let quiet = portable_quiet();
    let replace_overlay = replace_overlay && !quiet;
    let filter_drawn = filter_drawn && !quiet;
    let mut effective = filter_drawn;
    if let Ok(mut st) = state().lock() {
        if rev >= st.filter_rev {
            // Enabling the filter starts a fresh frame set: only textures bound
            // from now on count as "drawn".
            if filter_drawn && !st.filter_drawn {
                st.drawn.clear();
            }
            st.filter_drawn = filter_drawn;
            st.filter_rev = rev;
        }
        effective = st.filter_drawn;
        st.opacity = opacity.clamp(1, 100);
        st.overlay_enabled = replace_overlay;
        if !replace_overlay {
            st.osd_visible = false;
        }
    }
    FILTER_DRAWN.store(effective, Ordering::Release);
    // Log the overlay switch once per change: "the overlay does nothing" reports
    // need to distinguish "host disabled it" from "the hotkey never arrived".
    static LAST: AtomicBool = AtomicBool::new(false);
    if LAST.swap(replace_overlay, Ordering::AcqRel) != replace_overlay {
        append_log(&format!(
            "proxy: overlay {} (host flag)",
            if replace_overlay {
                "enabled"
            } else {
                "disabled"
            }
        ));
    }
}

/// Highlight `hash` green in-world (the GUI Textures tab's "Highlight in-game").
pub fn set_highlight(hash: u32, enabled: bool) {
    TINT_ON.store(enabled, Ordering::Release);
    if enabled && hash != 0 {
        // Selecting from the GUI also selects it in the overlay's list.
        overlay_select(hash, false);
    } else {
        TINT_HASH.store(0, Ordering::Release);
    }
    append_log(&format!(
        "proxy: highlight {} (0x{hash:08X})",
        if enabled { "on" } else { "off" }
    ));
}

/// Enable/disable the solid-colour test pattern (debug aid).
pub fn set_test_pattern(enabled: bool) {
    append_log(&format!("proxy: set_test_pattern={enabled}"));
    TEST_PATTERN.store(enabled, Ordering::Release);
    if !enabled {
        if let Ok(mut st) = state().lock() {
            st.test_cache.clear();
        }
    }
}

/// Configure in-game texture logging.
#[allow(clippy::too_many_arguments)]
pub fn set_cache(enabled: bool, dir: String) {
    let enabled = enabled && !portable_quiet();
    let dir = host_path(dir);
    let mut st = state_lock();
    st.cache_all = enabled;
    st.cache_dir = dir;
    append_log(&format!(
        "proxy: original cache {} dir={}",
        if enabled { "on" } else { "off" },
        st.cache_dir
    ));
    drop(st);
    if enabled {
        // Cache runs must not apply replacements: clear the current set and
        // make the next SetPackages a no-op as long as cache mode stays on.
        set_packages(Vec::new());
    }
}

#[allow(clippy::too_many_arguments)]
pub fn set_logging(
    enabled: bool,
    save_all: bool,
    out_dir: String,
    format: String,
    log_key: u32,
    overlay_key: u32,
    prev_key: u32,
    next_key: u32,
    reload_key: u32,
) {
    if portable_quiet() {
        return;
    }
    let out_dir = if out_dir.is_empty() {
        default_out_dir()
    } else {
        host_path(out_dir)
    };
    if let Ok(mut st) = state().lock() {
        st.log_enabled = enabled;
        st.log_save_all = save_all;
        st.log_out_dir = out_dir;
        if !format.is_empty() {
            st.format = format;
        }
        st.log_key = log_key;
        st.osd_key = overlay_key;
        st.prev_key = prev_key;
        st.next_key = next_key;
        st.reload_key = reload_key;
    }
}

// --- Overlay <-> GUI settings sync -----------------------------------------

/// Format/dir/flags the overlay shares with the GUI, pushed on change.
pub fn overlay_format() -> String {
    state_lock().format.clone()
}

pub fn overlay_dir() -> String {
    state_lock().log_out_dir.clone()
}

/// `which`: 0 = filter-to-drawn, 2 = save-all, 3 = test-pattern.
pub fn overlay_flag(which: u32) -> bool {
    match which {
        0 => state_lock().filter_drawn,
        2 => state_lock().log_save_all,
        3 => TEST_PATTERN.load(Ordering::Acquire),
        _ => false,
    }
}

pub fn overlay_opacity() -> u32 {
    state_lock().opacity.clamp(1, 100)
}

pub fn set_overlay_opacity(pct: u32) {
    state_lock().opacity = pct.clamp(1, 100);
    push_overlay_settings();
}

pub fn set_overlay_format(format: String) {
    if !format.is_empty() {
        state_lock().format = format;
    }
    push_overlay_settings();
}

pub fn set_overlay_dir(dir: String) {
    state_lock().log_out_dir = dir;
    push_overlay_settings();
}

pub fn set_overlay_flag(which: u32, value: bool) {
    match which {
        0 => {
            let mut st = state_lock();
            let changed = st.filter_drawn != value;
            st.filter_drawn = value;
            if changed {
                st.filter_rev = st.filter_rev.saturating_add(1);
            }
            // Start from an empty set so the filter shows what is drawn *from
            // now on* rather than everything bound since the process started.
            if value {
                st.drawn.clear();
            }
            drop(st);
            FILTER_DRAWN.store(value, Ordering::Release);
        }
        2 => state_lock().log_save_all = value,
        3 => TEST_PATTERN.store(value, Ordering::Release),
        _ => {}
    }
    push_overlay_settings();
}

fn push_overlay_settings() {
    let (format, out_dir, filter_drawn, opacity, save_all, test_pattern, rev) = {
        let st = state_lock();
        (
            st.format.clone(),
            st.log_out_dir.clone(),
            st.filter_drawn,
            st.opacity.clamp(1, 100),
            st.log_save_all,
            TEST_PATTERN.load(Ordering::Acquire),
            st.filter_rev,
        )
    };
    crate::ipc::send(ClientMessage::Settings {
        format,
        out_dir,
        filter_drawn,
        opacity,
        save_all,
        test_pattern,
        highlight: TINT_ON.load(Ordering::Acquire),
        rev,
    });
}

// --- In-game explorer (ImGui) model accessors ------------------------------

/// Whether the in-game overlay is currently shown *and enabled* (the host's
/// "Enable overlay" switch, or a local test force).
pub fn osd_enabled() -> bool {
    if portable_quiet() {
        return false;
    }
    if osd_forced() {
        return true;
    }
    let st = state_lock();
    st.overlay_enabled && st.osd_visible
}

/// Whether the overlay window is currently open (used to blank game mouse input).
pub fn overlay_active() -> bool {
    !portable_quiet() && OVERLAY_ACTIVE.load(Ordering::Acquire)
}

/// Whether the overlay window is currently shown.
pub fn osd_visible() -> bool {
    if osd_forced() {
        return true;
    }
    let st = state_lock();
    st.overlay_enabled && st.osd_visible
}

/// Show/hide the overlay window (used by the in-game X button). Ignored when the
/// overlay is disabled by the host.
pub fn set_osd_visible(visible: bool) {
    if let Ok(mut st) = state().lock() {
        let visible = visible && (st.overlay_enabled || osd_forced());
        if !visible {
            crate::pick::cancel_scan();
        }
        if st.osd_visible != visible {
            st.osd_visible = visible;
            append_log(&format!(
                "proxy: overlay {}",
                if visible { "shown" } else { "hidden (X)" }
            ));
        }
    }
}

/// Suspend/resume texture capture around the overlay frame (see
/// [`CAPTURE_SUSPEND`]): ImGui's font texture and our own thumbnails are also
/// created through the hooked vtable and must not be hashed.
pub fn set_capture_suspend(on: bool) {
    CAPTURE_SUSPEND.store(on, Ordering::Release);
}

fn capture_suspended() -> bool {
    CAPTURE_SUSPEND.load(Ordering::Acquire)
}

/// Debug kill-switch (`TEXMOD2_NO_CAPTURE`) to disable all texture capture.
fn capture_disabled() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("TEXMOD2_NO_CAPTURE").is_some())
}

/// Debug kill-switch (`TEXMOD2_NO_SURFACE`) for all surface + Update* capture.
fn surface_capture_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TEXMOD2_NO_SURFACE").is_none())
}

/// `UpdateSurface`/`UpdateTexture` capture enabled.
fn update_capture_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TEXMOD2_NO_UPDATE").is_none())
}

/// Surface-vtable (`GetSurfaceLevel` + surface Lock/Unlock) and `UpdateSurface`
/// capture. **Off by default**: in practice these also catch transient/cleared
/// surfaces and overwrite real uploads with garbage (and risk fighting graphics
/// mods), so the safer texture-`LockRect` + `UpdateTexture` + capture-on-bind
/// paths are used. Opt in with `TEXMOD2_SURFVT=1`.
fn surface_vt_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        // Opt-in while the surface path remains experimental. It is required
        // for Source-engine `UpdateSurface` uploads, but also touches
        // renderer-internal surfaces and has caused overlay crashes in HL2.
        std::env::var_os("TEXMOD2_SURFVT").is_some()
    })
}

/// Device-level `UpdateSurface` capture. Source-engine games need this (they
/// upload from a system-memory staging surface), but they do **not** need the
/// more invasive surface-vtable hooks, which are what destabilised HL2's overlay.
fn update_surface_capture_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if std::env::var_os("TEXMOD2_UPDATESURFACE").is_some() {
            return true;
        }
        if std::env::var_os("TEXMOD2_NO_UPDATESURFACE").is_some() {
            return false;
        }
        std::env::current_exe()
            .ok()
            .and_then(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase())
            })
            .is_some_and(|n| {
                ["hl2", "csgo", "portal", "tf", "left4dead", "srcds"]
                    .iter()
                    .any(|p| n.starts_with(p))
            })
    })
}

/// Whether to (re)try capturing `ptr` on this bind: once it is hashed we stop,
/// otherwise retry a few times so transient lock failures don't lose a texture.
fn take_probe_attempt(st: &mut State, ptr: usize) -> bool {
    if st.hashes.contains_key(&ptr) {
        return false;
    }
    let n = st.probe_tries.entry(ptr).or_insert(0);
    if *n >= 16 {
        return false;
    }
    *n += 1;
    true
}

/// Unique captured hashes in first-seen order with `(w, h, fmt, time)`.
pub fn overlay_list() -> Vec<(u32, u32, u32, u32, u64)> {
    let st = state_lock();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for &p in &st.order {
        if let Some(&hash) = st.hashes.get(&p) {
            if st.filter_drawn && !st.drawn.contains(&hash) {
                continue;
            }
            if seen.insert(hash) {
                let (w, h, fmt) = st.dims.get(&p).copied().unwrap_or((0, 0, 0));
                let time = st.times.get(&hash).copied().unwrap_or(0);
                out.push((hash, w, h, fmt, time));
            }
        }
    }
    out
}

/// Hash currently selected in the explorer (the primary/last one; 0 = none).
pub fn overlay_selected() -> u32 {
    state_lock().primary
}

/// Whether `hash` is part of the multi-selection.
pub fn overlay_is_selected(hash: u32) -> bool {
    state_lock().selected.contains(&hash)
}

/// Number of textures in the multi-selection.
pub fn overlay_selected_count() -> u32 {
    state_lock().selected.len() as u32
}

/// Clear the multi-selection.
pub fn overlay_clear_selection() {
    let mut st = state_lock();
    st.selected.clear();
    st.primary = 0;
}

/// Select `hash`. `additive` toggles it in the multi-selection; otherwise the
/// selection is replaced by just `hash`. Also sets the in-world highlight.
pub fn overlay_select(hash: u32, additive: bool) {
    let mut st = state_lock();
    let mut primary = hash;
    if additive {
        if st.selected.contains(&hash) {
            st.selected.remove(&hash);
            primary = st.selected.iter().next().copied().unwrap_or(0);
        } else {
            st.selected.insert(hash);
        }
    } else {
        st.selected.clear();
        if hash != 0 {
            st.selected.insert(hash);
        }
    }
    st.primary = if st.selected.contains(&hash) {
        hash
    } else {
        primary
    };
    if let Some(pos) = st
        .order
        .iter()
        .position(|p| st.hashes.get(p) == Some(&st.primary))
    {
        st.sel = pos;
    }
    drop(st);
    // Highlight the primary selection in-world.
    TINT_HASH.store(primary, Ordering::Release);
}

/// Add every texture between `from` and `to` (in list order) to the selection
/// (Shift+click range select).
pub fn overlay_select_range(from: u32, to: u32) {
    let list = overlay_list();
    let ia = list.iter().position(|e| e.0 == from);
    let ib = list.iter().position(|e| e.0 == to);
    if let (Some(a), Some(b)) = (ia, ib) {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let mut st = state_lock();
        for e in &list[lo..=hi] {
            st.selected.insert(e.0);
        }
        st.primary = to;
        if let Some(pos) = st.order.iter().position(|p| st.hashes.get(p) == Some(&to)) {
            st.sel = pos;
        }
        drop(st);
        TINT_HASH.store(to, Ordering::Release);
    }
}

/// Grid scale percentage (50..=200).
pub fn grid_scale() -> u32 {
    GRID_SCALE.load(Ordering::Acquire).clamp(50, 200)
}

/// Set the grid scale percentage (clamped).
pub fn set_grid_scale(pct: u32) {
    GRID_SCALE.store(pct.clamp(50, 200), Ordering::Release);
}

/// Extract every selected texture in `format` into `dir`.
pub fn extract_selection(format: &str, dir: &str, name: &str) {
    let hashes: Vec<u32> = state_lock().selected.iter().copied().collect();
    // A custom name only makes sense for a single selected texture.
    let single = hashes.len() == 1;
    for h in hashes {
        save_texture(h, format, dir, if single { name } else { "" });
    }
}

/// Whether in-world green highlighting is enabled.
pub fn tint_enabled() -> bool {
    TINT_ON.load(Ordering::Acquire)
}

/// Enable/disable in-world green highlighting (overlay checkbox).
pub fn set_tint_enabled(enabled: bool) {
    TINT_ON.store(enabled, Ordering::Release);
    if !enabled {
        TINT_HASH.store(0, Ordering::Release);
    }
}

/// Create/reuse the overlay preview texture for `hash` (`null` when unavailable).
static THUMB_QUEUE: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();

fn thumb_queue() -> &'static Mutex<Vec<u32>> {
    THUMB_QUEUE.get_or_init(|| Mutex::new(Vec::new()))
}

/// UI-facing thumbnail lookup. Never creates a D3D texture inside the overlay
/// render (creating many/locking textures inside EndScene crashed NFSU2); it
/// only returns an already-built thumbnail or queues the hash for the Present
/// path to build outside the scene.
pub fn overlay_thumb(hash: u32) -> *mut c_void {
    if let Some(&v) = state_lock().ovl_tex.get(&hash) {
        return if v.0.is_null() {
            std::ptr::null_mut()
        } else {
            v.0
        };
    }
    let mut queue = thumb_queue().lock().unwrap_or_else(|e| e.into_inner());
    if !queue.contains(&hash) {
        queue.push(hash);
    }
    std::ptr::null_mut()
}

fn overlay_thumb_create(hash: u32) -> *mut c_void {
    let device = state_lock().device;
    if device.is_null() {
        return std::ptr::null_mut();
    }
    unsafe {
        ovl_texture(device, hash)
            .map(|(t, _, _)| t)
            .unwrap_or(std::ptr::null_mut())
    }
}

/// Build queued thumbnails in small chunks outside the game's scene.
fn prepare_overlay_textures(device: *mut c_void) {
    if device.is_null() {
        return;
    }
    let mut made = 0usize;
    while made < 8 {
        let hash = {
            let mut queue = thumb_queue().lock().unwrap_or_else(|e| e.into_inner());
            match queue.first().copied() {
                Some(h) => {
                    queue.remove(0);
                    h
                }
                None => break,
            }
        };
        let _ = overlay_thumb_create(hash);
        made += 1;
    }
}

/// Create/reuse the full-resolution preview texture for `hash`.
pub fn overlay_preview(hash: u32) -> *mut c_void {
    let device = state_lock().device;
    if device.is_null() {
        return std::ptr::null_mut();
    }
    unsafe {
        preview_texture(device, hash)
            .map(|(t, _, _)| t)
            .unwrap_or(std::ptr::null_mut())
    }
}

/// True for the DXT/BC fourcc formats (surface rows are 4-pixel blocks).
fn is_block_compressed(fmt: u32) -> bool {
    matches!(
        fmt,
        0x3154_5844 // DXT1
            | 0x3254_5844 // DXT2
            | 0x3354_5844 // DXT3
            | 0x3454_5844 // DXT4
            | 0x3554_5844 // DXT5
            | 0x3149_5441 // ATI1
            | 0x3249_5441 // ATI2
    )
}

/// Render targets and depth-stencil surfaces are not authored textures.
fn junk_usage(usage: u32) -> bool {
    // D3DUSAGE_RENDERTARGET | D3DUSAGE_DEPTHSTENCIL
    usage & (0x0000_0001 | 0x0000_0002) != 0
}

/// Whether the explorer can decode, preview and replace `fmt`.
///
/// Formats outside this set (video luminance buffers, depth formats,
/// `D3DFMT_NULL`) would only ever appear as a blank cell, so they are not
/// captured at all.
fn capture_format_supported(fmt: u32) -> bool {
    d3dfmt_to_dds(fmt).is_some()
}

/// Map a D3DFORMAT value to a DDS format we can write.
fn d3dfmt_to_dds(fmt: u32) -> Option<DdsFormat> {
    match fmt {
        0x3154_5844 => Some(DdsFormat::Bc1),               // 'DXT1'
        0x3254_5844 | 0x3354_5844 => Some(DdsFormat::Bc2), // 'DXT2'/'DXT3'
        0x3454_5844 | 0x3554_5844 => Some(DdsFormat::Bc3), // 'DXT4'/'DXT5'
        0x3149_5441 => Some(DdsFormat::Bc4),               // 'ATI1'
        0x3249_5441 => Some(DdsFormat::Bc5),               // 'ATI2'
        21 | 22 => Some(DdsFormat::Rgb32),                 // A8R8G8B8 / X8R8G8B8
        _ => None,
    }
}

/// Write a captured surface as a DDS and append a `texmod.log` line.
fn save_captured_texture(
    dir: &str,
    hash: u32,
    w: u32,
    h: u32,
    fmt: DdsFormat,
    data: &[u8],
) -> bool {
    use std::io::Write;
    use std::path::Path;
    if dir.is_empty() {
        return false;
    }
    let name = format!("0x{hash:08X}.dds");
    let path = Path::new(dir).join(&name);
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let dds = texmod_core::texture::wrap_dds(w, h, fmt, 1, data);
    if std::fs::write(&path, &dds).is_err() {
        return false;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(Path::new(dir).join("texmod.log"))
    {
        let _ = writeln!(f, "0x{hash:08X}|{name}");
    }
    true
}

// --- exports ---------------------------------------------------------------

/// Proxy for `Direct3DCreate9`.
#[export_name = "Direct3DCreate9"]
#[allow(non_snake_case)]
pub extern "system" fn Direct3DCreate9(sdk_version: u32) -> *mut c_void {
    init_portable_early();
    record_event("loaded: Direct3DCreate9");
    crate::ipc::ensure_started();
    // Install the input interception as early as possible: games often create
    // DirectInput devices before the D3D device, and we must patch their IAT
    // entry before they call `DirectInput8Create`.
    if is_owner() {
        crate::dinput::install();
    }
    let create = win32::resolve_system(b"Direct3DCreate9\0");
    if create.is_null() {
        return std::ptr::null_mut();
    }
    let f: extern "system" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(create) };
    let d3d9 = f(sdk_version);
    if !d3d9.is_null() && is_owner() {
        unsafe { install_id3d9_hooks(d3d9, false) };
    }
    d3d9
}

/// Proxy for `Direct3DCreate9Ex`.
#[export_name = "Direct3DCreate9Ex"]
#[allow(non_snake_case, clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn Direct3DCreate9Ex(sdk_version: u32, out: *mut *mut c_void) -> HRESULT {
    init_portable_early();
    record_event("loaded: Direct3DCreate9Ex");
    crate::ipc::ensure_started();
    if is_owner() {
        crate::dinput::install();
    }
    let create = win32::resolve_system(b"Direct3DCreate9Ex\0");
    if create.is_null() {
        return -1;
    }
    let f: extern "system" fn(u32, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(create) };
    let hr = f(sdk_version, out);
    if hr == S_OK && !out.is_null() && unsafe { !(*out).is_null() } && is_owner() {
        unsafe { install_id3d9_hooks(*out, true) };
    }
    hr
}

// --- d3d9 export parity (drop-in mode) --------------------------------------
//
// A drop-in `d3d9.dll` must satisfy **every** import the game makes from
// d3d9.dll: the loader resolves the executable's imports *before* any of our
// code runs, so one missing name kills the process with
// STATUS_ENTRYPOINT_NOT_FOUND (0xC0000139) and leaves no TexMod2 log at all.
// UE3 titles (DmC: Devil May Cry, for instance) import the PIX markers
// `D3DPERF_*`; forward them (and the D3D9On12 factories) to the real library.

/// Forward an export to the system `d3d9.dll` (resolved once, fail-open).
fn forwarded(export: &[u8]) -> Option<usize> {
    let p = win32::resolve_system(export);
    (!p.is_null()).then_some(p as usize)
}

#[export_name = "D3DPERF_BeginEvent"]
#[allow(non_snake_case)]
pub extern "system" fn D3DPERF_BeginEvent(color: u32, name: *const u16) -> i32 {
    static P: OnceLock<usize> = OnceLock::new();
    let p = *P.get_or_init(|| forwarded(b"D3DPERF_BeginEvent\0").unwrap_or(0));
    if p == 0 {
        return 0;
    }
    let f: extern "system" fn(u32, *const u16) -> i32 = unsafe { std::mem::transmute(p) };
    f(color, name)
}

#[export_name = "D3DPERF_EndEvent"]
#[allow(non_snake_case)]
pub extern "system" fn D3DPERF_EndEvent() -> i32 {
    static P: OnceLock<usize> = OnceLock::new();
    let p = *P.get_or_init(|| forwarded(b"D3DPERF_EndEvent\0").unwrap_or(0));
    if p == 0 {
        return 0;
    }
    let f: extern "system" fn() -> i32 = unsafe { std::mem::transmute(p) };
    f()
}

#[export_name = "D3DPERF_SetMarker"]
#[allow(non_snake_case)]
pub extern "system" fn D3DPERF_SetMarker(color: u32, name: *const u16) {
    static P: OnceLock<usize> = OnceLock::new();
    let p = *P.get_or_init(|| forwarded(b"D3DPERF_SetMarker\0").unwrap_or(0));
    if p == 0 {
        return;
    }
    let f: extern "system" fn(u32, *const u16) = unsafe { std::mem::transmute(p) };
    f(color, name)
}

#[export_name = "D3DPERF_SetRegion"]
#[allow(non_snake_case)]
pub extern "system" fn D3DPERF_SetRegion(color: u32, name: *const u16) {
    static P: OnceLock<usize> = OnceLock::new();
    let p = *P.get_or_init(|| forwarded(b"D3DPERF_SetRegion\0").unwrap_or(0));
    if p == 0 {
        return;
    }
    let f: extern "system" fn(u32, *const u16) = unsafe { std::mem::transmute(p) };
    f(color, name)
}

#[export_name = "D3DPERF_QueryRepeatFrame"]
#[allow(non_snake_case)]
pub extern "system" fn D3DPERF_QueryRepeatFrame() -> i32 {
    static P: OnceLock<usize> = OnceLock::new();
    let p = *P.get_or_init(|| forwarded(b"D3DPERF_QueryRepeatFrame\0").unwrap_or(0));
    if p == 0 {
        return 0;
    }
    let f: extern "system" fn() -> i32 = unsafe { std::mem::transmute(p) };
    f()
}

#[export_name = "D3DPERF_SetOptions"]
#[allow(non_snake_case)]
pub extern "system" fn D3DPERF_SetOptions(options: u32) {
    static P: OnceLock<usize> = OnceLock::new();
    let p = *P.get_or_init(|| forwarded(b"D3DPERF_SetOptions\0").unwrap_or(0));
    if p == 0 {
        return;
    }
    let f: extern "system" fn(u32) = unsafe { std::mem::transmute(p) };
    f(options)
}

#[export_name = "D3DPERF_GetStatus"]
#[allow(non_snake_case)]
pub extern "system" fn D3DPERF_GetStatus() -> u32 {
    static P: OnceLock<usize> = OnceLock::new();
    let p = *P.get_or_init(|| forwarded(b"D3DPERF_GetStatus\0").unwrap_or(0));
    if p == 0 {
        return 0;
    }
    let f: extern "system" fn() -> u32 = unsafe { std::mem::transmute(p) };
    f()
}

#[export_name = "Direct3DCreate9On12"]
#[allow(non_snake_case)]
pub extern "system" fn Direct3DCreate9On12(
    sdk_version: u32,
    args: *mut c_void,
    num_args: u32,
) -> *mut c_void {
    static P: OnceLock<usize> = OnceLock::new();
    let p = *P.get_or_init(|| forwarded(b"Direct3DCreate9On12\0").unwrap_or(0));
    if p == 0 {
        return std::ptr::null_mut();
    }
    let f: extern "system" fn(u32, *mut c_void, u32) -> *mut c_void =
        unsafe { std::mem::transmute(p) };
    f(sdk_version, args, num_args)
}

#[export_name = "Direct3DCreate9On12Ex"]
#[allow(non_snake_case)]
pub extern "system" fn Direct3DCreate9On12Ex(
    sdk_version: u32,
    args: *mut c_void,
    num_args: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    static P: OnceLock<usize> = OnceLock::new();
    let p = *P.get_or_init(|| forwarded(b"Direct3DCreate9On12Ex\0").unwrap_or(0));
    if p == 0 {
        return -1;
    }
    let f: extern "system" fn(u32, *mut c_void, u32, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(p) };
    f(sdk_version, args, num_args, out)
}

unsafe fn install_id3d9_hooks(d3d9: *mut c_void, ex: bool) {
    static FACTORY_LOGS: AtomicU32 = AtomicU32::new(0);
    let vt = win32::vtable_of(d3d9);
    // An IDirect3D9Ex object also inherits the plain `CreateDevice` slot, and
    // plenty of games use `Direct3DCreate9Ex` followed by `CreateDevice`. Patch
    // both (when present) so the device is hooked regardless of which factory
    // call the game chose.
    let mut note = String::new();
    if *vt.add(ID3D9_CREATE_DEVICE) != hook_create_device as *mut c_void {
        let old = win32::patch_slot(vt, ID3D9_CREATE_DEVICE, hook_create_device as *mut c_void);
        // Never overwrite an already-set original (a second install would
        // otherwise make the hook chain to itself).
        if ORIG_CREATE_DEVICE.load(Ordering::Acquire).is_null() {
            ORIG_CREATE_DEVICE.store(old, Ordering::Release);
        }
        note.push_str(&format!(
            "CreateDevice was={} patched={}",
            map_addr(old as usize),
            if *vt.add(ID3D9_CREATE_DEVICE) == hook_create_device as *mut c_void {
                "yes"
            } else {
                "NO"
            }
        ));
    } else {
        note.push_str("CreateDevice already hooked");
    }
    if ex && *vt.add(ID3D9EX_CREATE_DEVICE_EX) != hook_create_device_ex as *mut c_void {
        let old = win32::patch_slot(
            vt,
            ID3D9EX_CREATE_DEVICE_EX,
            hook_create_device_ex as *mut c_void,
        );
        if ORIG_CREATE_DEVICE_EX.load(Ordering::Acquire).is_null() {
            ORIG_CREATE_DEVICE_EX.store(old, Ordering::Release);
        }
        note.push_str(&format!(
            " CreateDeviceEx was={} patched={}",
            map_addr(old as usize),
            if *vt.add(ID3D9EX_CREATE_DEVICE_EX) == hook_create_device_ex as *mut c_void {
                "yes"
            } else {
                "NO"
            }
        ));
    }
    if FACTORY_LOGS.fetch_add(1, Ordering::Relaxed) < 4 {
        record_event(&format!("injected: factory {d3d9:p} vt={vt:p} {note}"));
    }
}

// --- Hook-based delivery (injected / ASI) ----------------------------------
//
// When we are *injected* into the game (or loaded as an `.asi` by an ASI
// loader), our module is not the `d3d9.dll` the game imports, so nothing calls
// our exports. Instead we inline-detour the **system** `d3d9.dll` entry points
// — the same technique original TexMod/uMod used (`DetourFunc`) — and run the
// identical device-hook path. This writes no files into the game folder. The
// drop-in proxy (`NO_INJECTION` mode) remains a first-class option and the
// automatic fallback when hooking fails.

/// Trampoline to the original system `Direct3DCreate9` (set by `hook::install`).
static INJECTED_ORIG_CREATE9: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// Trampoline to the original system `Direct3DCreate9Ex`.
static INJECTED_ORIG_CREATE9EX: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// Runs the install exactly once (concurrent callers wait for it).
static INSTALL_ONCE: std::sync::Once = std::sync::Once::new();
/// Whether the injected detour was installed successfully.
static INJECTED_OK: AtomicBool = AtomicBool::new(false);
/// `Direct3DCreate9` / `Direct3DCreate9Ex` calls seen by the detour.
static C9_CALLS: AtomicU32 = AtomicU32::new(0);
static C9EX_CALLS: AtomicU32 = AtomicU32::new(0);
/// Set by `on_device_created`, read by the no-device watchdog.
static DEVICE_CREATED: AtomicBool = AtomicBool::new(false);

/// Process-wide single-instance guard. If a game folder ends up with two TexMod2
/// modules (e.g. a leftover drop-in `d3d9.dll` *and* `texmod2.asi`), the first to
/// attach claims a per-process named mutex; the second sees it already exists and
/// must not install a second set of device hooks (double-hooking clobbers the
/// originals and crashes the game).
/// 0 = unknown, 1 = owner, 2 = secondary.
static INSTANCE: AtomicU8 = AtomicU8::new(0);
const ERROR_ALREADY_EXISTS: u32 = 183;

/// Claim/observe the per-process TexMod2 slot. `true` for the owning instance
/// (installs hooks), `false` for a secondary one (pass-through only). Fail-open:
/// if the mutex cannot be created we treat ourselves as the owner.
pub fn claim_instance() -> bool {
    match INSTANCE.load(Ordering::Acquire) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    let name = format!("TexMod2-{}\0", unsafe { win32::GetCurrentProcessId() });
    let h = unsafe { win32::CreateMutexA(std::ptr::null_mut(), 0, name.as_ptr()) };
    let owner = h.is_null() || unsafe { win32::GetLastError() } != ERROR_ALREADY_EXISTS;
    INSTANCE.store(if owner { 1 } else { 2 }, Ordering::Release);
    append_log(&format!(
        "delivery: instance {}",
        if owner {
            "owner"
        } else {
            "secondary (skipping hooks)"
        }
    ));
    owner
}

pub(crate) fn is_owner() -> bool {
    match INSTANCE.load(Ordering::Acquire) {
        1 => true,
        2 => false,
        _ => claim_instance(),
    }
}

/// Wrapper the system `Direct3DCreate9` is detoured to when injected/ASI.
extern "system" fn injected_d3d_create9(sdk_version: u32) -> *mut c_void {
    let call = C9_CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    record_event(&format!(
        "injected: Direct3DCreate9 call #{call} thread=0x{:X}",
        unsafe { win32::GetCurrentThreadId() }
    ));
    start_device_watchdog();
    crate::ipc::ensure_started();
    if is_owner() {
        crate::dinput::install();
    }
    let orig = INJECTED_ORIG_CREATE9.load(Ordering::Acquire);
    if !is_callable(orig) {
        record_event("injected: Direct3DCreate9 has no callable original; returning NULL");
        return std::ptr::null_mut();
    }
    let f: extern "system" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(orig) };
    let d3d9 = f(sdk_version);
    if d3d9.is_null() {
        record_event("injected: Direct3DCreate9 returned NULL");
    } else if is_owner() {
        unsafe { install_id3d9_hooks(d3d9, false) };
    }
    d3d9
}

/// Wrapper the system `Direct3DCreate9Ex` is detoured to when injected/ASI.
extern "system" fn injected_d3d_create9_ex(sdk_version: u32, out: *mut *mut c_void) -> HRESULT {
    let call = C9EX_CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    record_event(&format!(
        "injected: Direct3DCreate9Ex call #{call} thread=0x{:X}",
        unsafe { win32::GetCurrentThreadId() }
    ));
    start_device_watchdog();
    crate::ipc::ensure_started();
    if is_owner() {
        crate::dinput::install();
    }
    let orig = INJECTED_ORIG_CREATE9EX.load(Ordering::Acquire);
    if !is_callable(orig) {
        record_event("injected: Direct3DCreate9Ex has no callable original; returning failure");
        return -1;
    }
    let f: extern "system" fn(u32, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(orig) };
    let hr = f(sdk_version, out);
    if hr == S_OK && !out.is_null() && unsafe { !(*out).is_null() } && is_owner() {
        unsafe { install_id3d9_hooks(*out, true) };
    }
    hr
}

/// Number of loaded replacements (test-only introspection).
#[cfg(test)]
pub(crate) fn debug_replacement_count() -> usize {
    state_lock().replacements.len()
}

/// Watch for the case where the attached process calls `Direct3DCreate9` and then
/// never creates a device. Such a process is not the renderer (a launcher or
/// config tool), or it renders with another API, or it dies before its first
/// frame; without this line the only evidence is a proxy log that stops after
/// the create call.
fn start_device_watchdog() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| {
            for _ in 0..6 {
                std::thread::sleep(std::time::Duration::from_secs(5));
                if DEVICE_CREATED.load(Ordering::Acquire) {
                    return;
                }
            }
            if DEVICE_CREATED.load(Ordering::Acquire) {
                return;
            }
            let mods = win32::loaded_graphics_modules();
            // Distinguish "not the renderer" from "the renderer uses another
            // API": the second case is a hard scope limit of the DX9 backend.
            let others: Vec<&str> = mods
                .iter()
                .map(|m| m.as_str())
                .filter(|m| {
                    matches!(
                        *m,
                        "d3d11.dll"
                            | "d3d12.dll"
                            | "d3d9on12.dll"
                            | "vulkan-1.dll"
                            | "opengl32.dll"
                    )
                })
                .collect();
            let verdict = if others.is_empty() {
                "This process never created a D3D9 device: it is a launcher/config tool, or it \
                 exits before rendering."
            } else {
                "This process never created a D3D9 device but loaded a non-DX9 renderer, so it is \
                 rendering with that API and the DX9 backend cannot hook it; switch the game to \
                 its DX9 mode if it has one."
            };
            record_event(&format!(
                "injected: NO DEVICE after 30s - Direct3DCreate9 calls={}, Ex calls={}, \
                 process={} (pid {}), loaded graphics modules=[{}] (non-DX9 renderers=[{}]). {}",
                C9_CALLS.load(Ordering::Acquire),
                C9EX_CALLS.load(Ordering::Acquire),
                win32::process_path(),
                unsafe { win32::GetCurrentProcessId() },
                mods.join(", "),
                others.join(", "),
                verdict
            ));
        });
    });
}

/// Report graphics modules that appear after TexMod2 attached. A game that loads
/// `d3d11.dll` (or D3D12/Vulkan/OpenGL) while never creating a D3D9 device is
/// rendering with that API, which is exactly the "injected but nothing happens"
/// case that is not visible from the import table.
fn start_graphics_module_watch() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| {
            const WATCH: [&str; 6] = [
                "d3d11.dll",
                "d3d12.dll",
                "dxgi.dll",
                "vulkan-1.dll",
                "opengl32.dll",
                "d3d8.dll",
            ];
            let mut seen = [false; WATCH.len()];
            let start = std::time::Instant::now();
            while start.elapsed().as_secs() < 90 {
                for (i, name) in WATCH.iter().enumerate() {
                    if seen[i] {
                        continue;
                    }
                    let mut c: Vec<u8> = name.as_bytes().to_vec();
                    c.push(0);
                    if !unsafe { win32::GetModuleHandleA(c.as_ptr()) }.is_null() {
                        seen[i] = true;
                        record_event(&format!(
                            "probe: {name} loaded at +{:.1}s",
                            start.elapsed().as_secs_f64()
                        ));
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        });
    });
}

/// Inline-detour the system `d3d9.dll` entry points. Idempotent (runs once) and
/// fail-open. Returns `true` if at least one entry point is hooked. A secondary
/// instance (another TexMod2 module already active) never installs.
pub fn install_injected() -> bool {
    if !is_owner() {
        return false;
    }
    INSTALL_ONCE.call_once(|| unsafe { install_injected_impl() });
    INJECTED_OK.load(Ordering::Acquire)
}

/// Set once, so the module-selection diagnostics appear exactly once per process.
static D3D9_SOURCE_LOGGED: AtomicBool = AtomicBool::new(false);

/// Resolve an entry point in the `d3d9.dll` the game actually imports, falling
/// back to the system copy only for exports the local wrapper does not provide.
unsafe fn resolve_hook_export(
    label: &str,
    export: &[u8],
) -> Option<(usize, &'static win32::D3d9Source)> {
    let resolution = win32::d3d9_module(game_dir().as_deref());
    if !D3D9_SOURCE_LOGGED.swap(true, Ordering::AcqRel) {
        for note in &resolution.notes {
            record_event(note);
        }
    }
    if let Some(src) = &resolution.source {
        let p = win32::get_proc(src, export);
        if !p.is_null() {
            return Some((p as usize, src));
        }
        record_event(&format!(
            "injected: {label} missing from {}; trying the system d3d9",
            src.path
        ));
    }
    if let Some(sys) = win32::system_source() {
        let p = win32::get_proc(sys, export);
        if !p.is_null() {
            return Some((p as usize, sys));
        }
    }
    record_event(&format!("injected: {label} not found in any d3d9.dll"));
    None
}

/// Inline-detour one exported entry point, following forwarders first and
/// logging the exact prologue bytes when the decoder must fail open.
unsafe fn hook_entry(label: &str, export: &[u8], wrapper: usize, slot: &AtomicPtr<c_void>) -> bool {
    if !slot.load(Ordering::Acquire).is_null() {
        return true;
    }
    let Some((proc, src)) = resolve_hook_export(label, export) else {
        return false;
    };
    let (body, hops) = crate::hook::resolve_forwarders(proc as *const u8);
    if hops > 0 {
        record_event(&format!(
            "injected: {label} forwarder {} -> {} ({hops} hop(s))",
            map_addr(proc),
            map_addr(body as usize)
        ));
    }
    let body_decodable = crate::hook::prologue_len(body, 5).is_some();
    match crate::hook::install_inline(proc as *mut c_void, wrapper) {
        Some(t) => {
            slot.store(t as *mut c_void, Ordering::Release);
            let at = if body_decodable || hops == 0 {
                map_addr(body as usize)
            } else {
                format!("{} (forwarder thunk)", map_addr(proc))
            };
            record_event(&format!(
                "injected: hooked {label} at {at} in {} ({})",
                src.path,
                if src.local { "local" } else { "system" }
            ));
            true
        }
        None => {
            record_event(&format!(
                "injected: {label} prologue not relocatable at {} bytes=[{}]",
                map_addr(body as usize),
                crate::hook::hex16(body)
            ));
            false
        }
    }
}

/// Log which process TexMod2 attached to, once per process. This is what tells a
/// "no overlay" report whether the module landed in the game or in its launcher.
fn log_process_once() {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::AcqRel) {
        record_event(&format!(
            "proxy: attached to {} (pid {})",
            win32::process_path(),
            unsafe { win32::GetCurrentProcessId() }
        ));
    }
}

unsafe fn install_injected_impl() {
    log_process_once();
    start_graphics_module_watch();
    let create9 = hook_entry(
        "Direct3DCreate9",
        b"Direct3DCreate9\0",
        injected_d3d_create9 as *const () as usize,
        &INJECTED_ORIG_CREATE9,
    );
    let create9_ex = hook_entry(
        "Direct3DCreate9Ex",
        b"Direct3DCreate9Ex\0",
        injected_d3d_create9_ex as *const () as usize,
        &INJECTED_ORIG_CREATE9EX,
    );
    INJECTED_OK.store(create9 || create9_ex, Ordering::Release);
}

/// True when *our own* module is named `d3d9.dll` (drop-in proxy mode), so the
/// game calls our exports and we must not double-hook the system library.
fn own_module_is_d3d9() -> bool {
    win32::module_info(hook_present as *mut c_void)
        .0
        .eq_ignore_ascii_case("d3d9.dll")
}

/// Delivery setup run on the `DllMain` worker thread. In drop-in proxy mode it
/// records the mode and returns (the exports already do the work). When
/// injected or loaded as `.asi`, it starts IPC and detours the system library.
pub fn delivery_init() {
    // Install the fault logger as early as possible so a crash before device
    // creation (e.g. in the input install) is still recorded with its module.
    unsafe { install_crashdump() };
    if !claim_instance() {
        record_event("delivery: secondary instance; no hooks installed");
        return;
    }
    init_portable_early();
    log_process_once();
    start_graphics_module_watch();
    start_portable();
    if own_module_is_d3d9() {
        record_event("delivery: drop-in proxy mode");
        return;
    }
    record_event("delivery: hook mode (injected/asi)");
    crate::ipc::ensure_started();
    install_injected();
}

/// Exported so a matching-bitness injector (or the test harness) can force the
/// injected setup deterministically, right after `LoadLibrary` and before the
/// game runs.
/// Harmless when the module is the game's `d3d9.dll` (it is still idempotent and
/// only detours the system copy). Returns 1 on success, 0 on fail-open.
#[export_name = "TexMod2InstallInjected"]
#[allow(non_snake_case)]
pub extern "system" fn TexMod2InstallInjected() -> i32 {
    init_portable_early();
    record_event("injected: TexMod2InstallInjected called");
    if !claim_instance() {
        record_event("injected: TexMod2InstallInjected secondary; no hooks");
        return 0;
    }
    crate::ipc::ensure_started();
    start_portable();
    install_injected() as i32
}

// --- IDirect3D9 hooks ------------------------------------------------------

extern "system" fn hook_create_device(
    this: *mut c_void,
    adapter: u32,
    dev_type: u32,
    hwnd: *mut c_void,
    flags: u32,
    params: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    count_event(&EV_CDEV, "create-device-req", 5);
    let orig = orig!(ORIG_CREATE_DEVICE);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(
        *mut c_void,
        u32,
        u32,
        *mut c_void,
        u32,
        *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT = unsafe { std::mem::transmute(orig) };
    let hr = f(this, adapter, dev_type, hwnd, flags, params, out);
    if hr == S_OK && !out.is_null() {
        let dev = unsafe { *out };
        if !dev.is_null() {
            unsafe { on_device_created(dev) };
        }
    }
    hr
}

extern "system" fn hook_create_device_ex(
    this: *mut c_void,
    adapter: u32,
    dev_type: u32,
    hwnd: *mut c_void,
    flags: u32,
    params: *mut c_void,
    mode: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    count_event(&EV_CDEV, "create-device-ex-req", 5);
    let orig = orig!(ORIG_CREATE_DEVICE_EX);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(
        *mut c_void,
        u32,
        u32,
        *mut c_void,
        u32,
        *mut c_void,
        *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT = unsafe { std::mem::transmute(orig) };
    let hr = f(this, adapter, dev_type, hwnd, flags, params, mode, out);
    if hr == S_OK && !out.is_null() {
        let dev = unsafe { *out };
        if !dev.is_null() {
            unsafe { on_device_created(dev) };
        }
    }
    hr
}

/// Optional self-contained crash dump (set `TEXMOD2_CRASHDUMP=<dir>`): installs
/// an unhandled-exception filter that writes `texmod2_crash.dmp` via dbghelp.
static CRASHDUMP_INSTALLED: AtomicBool = AtomicBool::new(false);

#[repr(C)]
struct ExceptionPointers {
    exception_record: *mut c_void,
    context_record: *mut c_void,
}

type MiniDumpWriteDumpFn = extern "system" fn(
    *mut c_void,
    u32,
    *mut c_void,
    u32,
    *mut c_void,
    *mut c_void,
    *mut c_void,
) -> i32;

unsafe fn install_crashdump() {
    // Panics inside FFI callbacks abort with 0xC0000409; record the message so
    // the proxy log explains the crash instead of ending at the last hook.
    static PANIC_HOOK: OnceLock<()> = OnceLock::new();
    PANIC_HOOK.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            append_log(&format!("PANIC: {info}"));
            prev(info);
        }));
    });
    static VEH: AtomicBool = AtomicBool::new(false);
    // Always observe (never handle) real hardware faults so the lifecycle log
    // records the faulting instruction even without any environment setup.
    if !VEH.swap(true, Ordering::AcqRel) {
        win32::AddVectoredExceptionHandler(1, veh_log as *mut c_void);
    }
    if std::env::var_os("TEXMOD2_CRASHDUMP").is_none() {
        return;
    }
    if CRASHDUMP_INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    win32::SetUnhandledExceptionFilter(crash_filter as *mut c_void);
}

/// Logs a hardware fault's address/registers/stack so we can tell whether an
/// access violation is inside our hooks (or the game / D3DX) with no setup. Only
/// access violations, illegal instructions and stack overflows are logged; the
/// handler always returns `EXCEPTION_CONTINUE_SEARCH`.
extern "system" fn veh_log(info: *mut ExceptionPointers) -> i32 {
    const EXCEPTION_ACCESS_VIOLATION: u32 = 0xC000_0005;
    const EXCEPTION_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;
    const EXCEPTION_STACK_OVERFLOW: u32 = 0xC000_00FD;
    const EXCEPTION_STACK_BUFFER_OVERRUN: u32 = 0xC000_0409;
    // Never log recursively: a fault inside this handler must not re-enter it.
    static IN_FAULT: AtomicBool = AtomicBool::new(false);
    unsafe {
        if info.is_null() {
            return 0;
        }
        let ep = &*info;
        if ep.exception_record.is_null() {
            return 0;
        }
        let er = ep.exception_record as *const u32;
        let code = *er;
        if code != EXCEPTION_ACCESS_VIOLATION
            && code != EXCEPTION_ILLEGAL_INSTRUCTION
            && code != EXCEPTION_STACK_OVERFLOW
            && code != EXCEPTION_STACK_BUFFER_OVERRUN
        {
            return 0;
        }
        if IN_FAULT.swap(true, Ordering::AcqRel) {
            return 0;
        }
        // EXCEPTION_RECORD.ExceptionAddress is pointer-sized and follows the
        // three 4-byte fields (code, flags, nested record).
        let addr = if cfg!(target_pointer_width = "64") {
            *(er.add(4) as *const u64) as usize
        } else {
            *(er.add(3)) as usize
        };
        let ctx = ep.context_record as *const u8;
        if ctx.is_null() {
            append_log(&format!("FAULT code={code:#x} addr={}", map_addr(addr)));
            return 0;
        }
        if cfg!(target_pointer_width = "64") {
            // Win64 CONTEXT register offsets (WinNT.h).
            let rd = |off: usize| *(ctx.add(off) as *const u64) as usize;
            let (rip, rsp) = (rd(0xF8), rd(0x98));
            append_log(&format!(
                "FAULT code={code:#x} addr={} rip={}",
                map_addr(addr),
                map_addr(rip)
            ));
            append_log(&format!(
                "FAULT regs rax={} rbx={} rcx={} rdx={} rsi={} rdi={} rbp={} rsp={}",
                hex(rd(0x78)),
                hex(rd(0x90)),
                hex(rd(0x80)),
                hex(rd(0x88)),
                hex(rd(0xA8)),
                hex(rd(0xB0)),
                hex(rd(0xA0)),
                hex(rsp)
            ));
            for i in 0..24 {
                let v = *(rsp as *const u64).add(i) as usize;
                let m = map_addr(v);
                if m.contains('+') {
                    append_log(&format!("FAULT stack[{i}] {m}"));
                }
            }
        } else {
            // x86 CONTEXT register offsets.
            let rd = |off: usize| *(ctx.add(off) as *const u32) as usize;
            let (edi, esi, ebx, edx, ecx, eax, ebp, eip, esp) = (
                rd(0x9C),
                rd(0xA0),
                rd(0xA4),
                rd(0xA8),
                rd(0xAC),
                rd(0xB0),
                rd(0xB4),
                rd(0xB8),
                rd(0xC4),
            );
            append_log(&format!(
                "FAULT code={code:#x} addr={} eip={}",
                map_addr(addr),
                map_addr(eip)
            ));
            append_log(&format!(
                "FAULT regs eax={} ebx={} ecx={} edx={} esi={} edi={} ebp={} esp={}",
                hex(eax),
                hex(ebx),
                hex(ecx),
                hex(edx),
                hex(esi),
                hex(edi),
                hex(ebp),
                hex(esp)
            ));
            for i in 0..24 {
                let p = esp as *const u32;
                if p.is_null() {
                    break;
                }
                let v = *p.add(i) as usize;
                let m = map_addr(v);
                if m.contains('+') {
                    append_log(&format!("FAULT stack[{i}] {m}"));
                }
            }
            // Debug builds keep frame pointers: walk the ebp chain for the real
            // call stack (the raw stack scan above is fooled by a corrupted frame).
            let mut fp = ebp as *const u32;
            for i in 0..20 {
                if fp.is_null() || (fp as usize) < 0x1000 {
                    break;
                }
                let next = *fp as usize;
                let ret = *fp.add(1) as usize;
                let m = map_addr(ret);
                if m.contains('+') {
                    append_log(&format!("FAULT ebp[{i}] {m}"));
                }
                if next <= fp as usize || next > (fp as usize).saturating_add(0x100000) {
                    break;
                }
                fp = next as *const u32;
            }
        }
    }
    0 // EXCEPTION_CONTINUE_SEARCH
}

fn hex(v: usize) -> String {
    if cfg!(target_pointer_width = "64") {
        format!("0x{v:016X}")
    } else {
        format!("0x{v:08X}")
    }
}

/// True if `addr` is the pristine system `d3d9.dll` function (not our proxy and
/// not another module's hook). Used to hook shared vtables without ever fighting
/// another mod: we only install/re-install over an untouched system function.
fn is_pristine_d3d9(addr: usize) -> bool {
    if addr == 0 {
        return false;
    }
    let (leaf, base) = win32::module_info(addr as *mut c_void);
    if base == 0 {
        return false;
    }
    // Our own proxy is also named d3d9.dll, so exclude it by base address.
    static OUR: OnceLock<usize> = OnceLock::new();
    let ours = *OUR.get_or_init(|| win32::module_info(hook_present as *mut c_void).1);
    base != ours && leaf.eq_ignore_ascii_case("d3d9.dll")
}

fn map_addr(a: usize) -> String {
    if a == 0 {
        return "0".into();
    }
    let (name, base) = win32::module_info(a as *mut c_void);
    if base == 0 || name.is_empty() {
        format!("0x{a:X}")
    } else {
        format!("{name}+0x{:X}", a - base)
    }
}

extern "system" fn crash_filter(info: *mut ExceptionPointers) -> i32 {
    unsafe {
        let dir = std::env::var("TEXMOD2_CRASHDUMP")
            .ok()
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| state_dir().display().to_string());
        let Ok(path) = std::ffi::CString::new(format!("{dir}\\texmod2_crash.dmp")) else {
            return 0;
        };
        let h = win32::CreateFileA(
            path.as_ptr() as *const u8,
            0x4000_0000,
            0,
            std::ptr::null_mut(),
            2,
            0,
            std::ptr::null_mut(),
        );
        if h as isize == -1 {
            return 0;
        }
        let dbg = win32::LoadLibraryA(b"dbghelp.dll\0".as_ptr());
        if !dbg.is_null() {
            let p = win32::GetProcAddress(dbg, b"MiniDumpWriteDump\0".as_ptr());
            if !p.is_null() {
                let f: MiniDumpWriteDumpFn = std::mem::transmute(p);
                let mut mei = [0u8; 12];
                *(mei.as_mut_ptr() as *mut u32) = win32::GetCurrentThreadId();
                *(mei.as_mut_ptr().add(4) as *mut *mut c_void) = info as *mut c_void;
                *(mei.as_mut_ptr().add(8) as *mut i32) = 0;
                f(
                    win32::GetCurrentProcess(),
                    win32::GetCurrentProcessId(),
                    h,
                    0x2 | 0x20 | 0x1000,
                    mei.as_mut_ptr() as *mut c_void,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
            }
        }
        win32::CloseHandle(h);
    }
    0
}

unsafe fn on_device_created(device: *mut c_void) {
    DEVICE_CREATED.store(true, Ordering::Release);
    count_event(&EV_DEV, "device-created", 3);
    install_crashdump();
    let vt = win32::vtable_of(device);

    // Many runtimes expose the device through the IDirect3DDevice9Ex interface,
    // whose vtable is separate from the plain IDirect3DDevice9 vtable. Patch both.
    let qi_ptr = *vt;
    if !is_callable(qi_ptr) {
        return;
    }
    let qi: extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT =
        std::mem::transmute(qi_ptr);
    let mut ex: *mut c_void = std::ptr::null_mut();
    let ex_vt = if qi(device, &IID_ID3DDEVICE9EX, &mut ex) == S_OK && !ex.is_null() {
        let v = win32::vtable_of(ex);
        let release_ptr = *win32::vtable_of(ex).add(2);
        if is_callable(release_ptr) {
            let release: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(release_ptr);
            release(ex);
        }
        Some(v)
    } else {
        None
    };

    let mut st = state_lock();
    st.device = device;
    patch_device_vtable(vt, &mut st);
    if let Some(v) = ex_vt {
        count_event(&EV_DEV, "device-ex-vtable", 1);
        patch_device_vtable(v, &mut st);
    }
    drop(st);
    unsafe { hook_swapchain(device) };
    // Hook DirectInput8 here: the game initialises it right after creating the
    // D3D9 device, so this is early enough to intercept its mouse setup.
    if is_owner() {
        crate::dinput::install();
    }
}

/// UE3 and several other engines present through `IDirect3DSwapChain9::Present`
/// instead of `IDirect3DDevice9::Present`. The overlay hotkey and lazy ImGui init
/// live in the Present path, so hooking only the device slot leaves those games
/// with a working texture pipeline but no overlay. Hook the swap chain too.
unsafe fn hook_swapchain(device: *mut c_void) {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    let vt = win32::vtable_of(device);
    let get_swapchain_ptr = *vt.add(D3DDEV_GET_SWAPCHAIN);
    if !is_callable(get_swapchain_ptr) {
        return;
    }
    let get_swapchain: extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT =
        std::mem::transmute(get_swapchain_ptr);
    let mut chain: *mut c_void = std::ptr::null_mut();
    if get_swapchain(device, 0, &mut chain) != S_OK || chain.is_null() {
        return;
    }
    let cvt = win32::vtable_of(chain);
    if *cvt.add(SWAPCHAIN_PRESENT) != hook_swapchain_present as *mut c_void {
        let old = win32::patch_slot(
            cvt,
            SWAPCHAIN_PRESENT,
            hook_swapchain_present as *mut c_void,
        );
        if ORIG_SWAPCHAIN_PRESENT.load(Ordering::Acquire).is_null() {
            ORIG_SWAPCHAIN_PRESENT.store(old, Ordering::Release);
        }
        if !LOGGED.swap(true, Ordering::AcqRel) {
            record_event(&format!(
                "injected: swap-chain Present hooked (slot {SWAPCHAIN_PRESENT}) so UE3-style \
                 presenters reach the overlay"
            ));
        }
    }
    // GetSwapChain added a reference; the vtable itself is process-wide.
    let release_ptr = *cvt.add(2);
    if is_callable(release_ptr) {
        let release: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(release_ptr);
        release(chain);
    }
}

unsafe fn patch_device_vtable(vt: *mut *mut c_void, st: &mut State) {
    if st.hooked_device_vt == vt as usize {
        return;
    }
    let old = win32::patch_slot(
        vt,
        D3DDEV_CREATE_TEXTURE,
        hook_create_texture as *mut c_void,
    );
    ORIG_CREATE_TEXTURE.store(old, Ordering::Release);
    let old = win32::patch_slot(vt, D3DDEV_SET_TEXTURE, hook_set_texture as *mut c_void);
    ORIG_SET_TEXTURE.store(old, Ordering::Release);
    let old = win32::patch_slot(vt, D3DDEV_END_SCENE, hook_end_scene as *mut c_void);
    ORIG_END_SCENE.store(old, Ordering::Release);
    let old = win32::patch_slot(vt, D3DDEV_PRESENT, hook_present as *mut c_void);
    ORIG_PRESENT.store(old, Ordering::Release);
    if update_capture_enabled() && surface_capture_enabled() {
        let old = win32::patch_slot(
            vt,
            D3DDEV_UPDATE_TEXTURE,
            hook_update_texture as *mut c_void,
        );
        ORIG_UPDATE_TEXTURE.store(old, Ordering::Release);
    }
    if update_surface_capture_enabled() && update_capture_enabled() && surface_capture_enabled() {
        let old = win32::patch_slot(
            vt,
            D3DDEV_UPDATE_SURFACE,
            hook_update_surface as *mut c_void,
        );
        ORIG_UPDATE_SURFACE.store(old, Ordering::Release);
    }
    let old = win32::patch_slot(vt, D3DDEV_RESET, hook_reset as *mut c_void);
    ORIG_RESET.store(old, Ordering::Release);
    st.hooked_device_vt = vt as usize;
    start_vtable_monitor(vt);
}

/// Background watchdog / hook-lock. An ASI module in this game restores the
/// device vtable to the pristine system `d3d9.dll` functions shortly after we
/// patch it, which would silence our hooks. Detect that and re-install ours,
/// remembering the displaced pointer so our hook still chains to it.
unsafe fn start_vtable_monitor(vt: *mut *mut c_void) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let base = vt as usize;
        std::thread::spawn(move || {
            let vt = base as *mut *mut c_void;
            let mut watch: Vec<(usize, *mut c_void, &str)> = vec![
                (
                    D3DDEV_CREATE_TEXTURE,
                    hook_create_texture as *mut c_void,
                    "create-texture",
                ),
                (
                    D3DDEV_SET_TEXTURE,
                    hook_set_texture as *mut c_void,
                    "set-texture",
                ),
                (D3DDEV_END_SCENE, hook_end_scene as *mut c_void, "end-scene"),
                (D3DDEV_PRESENT, hook_present as *mut c_void, "present"),
            ];
            if update_capture_enabled() && surface_capture_enabled() {
                watch.push((
                    D3DDEV_UPDATE_TEXTURE,
                    hook_update_texture as *mut c_void,
                    "update-texture",
                ));
            }
            if update_surface_capture_enabled() && update_capture_enabled() && surface_capture_enabled() {
                watch.push((
                    D3DDEV_UPDATE_SURFACE,
                    hook_update_surface as *mut c_void,
                    "update-surface",
                ));
            }
            watch.push((D3DDEV_RESET, hook_reset as *mut c_void, "reset"));
            let mut last: Vec<usize> = watch.iter().map(|(_, w, _)| *w as usize).collect();
            let mut rehooks: Vec<u32> = vec![0; watch.len()];
            append_log(&format!("# vtmon start vt={vt:p}"));
            for &(slot, _, name) in &watch {
                let cur = vt.add(slot).read();
                append_log(&format!("# vtmon {name} slot={slot} ours={cur:p}"));
            }
            loop {
                // Fast poll: while a foreign hooker owns the vtable we miss
                // frames and textures, so re-assert quickly after a change.
                std::thread::sleep(std::time::Duration::from_millis(100));
                for (i, (slot, hook, name)) in watch.iter().enumerate() {
                    let cur = vt.add(*slot).read() as usize;
                    if cur == *hook as usize {
                        last[i] = cur;
                        continue;
                    }
                    if cur == last[i] {
                        continue;
                    }
                    let owner = win32::module_for_address(cur as *mut c_void);
                    if !is_pristine_d3d9(cur) {
                        // Another module owns this slot now (a mod's hook, which
                        // almost always chains to ours). Never fight it.
                        last[i] = cur;
                        append_hashlog(&format!(
                            "# vtmon {name} slot={slot} now {cur:#x} in {owner}; leaving it"
                        ));
                        continue;
                    }
                    if rehooks[i] < 50 {
                        let displaced = rehook_slot(vt, *slot, *hook);
                        rehooks[i] += 1;
                        last[i] = *hook as usize;
                        append_hashlog(&format!(
                            "# vtmon {name} slot={slot} was {cur:#x} in {owner}; rehooked (displaced {displaced:p})"
                        ));
                    } else {
                        last[i] = cur;
                        append_hashlog(&format!(
                            "# vtmon {name} slot={slot} still {cur:#x} in {owner}; giving up"
                        ));
                    }
                }
            }
        });
    });
}

/// Re-install `hook` in `slot`. We deliberately do **not** overwrite `ORIG_*`:
/// if a later mod hooks the slot and chains to our hook (the common pattern),
/// setting `ORIG` to that mod's hook would make our hook call it, which calls
/// back into our hook -> infinite recursion. Keeping `ORIG` as the true original
/// makes our hook a chain terminal, so re-hooking can never create a cycle.
unsafe fn rehook_slot(vt: *mut *mut c_void, slot: usize, hook: *mut c_void) -> *mut c_void {
    win32::patch_slot(vt, slot, hook)
}

// --- IDirect3DDevice9 hooks ------------------------------------------------

extern "system" fn hook_create_texture(
    this: *mut c_void,
    width: UINT,
    height: UINT,
    _levels: UINT,
    _usage: DWORD,
    _format: DWORD,
    _pool: DWORD,
    out: *mut *mut c_void,
    shared: *mut c_void,
) -> HRESULT {
    count_event(
        &EV_TEXREQ,
        &format!(
            "create-texture-req {width}x{height} fmt={_format:#x} pool={_pool} usage={_usage:#x}"
        ),
        tex_log_limit(),
    );
    let orig = orig!(ORIG_CREATE_TEXTURE);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(
        *mut c_void,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        *mut *mut c_void,
        *mut c_void,
    ) -> HRESULT = unsafe { std::mem::transmute(orig) };
    let hr = f(
        this, width, height, _levels, _usage, _format, _pool, out, shared,
    );
    if hr == S_OK && !out.is_null() && !capture_suspended() && !capture_disabled() {
        let tex = unsafe { *out };
        if !tex.is_null() {
            count_event(
                &EV_TEX,
                &format!(
                    "create-texture {width}x{height} fmt={_format:#x} pool={_pool} usage={_usage:#x}"
                ),
                tex_log_limit(),
            );
            let mut st = state_lock();
            let ptr = tex as usize;
            // A D3D9 texture address is reused after the previous object is
            // released. Drop the previous texture's per-pointer state so the new
            // one is hashed again (an exhausted probe counter or a stale hash
            // would otherwise hide it forever) and so a pointer that used to be
            // a render target can become a normal texture.
            st.hashes.remove(&ptr);
            st.uploads.remove(&ptr);
            st.probe_tries.remove(&ptr);
            st.locks.remove(&ptr);
            st.junk.remove(&ptr);
            st.dims.remove(&ptr);
            let supported = capture_format_supported(_format);
            // 1-pixel-wide/high textures are gradients, LUTs and decal masks, not
            // editable image textures; in NFSU2 there are hundreds of 64x1 strips.
            let too_thin = width < 2 || height < 2;
            if !supported || too_thin || junk_usage(_usage) {
                st.junk.insert(ptr);
                static JUNK_LOGS: AtomicU32 = AtomicU32::new(0);
                if JUNK_LOGS.fetch_add(1, Ordering::Relaxed) < 8 {
                    append_log(&format!(
                        "capture: skip {width}x{height} fmt={_format:#x} usage={_usage:#x} \
                         ({})",
                        if !supported {
                            "format not supported by the explorer"
                        } else if too_thin {
                            "1D texture"
                        } else {
                            "render target/depth"
                        }
                    ));
                }
            } else {
                st.dims.insert(ptr, (width, height, _format));
            }
            // Hook the texture vtable once (shared by all textures of this class).
            let tvt = unsafe { win32::vtable_of(tex) };
            if st.hooked_texture_vt != tvt as usize {
                let old = unsafe {
                    win32::patch_slot(
                        tvt,
                        D3DTEX_GET_SURFACE_LEVEL,
                        hook_get_surface_level as *mut c_void,
                    )
                };
                ORIG_GET_SURFACE_LEVEL.store(old, Ordering::Release);
                let old = unsafe {
                    win32::patch_slot(tvt, D3DTEX_LOCK_RECT, hook_lock_rect as *mut c_void)
                };
                ORIG_LOCK_RECT.store(old, Ordering::Release);
                let old = unsafe {
                    win32::patch_slot(tvt, D3DTEX_UNLOCK_RECT, hook_unlock_rect as *mut c_void)
                };
                ORIG_UNLOCK_RECT.store(old, Ordering::Release);
                st.hooked_texture_vt = tvt as usize;
            }
        }
    }
    hr
}

/// Remember a level-0 lock (of a texture or a surface) so `UnlockRect` can hash.
unsafe fn record_lock(this: usize, locked: *mut D3DLockedRect, rect: *const c_void) {
    let lr = &*locked;
    state_lock().locks.insert(
        this,
        LockRec {
            bits: lr.bits as usize,
            pitch: lr.pitch,
            full_surface: rect.is_null(),
            surface: None,
        },
    );
}

extern "system" fn hook_lock_rect(
    this: *mut c_void,
    level: u32,
    locked: *mut D3DLockedRect,
    rect: *const c_void,
    flags: u32,
) -> HRESULT {
    let orig = orig!(ORIG_LOCK_RECT);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(*mut c_void, u32, *mut D3DLockedRect, *const c_void, u32) -> HRESULT =
        unsafe { std::mem::transmute(orig) };
    let hr = f(this, level, locked, rect, flags);
    if hr == S_OK && level == 0 && !locked.is_null() && !capture_suspended() && !capture_disabled()
    {
        count_event(&EV_LOCK, "lock-rect0", 2);
        unsafe { record_lock(this as usize, locked, rect) };
    }
    hr
}

// IDirect3DSurface9 lock/unlock: some engines (RenderWare in GTA SA) upload
// textures by locking the level-0 *surface* returned by GetSurfaceLevel rather
// than the texture itself. We map the surface back to its texture and hash it
// the same way.
extern "system" fn hook_get_surface_level(
    this: *mut c_void,
    level: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    let orig = orig!(ORIG_GET_SURFACE_LEVEL);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(orig) };
    let hr = f(this, level, out);
    if hr == S_OK
        && level == 0
        && !out.is_null()
        && !capture_suspended()
        && !capture_disabled()
        && surface_vt_enabled()
        && surface_capture_enabled()
    {
        let surf = unsafe { *out };
        if !surf.is_null() {
            let svt = unsafe { win32::vtable_of(surf) };
            let mut st = state_lock();
            if st.hooked_surface_vt != svt as usize {
                // Never fight another module's surface hooks: only install if the
                // slots are still the pristine system d3d9 functions.
                let p_lock = unsafe { *svt.add(D3DSURF_LOCK_RECT) } as usize;
                let p_unlock = unsafe { *svt.add(D3DSURF_UNLOCK_RECT) } as usize;
                st.hooked_surface_vt = svt as usize; // decide once
                if is_pristine_d3d9(p_lock) && is_pristine_d3d9(p_unlock) {
                    let old = unsafe {
                        win32::patch_slot(
                            svt,
                            D3DSURF_LOCK_RECT,
                            hook_surface_lock_rect as *mut c_void,
                        )
                    };
                    ORIG_SURF_LOCK_RECT.store(old, Ordering::Release);
                    let old = unsafe {
                        win32::patch_slot(
                            svt,
                            D3DSURF_UNLOCK_RECT,
                            hook_surface_unlock_rect as *mut c_void,
                        )
                    };
                    ORIG_SURF_UNLOCK_RECT.store(old, Ordering::Release);
                }
            }
        }
    }
    hr
}

/// `(width, height, format)` of a surface via `IDirect3DSurface9::GetDesc`.
unsafe fn surface_desc(surface: *mut c_void) -> Option<(u32, u32, u32)> {
    let vt = win32::vtable_of(surface);
    let p = *vt.add(D3DSURF_GET_DESC);
    if p.is_null() {
        return None;
    }
    let get_desc: extern "system" fn(*mut c_void, *mut D3DSurfaceDesc) -> HRESULT =
        std::mem::transmute(p);
    let mut desc: D3DSurfaceDesc = std::mem::zeroed();
    if get_desc(surface, &mut desc) == S_OK && desc.width > 0 && desc.height > 0 {
        Some((desc.width, desc.height, desc.format))
    } else {
        None
    }
}

/// The texture that owns `surface` (AddRef'd), or `None` if it is not a texture
/// surface (render target / backbuffer). Caller must `Release` the result.
unsafe fn surface_owner_texture(surface: *mut c_void) -> Option<*mut c_void> {
    let vt = win32::vtable_of(surface);
    let p = *vt.add(D3DSURF_GET_CONTAINER);
    if p.is_null() {
        return None;
    }
    let get_container: extern "system" fn(*mut c_void, *const u8, *mut *mut c_void) -> HRESULT =
        std::mem::transmute(p);
    let mut tex: *mut c_void = std::ptr::null_mut();
    if get_container(surface, IID_IDIRECT3DTEXTURE9.as_ptr(), &mut tex) == S_OK && !tex.is_null() {
        Some(tex)
    } else {
        None
    }
}

unsafe fn release_com(ptr: *mut c_void, slot: usize) {
    if ptr.is_null() {
        return;
    }
    let p = *win32::vtable_of(ptr).add(slot);
    if !p.is_null() {
        let f: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(p);
        f(ptr);
    }
}

extern "system" fn hook_surface_lock_rect(
    this: *mut c_void,
    locked: *mut D3DLockedRect,
    rect: *const c_void,
    flags: u32,
) -> HRESULT {
    let orig = orig!(ORIG_SURF_LOCK_RECT);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(*mut c_void, *mut D3DLockedRect, *const c_void, u32) -> HRESULT =
        unsafe { std::mem::transmute(orig) };
    let hr = f(this, locked, rect, flags);
    if hr == S_OK
        && !locked.is_null()
        && rect.is_null()
        && !capture_suspended()
        && !capture_disabled()
    {
        // Read the surface's dimensions and owning texture now, while both are
        // valid, so the record never goes stale (pointer maps can be reused).
        let desc = unsafe { surface_desc(this) };
        let owner = unsafe { surface_owner_texture(this) };
        if let (Some((w, h, fmt)), Some(owner)) = (desc, owner) {
            let lr = unsafe { &*locked };
            state_lock().locks.insert(
                this as usize,
                LockRec {
                    bits: lr.bits as usize,
                    pitch: lr.pitch,
                    full_surface: true,
                    surface: Some((owner as usize, w, h, fmt)),
                },
            );
            count_event(&EV_LOCK, "surf-lock", 2);
        }
    }
    hr
}

extern "system" fn hook_surface_unlock_rect(this: *mut c_void) -> HRESULT {
    let orig = orig!(ORIG_SURF_UNLOCK_RECT);
    if !is_callable(orig) {
        return -1;
    }
    if !capture_suspended()
        && !capture_disabled()
        && state_lock().locks.contains_key(&(this as usize))
    {
        count_event(&EV_UNLOCK, "surf-unlock", 2);
        unsafe { process_unlock(this as usize) };
    }
    let f: extern "system" fn(*mut c_void) -> HRESULT = unsafe { std::mem::transmute(orig) };
    f(this)
}

/// Hash the bytes captured by a matching `record_lock`, storing the result
/// against the *owning* texture (a surface maps back to the texture it came
/// from). Runs before the original `UnlockRect` flushes the mapping.
/// Hash captured bytes and store them against `owner` (a texture pointer).
unsafe fn store_capture(owner: usize, w: u32, h: u32, fmt: u32, hashed: &[u8]) {
    if w < 2 || h < 2 || state_lock().junk.contains(&owner) {
        return;
    }
    // Skip fully-empty captures (uninitialised surfaces / textures bound before
    // they were uploaded) so they don't show up as blank "garbage" entries.
    if hashed.iter().all(|&b| b == 0) {
        return;
    }
    let quiet = portable_quiet();
    let hash = texmod_checksum(hashed);
    if quiet {
        let mut st = state_lock();
        st.hashes.insert(owner, hash);
        st.dims.insert(owner, (w, h, fmt));
        return;
    }
    record_hash(hash, w, h, fmt);
    dump_surface(hash, w, h, fmt, hashed);
    let mut st = state_lock();
    st.hashes.insert(owner, hash);
    st.uploads.insert(owner, hashed.to_vec());
    if st.cache_all && !st.cache_dir.is_empty() {
        cache_original(&st.cache_dir, hash, w, h, fmt, hashed);
    }
    st.dims.insert(owner, (w, h, fmt));
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    st.times.entry(hash).or_insert(time);
    if st.seen.insert(owner) {
        st.order.push(owner);
    }
    if st.sent_hashes.insert(hash) {
        crate::ipc::send(ClientMessage::TextureSeen {
            hash,
            width: w,
            height: h,
            format: fmt,
            time,
        });
    }
    if st.log_enabled && st.log_save_all && !st.saved.contains(&hash) {
        if let Some(df) = d3dfmt_to_dds(fmt) {
            let out = st.log_out_dir.clone();
            if save_captured_texture(&out, hash, w, h, df, hashed) {
                st.saved.insert(hash);
            }
        }
    }
}

/// Hash the bytes captured by a matching `record_lock` (of a texture or a
/// surface). Runs before the original `UnlockRect` flushes the mapping.
unsafe fn process_unlock(this: usize) {
    let Some(rec) = state_lock().locks.remove(&this) else {
        return;
    };
    // A sub-rectangle lock has an offset origin and a smaller mapping, so its
    // bytes cannot be hashed as a whole surface; skip it (fail open).
    if !rec.full_surface {
        return;
    }
    // Resolve the hash key (owning texture) and the dimensions. Surface locks
    // carry their own owner/dims; texture locks are keyed by the texture itself.
    let (owner, w, h, fmt) = match rec.surface {
        Some((tex, w, h, fmt)) => (tex, w, h, fmt),
        None => {
            let Some((w, h, fmt)) = state_lock().dims.get(&this).copied() else {
                return;
            };
            (this, w, h, fmt)
        }
    };
    let size = texmod_core::hash::texmod_hash_len(d3dformat_bits_per_pixel(fmt), w, h);
    let rows = if is_block_compressed(fmt) {
        h.div_ceil(4)
    } else {
        h
    };
    let avail = rec.pitch.max(0) as usize * rows as usize;
    let take = size.min(avail);
    if rec.bits != 0 && size > 0 {
        let src = std::slice::from_raw_parts(rec.bits as *const u8, avail);
        store_capture(owner, w, h, fmt, &src[..take]);
    }
    // Release the texture reference taken by GetContainer at lock time.
    if rec.surface.is_some() {
        unsafe { release_com(owner as *mut c_void, 2) };
    }
}

/// Capture-on-bind fallback: lock the bound texture's level-0 once and hash it.
/// Covers engines (GTA SA / RenderWare) that upload through system surfaces and
/// `UpdateTexture` instead of locking the destination texture themselves. The
/// caller has already marked `texture` as probed so we only try once.
unsafe fn probe_texture_into(src_tex: *mut c_void, owner: *mut c_void) {
    let vt = win32::vtable_of(src_tex);
    // Only 2D textures: a cube/volume texture shares the base slots but interprets
    // LockRect's arguments (and the locked struct) differently, so hashing it as a
    // 2D surface reads garbage. `GetType` (slot 10) is cheap insurance.
    let p_type = *vt.add(D3DRES_GET_TYPE);
    if is_callable(p_type) {
        let get_type: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(p_type);
        if get_type(src_tex) != D3DRTYPE_TEXTURE {
            return;
        }
    }
    let p_desc = *vt.add(D3DTEX_GET_LEVEL_DESC);
    let p_lock = *vt.add(D3DTEX_LOCK_RECT);
    let p_unlock = *vt.add(D3DTEX_UNLOCK_RECT);
    if !is_callable(p_desc) || !is_callable(p_lock) || !is_callable(p_unlock) {
        return;
    }
    let get_desc: extern "system" fn(*mut c_void, u32, *mut D3DSurfaceDesc) -> HRESULT =
        std::mem::transmute(p_desc);
    let lock: extern "system" fn(
        *mut c_void,
        u32,
        *mut D3DLockedRect,
        *const c_void,
        u32,
    ) -> HRESULT = std::mem::transmute(p_lock);
    let unlock: extern "system" fn(*mut c_void, u32) -> HRESULT = std::mem::transmute(p_unlock);
    let mut desc: D3DSurfaceDesc = std::mem::zeroed();
    if get_desc(src_tex, 0, &mut desc) != S_OK || desc.width == 0 || desc.height == 0 {
        return;
    }
    let (w, h, fmt) = (desc.width, desc.height, desc.format);
    let size = texmod_core::hash::texmod_hash_len(d3dformat_bits_per_pixel(fmt), w, h);
    if size == 0 {
        return;
    }
    // Our own lock/unlock hooks must not re-enter capture while we probe.
    set_capture_suspend(true);
    let mut lr = D3DLockedRect {
        pitch: 0,
        bits: std::ptr::null_mut(),
    };
    let mut owned: Option<Vec<u8>> = None;
    if lock(src_tex, 0, &mut lr, std::ptr::null(), D3DLOCK_READONLY) == S_OK && !lr.bits.is_null() {
        let rows = if is_block_compressed(fmt) {
            h.div_ceil(4)
        } else {
            h
        };
        let avail = lr.pitch.max(0) as usize * rows as usize;
        let take = size.min(avail);
        if take > 0 {
            let src = std::slice::from_raw_parts(lr.bits as *const u8, avail);
            owned = Some(src[..take].to_vec());
        }
        unlock(src_tex, 0);
    }
    set_capture_suspend(false);
    if let Some(bytes) = owned {
        store_capture(owner as usize, w, h, fmt, &bytes);
    }
}

/// Capture a texture uploaded via `IDirect3DDevice9::UpdateTexture`: the source
/// is a system texture we can lock; hash it against the destination texture.
extern "system" fn hook_update_texture(
    this: *mut c_void,
    src: *mut c_void,
    dst: *mut c_void,
) -> HRESULT {
    let orig = orig!(ORIG_UPDATE_TEXTURE);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(orig) };
    let hr = f(this, src, dst);
    if hr == S_OK && !capture_suspended() && !capture_disabled() && !src.is_null() && !dst.is_null()
    {
        let probe;
        {
            let mut st = state_lock();
            let ptr = dst as usize;
            probe = take_probe_attempt(&mut st, ptr);
        }
        if probe {
            unsafe { probe_texture_into(src, dst) };
        }
    }
    hr
}

/// Capture a surface uploaded via `IDirect3DDevice9::UpdateSurface`: the source
/// is a system surface we can lock; hash it against the destination's texture.
unsafe fn probe_surface_into(src_surf: *mut c_void, owner: *mut c_void) {
    let vt = win32::vtable_of(src_surf);
    let p_desc = *vt.add(D3DSURF_GET_DESC);
    let p_lock = *vt.add(D3DSURF_LOCK_RECT);
    let p_unlock = *vt.add(D3DSURF_UNLOCK_RECT);
    if !is_callable(p_desc) || !is_callable(p_lock) || !is_callable(p_unlock) {
        return;
    }
    let get_desc: extern "system" fn(*mut c_void, *mut D3DSurfaceDesc) -> HRESULT =
        std::mem::transmute(p_desc);
    let lock: extern "system" fn(*mut c_void, *mut D3DLockedRect, *const c_void, u32) -> HRESULT =
        std::mem::transmute(p_lock);
    let unlock: extern "system" fn(*mut c_void) -> HRESULT = std::mem::transmute(p_unlock);
    let mut desc: D3DSurfaceDesc = std::mem::zeroed();
    if get_desc(src_surf, &mut desc) != S_OK || desc.width == 0 || desc.height == 0 {
        return;
    }
    let (w, h, fmt) = (desc.width, desc.height, desc.format);
    let size = texmod_core::hash::texmod_hash_len(d3dformat_bits_per_pixel(fmt), w, h);
    if size == 0 {
        return;
    }
    set_capture_suspend(true);
    let mut lr = D3DLockedRect {
        pitch: 0,
        bits: std::ptr::null_mut(),
    };
    let mut owned: Option<Vec<u8>> = None;
    if lock(src_surf, &mut lr, std::ptr::null(), D3DLOCK_READONLY) == S_OK {
        if !lr.bits.is_null() {
            let rows = if is_block_compressed(fmt) {
                h.div_ceil(4)
            } else {
                h
            };
            let avail = lr.pitch.max(0) as usize * rows as usize;
            let take = size.min(avail);
            if take > 0 {
                let src = std::slice::from_raw_parts(lr.bits as *const u8, avail);
                owned = Some(src[..take].to_vec());
            }
        }
        unlock(src_surf);
    }
    set_capture_suspend(false);
    if let Some(bytes) = owned {
        store_capture(owner as usize, w, h, fmt, &bytes);
    }
}

extern "system" fn hook_update_surface(
    this: *mut c_void,
    src: *mut c_void,
    src_rect: *const c_void,
    dst: *mut c_void,
    dst_point: *const c_void,
) -> HRESULT {
    let orig = orig!(ORIG_UPDATE_SURFACE);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
        *const c_void,
    ) -> HRESULT = unsafe { std::mem::transmute(orig) };
    let hr = f(this, src, src_rect, dst, dst_point);
    if hr == S_OK && !capture_suspended() && !capture_disabled() && !src.is_null() && !dst.is_null()
    {
        // The destination surface's owning texture is what SetTexture binds.
        let vt = unsafe { win32::vtable_of(dst) };
        let get_container = unsafe { *vt.add(D3DSURF_GET_CONTAINER) };
        if !get_container.is_null() {
            let f: extern "system" fn(*mut c_void, *const u8, *mut *mut c_void) -> HRESULT =
                unsafe { std::mem::transmute(get_container) };
            let mut tex: *mut c_void = std::ptr::null_mut();
            if f(dst, IID_IDIRECT3DTEXTURE9.as_ptr(), &mut tex) == S_OK && !tex.is_null() {
                let probe = {
                    let mut st = state_lock();
                    take_probe_attempt(&mut st, tex as usize)
                };
                if probe {
                    unsafe { probe_surface_into(src, tex) };
                }
                let release = unsafe { *win32::vtable_of(tex).add(2) };
                if !release.is_null() {
                    let f: extern "system" fn(*mut c_void) -> u32 =
                        unsafe { std::mem::transmute(release) };
                    f(tex);
                }
            }
        }
    }
    hr
}

extern "system" fn hook_unlock_rect(this: *mut c_void, level: u32) -> HRESULT {
    let orig = orig!(ORIG_UNLOCK_RECT);
    if !is_callable(orig) {
        return -1;
    }
    if level == 0 && !capture_suspended() && !capture_disabled() {
        count_event(&EV_UNLOCK, "unlock-rect0", 2);
        unsafe { process_unlock(this as usize) };
    }
    let f: extern "system" fn(*mut c_void, u32) -> HRESULT = unsafe { std::mem::transmute(orig) };
    f(this, level)
}

extern "system" fn hook_set_texture(
    this: *mut c_void,
    stage: u32,
    texture: *mut c_void,
) -> HRESULT {
    count_event(&EV_SETTEX, "set-texture", 5);
    let orig = orig!(ORIG_SET_TEXTURE);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(orig) };
    set_texture_pipeline(f, this, stage, texture)
}

/// Run a game `SetTexture` through capture, picking, highlight, debug and
/// replacement handling. Split from the hook so tests can exercise the
/// bookkeeping against a stub binding function instead of a live device.
fn set_texture_pipeline(
    f: extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT,
    this: *mut c_void,
    stage: u32,
    texture: *mut c_void,
) -> HRESULT {
    // While the overlay renders, ImGui and our thumbnails set textures too;
    // don't let those hit the replacement/filter path.
    if capture_suspended() {
        return f(this, stage, texture);
    }

    // Capture-on-bind fallback: on the first bind of each texture, lock it once
    // and hash it (covers engines that upload without locking the destination).
    if !capture_disabled() && !texture.is_null() {
        let probe;
        {
            let mut st = state_lock();
            let ptr = texture as usize;
            probe = !st.junk.contains(&ptr) && take_probe_attempt(&mut st, ptr);
        }
        if probe {
            unsafe { probe_texture_into(texture, texture) };
        }
    }

    // Record the game's original binding before any substitution returns: the
    // `*` filter is about what the game drew, not which texture we forwarded
    // (picker mask, green highlight, test pattern or package replacement).
    if FILTER_DRAWN.load(Ordering::Relaxed) && !texture.is_null() {
        track_drawn(texture);
    }

    // Viewport picking: on the scan frames, masked textures are replaced with a
    // shared 1x1 texture so the diff can tell which one covers each pixel.
    if stage == 0 && !texture.is_null() {
        if let Some(sub) = crate::pick::substitute(texture) {
            return f(this, stage, sub);
        }
        crate::pick::note_bound(texture);
    }

    // Green in-world highlight: every texture in the selection is substituted
    // with a green copy so the user can see exactly which ones they picked.
    if TINT_ON.load(Ordering::Relaxed) && !texture.is_null() && !crate::pick::ui_suppressed() {
        let want = {
            let st = state_lock();
            st.hashes
                .get(&(texture as usize))
                .is_some_and(|h| st.selected.contains(h))
        };
        if want {
            if let Some(green) = unsafe { tint_for(this, texture) } {
                return f(this, stage, green);
            }
        }
    }

    // Debug: paint every tracked texture a solid colour.
    if TEST_PATTERN.load(Ordering::Relaxed) && !texture.is_null() {
        if let Some(r) = test_replacement(texture) {
            return f(this, stage, r);
        }
    }

    // No mods loaded: zero-overhead pass-through.
    if !HAS_REPLACEMENTS.load(Ordering::Acquire) {
        return f(this, stage, texture);
    }
    if let Some(replacement) = replacement_for(texture) {
        return f(this, stage, replacement);
    }
    f(this, stage, texture)
}

/// Record that `texture` was bound this frame (for the `*` filter).
fn track_drawn(texture: *mut c_void) {
    let mut st = state_lock();
    if let Some(&h) = st.hashes.get(&(texture as usize)) {
        st.drawn.insert(h);
    }
}

extern "system" fn hook_end_scene(this: *mut c_void) -> HRESULT {
    // Log frame progress (1st, 100th, 1000th) so we can tell whether the game
    // is actually rendering.
    let frames = EV_ENDSCENE.fetch_add(1, Ordering::Relaxed);
    if frames == 0 || frames == 99 || frames == 999 {
        append_hashlog(&format!("# end-scene #{frames}"));
    }
    let orig = orig!(ORIG_END_SCENE);
    if !is_callable(orig) {
        return -1;
    }
    // Build any green highlight copies here, inside the scene but outside the
    // game's SetTexture calls (resource creation there crashes some games).
    unsafe { prepare_highlight(this) };
    // Draw the Dear ImGui overlay while we are still inside the game's scene
    // (DefaultPool rendering requires an open BeginScene/EndScene pair). The
    // viewport-picking scan frames must not contain the overlay.
    if osd_enabled() && crate::imgui_overlay::available() && !crate::pick::ui_suppressed() {
        crate::imgui_overlay::render(this);
    }
    let f: extern "system" fn(*mut c_void) -> HRESULT = unsafe { std::mem::transmute(orig) };
    f(this)
}

extern "system" fn hook_present(
    this: *mut c_void,
    src: *const c_void,
    dst: *const c_void,
    hwnd: *mut c_void,
    dirty: *const c_void,
) -> HRESULT {
    let frames = EV_PRESENT.fetch_add(1, Ordering::Relaxed);
    if frames == 0 || frames == 99 || frames == 999 {
        append_hashlog(&format!("# present #{frames}"));
    }
    let was_substituting = crate::pick::substituting();
    present_common(this, hwnd);
    if was_substituting {
        // The frame was rendered with the pick mask; do not show it.
        return S_OK;
    }
    let orig = orig!(ORIG_PRESENT);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(
        *mut c_void,
        *const c_void,
        *const c_void,
        *mut c_void,
        *const c_void,
    ) -> HRESULT = unsafe { std::mem::transmute(orig) };
    f(this, src, dst, hwnd, dirty)
}

/// `IDirect3DSwapChain9::Present` — what UE3-style engines actually call.
extern "system" fn hook_swapchain_present(
    this: *mut c_void,
    src: *const c_void,
    dst: *const c_void,
    hwnd: *mut c_void,
    dirty: *const c_void,
) -> HRESULT {
    let frames = EV_PRESENT.fetch_add(1, Ordering::Relaxed);
    if frames == 0 || frames == 99 || frames == 999 {
        append_hashlog(&format!("# present #{frames} (swap chain)"));
    }
    let orig = orig!(ORIG_SWAPCHAIN_PRESENT);
    if !is_callable(orig) {
        return -1;
    }
    // `this` is the swap chain; the device is needed for ImGui.
    let was_substituting = crate::pick::substituting();
    let device = unsafe { swapchain_device(this) };
    if !device.is_null() {
        present_common(device, hwnd);
    }
    if was_substituting {
        return S_OK;
    }
    let f: extern "system" fn(
        *mut c_void,
        *const c_void,
        *const c_void,
        *mut c_void,
        *const c_void,
    ) -> HRESULT = unsafe { std::mem::transmute(orig) };
    f(this, src, dst, hwnd, dirty)
}

/// `IDirect3DSwapChain9::GetDevice` (slot 8) without keeping the reference.
unsafe fn swapchain_device(chain: *mut c_void) -> *mut c_void {
    let vt = win32::vtable_of(chain);
    let get_ptr = *vt.add(8);
    if !is_callable(get_ptr) {
        return std::ptr::null_mut();
    }
    let get: extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
        std::mem::transmute(get_ptr);
    let mut device: *mut c_void = std::ptr::null_mut();
    if get(chain, &mut device) != S_OK {
        return std::ptr::null_mut();
    }
    let release_ptr = *win32::vtable_of(device).add(2);
    if is_callable(release_ptr) {
        let release: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(release_ptr);
        release(device);
    }
    device
}

fn present_common(device: *mut c_void, hwnd: *mut c_void) {
    if portable_quiet() {
        OVERLAY_ACTIVE.store(false, Ordering::Release);
        if PREV_OSD.swap(false, Ordering::AcqRel) {
            crate::dinput::set_intercept(false);
        }
        crate::imgui_overlay::set_active(false);
        state_lock().drawn.clear();
        return;
    }
    crate::pick::frame_boundary(device);
    handle_input();
    // Also safe here (outside Begin/EndScene): keeps the highlight working for
    // engines that only call `Present` without a usable `EndScene`.
    unsafe { prepare_highlight(device) };
    // The overlay renders in the EndScene hook (still inside the game's scene).
    // Here we only lazily bring ImGui up and tell the WndProc whether it is
    // visible, so game input passes through untouched while it is hidden.
    let osd_on = osd_enabled();
    OVERLAY_ACTIVE.store(osd_on, Ordering::Release);
    if osd_on != PREV_OSD.swap(osd_on, Ordering::AcqRel) {
        // Open: release the game's DirectInput mouse so it cannot steer the
        // pointer. Close: hand it back.
        crate::dinput::set_intercept(osd_on);
    }
    crate::imgui_overlay::set_active(osd_on);
    if osd_on {
        let target = if hwnd.is_null() {
            unsafe { win32::GetForegroundWindow() }
        } else {
            hwnd
        };
        if target.is_null() {
            // Without a window ImGui cannot install its WndProc; say so once
            // instead of silently never initialising.
            static NO_WINDOW: AtomicBool = AtomicBool::new(false);
            if !NO_WINDOW.swap(true, Ordering::AcqRel) {
                record_event("overlay: present has no window handle yet; deferring ImGui init");
            }
            return;
        }
        crate::imgui_overlay::ensure_init(device, target);
        CAPTURE_SUSPEND.store(true, Ordering::Release);
        prepare_overlay_textures(device);
        CAPTURE_SUSPEND.store(false, Ordering::Release);
    }
    // The `*` filter means "textures drawn in this frame". The frame's EndScene
    // has already rendered the overlay from that set, so reset it here for the
    // next frame. Without this reset it accumulated every texture the game had
    // ever bound and the filter stopped filtering anything.
    if FILTER_DRAWN.load(Ordering::Relaxed) {
        state_lock().drawn.clear();
    }
}

extern "system" fn hook_reset(this: *mut c_void, params: *mut c_void) -> HRESULT {
    let orig = orig!(ORIG_RESET);
    if !is_callable(orig) {
        return -1;
    }
    let f: extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(orig) };
    let hr = f(this, params);
    if hr == S_OK {
        // Default-pool resources are lost across a reset: drop cached replacement
        // and overlay textures so they are rebuilt, and forget hashes so
        // re-created textures are re-hashed.
        {
            let mut st = state_lock();
            st.cache.clear();
            st.test_cache.clear();
            st.ovl_tex.clear();
            st.ovl_preview.clear();
            thumb_queue()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            st.tint_cache.clear();
            st.hashes.clear();
            st.locks.clear();
            st.uploads.clear();
            st.dims.clear();
            st.probe_tries.clear();
            st.order.clear();
            st.seen.clear();
            st.sent_hashes.clear();
            st.drawn.clear();
            st.times.clear();
            st.selected.clear();
            st.primary = 0;
            st.sel = 0;
        }
        crate::imgui_overlay::invalidate();
        crate::pick::on_device_reset();
        // The host keeps its own copy of `TextureSeen`; without this it would
        // show every texture from before the reset while the overlay starts
        // empty (the "bogus textures in the desktop tab" case).
        crate::ipc::send(ClientMessage::TexturesCleared);
        append_log("proxy: device reset");
    }
    hr
}

/// Solid-colour replacement for `texture`'s dimensions, cached by (w, h).
fn test_replacement(texture: *mut c_void) -> Option<*mut c_void> {
    let (w, h) = {
        let st = state_lock();
        let (w, h, _) = *st.dims.get(&(texture as usize))?;
        if let Some(&cached) = st.test_cache.get(&(w, h)) {
            return Some(cached);
        }
        (w, h)
    };
    if w == 0 || h == 0 {
        return None;
    }
    let created = solid_replacement(w, h)?;
    count_event(&EV_TEST, "test-pattern applied", 3);
    state_lock().test_cache.insert((w, h), created);
    Some(created)
}

/// Build an A8R8G8B8 checkerboard test-pattern texture at `w`x`h`.
fn solid_replacement(w: u32, h: u32) -> Option<*mut c_void> {
    let (w, h) = (w as usize, h as usize);
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let c = if ((x / 32) + (y / 32)) % 2 == 0 {
                [0xFF, 0x00, 0xFF, 0xFF] // BGRA magenta
            } else {
                [0x00, 0xFF, 0xFF, 0xFF] // BGRA yellow
            };
            data[i..i + 4].copy_from_slice(&c);
        }
    }
    let dds = wrap_dds(w as u32, h as u32, DdsFormat::Rgb32, 1, &data);
    let device = state_lock().device;
    unsafe { create_texture_from_dds(device, &dds) }
}

/// Resolve, creating if needed, the replacement texture for `texture`'s hash.
/// Locks the state once on the common (cache-hit / no-replacement) paths.
fn replacement_for(texture: *mut c_void) -> Option<*mut c_void> {
    if texture.is_null() {
        return None;
    }
    let (hash, device, dds) = {
        let st = state_lock();
        let hash = match st.hashes.get(&(texture as usize)) {
            Some(&h) => h,
            None => {
                count_event(&EV_REPL_NOHASH, "repl: set-texture with no hash yet", 3);
                return None;
            }
        };
        if let Some(&cached) = st.cache.get(&hash) {
            return Some(cached);
        }
        match st.replacements.get(&hash) {
            Some(dds) => (hash, st.device, Arc::clone(dds)),
            None => {
                count_event(
                    &EV_REPL_NOMATCH,
                    &format!("repl: no match for 0x{hash:08X}"),
                    5,
                );
                return None;
            }
        }
    };
    let created = unsafe { create_texture_from_dds(device, dds.as_slice()) };
    match created {
        Some(tex) => {
            count_event(
                &EV_REPL_OK,
                &format!("repl: applied 0x{hash:08X} ({} bytes)", dds.len()),
                10,
            );
            state_lock().cache.insert(hash, tex);
            Some(tex)
        }
        None => {
            count_event(
                &EV_REPL_FAIL,
                &format!("repl: CREATE FAILED for 0x{hash:08X} ({} bytes)", dds.len()),
                10,
            );
            None
        }
    }
}

type D3dxCreateFromMemory =
    extern "system" fn(*mut c_void, *const c_void, u32, *mut *mut c_void) -> HRESULT;

/// Load a DDS from memory via `D3DXCreateTextureFromFileInMemory` (d3dx9_43.dll).
unsafe fn create_texture_from_dds(device: *mut c_void, dds: &[u8]) -> Option<*mut c_void> {
    if device.is_null() {
        return None;
    }
    let f = d3dx_create_from_memory();
    if !is_callable(f) {
        return None;
    }
    let f: D3dxCreateFromMemory = std::mem::transmute(f);
    // `D3DXCreateTextureFromFileInMemory` internally calls the device's
    // CreateTexture/Lock/Unlock, which are *our* hooks. Suspend capture around it
    // so D3DX's own upload is not re-captured (and we do not re-enter the capture
    // path from inside the game's SetTexture).
    set_capture_suspend(true);
    let mut out: *mut c_void = std::ptr::null_mut();
    let hr = f(
        device,
        dds.as_ptr() as *const c_void,
        dds.len() as u32,
        &mut out,
    );
    set_capture_suspend(false);
    if hr == S_OK && !out.is_null() {
        Some(out)
    } else {
        None
    }
}

fn d3dx_create_from_memory() -> *mut c_void {
    static PTR: OnceLock<usize> = OnceLock::new();
    *PTR.get_or_init(|| {
        let module = d3dx_module();
        if module.is_null() {
            return 0;
        }
        unsafe {
            win32::GetProcAddress(module, b"D3DXCreateTextureFromFileInMemory\0".as_ptr()) as usize
        }
    }) as *mut c_void
}

/// Load `d3dx9_43.dll` from the system directory once.
fn d3dx_module() -> *mut c_void {
    static PTR: OnceLock<usize> = OnceLock::new();
    *PTR.get_or_init(|| {
        let mut path = {
            let mut buf = [0u8; 260];
            let n = unsafe { win32::GetSystemDirectoryA(buf.as_mut_ptr(), 260) };
            if n == 0 {
                b"C:\\Windows\\System32".to_vec()
            } else {
                buf[..n as usize].to_vec()
            }
        };
        path.extend_from_slice(b"\\d3dx9_43.dll\0");
        unsafe { win32::LoadLibraryA(path.as_ptr()) as usize }
    }) as *mut c_void
}

/// Create (once) an A8R8G8B8 overlay thumbnail texture from captured bytes.
/// Create an A8R8G8B8 texture and upload tightly-packed RGBA rows (top-down).
unsafe fn create_rgba_texture(
    device: *mut c_void,
    w: u32,
    h: u32,
    px: &[u8],
) -> Option<*mut c_void> {
    let create: extern "system" fn(
        *mut c_void,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        *mut *mut c_void,
        *mut c_void,
    ) -> i32 = std::mem::transmute(*win32::vtable_of(device).add(D3DDEV_CREATE_TEXTURE));
    let mut tex: *mut c_void = std::ptr::null_mut();
    // Dynamic default-pool textures can be locked with DISCARD and are valid
    // ImGui render targets. MANAGED textures return D3DERR_INVALIDCALL on some
    // D3D9Ex devices.
    let hr = create(
        device,
        w,
        h,
        1,
        0x0000_0200,
        21,
        0,
        &mut tex,
        std::ptr::null_mut(),
    );
    if hr != 0 || tex.is_null() {
        append_log(&format!(
            "overlay: CreateTexture {w}x{h} failed hr=0x{hr:08X} tex={tex:p}"
        ));
        return None;
    }
    let lock: extern "system" fn(*mut c_void, u32, *mut D3DLockedRect, *const c_void, u32) -> i32 =
        std::mem::transmute(*win32::vtable_of(tex).add(D3DTEX_LOCK_RECT));
    let unlock: extern "system" fn(*mut c_void, u32) -> i32 =
        std::mem::transmute(*win32::vtable_of(tex).add(D3DTEX_UNLOCK_RECT));
    let mut lr = D3DLockedRect {
        pitch: 0,
        bits: std::ptr::null_mut(),
    };
    const D3DLOCK_DISCARD: u32 = 0x0000_2000;
    let hr_lock = lock(tex, 0, &mut lr, std::ptr::null(), D3DLOCK_DISCARD);
    if hr_lock == 0 && !lr.bits.is_null() {
        let pitch = lr.pitch as usize;
        for y in 0..h as usize {
            let src = y * w as usize * 4;
            let dst = (lr.bits as *mut u8).add(y * pitch);
            std::ptr::copy_nonoverlapping(px.as_ptr().add(src), dst, w as usize * 4);
        }
        unlock(tex, 0);
    } else {
        append_log(&format!(
            "overlay: LockRect {w}x{h} failed hr=0x{hr_lock:08X}"
        ));
        return None;
    }
    Some(tex)
}

/// Create/reuse a green-highlighted copy of a captured texture, so the selected
/// texture visibly turns green in-world (identifies what you picked).
///
/// The copy is built in [`prepare_highlight`] from `EndScene`, **not** here: a
/// `SetTexture` hook must never create D3D resources (that crashes some games).
unsafe fn tint_for(_device: *mut c_void, texture: *mut c_void) -> Option<*mut c_void> {
    let st = state_lock();
    let hash = *st.hashes.get(&(texture as usize))?;
    st.tint_cache
        .get(&(texture as usize, hash))
        .copied()
        .filter(|tex| !tex.is_null())
}

/// Build the green copy of `hash` (render thread, inside the scene).
unsafe fn build_tint(device: *mut c_void, hash: u32) -> Option<*mut c_void> {
    let (_, _, dds) = dds_for_hash(hash)?;
    let info = parse_header(&dds).ok()?;
    let (w, h) = (info.width, info.height);
    // Refuse absurd sizes: a 4k/8k same-size copy can exhaust a 32-bit game.
    if w == 0 || h == 0 || w > 2048 || h > 2048 || w.saturating_mul(h) > 4_194_304 {
        return None;
    }
    let rgba = decode_rgba8(&dds, &info).ok()?;
    if rgba.len() < w as usize * h as usize * 4 {
        return None;
    }
    // Green-dominant copy that keeps some original detail and stays visible even
    // for textures whose alpha channel is zero.
    let mut px = rgba;
    for c in px.chunks_exact_mut(4) {
        let g = c[1] as u32;
        c[0] = 0;
        c[1] = ((g * 3 / 4) + 96).min(255) as u8;
        c[2] = 0;
        c[3] = c[3].max(128);
    }
    // Our own texture: stop the capture hooks recording/hashing it.
    set_capture_suspend(true);
    let tex = create_rgba_texture(device, w, h, &px);
    set_capture_suspend(false);
    let tex = tex?;
    append_log(&format!(
        "proxy: highlight 0x{hash:08X} ({w}x{h}) green in-world"
    ));
    Some(tex)
}

/// Prepare green copies for the current selection while the device is in a safe
/// state (called from `EndScene`, outside any `SetTexture`).
pub(crate) unsafe fn prepare_highlight(device: *mut c_void) {
    if portable_quiet() || crate::pick::ui_suppressed() {
        return;
    }
    if device.is_null() || !TINT_ON.load(Ordering::Relaxed) {
        return;
    }
    let wanted: Vec<(usize, u32)> = {
        let st = state_lock();
        if st.selected.is_empty() {
            return;
        }
        let mut per_hash: HashMap<u32, u8> = HashMap::new();
        let mut out = Vec::new();
        for (&ptr, &hash) in &st.hashes {
            if !st.selected.contains(&hash) || st.tint_cache.contains_key(&(ptr, hash)) {
                continue;
            }
            let n = per_hash.entry(hash).or_insert(0);
            if *n < 2 {
                out.push((ptr, hash));
                *n += 1;
            }
        }
        out
    };
    for (ptr, hash) in wanted {
        // `None` is cached as a null pointer so a texture we cannot copy is not
        // retried every frame (tint_for filters it out).
        let tex = unsafe { build_tint(device, hash) };
        let mut st = state_lock();
        if st.selected.contains(&hash) {
            st.tint_cache
                .insert((ptr, hash), tex.unwrap_or(std::ptr::null_mut()));
        }
    }
}

fn thumb_fail(hash: u32, reason: &str) {
    static SEEN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&hash) {
        seen.push(hash);
        append_log(&format!("overlay thumb 0x{hash:08X}: {reason}"));
    }
}

fn cache_thumb_failure(hash: u32) {
    state_lock()
        .ovl_tex
        .insert(hash, (std::ptr::null_mut(), 0, 0));
}

unsafe fn ovl_texture(device: *mut c_void, hash: u32) -> Option<(*mut c_void, u32, u32)> {
    if let Some(&v) = state_lock().ovl_tex.get(&hash) {
        return (!v.0.is_null()).then_some(v);
    }
    let Some((_, _, dds)) = dds_for_hash(hash) else {
        thumb_fail(hash, "no captured upload data");
        cache_thumb_failure(hash);
        return None;
    };
    let Ok(info) = parse_header(&dds) else {
        thumb_fail(hash, "invalid DDS header");
        cache_thumb_failure(hash);
        return None;
    };
    let Ok(rgba) = decode_rgba8(&dds, &info) else {
        thumb_fail(hash, "unsupported/undecodable format");
        cache_thumb_failure(hash);
        return None;
    };
    let (tw, th, px) = downscale(&rgba, info.width, info.height, 64);
    if tw == 0 || th == 0 {
        cache_thumb_failure(hash);
        return None;
    }
    let tex = match create_rgba_texture(device, tw, th, &px) {
        Some(t) => t,
        None => {
            thumb_fail(hash, "CreateTexture/Lock failed");
            cache_thumb_failure(hash);
            return None;
        }
    };
    state_lock().ovl_tex.insert(hash, (tex, tw, th));
    Some((tex, tw, th))
}

/// Full-resolution preview texture for the selected texture (no downscale).
unsafe fn preview_texture(device: *mut c_void, hash: u32) -> Option<(*mut c_void, u32, u32)> {
    if let Some(&v) = state_lock().ovl_preview.get(&hash) {
        return Some(v);
    }
    let (_, _, dds) = dds_for_hash(hash)?;
    let info = parse_header(&dds).ok()?;
    let rgba = decode_rgba8(&dds, &info).ok()?;
    let (w, h) = (info.width, info.height);
    if w == 0 || h == 0 || rgba.len() < w as usize * h as usize * 4 {
        return None;
    }
    let tex = create_rgba_texture(device, w, h, &rgba)?;
    state_lock().ovl_preview.insert(hash, (tex, w, h));
    Some((tex, w, h))
}

/// Build the original texture's DDS from the surface bytes we captured.
fn dds_for_hash(hash: u32) -> Option<(u32, u32, Vec<u8>)> {
    let st = state_lock();
    let ptr = st
        .hashes
        .iter()
        .find(|(_, &h)| h == hash)
        .map(|(&p, _)| p)?;
    let &(w, h, fmt) = st.dims.get(&ptr)?;
    let bytes = st.uploads.get(&ptr)?;
    let df = d3dfmt_to_dds(fmt)?;
    Some((w, h, wrap_dds(w, h, df, 1, bytes)))
}

/// The first capture for a hash, read from the on-disk original cache.
fn dds_for_original(hash: u32) -> Option<(u32, u32, Vec<u8>)> {
    let st = state_lock();
    if !st.cache_all || st.cache_dir.is_empty() {
        return None;
    }
    let path = cache_path(&st.cache_dir, hash);
    drop(st);
    let dds = std::fs::read(path).ok()?;
    let info = texmod_core::texture::parse_header(&dds).ok()?;
    Some((info.width, info.height, dds))
}

fn cache_path(dir: &str, hash: u32) -> std::path::PathBuf {
    std::path::Path::new(dir).join(format!("0x{hash:08X}.dds"))
}

fn cache_original(dir: &str, hash: u32, w: u32, h: u32, fmt: u32, bytes: &[u8]) {
    let Some(df) = d3dfmt_to_dds(fmt) else {
        return;
    };
    let path = cache_path(dir, hash);
    if path.exists() {
        return;
    }
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let dds = wrap_dds(w, h, df, 1, bytes);
    let _ = std::fs::write(path, dds);
}

fn downscale(rgba: &[u8], w: u32, h: u32, max: u32) -> (u32, u32, Vec<u8>) {
    if w <= max && h <= max {
        return (w, h, rgba.to_vec());
    }
    let scale = max as f32 / w.max(h) as f32;
    let tw = ((w as f32 * scale) as u32).max(1);
    let th = ((h as f32 * scale) as u32).max(1);
    let mut out = vec![0u8; (tw * th * 4) as usize];
    for y in 0..th {
        for x in 0..tw {
            let sx = (x * w / tw).min(w - 1);
            let sy = (y * h / th).min(h - 1);
            let si = ((sy * w + sx) * 4) as usize;
            let di = ((y * tw + x) * 4) as usize;
            out[di..di + 4].copy_from_slice(&rgba[si..si + 4]);
        }
    }
    (tw, th, out)
}

/// Send a downscaled RGBA preview of the texture with `hash` (host request).
pub fn request_thumbnail(hash: u32) {
    let Some((tw, th, small)) = thumbnail_payload(hash) else {
        append_log(&format!("proxy: thumbnail miss 0x{hash:08X}"));
        return;
    };
    crate::ipc::send(ClientMessage::Thumbnail {
        hash,
        width: tw,
        height: th,
        rgba: small,
    });
}

/// Original texture preview (never the replacement), for the comparison pane.
pub fn request_original_thumbnail(hash: u32) {
    let Some((tw, th, small)) = original_thumbnail_payload(hash) else {
        append_log(&format!("proxy: original thumbnail miss 0x{hash:08X}"));
        return;
    };
    crate::ipc::send(ClientMessage::OriginalThumbnail {
        hash,
        width: tw,
        height: th,
        rgba: small,
    });
}

fn thumbnail_payload(hash: u32) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, dds) = dds_for_hash(hash)?;
    let info = parse_header(&dds).ok()?;
    let rgba = decode_rgba8(&dds, &info).ok()?;
    let (tw, th, small) = downscale(&rgba, w, h, 96);
    (tw > 0 && th > 0).then_some((tw, th, small))
}

fn original_thumbnail_payload(hash: u32) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, dds) = dds_for_original(hash)?;
    let info = parse_header(&dds).ok()?;
    let rgba = decode_rgba8(&dds, &info).ok()?;
    let (tw, th, small) = downscale(&rgba, w, h, 96);
    (tw > 0 && th > 0).then_some((tw, th, small))
}

/// Encode a texture's original DDS into `format` bytes (or the raw DDS).
fn encode_surface(dds: &[u8], format: &str) -> Option<Vec<u8>> {
    if format.eq_ignore_ascii_case("dds") {
        return Some(dds.to_vec());
    }
    let info = parse_header(dds).ok()?;
    let rgba = decode_rgba8(dds, &info).ok()?;
    let img = image::RgbaImage::from_raw(info.width, info.height, rgba)?;
    let fmt = match format.to_lowercase().as_str() {
        "png" => image::ImageFormat::Png,
        "bmp" => image::ImageFormat::Bmp,
        "tga" => image::ImageFormat::Tga,
        "jpg" | "jpeg" => image::ImageFormat::Jpeg,
        _ => return Some(dds.to_vec()),
    };
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, fmt)
        .ok()?;
    Some(buf.into_inner())
}

fn ext_for(format: &str) -> &'static str {
    match format.to_lowercase().as_str() {
        "png" => "png",
        "bmp" => "bmp",
        "tga" => "tga",
        "jpg" | "jpeg" => "jpg",
        _ => "dds",
    }
}

/// A safe file stem (no path separators or Windows-invalid characters).
fn sanitize_stem(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty()
        || s.chars().any(|c| {
            matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()
        })
    {
        return None;
    }
    Some(s.to_string())
}

/// Append a `0xHASH|file` line to `dir\texmod.log`, so a renamed export still
/// binds back to its hash (the "proper filenames" flow).
fn append_manifest(dir: &str, hash: u32, file: &str) {
    use std::io::Write;
    let _ = std::fs::create_dir_all(dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::path::Path::new(dir).join("texmod.log"))
    {
        let _ = writeln!(f, "0x{hash:08X}|{file}");
    }
}

/// Append a `0xHASH=FORMAT` line to `dir\texmod.formats`, recording the original
/// compression so the explorer can warn if an edited file changed it.
fn append_formats(dir: &str, hash: u32, fmt: &str) {
    use std::io::Write;
    let _ = std::fs::create_dir_all(dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::path::Path::new(dir).join("texmod.formats"))
    {
        let _ = writeln!(f, "0x{hash:08X}={fmt}");
    }
}

/// Write a texture as `<stem>.<ext>` (`stem` defaults to `0xHASH`) and record it
/// in `texmod.log`. Returns the file name written.
fn write_texture(hash: u32, format: &str, dir: &str, name: Option<&str>) -> Option<String> {
    if dir.is_empty() {
        return None;
    }
    // Prefer the bytes captured in memory: the explorer's Extract buttons must
    // work whether or not "cache originals" is enabled. The on-disk cache is the
    // fallback for textures whose in-memory upload was pruned.
    let dds = dds_for_hash(hash)
        .map(|(_, _, d)| d)
        .or_else(|| dds_for_original(hash).map(|(_, _, d)| d))?;
    let bytes = encode_surface(&dds, format)?;
    let _ = std::fs::create_dir_all(dir);
    let stem = name
        .and_then(sanitize_stem)
        .unwrap_or_else(|| format!("0x{hash:08X}"));
    let file = format!("{stem}.{}", ext_for(format));
    let path = std::path::Path::new(dir).join(&file);
    std::fs::write(&path, &bytes).ok()?;
    append_manifest(dir, hash, &file);
    if let Ok(info) = texmod_core::texture::parse_header(&dds) {
        append_formats(dir, hash, &info.format.name());
    }
    Some(file)
}

/// Save one texture in `format` into `dir`, optionally named `name`.
pub fn save_texture(hash: u32, format: &str, dir: &str, name: &str) {
    if portable_quiet() {
        return;
    }
    let dir = host_path(dir.to_string());
    let dir = dir.as_str();
    match write_texture(hash, format, dir, Some(name)) {
        Some(file) => {
            append_log(&format!("proxy: saved {file}"));
            crate::ipc::send(ClientMessage::Logged {
                path: format!("{dir}\\{file}"),
            });
        }
        None => append_log(&format!("proxy: save miss 0x{hash:08X}")),
    }
}

/// Human-readable D3D format name used by the size/format save filters.
fn d3dfmt_label(fmt: u32) -> String {
    match fmt {
        0x3154_5844 => "DXT1".into(),
        0x3254_5844 => "DXT2".into(),
        0x3354_5844 => "DXT3".into(),
        0x3454_5844 => "DXT4".into(),
        0x3554_5844 => "DXT5".into(),
        0x3149_5441 => "ATI1".into(),
        0x3249_5441 => "ATI2".into(),
        21 => "A8R8G8B8".into(),
        22 => "X8R8G8B8".into(),
        23 => "R5G6B5".into(),
        24 => "X1R5G5B5".into(),
        25 => "A1R5G5B5".into(),
        26 => "A4R4G4B4".into(),
        27 => "A8".into(),
        28 => "X8".into(),
        0 => "UNKNOWN".into(),
        other => format!("0x{other:X}"),
    }
}

/// Save every tracked texture that has surface data, in `format`, into `dir`.
pub fn save_all(format: &str, dir: &str) {
    save_all_filtered(format, dir, 0, 0, &[]);
}

/// Save all textures matching the optional uMod-style filters:
/// `min_width`/`min_height` (0 = no minimum) and `formats` (empty = any).
pub fn save_all_filtered(
    format: &str,
    dir: &str,
    min_width: u32,
    min_height: u32,
    formats: &[String],
) {
    if portable_quiet() {
        return;
    }
    let dir = host_path(dir.to_string());
    let dir = dir.as_str();
    let wanted: std::collections::HashSet<String> = formats
        .iter()
        .map(|f| f.trim().to_ascii_uppercase())
        .filter(|f| !f.is_empty() && f != "ANY")
        .collect();
    let min_side = min_width.max(min_height);
    let mut seen = std::collections::HashSet::new();
    let items: Vec<u32> = {
        let st = state_lock();
        st.uploads
            .keys()
            .filter_map(|p| {
                let hash = *st.hashes.get(p)?;
                let &(w, h, fmt) = st.dims.get(p)?;
                if min_side > 0 && w.max(h) < min_side {
                    return None;
                }
                if !wanted.is_empty() && !wanted.contains(&d3dfmt_label(fmt).to_ascii_uppercase()) {
                    return None;
                }
                seen.insert(hash).then_some(hash)
            })
            .collect()
    };
    let mut n = 0usize;
    for h in items {
        if write_texture(h, format, dir, None).is_some() {
            n += 1;
        }
    }
    append_log(&format!(
        "proxy: save_all {n} -> {dir} (min {min_width}x{min_height}, {} format filter(s))",
        wanted.len()
    ));
}

#[cfg(test)]
mod capture_filter_tests {
    use super::*;

    /// Formats the explorer cannot decode must never enter the list: video
    /// luminance buffers (L8), depth formats and `D3DFMT_NULL` only produced
    /// blank cells (and, in streaming games, thousands of them).
    #[test]
    fn capture_skips_unsupported_formats() {
        for fmt in [50u32, 77, 0x4E54_5A49, 0x4C4C_554E, 0] {
            assert!(
                !capture_format_supported(fmt),
                "format {fmt:#x} must be skipped"
            );
        }
        for fmt in [
            0x3154_5844,
            0x3254_5844,
            0x3354_5844,
            0x3554_5844,
            0x3149_5441,
            0x3249_5441,
            21,
            22,
        ] {
            assert!(
                capture_format_supported(fmt),
                "format {fmt:#x} must be captured"
            );
        }
    }

    /// Render targets and depth-stencil surfaces are not authored textures.
    #[test]
    fn capture_skips_render_targets_and_depth_stencil() {
        assert!(junk_usage(0x1)); // D3DUSAGE_RENDERTARGET
        assert!(junk_usage(0x2)); // D3DUSAGE_DEPTHSTENCIL
        assert!(junk_usage(0x200 | 0x1));
        assert!(!junk_usage(0)); // plain texture
        assert!(!junk_usage(0x200)); // D3DUSAGE_DYNAMIC
        assert!(!junk_usage(0x8)); // D3DUSAGE_AUTOGENMIPMAP
    }
}

#[cfg(test)]
mod filter_flag_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::sync::Mutex;

    /// These tests share the proxy's global state, so they must not interleave.
    static STATE_LOCK: Mutex<()> = Mutex::new(());
    static BOUND_TEXTURE: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn stub_set_texture(
        _this: *mut c_void,
        _stage: u32,
        texture: *mut c_void,
    ) -> HRESULT {
        BOUND_TEXTURE.store(texture as usize, AtomicOrdering::Release);
        S_OK
    }

    #[test]
    fn filter_flag_lists_drawn_and_ignores_stale_revisions() {
        let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut st = state_lock();
            st.order = vec![11, 12, 13];
            st.hashes.insert(11, 0xAA);
            st.hashes.insert(12, 0xBB);
            st.hashes.insert(13, 0xCC);
            for p in [11usize, 12, 13] {
                st.dims.insert(p, (64, 64, 21));
                let h = *st.hashes.get(&p).unwrap();
                st.times.insert(h, 1);
            }
            st.drawn.clear();
            st.drawn.insert(0xAA);
            st.selected.clear();
            st.filter_drawn = true;
            st.filter_rev = 2;
        }
        FILTER_DRAWN.store(true, Ordering::Release);
        let list = overlay_list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0, 0xAA);

        // A greeting built before the overlay toggle carries a lower revision
        // and must not switch the filter off.
        set_flags(false, 100, true, 1);
        assert!(state_lock().filter_drawn);
        assert_eq!(overlay_list().len(), 1);

        // A newer explicit desktop change is accepted.
        set_flags(false, 100, true, 3);
        assert!(!state_lock().filter_drawn);
        assert_eq!(overlay_list().len(), 3);
        {
            let mut st = state_lock();
            st.order.clear();
            st.hashes.clear();
            st.dims.clear();
            st.times.clear();
            st.drawn.clear();
        }
        FILTER_DRAWN.store(false, Ordering::Release);
    }

    /// A selected texture is bound as our green highlight copy; it is still a
    /// texture the game drew this frame and must stay in the `*` filtered list.
    #[test]
    fn filter_lists_selected_texture_after_highlight_substitution() {
        let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ptr = 0x1234usize;
        let hash = 0xD00D_1234u32;
        let green = 0x5678usize as *mut c_void;
        {
            let mut st = state_lock();
            st.order = vec![ptr];
            st.hashes.insert(ptr, hash);
            st.dims.insert(ptr, (64, 64, 21));
            st.times.insert(hash, 1);
            st.selected.clear();
            st.selected.insert(hash);
            st.tint_cache.insert((ptr, hash), green);
            st.drawn.clear();
            st.filter_drawn = true;
        }
        FILTER_DRAWN.store(true, Ordering::Release);
        TINT_ON.store(true, Ordering::Release);
        HAS_REPLACEMENTS.store(false, Ordering::Release);
        BOUND_TEXTURE.store(0, AtomicOrdering::Release);

        let hr = set_texture_pipeline(
            stub_set_texture,
            std::ptr::null_mut(),
            0,
            ptr as *mut c_void,
        );

        assert_eq!(hr, S_OK);
        assert_eq!(
            BOUND_TEXTURE.load(AtomicOrdering::Acquire),
            green as usize,
            "the selected texture should still be forwarded as its highlight copy"
        );
        assert!(
            state_lock().drawn.contains(&hash),
            "the original game texture binding must still count as drawn"
        );
        let list = overlay_list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0, hash);

        {
            let mut st = state_lock();
            st.order.clear();
            st.hashes.clear();
            st.dims.clear();
            st.times.clear();
            st.selected.clear();
            st.tint_cache.clear();
            st.drawn.clear();
            st.filter_drawn = false;
        }
        FILTER_DRAWN.store(false, Ordering::Release);
        BOUND_TEXTURE.store(0, AtomicOrdering::Release);
    }
}

#[cfg(test)]
mod portable_tests {
    use super::{portable_packages, TEXMOD2_PORTABLE_FLAG};
    use std::path::{Path, PathBuf};
    use texmod_core::portable::{PortableConfig, PORTABLE_CONFIG_FILE};

    fn unique(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("texmod2-portable-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_config(dir: &Path, cfg: &PortableConfig) {
        std::fs::write(dir.join(PORTABLE_CONFIG_FILE), cfg.to_json()).unwrap();
    }

    #[test]
    fn discovery_finds_tpf_next_to_the_game_and_in_package_folders() {
        let dir = std::env::temp_dir().join(format!("texmod2-portable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("texmod2").join("packages")).unwrap();
        std::fs::create_dir_all(dir.join("packages")).unwrap();
        std::fs::write(dir.join("a.tpf"), b"x").unwrap();
        std::fs::write(dir.join("b.TPF"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        std::fs::write(dir.join("texmod2").join("packages").join("c.tpf"), b"x").unwrap();
        std::fs::write(dir.join("packages").join("d.tpf"), b"x").unwrap();

        let found = portable_packages(&dir);
        // Deterministic (sorted by path) load order.
        assert!(
            found.windows(2).all(|w| w[0] <= w[1]),
            "not sorted: {found:?}"
        );
        let mut names: Vec<String> = found
            .iter()
            .map(|p| {
                std::path::Path::new(p)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(names, vec!["a.tpf", "b.TPF", "c.tpf", "d.tpf"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovery_ignores_a_missing_folder() {
        let dir =
            std::env::temp_dir().join(format!("texmod2-portable-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(portable_packages(&dir).is_empty());
    }

    #[test]
    fn config_selects_only_listed_tpf_files_in_order() {
        let dir = unique("config-subset");
        for name in ["a.tpf", "b.tpf", "c.tpf", "notes.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        write_config(
            &dir,
            &PortableConfig {
                version: 1,
                auto_discover: false,
                packages: vec![
                    "c.tpf".into(),
                    "missing.tpf".into(),
                    "../escape.tpf".into(),
                    "notes.txt".into(),
                    "a.tpf".into(),
                    "c.tpf".into(),
                ],
            },
        );
        let found = portable_packages(&dir);
        assert_eq!(
            found,
            vec![
                dir.join("c.tpf").display().to_string(),
                dir.join("a.tpf").display().to_string(),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_auto_discover_appends_glob_without_duplicates() {
        let dir = unique("config-auto");
        std::fs::create_dir_all(dir.join("texmod2").join("packages")).unwrap();
        std::fs::create_dir_all(dir.join("packages")).unwrap();
        std::fs::write(dir.join("a.tpf"), b"x").unwrap();
        std::fs::write(dir.join("b.tpf"), b"x").unwrap();
        std::fs::write(dir.join("texmod2").join("packages").join("c.tpf"), b"x").unwrap();
        std::fs::write(dir.join("packages").join("d.tpf"), b"x").unwrap();
        write_config(
            &dir,
            &PortableConfig {
                version: 1,
                auto_discover: true,
                packages: vec!["b.tpf".into()],
            },
        );
        let found = portable_packages(&dir);
        assert_eq!(found.len(), 4, "listed + discovered: {found:?}");
        assert_eq!(Path::new(&found[0]), dir.join("b.tpf"));
        let rest: Vec<&str> = found[1..].iter().map(String::as_str).collect();
        for path in [
            dir.join("a.tpf"),
            dir.join("packages").join("d.tpf"),
            dir.join("texmod2").join("packages").join("c.tpf"),
        ] {
            assert!(
                rest.contains(&path.display().to_string().as_str()),
                "missing {} in {found:?}",
                path.display()
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_config_falls_back_to_glob() {
        let dir = unique("config-invalid");
        std::fs::write(dir.join("a.tpf"), b"x").unwrap();
        std::fs::write(dir.join("b.tpf"), b"x").unwrap();
        let expected = vec![
            dir.join("a.tpf").display().to_string(),
            dir.join("b.tpf").display().to_string(),
        ];
        for raw in [
            b"{ not json".as_slice(),
            br#"{"version":2,"auto_discover":false,"packages":["a.tpf"]}"#.as_slice(),
        ] {
            std::fs::write(dir.join(PORTABLE_CONFIG_FILE), raw).unwrap();
            assert_eq!(portable_packages(&dir), expected);
        }
        // A valid empty config is honoured: no glob fallback.
        write_config(
            &dir,
            &PortableConfig {
                version: 1,
                auto_discover: false,
                packages: Vec::new(),
            },
        );
        assert!(portable_packages(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn embedded_flag_bytes_match_shared_identity_constants() {
        let flag = unsafe { std::ptr::read_volatile(std::ptr::addr_of!(TEXMOD2_PORTABLE_FLAG)) };
        assert_eq!(&flag[..], texmod_core::identity::PORTABLE_FLAG_OFF);
        assert_eq!(flag.len(), 20);
        assert_eq!(texmod_core::identity::PORTABLE_FLAG_ON.len(), 20);
    }
}
