//! In-game Dear ImGui overlay glue.
//!
//! The vendored C++ ImGui backends and our `imgui_shim.cpp` UI are compiled by
//! `build.rs`; this module is the Rust side of the bridge. It exposes:
//!
//! * the lifecycle the proxy hooks call (`ensure_init`, `set_active`,
//!   `render`, `invalidate`);
//! * `#[no_mangle]` model callbacks the C++ UI calls back into (texture list,
//!   thumbnails, selection, format/folder, extract actions).
//!
//! Everything is fail-open: if ImGui cannot initialize, [`available`] stays
//! `false` and the overlay is simply skipped.

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::proxy;

extern "C" {
    fn t2_imgui_init(device: *mut c_void, hwnd: *mut c_void) -> i32;
    fn t2_imgui_shutdown();
    fn t2_imgui_set_active(active: i32);
    fn t2_imgui_invalidate();
    fn t2_imgui_frame_begin();
    fn t2_imgui_draw();
    fn t2_imgui_frame_end(device: *mut c_void);
    fn t2_imgui_available() -> i32;
}

/// One row of the explorer: `(hash, w, h, fmt, capture time)`.
type TexEntry = (u32, u32, u32, u32, u64);

static READY: AtomicBool = AtomicBool::new(false);
static SNAPSHOT: OnceLock<Mutex<Vec<TexEntry>>> = OnceLock::new();
static FORMAT_PTR: AtomicPtr<c_char> = AtomicPtr::new(std::ptr::null_mut());
static DIR_PTR: AtomicPtr<c_char> = AtomicPtr::new(std::ptr::null_mut());

fn snapshot() -> &'static Mutex<Vec<TexEntry>> {
    SNAPSHOT.get_or_init(|| Mutex::new(Vec::new()))
}

/// Replace a leaked C-string slot (old value intentionally leaked so a pointer
/// a C++ frame is still holding never dangles).
fn store_cstr(slot: &AtomicPtr<c_char>, value: &str) {
    let c = CString::new(value).unwrap_or_default();
    let p = c.into_raw();
    slot.store(p, Ordering::Release);
}

// --- lifecycle called from the proxy hooks ---------------------------------

/// Initialize ImGui on first use (idempotent, fail-open).
pub fn ensure_init(device: *mut c_void, hwnd: *mut c_void) {
    if READY.load(Ordering::Acquire) || device.is_null() || hwnd.is_null() {
        return;
    }
    let ok = unsafe { t2_imgui_init(device, hwnd) } != 0;
    READY.store(ok, Ordering::Release);
    proxy::log_event(if ok {
        "imgui: overlay initialized"
    } else {
        "imgui: overlay init failed (overlay disabled)"
    });
}

/// Whether the overlay can render.
pub fn available() -> bool {
    READY.load(Ordering::Acquire) && unsafe { t2_imgui_available() != 0 }
}

/// Tell the WndProc (and cursor) whether the overlay is visible this frame.
pub fn set_active(active: bool) {
    if READY.load(Ordering::Acquire) {
        unsafe { t2_imgui_set_active(active as i32) };
    }
}

/// Drop default-pool device objects ahead of a device reset.
pub fn invalidate() {
    if READY.load(Ordering::Acquire) {
        unsafe { t2_imgui_invalidate() };
    }
}

/// Draw one overlay frame into `device` (called from the `EndScene` hook).
pub fn render(device: *mut c_void) {
    if !available() {
        return;
    }
    refresh_snapshot();

    // Texture capture is suspended for the whole overlay frame so ImGui's own
    // font texture and our thumbnails (created through the hooked vtable) are
    // never captured as game textures. Restored on scope exit, even on panic.
    struct SuspendGuard;
    impl Drop for SuspendGuard {
        fn drop(&mut self) {
            proxy::set_capture_suspend(false);
        }
    }
    proxy::set_capture_suspend(true);
    let _guard = SuspendGuard;

    unsafe {
        t2_imgui_frame_begin();
        t2_imgui_draw();
        t2_imgui_frame_end(device);
    }
}

fn refresh_snapshot() {
    let list = proxy::overlay_list();
    let mut guard = snapshot().lock().unwrap_or_else(|e| e.into_inner());
    *guard = list;
}

#[allow(dead_code)]
pub fn shutdown() {
    if READY.load(Ordering::Acquire) {
        unsafe { t2_imgui_shutdown() };
        READY.store(false, Ordering::Release);
    }
}

