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
//! See `docs/re/hash.md` for the still-open question of the exact hashed range.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use texmod_core::hash::quick_checksum;
use texmod_core::protocol::Replacement;
use texmod_core::texture::DdsFormat;

use crate::win32::{self, DWORD, HRESULT, S_OK, UINT};

// --- vtable slot indices ---------------------------------------------------

const ID3D9_CREATE_DEVICE: usize = 16;
const ID3D9EX_CREATE_DEVICE_EX: usize = 18;

const D3DDEV_CREATE_TEXTURE: usize = 23;
const D3DDEV_SET_TEXTURE: usize = 65;
const D3DDEV_END_SCENE: usize = 42;

const D3DTEX_LOCK_RECT: usize = 19;
const D3DTEX_UNLOCK_RECT: usize = 20;

const ID3DXFONT_DRAWTEXTA: usize = 9;

#[repr(C)]
pub struct D3DLockedRect {
    pub pitch: i32,
    pub bits: *mut c_void,
}

#[derive(Default)]
struct Originals {
    create_device: *mut c_void,
    create_device_ex: *mut c_void,
    create_texture: *mut c_void,
    set_texture: *mut c_void,
    end_scene: *mut c_void,
    lock_rect: *mut c_void,
    unlock_rect: *mut c_void,
}

struct LockRec {
    bits: usize,
    pitch: i32,
}

struct State {
    device: *mut c_void,
    originals: Originals,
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
}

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
            originals: Originals::default(),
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
    }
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
        let mut v = Vec::new();
        if let Ok(t) = std::env::var("TEMP") {
            v.push(t);
        }
        if let Some(d) = game_dir() {
            if !v.iter().any(|x| x.eq_ignore_ascii_case(&d)) {
                v.push(d);
            }
        }
        v
    })
}

fn append_hashlog(line: &str) {
    use std::io::Write;
    let paths: Vec<String> = match std::env::var("TEXMOD2_HASHLOG").ok() {
        Some(p) => vec![p],
        None => diag_dirs()
            .iter()
            .map(|d| format!("{d}\\texmod2_hashes.txt"))
            .collect(),
    };
    for path in paths {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Record a computed texture hash for validation: `0xHASH|WxH|fmt`.
fn record_hash(hash: u32, w: u32, h: u32, fmt: u32) {
    append_hashlog(&format!("0x{hash:08X}|{w}x{h}|{fmt:#010X}"));
}

/// Record a lifecycle event (e.g. that the proxy loaded into the game).
fn record_event(tag: &str) {
    append_hashlog(&format!("# {tag}"));
}

static EV_DEV: AtomicU32 = AtomicU32::new(0);
static EV_TEX: AtomicU32 = AtomicU32::new(0);
static EV_LOCK: AtomicU32 = AtomicU32::new(0);
static EV_UNLOCK: AtomicU32 = AtomicU32::new(0);
static EV_SETTEX: AtomicU32 = AtomicU32::new(0);
static EV_ENDSCENE: AtomicU32 = AtomicU32::new(0);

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
        append_hashlog(&format!("# {tag} #{n}"));
    }
}

/// Dump the exact bytes we hashed (level-0 LockRect surface) so the size can be
/// pinned against the package's definition. `TEXMOD2_SURFACEDIR` overrides the
/// default `<%TEMP%|game dir>\texmod2_surfaces`.
fn dump_surface(hash: u32, w: u32, h: u32, fmt: u32, data: &[u8]) {
    let dirs: Vec<String> = match std::env::var("TEXMOD2_SURFACEDIR").ok() {
        Some(p) => vec![p],
        None => diag_dirs()
            .iter()
            .map(|d| format!("{d}\\texmod2_surfaces"))
            .collect(),
    };
    for dir in dirs {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(format!("{dir}\\{hash:08X}_{w}x{h}_{fmt:08X}.bin"), data);
    }
}

/// Enable/disable the in-game overlay.
pub fn set_osd(enabled: bool) {
    if let Ok(mut st) = state().lock() {
        st.osd = enabled;
    }
}

