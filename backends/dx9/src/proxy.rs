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
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use texmod_core::hash::texmod_checksum;
use texmod_core::protocol::{ClientMessage, Replacement};
use texmod_core::texture::{
    d3dformat_bits_per_pixel, decode_rgba8, parse_header, wrap_dds, DdsFormat,
};

use crate::win32::{self, DWORD, HRESULT, S_OK, UINT};

// --- vtable slot indices ---------------------------------------------------

const ID3D9_CREATE_DEVICE: usize = 16;
const ID3D9EX_CREATE_DEVICE_EX: usize = 18;

const D3DDEV_RESET: usize = 16;
const D3DDEV_CREATE_TEXTURE: usize = 23;
const D3DDEV_SET_TEXTURE: usize = 65;
const D3DDEV_END_SCENE: usize = 42;
const D3DDEV_PRESENT: usize = 17;
const D3DDEV_SET_RENDER_STATE: usize = 57;
const D3DDEV_DRAW_PRIMITIVE_UP: usize = 83;
const D3DDEV_SET_FVF: usize = 89;

/// In-game explorer grid geometry.
const OVL_COLS: usize = 6;
const OVL_ROWS: usize = 6;
const OVL_CELL: f32 = 64.0;
const OVL_PAD: f32 = 6.0;

const D3DTEX_LOCK_RECT: usize = 19;
const D3DTEX_UNLOCK_RECT: usize = 20;

#[allow(dead_code)]
const ID3DXFONT_DRAWTEXTA: usize = 9;

#[repr(C)]
pub struct D3DLockedRect {
    pub pitch: i32,
    pub bits: *mut c_void,
}

// The original (system) methods our hooks chain to. Published lock-free so the
// hot hooks (`SetTexture`, `EndScene`, ...) never take the state mutex.
static ORIG_CREATE_DEVICE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_CREATE_DEVICE_EX: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_CREATE_TEXTURE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_SET_TEXTURE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_END_SCENE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_PRESENT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_LOCK_RECT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_UNLOCK_RECT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_RESET: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Load an original method pointer (lock-free).
macro_rules! orig {
    ($slot:ident) => {
        $slot.load(Ordering::Acquire)
    };
}

/// Embedded marker so the host GUI can tell our proxy apart from a game's real
/// `d3d9.dll` before backing anything up.
pub static TEXMOD2_MARKER: [u8; 17] = *b"TEXMOD2PROXYMARK\0";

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
    #[allow(dead_code)]
    uploads: HashMap<usize, Vec<u8>>,
    /// hash -> replacement DDS bytes
    replacements: HashMap<u32, Vec<u8>>,
    /// hash -> created replacement texture
    cache: HashMap<u32, *mut c_void>,
    hooked_device_vt: usize,
    hooked_texture_vt: usize,
    /// Lazily-created `ID3DXFont` for the overlay.
    font: *mut c_void,
    /// Whether the in-game overlay is enabled.
    osd: bool,
    /// Logging state.
    log_enabled: bool,
    log_save_all: bool,
    log_out_dir: String,
    saved: std::collections::HashSet<u32>,
    /// In-game selection: texture pointers in first-seen order, the current
    /// index, and the hashes bound this frame (for the `*` filter).
    order: Vec<usize>,
    seen: std::collections::HashSet<usize>,
    sent_hashes: std::collections::HashSet<u32>,
    drawn: std::collections::HashSet<u32>,
    sel: usize,
    filter_drawn: bool,
    /// Configurable log key (0 = VK_RETURN).
    log_key: u32,
    prev_keys: [bool; 10],
    /// Last selection reported to the host over IPC.
    last_sent: Option<(u32, u32, u32)>,
    /// Test-pattern textures cached by (width, height).
    test_cache: HashMap<(u32, u32), *mut c_void>,
    /// Overlay thumbnail textures (our own), cached by hash with (tex, w, h).
    ovl_tex: HashMap<u32, (*mut c_void, u32, u32)>,
    /// First visible cell index in the in-game explorer grid.
    ovl_first: usize,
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
            replacements: HashMap::new(),
            cache: HashMap::new(),
            hooked_device_vt: 0,
            hooked_texture_vt: 0,
            font: std::ptr::null_mut(),
            osd: false,
            log_enabled: false,
            log_save_all: false,
            log_out_dir: String::new(),
            saved: std::collections::HashSet::new(),
            order: Vec::new(),
            seen: std::collections::HashSet::new(),
            sent_hashes: std::collections::HashSet::new(),
            drawn: std::collections::HashSet::new(),
            sel: 0,
            filter_drawn: false,
            log_key: 0,
            prev_keys: [false; 10],
            last_sent: None,
            test_cache: HashMap::new(),
            ovl_tex: HashMap::new(),
            ovl_first: 0,
        })
    })
}