// --- model callbacks invoked by the C++ UI ---------------------------------

#[no_mangle]
pub extern "C" fn t2_model_count() -> i32 {
    snapshot().lock().map(|g| g.len() as i32).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn t2_model_info(
    index: i32,
    hash: *mut u32,
    w: *mut u32,
    h: *mut u32,
    fmt: *mut u32,
    time: *mut u64,
) -> i32 {
    if index < 0 {
        return 0;
    }
    let guard = match snapshot().lock() {
        Ok(g) => g,
        Err(_) => return 0,
    };
    let Some(&(eh, ew, eh2, ef, et)) = guard.get(index as usize) else {
        return 0;
    };
    unsafe {
        if !hash.is_null() {
            *hash = eh;
        }
        if !w.is_null() {
            *w = ew;
        }
        if !h.is_null() {
            *h = eh2;
        }
        if !fmt.is_null() {
            *fmt = ef;
        }
        if !time.is_null() {
            *time = et;
        }
    }
    1
}

#[no_mangle]
pub extern "C" fn t2_model_thumb(hash: u32) -> *mut c_void {
    proxy::overlay_thumb(hash)
}

#[no_mangle]
pub extern "C" fn t2_model_preview(hash: u32) -> *mut c_void {
    proxy::overlay_preview(hash)
}

#[no_mangle]
pub extern "C" fn t2_model_selected() -> u32 {
    proxy::overlay_selected()
}

#[no_mangle]
pub extern "C" fn t2_model_select(hash: u32, additive: i32) {
    proxy::overlay_select(hash, additive != 0);
}

#[no_mangle]
pub extern "C" fn t2_model_is_selected(hash: u32) -> i32 {
    proxy::overlay_is_selected(hash) as i32
}

#[no_mangle]
pub extern "C" fn t2_model_selected_count() -> i32 {
    proxy::overlay_selected_count() as i32
}

#[no_mangle]
pub extern "C" fn t2_model_clear_selection() {
    proxy::overlay_clear_selection();
}

#[no_mangle]
pub extern "C" fn t2_model_extract_selection(
    format: *const c_char,
    dir: *const c_char,
    name: *const c_char,
) {
    let format = unsafe { cstr_from(format) };
    let dir = unsafe { cstr_from(dir) };
    let name = unsafe { cstr_from(name) };
    std::thread::spawn(move || proxy::extract_selection(&format, &dir, &name));
}

#[no_mangle]
pub extern "C" fn t2_model_grid_scale() -> i32 {
    proxy::grid_scale() as i32
}

#[no_mangle]
pub extern "C" fn t2_model_set_grid_scale(scale: i32) {
    proxy::set_grid_scale(scale.max(0) as u32);
}

#[no_mangle]
pub extern "C" fn t2_model_visible() -> i32 {
    proxy::osd_visible() as i32
}

#[no_mangle]
pub extern "C" fn t2_model_set_visible(visible: i32) {
    proxy::set_osd_visible(visible != 0);
}

#[no_mangle]
pub extern "C" fn t2_model_tint() -> i32 {
    proxy::tint_enabled() as i32
}

#[no_mangle]
pub extern "C" fn t2_model_set_tint(enabled: i32) {
    proxy::set_tint_enabled(enabled != 0);
}

#[no_mangle]
pub extern "C" fn t2_model_extract_selected(hash: u32, format: *const c_char, dir: *const c_char) {
    let format = unsafe { cstr_from(format) };
    let dir = unsafe { cstr_from(dir) };
    // Encoding is pure CPU + file I/O; keep the render thread responsive.
    std::thread::spawn(move || proxy::save_texture(hash, &format, &dir, ""));
}

#[no_mangle]
pub extern "C" fn t2_model_extract_all(format: *const c_char, dir: *const c_char) {
    let format = unsafe { cstr_from(format) };
    let dir = unsafe { cstr_from(dir) };
    std::thread::spawn(move || proxy::save_all(&format, &dir));
}

#[no_mangle]
pub extern "C" fn t2_model_reload() {
    std::thread::spawn(proxy::reload_packages);
}

/// Refresh a leaked CString slot to match `value`, returning a stable pointer.
fn refresh_cstr(slot: &AtomicPtr<c_char>, value: String) -> *const c_char {
    let cur = slot.load(Ordering::Acquire);
    if !cur.is_null() {
        if let Ok(s) = unsafe { CStr::from_ptr(cur) }.to_str() {
            if s == value {
                return cur;
            }
        }
    }
    store_cstr(slot, &value);
    slot.load(Ordering::Acquire)
}

#[no_mangle]
pub extern "C" fn t2_model_format() -> *const c_char {
    refresh_cstr(&FORMAT_PTR, proxy::overlay_format())
}

#[no_mangle]
pub extern "C" fn t2_model_dir() -> *const c_char {
    let dir = proxy::overlay_dir();
    let dir = if dir.is_empty() {
        proxy::default_out_dir()
    } else {
        dir
    };
    refresh_cstr(&DIR_PTR, dir)
}

#[no_mangle]
pub extern "C" fn t2_model_set_format(format: *const c_char) {
    let s = unsafe { cstr_from(format) };
    if !s.is_empty() {
        proxy::set_overlay_format(s);
    }
}

#[no_mangle]
pub extern "C" fn t2_model_set_dir(dir: *const c_char) {
    let s = unsafe { cstr_from(dir) };
    proxy::set_overlay_dir(s);
}

/// Shared flag: `which` 0 = filter-to-drawn, 2 = save-all, 3 = test-pattern.
#[no_mangle]
pub extern "C" fn t2_model_flag(which: u32) -> i32 {
    proxy::overlay_flag(which) as i32
}

#[no_mangle]
pub extern "C" fn t2_model_set_flag(which: u32, value: i32) {
    proxy::set_overlay_flag(which, value != 0);
}

#[no_mangle]
pub extern "C" fn t2_model_select_range(from: u32, to: u32) {
    proxy::overlay_select_range(from, to);
}

#[no_mangle]
pub extern "C" fn t2_model_opacity() -> i32 {
    proxy::overlay_opacity() as i32
}

#[no_mangle]
pub extern "C" fn t2_model_set_opacity(pct: i32) {
    proxy::set_overlay_opacity(pct.max(0) as u32);
}

#[no_mangle]
pub extern "C" fn t2_model_fmt_name(fmt: u32) -> *const c_char {
    let name: &[u8] = match fmt {
        0x3154_5844 => b"DXT1\0",
        0x3254_5844 => b"DXT2\0",
        0x3354_5844 => b"DXT3\0",
        0x3454_5844 => b"DXT4\0",
        0x3554_5844 => b"DXT5\0",
        0x3149_5441 => b"ATI1\0",
        0x3249_5441 => b"ATI2\0",
        21 => b"A8R8G8B8\0",
        22 => b"X8R8G8B8\0",
        23 => b"R5G6B5\0",
        0 => b"UNKNOWN\0",
        _ => b"?\0",
    };
    name.as_ptr() as *const c_char
}

#[no_mangle]
pub extern "C" fn t2_model_log(message: *const c_char) {
    let s = unsafe { cstr_from(message) };
    proxy::log_event(&s);
}

// --- Viewport picking (frozen frame, click to select) ----------------------

#[no_mangle]
pub extern "C" fn t2_model_pick_begin() {
    crate::pick::begin();
}

#[no_mangle]
pub extern "C" fn t2_model_pick_close() {
    crate::pick::close();
}

#[no_mangle]
pub extern "C" fn t2_model_pick_state() -> i32 {
    crate::pick::state()
}

#[no_mangle]
pub extern "C" fn t2_model_pick_status() -> *const c_char {
    static STATUS: OnceLock<Mutex<CString>> = OnceLock::new();
    let slot = STATUS.get_or_init(|| Mutex::new(CString::default()));
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    *guard = CString::new(crate::pick::status()).unwrap_or_default();
    guard.as_ptr()
}

#[no_mangle]
pub extern "C" fn t2_model_pick_image(w: *mut u32, h: *mut u32) -> *mut c_void {
    match crate::pick::image() {
        Some((texture, width, height)) => {
            unsafe {
                if !w.is_null() {
                    *w = width;
                }
                if !h.is_null() {
                    *h = height;
                }
            }
            texture
        }
        None => {
            unsafe {
                if !w.is_null() {
                    *w = 0;
                }
                if !h.is_null() {
                    *h = 0;
                }
            }
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub extern "C" fn t2_model_pick_at(x: i32, y: i32) -> u32 {
    crate::pick::pick_at(x, y)
}

unsafe fn cstr_from(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    CStr::from_ptr(p).to_string_lossy().into_owned()
}