/// Configure in-game texture logging.
pub fn set_logging(enabled: bool, save_all: bool, out_dir: String) {
    if let Ok(mut st) = state().lock() {
        st.log_enabled = enabled;
        st.log_save_all = save_all;
        st.log_out_dir = out_dir;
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
fn save_texture(dir: &str, hash: u32, w: u32, h: u32, fmt: DdsFormat, data: &[u8]) -> bool {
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

fn current_status() -> String {
    let n = state_lock().replacements.len();
    format!("TexMod2 - {n} replacement(s) loaded")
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
    let mut st = state_lock();
    if ex {
        st.originals.create_device_ex = win32::patch_slot(
            vt,
            ID3D9EX_CREATE_DEVICE_EX,
            hook_create_device_ex as *mut c_void,
        );
    } else {
        st.originals.create_device =
            win32::patch_slot(vt, ID3D9_CREATE_DEVICE, hook_create_device as *mut c_void);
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
    let orig = state_lock().originals.create_device;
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
    let orig = state_lock().originals.create_device_ex;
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
    st.originals.create_texture = win32::patch_slot(
        vt,
        D3DDEV_CREATE_TEXTURE,
        hook_create_texture as *mut c_void,
    );
    st.originals.set_texture =
        win32::patch_slot(vt, D3DDEV_SET_TEXTURE, hook_set_texture as *mut c_void);
    st.originals.end_scene = win32::patch_slot(vt, D3DDEV_END_SCENE, hook_end_scene as *mut c_void);
    st.hooked_device_vt = vt as usize;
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
    let orig = state_lock().originals.create_texture;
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
                st.originals.lock_rect = unsafe {
                    win32::patch_slot(tvt, D3DTEX_LOCK_RECT, hook_lock_rect as *mut c_void)
                };
                st.originals.unlock_rect = unsafe {
                    win32::patch_slot(tvt, D3DTEX_UNLOCK_RECT, hook_unlock_rect as *mut c_void)
                };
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
    let orig = state_lock().originals.lock_rect;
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
            },
        );
    }
    hr
}

extern "system" fn hook_unlock_rect(this: *mut c_void, level: u32) -> HRESULT {
    let orig = state_lock().originals.unlock_rect;
    if orig.is_null() {
        return -1;
    }
    if level == 0 {
        count_event(&EV_UNLOCK, "unlock-rect0", 2);
        // Copy the uploaded bytes before handing control back.
        let rec = state_lock().locks.remove(&(this as usize));
        if let Some(rec) = rec {
            let dims = state_lock().dims.get(&(this as usize)).copied();
            if let Some((w, h, fmt)) = dims {
                // For block-compressed formats the surface is in 4x4 blocks.
                let rows = if is_block_compressed(fmt) {
                    h.div_ceil(4)
                } else {
                    h
                };
                let len = rec.pitch as usize * rows as usize;
                if rec.bits != 0 && len > 0 && w > 0 && h > 0 {
                    let src = unsafe { std::slice::from_raw_parts(rec.bits as *const u8, len) };
                    let hash = quick_checksum(src);
                    record_hash(hash, w, h, fmt);
                    dump_surface(hash, w, h, fmt, src);
                    let mut st = state_lock();
                    st.hashes.insert(this as usize, hash);
                    st.uploads.insert(this as usize, src.to_vec());
                    if st.log_enabled && st.log_save_all && !st.saved.contains(&hash) {
                        if let Some(df) = d3dfmt_to_dds(fmt) {
                            let out = st.log_out_dir.clone();
                            if save_texture(&out, hash, w, h, df, src) {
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
    let orig = state_lock().originals.set_texture;
    if orig.is_null() {
        return -1;
    }
    let f: extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT =
        unsafe { std::mem::transmute(orig) };

    if let Some(replacement) = replacement_for(texture) {
        return f(this, stage, replacement);
    }
    f(this, stage, texture)
}

extern "system" fn hook_end_scene(this: *mut c_void) -> HRESULT {
    // Log frame progress (1st, 100th, 1000th) so we can tell whether the game
    // is actually rendering.
    let frames = EV_ENDSCENE.fetch_add(1, Ordering::Relaxed);
    if frames == 0 || frames == 99 || frames == 999 {
        append_hashlog(&format!("# end-scene #{frames}"));
    }
    let orig = state_lock().originals.end_scene;
    if orig.is_null() {
        return -1;
    }
    let f: extern "system" fn(*mut c_void) -> HRESULT = unsafe { std::mem::transmute(orig) };
    let hr = f(this);
    if state_lock().osd {
        let text = current_status();
        unsafe { draw_osd(this, &text) };
    }
    hr
}

/// Resolve, creating if needed, the replacement texture for `texture`'s hash.
fn replacement_for(texture: *mut c_void) -> Option<*mut c_void> {
    if texture.is_null() {
        return None;
    }
    let hash = *state_lock().hashes.get(&(texture as usize))?;
    {
        let st = state_lock();
        if let Some(&cached) = st.cache.get(&hash) {
            return Some(cached);
        }
        if !st.replacements.contains_key(&hash) {
            return None;
        }
    }
    // Create outside the main lock critical section as little as possible.
    let device = state_lock().device;
    let dds = state_lock().replacements.get(&hash).cloned()?;
    let created = unsafe { create_texture_from_dds(device, &dds) };
    if let Some(tex) = created {
        state_lock().cache.insert(hash, tex);
        Some(tex)
    } else {
        None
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

/// Draw a status line in the top-left corner (overlay).
unsafe fn draw_osd(device: *mut c_void, text: &str) {
    let font = ensure_font(device);
    if font.is_null() {
        return;
    }
    let draw_text: extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const u8,
        i32,
        *mut Rect,
        u32,
        u32,
    ) -> i32 = std::mem::transmute(*win32::vtable_of(font).add(ID3DXFONT_DRAWTEXTA));
    let mut s: Vec<u8> = text.bytes().chain(std::iter::once(0)).collect();
    let mut rect = Rect {
        left: 10,
        top: 10,
        right: 600,
        bottom: 40,
    };
    draw_text(
        font,
        std::ptr::null_mut(),
        s.as_mut_ptr(),
        -1,
        &mut rect,
        0,
        0xFFFF_FF00,
    );
}