/// Register/replace the replacement set. `dds` bytes are stored keyed by hash.
pub fn set_replacements(replacements: Vec<Replacement>) {
    if let Ok(mut st) = state().lock() {
        st.replacements.clear();
        for r in replacements {
            st.replacements.insert(r.hash, r.dds);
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

/// Read the given `.tpf` packages and build the replacement map locally, so the
/// texture bytes never cross the IPC pipe. Runs on the IPC thread; the first
/// package wins on hash conflicts.
pub fn set_packages(paths: Vec<String>) {
    let mut map: HashMap<u32, Vec<u8>> = HashMap::new();
    for p in &paths {
        let Ok(reader) = texmod_core::tpf::TpfReader::open_file(std::path::Path::new(p)) else {
            append_log(&format!("proxy: set_packages cannot open {p}"));
            continue;
        };
        let defs = match reader.def_text() {
            Ok(Some(text)) => texmod_core::def::parse(&text).unwrap_or_default(),
            _ => Vec::new(),
        };
        for d in defs {
            let name = texmod_core::tpf::normalize_entry_name(&d.path);
            if let Ok(Some(entry)) = reader.read(&name) {
                map.entry(d.hash).or_insert(entry.data);
            }
        }
    }
    append_log(&format!(
        "proxy: set_packages files={} entries={}",
        paths.len(),
        map.len()
    ));
    let mut st = state_lock();
    st.replacements = map;
    st.cache.clear();
    HAS_REPLACEMENTS.store(!st.replacements.is_empty(), Ordering::Release);
}

/// Directory of the running executable (the game folder), used as the default
/// home for diagnostic output so it lands somewhere writable.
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

/// Directories where diagnostics are written: `%TEMP%` (where it has always
/// worked) and the game folder, so the files are found either way.
fn diag_dirs() -> &'static Vec<String> {
    static DIRS: OnceLock<Vec<String>> = OnceLock::new();
    DIRS.get_or_init(|| {
        // Write next to the game executable only; no %TEMP% copies.
        match game_dir() {
            Some(d) => vec![d],
            None => vec![".".to_string()],
        }
    })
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
    *ON.get_or_init(|| std::env::var_os("TEXMOD2_OSD").is_some())
}

/// Always-on, bounded lifecycle log next to the game exe (`texmod2_proxy.log`),
/// so we can diagnose whether the proxy loaded and talked to the host without
/// any environment setup.
fn log_path() -> Option<String> {
    game_dir().map(|d| format!("{d}\\texmod2_proxy.log"))
}

static LOG_LINES: AtomicU32 = AtomicU32::new(0);

fn append_log(line: &str) {
    use std::io::Write;
    if LOG_LINES.fetch_add(1, Ordering::Relaxed) > 4000 {
        return;
    }
    if let Some(path) = log_path() {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(f, "{line}");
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

// --- In-game controls (parity with TexMod) --------------------------------

const VK_RETURN: i32 = 0x0D;
const VK_NUMPAD_ADD: i32 = 0x6B;
const VK_NUMPAD_SUBTRACT: i32 = 0x6D;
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
}

/// Save the currently selected texture as a DDS (logging mode).
fn save_selected(st: &State) {
    if !st.log_enabled || st.log_out_dir.is_empty() {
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
    let mut st = state_lock();
    if edge(&mut st, 0, VK_NUMPAD_ADD) {
        select_step(&mut st, 1);
    }
    if edge(&mut st, 1, VK_NUMPAD_SUBTRACT) {
        select_step(&mut st, -1);
    }
    if edge(&mut st, 2, VK_NUMPAD_MULTIPLY) {
        st.filter_drawn = !st.filter_drawn;
        FILTER_DRAWN.store(st.filter_drawn, Ordering::Release);
    }
    if edge(&mut st, 3, VK_NUMPAD_DIVIDE) {
        st.sel = 0;
        st.cache.clear();
    }
    if edge(&mut st, 4, VK_DECIMAL) {
        st.cache.clear();
    }
    let log_key = if st.log_key == 0 {
        VK_RETURN
    } else {
        st.log_key as i32
    };
    if edge(&mut st, 5, log_key) {
        save_selected(&st);
    }

    // In-game explorer: mouse click selects a cell; PageUp/PageDown scroll.
    if edge(&mut st, 6, 0x01) {
        let mut pt = win32::Point { x: 0, y: 0 };
        let hwnd = unsafe { win32::GetForegroundWindow() };
        let ok = unsafe { win32::GetCursorPos(&mut pt) } != 0
            && unsafe { win32::ScreenToClient(hwnd, &mut pt) } != 0;
        if ok {
            let cell = OVL_CELL + OVL_PAD;
            let (fx, fy) = (pt.x as f32, pt.y as f32);
            if fx >= OVL_PAD && fy >= OVL_PAD {
                let col = ((fx - OVL_PAD) / cell) as usize;
                let row = ((fy - OVL_PAD) / cell) as usize;
                if col < OVL_COLS && row < OVL_ROWS {
                    let idx = st.ovl_first + row * OVL_COLS + col;
                    let hashes = unique_hashes(&st);
                    if idx < hashes.len() {
                        let h = hashes[idx];
                        if let Some(op) = st.order.iter().position(|p| st.hashes.get(p) == Some(&h))
                        {
                            st.sel = op;
                        }
                    }
                }
            }
        }
    }
    if edge(&mut st, 7, 0x21) {
        st.ovl_first = st.ovl_first.saturating_sub(OVL_COLS * OVL_ROWS);
    }
    if edge(&mut st, 8, 0x22) {
        st.ovl_first = st.ovl_first.saturating_add(OVL_COLS * OVL_ROWS);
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
    if st.last_sent != Some(cur) {
        st.last_sent = Some(cur);
        crate::ipc::send(ClientMessage::Selection {
            hash: cur.0,
            index: cur.1,
            count: cur.2,
        });
    }
    st.drawn.clear();
}

/// Dump the exact bytes we hashed (level-0 LockRect surface) for offline
/// validation. Off unless `TEXMOD2_SURFACEDIR` is set, so normal play does no
/// per-texture disk I/O.
fn dump_surface(hash: u32, w: u32, h: u32, fmt: u32, data: &[u8]) {
    let Ok(dir) = std::env::var("TEXMOD2_SURFACEDIR") else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(format!("{dir}\\{hash:08X}_{w}x{h}_{fmt:08X}.bin"), data);
}

/// Toggle the overlay `*` filter and the replace overlay.
pub fn set_flags(filter_drawn: bool, replace_overlay: bool) {
    if let Ok(mut st) = state().lock() {
        st.filter_drawn = filter_drawn;
        st.osd = replace_overlay;
    }
    FILTER_DRAWN.store(filter_drawn, Ordering::Release);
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
pub fn set_logging(enabled: bool, save_all: bool, out_dir: String, log_key: u32) {
    if let Ok(mut st) = state().lock() {
        st.log_enabled = enabled;
        st.log_save_all = save_all;
        st.log_out_dir = out_dir;
        st.log_key = log_key;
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

/// The overlay text lines and their colours (0xAARRGGBB).
#[allow(dead_code)]
fn osd_lines() -> Vec<(String, u32)> {
    let st = state_lock();
    let repl = st.replacements.len();
    let total = st.order.len();
    let sel = if total == 0 { 0 } else { st.sel.min(total - 1) };
    let hash = st
        .order
        .get(sel)
        .and_then(|p| st.hashes.get(p))
        .copied()
        .unwrap_or(0);
    let (w, h) = st
        .order
        .get(sel)
        .and_then(|p| st.dims.get(p))
        .map(|&(w, h, _)| (w, h))
        .unwrap_or((0, 0));
    let replaced = st.replacements.contains_key(&hash);
    let filter = if st.filter_drawn { "  [drawn]" } else { "" };
    vec![
        (
            format!("TexMod2   {total} textures   {repl} replacements{filter}"),
            0xFFFF_FF00,
        ),
        (
            format!(
                "Selected {}/{}   0x{hash:08X}   {w}x{h}",
                if total == 0 { 0 } else { sel + 1 },
                total
            ),
            0xFFFF_FFFF,
        ),
        (
            if replaced {
                "REPLACED".to_string()
            } else {
                "not replaced".to_string()
            },
            if replaced { 0xFF00_FF00 } else { 0xFF80_8080 },
        ),
    ]
}

// --- exports ---------------------------------------------------------------

/// Proxy for `Direct3DCreate9`.
#[export_name = "Direct3DCreate9"]
#[allow(non_snake_case)]
pub extern "system" fn Direct3DCreate9(sdk_version: u32) -> *mut c_void {
    record_event("loaded: Direct3DCreate9");
    crate::ipc::ensure_started();
    let create = win32::resolve_system(b"Direct3DCreate9\0");
    if create.is_null() {
        return std::ptr::null_mut();
    }
    let f: extern "system" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(create) };
    let d3d9 = f(sdk_version);
    if !d3d9.is_null() {
        unsafe { install_id3d9_hooks(d3d9, false) };
    }
    d3d9
}

/// Proxy for `Direct3DCreate9Ex`.
#[export_name = "Direct3DCreate9Ex"]
#[allow(non_snake_case, clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn Direct3DCreate9Ex(sdk_version: u32, out: *mut *mut c_void) -> HRESULT {
    record_event("loaded: Direct3DCreate9Ex");
    crate::ipc::ensure_started();
    let create = win32::resolve_system(b"Direct3DCreate9Ex\0");
    if create.is_null() {
        return -1;
    }
    let f: extern "system" fn(u32, *mut *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(create) };
    let hr = f(sdk_version, out);
    if hr == S_OK && !out.is_null() && unsafe { !(*out).is_null() } {
        unsafe { install_id3d9_hooks(*out, true) };
    }
    hr
}

unsafe fn install_id3d9_hooks(d3d9: *mut c_void, ex: bool) {
    let vt = win32::vtable_of(d3d9);
    if ex {
        let old = win32::patch_slot(
            vt,
            ID3D9EX_CREATE_DEVICE_EX,
            hook_create_device_ex as *mut c_void,
        );
        ORIG_CREATE_DEVICE_EX.store(old, Ordering::Release);
    } else {
        let old = win32::patch_slot(vt, ID3D9_CREATE_DEVICE, hook_create_device as *mut c_void);
        ORIG_CREATE_DEVICE.store(old, Ordering::Release);
    }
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
    if orig.is_null() {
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
    if orig.is_null() {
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

unsafe fn on_device_created(device: *mut c_void) {
    count_event(&EV_DEV, "device-created", 3);
    let vt = win32::vtable_of(device);

    // Many runtimes expose the device through the IDirect3DDevice9Ex interface,
    // whose vtable is separate from the plain IDirect3DDevice9 vtable. Patch both.
    let qi: extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HRESULT =
        std::mem::transmute(*vt);
    let mut ex: *mut c_void = std::ptr::null_mut();
    let ex_vt = if qi(device, &IID_ID3DDEVICE9EX, &mut ex) == S_OK && !ex.is_null() {
        let v = win32::vtable_of(ex);
        let release: extern "system" fn(*mut c_void) -> u32 =
            std::mem::transmute(*win32::vtable_of(ex).add(2));
        release(ex);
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
            let watch: [(usize, *mut c_void, &str); 5] = [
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
                (D3DDEV_RESET, hook_reset as *mut c_void, "reset"),
            ];
            let mut last: [usize; 5] = watch.map(|(_, w, _)| w as usize);
            let mut rehooks: [u32; 5] = [0; 5];
            append_log(&format!("# vtmon start vt={vt:p}"));
            for (slot, _, name) in watch {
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

/// Re-install `hook` in `slot`, recording the displaced pointer as the original
/// our hook calls through, so chaining to any later (inline) hook is preserved.
unsafe fn rehook_slot(vt: *mut *mut c_void, slot: usize, hook: *mut c_void) -> *mut c_void {
    let displaced = win32::patch_slot(vt, slot, hook);
    let target = match slot {
        D3DDEV_CREATE_TEXTURE => &ORIG_CREATE_TEXTURE,
        D3DDEV_SET_TEXTURE => &ORIG_SET_TEXTURE,
        D3DDEV_END_SCENE => &ORIG_END_SCENE,
        D3DDEV_PRESENT => &ORIG_PRESENT,
        D3DDEV_RESET => &ORIG_RESET,
        _ => return displaced,
    };
    target.store(displaced, Ordering::Release);
    displaced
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
        &format!("create-texture-req {width}x{height} fmt={_format:#x} pool={_pool}"),
        20,
    );
    let orig = orig!(ORIG_CREATE_TEXTURE);
    if orig.is_null() {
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
    if hr == S_OK && !out.is_null() {
        let tex = unsafe { *out };
        if !tex.is_null() {
            count_event(
                &EV_TEX,
                &format!("create-texture {width}x{height} fmt={_format:#x}"),
                20,
            );
            let mut st = state_lock();
            st.dims.insert(tex as usize, (width, height, _format));
            // Hook the texture vtable once (shared by all textures of this class).
            let tvt = unsafe { win32::vtable_of(tex) };
            if st.hooked_texture_vt != tvt as usize {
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

extern "system" fn hook_lock_rect(
    this: *mut c_void,
    level: u32,
    locked: *mut D3DLockedRect,
    rect: *const c_void,
    flags: u32,
) -> HRESULT {
    let orig = orig!(ORIG_LOCK_RECT);
    if orig.is_null() {
        return -1;
    }
    let f: extern "system" fn(*mut c_void, u32, *mut D3DLockedRect, *const c_void, u32) -> HRESULT =
        unsafe { std::mem::transmute(orig) };
    let hr = f(this, level, locked, rect, flags);
    if hr == S_OK && level == 0 && !locked.is_null() {
        count_event(&EV_LOCK, "lock-rect0", 2);
        let lr = unsafe { &*locked };
        state().lock().unwrap().locks.insert(
            this as usize,
            LockRec {
                bits: lr.bits as usize,
                pitch: lr.pitch,
                full_surface: rect.is_null(),
            },
        );
    }
    hr
}

extern "system" fn hook_unlock_rect(this: *mut c_void, level: u32) -> HRESULT {
    let orig = orig!(ORIG_UNLOCK_RECT);
    if orig.is_null() {
        return -1;
    }
    if level == 0 {
        count_event(&EV_UNLOCK, "unlock-rect0", 2);
        // Copy the uploaded bytes before handing control back.
        let rec = state_lock().locks.remove(&(this as usize));
        if let Some(rec) = rec {
            // A sub-rectangle lock has an offset origin and a smaller mapping, so
            // its bytes cannot be hashed as a whole surface; skip it (fail open).
            let dims = if rec.full_surface {
                state_lock().dims.get(&(this as usize)).copied()
            } else {
                None
            };
            if let Some((w, h, fmt)) = dims {
                // TexMod hashes exactly `bits_per_pixel * w * h / 8` bytes from
                // the start of the locked level-0 surface, ignoring pitch. See
                // docs/re/hash.md (verified against original TexMod's dumps).
                let size = texmod_core::hash::texmod_hash_len(d3dformat_bits_per_pixel(fmt), w, h);
                // For block-compressed formats the surface rows are 4-pixel blocks.
                let rows = if is_block_compressed(fmt) {
                    h.div_ceil(4)
                } else {
                    h
                };
                let avail = rec.pitch.max(0) as usize * rows as usize;
                let take = size.min(avail);
                if rec.bits != 0 && size > 0 {
                    let src = unsafe { std::slice::from_raw_parts(rec.bits as *const u8, avail) };
                    let hashed = &src[..take];
                    let hash = texmod_checksum(hashed);
                    record_hash(hash, w, h, fmt);
                    dump_surface(hash, w, h, fmt, hashed);
                    let mut st = state_lock();
                    st.hashes.insert(this as usize, hash);
                    st.uploads.insert(this as usize, hashed.to_vec());
                    if st.seen.insert(this as usize) {
                        st.order.push(this as usize);
                    }
                    if st.sent_hashes.insert(hash) {
                        let time = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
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
            }
        }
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
    if orig.is_null() {
        return -1;
    }
    let f: extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(orig) };

    // Debug: paint every tracked texture a solid colour.
    if TEST_PATTERN.load(Ordering::Relaxed) && !texture.is_null() {
        if let Some(r) = test_replacement(texture) {
            return f(this, stage, r);
        }
    }

    // No mods loaded: zero-overhead pass-through (still track the `*` filter).
    if !HAS_REPLACEMENTS.load(Ordering::Acquire) {
        if FILTER_DRAWN.load(Ordering::Relaxed) && !texture.is_null() {
            track_drawn(texture);
        }
        return f(this, stage, texture);
    }
    if FILTER_DRAWN.load(Ordering::Relaxed) && !texture.is_null() {
        track_drawn(texture);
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
    if orig.is_null() {
        return -1;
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
    handle_input();
    let orig = orig!(ORIG_PRESENT);
    if orig.is_null() {
        return -1;
    }
    let f: extern "system" fn(
        *mut c_void,
        *const c_void,
        *const c_void,
        *mut c_void,
        *const c_void,
    ) -> HRESULT = unsafe { std::mem::transmute(orig) };

    // Overlay is drawn here, before the present, after the game's EndScene.
    let osd_on = state_lock().osd || osd_forced();
    if osd_on {
        unsafe { draw_overlay(this) };
    }
    f(this, src, dst, hwnd, dirty)
}

extern "system" fn hook_reset(this: *mut c_void, params: *mut c_void) -> HRESULT {
    let orig = orig!(ORIG_RESET);
    if orig.is_null() {
        return -1;
    }
    let f: extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(orig) };
    let hr = f(this, params);
    if hr == S_OK {
        // Default-pool resources are lost across a reset: drop cached replacement
        // textures and the overlay font so they are rebuilt, and forget hashes so
        // re-created textures are re-hashed.
        let mut st = state_lock();
        st.font = std::ptr::null_mut();
        st.cache.clear();
        st.test_cache.clear();
        st.ovl_tex.clear();
        st.ovl_first = 0;
        st.hashes.clear();
        st.locks.clear();
        st.uploads.clear();
        st.dims.clear();
        st.order.clear();
        st.seen.clear();
        st.drawn.clear();
        st.sel = 0;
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
            Some(dds) => (hash, st.device, dds.clone()),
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
    let created = unsafe { create_texture_from_dds(device, &dds) };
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
    if f.is_null() {
        return None;
    }
    let f: D3dxCreateFromMemory = std::mem::transmute(f);
    let mut out: *mut c_void = std::ptr::null_mut();
    let hr = f(
        device,
        dds.as_ptr() as *const c_void,
        dds.len() as u32,
        &mut out,
    );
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

#[allow(dead_code)]
fn d3dx_create_font() -> *mut c_void {
    static PTR: OnceLock<usize> = OnceLock::new();
    *PTR.get_or_init(|| {
        let module = d3dx_module();
        if module.is_null() {
            return 0;
        }
        unsafe { win32::GetProcAddress(module, b"D3DXCreateFontA\0".as_ptr()) as usize }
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

#[allow(dead_code)]
type D3dxCreateFontA = extern "system" fn(
    *mut c_void, // device
    i32,         // height
    u32,         // width
    u32,         // weight
    u32,         // mip levels
    i32,         // italic
    u32,         // charset
    u32,         // output precision
    u32,         // quality
    u32,         // pitch and family
    *const u8,   // face name
    *mut *mut c_void,
) -> HRESULT;

/// Create the overlay font on first use.
#[allow(dead_code)]
unsafe fn ensure_font(device: *mut c_void) -> *mut c_void {
    if device.is_null() {
        return std::ptr::null_mut();
    }
    {
        let st = state_lock();
        if !st.font.is_null() {
            return st.font;
        }
    }
    let create = d3dx_create_font();
    if create.is_null() {
        return std::ptr::null_mut();
    }
    let create: D3dxCreateFontA = std::mem::transmute(create);
    let mut font: *mut c_void = std::ptr::null_mut();
    let hr = create(
        device,
        16,
        0,
        400,
        1,
        0,
        0,
        0,
        0,
        0,
        b"Arial\0".as_ptr(),
        &mut font,
    );
    if hr == S_OK && !font.is_null() {
        state_lock().font = font;
        font
    } else {
        std::ptr::null_mut()
    }
}

/// Draw the overlay.
///
/// Currently a no-op: the `ID3DXFont::DrawTextA` path crashes the target (it
/// reproducibly faults inside `tools/d3d9test`), so the in-game overlay is
/// disabled until a GDI-based renderer replaces it. The plumbing (`osd_lines`,
/// the `osd` flag) is kept.
#[allow(dead_code)]
unsafe fn draw_osd(_device: *mut c_void, _lines: &[(String, u32)]) {}

#[repr(C)]
struct XyzrhwVert {
    x: f32,
    y: f32,
    z: f32,
    rhw: f32,
    color: u32,
    u: f32,
    v: f32,
}

/// Draw a screen-space textured quad (null texture = solid colour).
unsafe fn draw_quad(
    device: *mut c_void,
    tex: *mut c_void,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: u32,
) {
    let set_rs: extern "system" fn(*mut c_void, u32, u32) -> i32 =
        std::mem::transmute(*win32::vtable_of(device).add(D3DDEV_SET_RENDER_STATE));
    let set_fvf: extern "system" fn(*mut c_void, u32) -> i32 =
        std::mem::transmute(*win32::vtable_of(device).add(D3DDEV_SET_FVF));
    let set_tex: extern "system" fn(*mut c_void, u32, *mut c_void) -> i32 =
        std::mem::transmute(*win32::vtable_of(device).add(D3DDEV_SET_TEXTURE));
    let dpup: extern "system" fn(*mut c_void, u32, u32, *const c_void, u32) -> i32 =
        std::mem::transmute(*win32::vtable_of(device).add(D3DDEV_DRAW_PRIMITIVE_UP));
    set_rs(device, 7, 0); // ZENABLE off
    set_rs(device, 137, 0); // LIGHTING off
    set_rs(device, 22, 1); // CULLMODE none
    set_rs(device, 28, 0); // FOGENABLE off
    set_rs(device, 27, 1); // ALPHABLENDENABLE on
    set_rs(device, 19, 5); // SRCBLEND = SRCALPHA
    set_rs(device, 20, 6); // DESTBLEND = INVSRCALPHA
    set_fvf(device, 0x144);
    set_tex(device, 0, tex);
    let v = [
        XyzrhwVert {
            x,
            y,
            z: 0.0,
            rhw: 1.0,
            color,
            u: 0.0,
            v: 0.0,
        },
        XyzrhwVert {
            x: x + w,
            y,
            z: 0.0,
            rhw: 1.0,
            color,
            u: 1.0,
            v: 0.0,
        },
        XyzrhwVert {
            x,
            y: y + h,
            z: 0.0,
            rhw: 1.0,
            color,
            u: 0.0,
            v: 1.0,
        },
        XyzrhwVert {
            x: x + w,
            y: y + h,
            z: 0.0,
            rhw: 1.0,
            color,
            u: 1.0,
            v: 1.0,
        },
    ];
    dpup(
        device,
        5,
        2,
        v.as_ptr() as *const c_void,
        std::mem::size_of::<XyzrhwVert>() as u32,
    );
}

/// Create (once) an A8R8G8B8 overlay thumbnail texture from captured bytes.
unsafe fn ovl_texture(device: *mut c_void, hash: u32) -> Option<(*mut c_void, u32, u32)> {
    if let Some(&v) = state_lock().ovl_tex.get(&hash) {
        return Some(v);
    }
    let (_, _, dds) = dds_for_hash(hash)?;
    let info = parse_header(&dds).ok()?;
    let rgba = decode_rgba8(&dds, &info).ok()?;
    let (tw, th, px) = downscale(&rgba, info.width, info.height, 64);
    if tw == 0 || th == 0 {
        return None;
    }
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
    if create(device, tw, th, 1, 0, 21, 1, &mut tex, std::ptr::null_mut()) != 0 || tex.is_null() {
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
    if lock(tex, 0, &mut lr, std::ptr::null(), 0) == 0 && !lr.bits.is_null() {
        let pitch = lr.pitch as usize;
        for y in 0..th as usize {
            let src = y * tw as usize * 4;
            let dst = (lr.bits as *mut u8).add(y * pitch);
            std::ptr::copy_nonoverlapping(px.as_ptr().add(src), dst, tw as usize * 4);
        }
        unlock(tex, 0);
    }
    state_lock().ovl_tex.insert(hash, (tex, tw, th));
    Some((tex, tw, th))
}

/// Unique texture hashes in capture order (deduped).
fn unique_hashes(st: &State) -> Vec<u32> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for &p in &st.order {
        if let Some(&h) = st.hashes.get(&p) {
            if seen.insert(h) {
                out.push(h);
            }
        }
    }
    out
}

/// In-game explorer: a grid of texture thumbnails (selected = green frame).
unsafe fn draw_overlay(device: *mut c_void) {
    let (hashes, sel_hash, mut first) = {
        let st = state_lock();
        let hashes = unique_hashes(&st);
        let sel_hash = st
            .order
            .get(st.sel.min(st.order.len().saturating_sub(1)))
            .and_then(|p| st.hashes.get(p))
            .copied()
            .unwrap_or(0);
        (hashes, sel_hash, st.ovl_first)
    };
    if hashes.is_empty() {
        return;
    }
    first = first.min(hashes.len().saturating_sub(1));
    let per = OVL_COLS * OVL_ROWS;
    let panel_w = OVL_COLS as f32 * (OVL_CELL + OVL_PAD) + OVL_PAD;
    let panel_h = OVL_ROWS as f32 * (OVL_CELL + OVL_PAD) + OVL_PAD;
    draw_quad(
        device,
        std::ptr::null_mut(),
        0.0,
        0.0,
        panel_w,
        panel_h,
        0xC000_0000,
    );
    for j in 0..per {
        let idx = first + j;
        if idx >= hashes.len() {
            break;
        }
        let hash = hashes[idx];
        let col = (j % OVL_COLS) as f32;
        let row = (j / OVL_COLS) as f32;
        let x = OVL_PAD + col * (OVL_CELL + OVL_PAD);
        let y = OVL_PAD + row * (OVL_CELL + OVL_PAD);
        if hash == sel_hash {
            draw_quad(
                device,
                std::ptr::null_mut(),
                x - 2.0,
                y - 2.0,
                OVL_CELL + 4.0,
                OVL_CELL + 4.0,
                0xFF00_FF00,
            );
        }
        match ovl_texture(device, hash) {
            Some((tex, tw, th)) => {
                let s = OVL_CELL / (tw.max(th).max(1) as f32);
                let (w, h) = (tw as f32 * s, th as f32 * s);
                let (cx, cy) = (x + (OVL_CELL - w) / 2.0, y + (OVL_CELL - h) / 2.0);
                draw_quad(device, tex, cx, cy, w, h, 0xFFFF_FFFF);
            }
            None => draw_quad(
                device,
                std::ptr::null_mut(),
                x,
                y,
                OVL_CELL,
                OVL_CELL,
                0xFF40_4040,
            ),
        }
    }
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
    let Some((w, h, dds)) = dds_for_hash(hash) else {
        append_log(&format!("proxy: thumbnail miss 0x{hash:08X}"));
        return;
    };
    let Ok(info) = parse_header(&dds) else { return };
    let Ok(rgba) = decode_rgba8(&dds, &info) else {
        return;
    };
    let (tw, th, small) = downscale(&rgba, w, h, 96);
    crate::ipc::send(ClientMessage::Thumbnail {
        hash,
        width: tw,
        height: th,
        rgba: small,
    });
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

fn write_texture(hash: u32, format: &str, dir: &str) -> bool {
    if dir.is_empty() {
        return false;
    }
    let Some((_, _, dds)) = dds_for_hash(hash) else {
        return false;
    };
    let Some(bytes) = encode_surface(&dds, format) else {
        return false;
    };
    let _ = std::fs::create_dir_all(dir);
    let path = std::path::Path::new(dir).join(format!("0x{hash:08X}.{}", ext_for(format)));
    std::fs::write(&path, &bytes).is_ok()
}

/// Save one texture in `format` into `dir`.
pub fn save_texture(hash: u32, format: &str, dir: &str) {
    if write_texture(hash, format, dir) {
        append_log(&format!("proxy: saved 0x{hash:08X}.{}", ext_for(format)));
        crate::ipc::send(ClientMessage::Logged {
            path: format!("{dir}\\0x{hash:08X}.{}", ext_for(format)),
        });
    } else {
        append_log(&format!("proxy: save miss 0x{hash:08X}"));
    }
}

/// Save every tracked texture that has surface data, in `format`, into `dir`.
pub fn save_all(format: &str, dir: &str) {
    let hashes: Vec<u32> = {
        let st = state_lock();
        st.uploads
            .keys()
            .filter_map(|p| st.hashes.get(p).copied())
            .collect()
    };
    let mut n = 0usize;
    for h in hashes {
        if write_texture(h, format, dir) {
            n += 1;
        }
    }
    append_log(&format!("proxy: save_all {n} -> {dir}"));
}
