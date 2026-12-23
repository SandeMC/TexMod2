//! Mouse interception for the in-game overlay.
//!
//! NFSU2's mouse is driven by the game plus its ASI plugins: the game reads the
//! cursor with `GetCursorPos` (normalised deltas) and buttons via DirectInput,
//! while `NFSU_XtendedInput.asi` uses `ClipCursor` + raw input and the
//! WidescreenFix calls `SetCursorPos`. To "block mouse input to the game"
//! completely we patch the relevant imports in **every** loaded module so that,
//! while the overlay is open, they are neutralised:
//!
//! * `GetCursorPos` -> frozen point (no movement, no clicks);
//! * `SetCursorPos` -> no-op (nothing can re-centre the pointer);
//! * `ClipCursor`   -> no-op (nothing can confine the pointer);
//! * `GetRawInputData`/`GetRawInputBuffer` -> error (no raw mouse deltas);
//! * every DirectInput device -> unacquired / blanked state.
//!
//! On close everything is restored. Fail-open: bad pointers/modules are skipped.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

use crate::win32::{self, HRESULT, S_OK};

// IDirectInput8 vtable slot 3; IDirectInputDevice8 slots 7,9,10 (after IUnknown).
const DI8_CREATE_DEVICE: usize = 3;
const DI8_ACQUIRE: usize = 7;
const DI8_GET_DEVICE_STATE: usize = 9;
const DI8_GET_DEVICE_DATA: usize = 10;

/// `GUID_SysKeyboard` = {6F1D2B61-D5A0-11CF-BFC7-444553540000}. Creating a
/// keyboard device is harmless (unlike a mouse device, which can crash some
/// games) and it shares the same `IDirectInputDevice8` vtable, so patching it
/// also hooks a mouse device another module created before us.
const GUID_SYSKEYBOARD: [u8; 16] = [
    0x61, 0x2B, 0x1D, 0x6F, 0xA0, 0xD5, 0xCF, 0x11, 0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00,
];
/// `IID_IDirectInput8A` = {BF798030-483A-4DA2-AA99-5D64ED369700}.
const IID_IDIRECTINPUT8A: [u8; 16] = [
    0x30, 0x80, 0x79, 0xBF, 0x3A, 0x48, 0xA2, 0x4D, 0xAA, 0x99, 0x5D, 0x64, 0xED, 0x36, 0x97, 0x00,
];

static INSTALLED: AtomicBool = AtomicBool::new(false);
static INLINE_DONE: AtomicBool = AtomicBool::new(false);
static DI8_VT_HOOKED: AtomicBool = AtomicBool::new(false);
static ORIG_CREATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_DEVICE: AtomicUsize = AtomicUsize::new(0);
static ORIG_ACQUIRE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_STATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_CURSOR_POS: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_CURSOR_POS: AtomicUsize = AtomicUsize::new(0);
static ORIG_CLIP_CURSOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_RAW_INPUT: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_RAW_INPUT_BUFFER: AtomicUsize = AtomicUsize::new(0);
/// The DirectInput device vtable we hooked (shared by all device instances).
static HOOKED_DEV_VT: AtomicUsize = AtomicUsize::new(0);
/// True while we create a throwaway device just to reach the shared vtable: such
/// a device is released immediately and must not be tracked (a dangling entry).
static THROWAWAY: AtomicBool = AtomicBool::new(false);

/// Every DirectInput device created, so we can release them while the overlay is
/// open (games may create the mouse with a non-standard GUID).
fn devices() -> &'static std::sync::Mutex<Vec<usize>> {
    static D: std::sync::OnceLock<std::sync::Mutex<Vec<usize>>> = std::sync::OnceLock::new();
    D.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}
static FROZEN_X: AtomicI32 = AtomicI32::new(0);
static FROZEN_Y: AtomicI32 = AtomicI32::new(0);

// One-shot diagnostics (enabled with TEXMOD2_DEBUG) so we can see which input
// paths a game actually uses while the overlay is open.
static LOG_GETCUR: AtomicBool = AtomicBool::new(false);
static LOG_SETCUR: AtomicBool = AtomicBool::new(false);
static LOG_CLIP: AtomicBool = AtomicBool::new(false);
static LOG_RAW: AtomicBool = AtomicBool::new(false);
static LOG_ACQ: AtomicBool = AtomicBool::new(false);
static LOG_STATE: AtomicBool = AtomicBool::new(false);
static LOG_CREATE: AtomicBool = AtomicBool::new(false);

fn log_once(flag: &AtomicBool, msg: &str) {
    static DEBUG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*DEBUG.get_or_init(|| std::env::var_os("TEXMOD2_DEBUG").is_some()) {
        return;
    }
    if !flag.swap(true, Ordering::Relaxed) {
        crate::proxy::log_event(msg);
    }
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct ModuleEntry32W {
    dw_size: u32,
    th32_module_id: u32,
    th32_process_id: u32,
    glblcnt_usage: u32,
    proccnt_usage: u32,
    mod_base_addr: *mut u8,
    mod_base_size: u32,
    h_module: *mut c_void,
    sz_module: [u16; 256],
    sz_exe_path: [u16; 260],
}

type DirectInput8CreateFn =
    extern "system" fn(*mut c_void, u32, *const c_void, *mut *mut c_void, *mut c_void) -> HRESULT;
type CreateDeviceFn =
    extern "system" fn(*mut c_void, *const u8, *mut *mut c_void, *mut c_void) -> HRESULT;
type AcquireFn = extern "system" fn(*mut c_void) -> HRESULT;
type GetDeviceStateFn = extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT;
type GetDeviceDataFn = extern "system" fn(*mut c_void, u32, *mut c_void, *mut u32, u32) -> HRESULT;
type GetCursorPosFn = extern "system" fn(*mut Point) -> i32;
type SetCursorPosFn = extern "system" fn(i32, i32) -> i32;
type ClipCursorFn = extern "system" fn(*const Rect) -> i32;
type GetRawInputDataFn = extern "system" fn(*mut c_void, u32, *mut c_void, *mut u32, u32) -> u32;
type GetRawInputBufferFn = extern "system" fn(*mut c_void, *mut u32, u32) -> u32;

/// Patch the relevant imports in every loaded module (called from
/// `on_device_created`, after the ASI plugins have been loaded).
pub fn install() {
    if std::env::var_os("TEXMOD2_NO_DINPUT").is_some() {
        return;
    }
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    unsafe {
        resolve_originals();
        let our_base = our_module_base();
        patch_all_modules(our_base);
        hook_shared_device_vtable();
    }
    crate::proxy::log_event("input: mouse interception installed");
}

/// Inline-hook the real `DirectInput8Create` (steal prologue + trampoline) so
/// every caller is intercepted regardless of IAT/bound-import state or module
/// timing — the approach Special K uses. Fail-open: if the prologue is not one
/// we can relocate, we do nothing (the IAT hooks still apply).
unsafe fn install_inline_dinput8create() {
    if std::env::var_os("TEXMOD2_NO_DINPUT").is_some() || INLINE_DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    let dll = win32::GetModuleHandleA(b"dinput8.dll\0".as_ptr());
    if dll.is_null() {
        return;
    }
    let target = win32::GetProcAddress(dll, b"DirectInput8Create\0".as_ptr());
    if target.is_null() {
        return;
    }
    match crate::hook::install_inline(
        target,
        hook_direct_input8_create as DirectInput8CreateFn as usize,
    ) {
        Some(tramp) => {
            ORIG_CREATE.store(tramp, Ordering::Release);
            crate::proxy::log_event("input: inline-hooked DirectInput8Create");
        }
        None => {
            crate::proxy::log_event("input: inline DirectInput8Create skipped (unknown prologue)")
        }
    }
}

/// Create a throwaway `IDirectInput8` + `GUID_SysKeyboard` device and patch the
/// shared `IDirectInputDevice8` vtable. Every device uses that vtable, so this
/// also hooks a mouse device another module created before we loaded. Fail-open.
unsafe fn hook_shared_device_vtable() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if std::env::var_os("TEXMOD2_NO_DEVHOOK").is_some() || DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    let di8 = win32::GetModuleHandleA(b"dinput8.dll\0".as_ptr());
    if di8.is_null() {
        return;
    }
    let create = win32::GetProcAddress(di8, b"DirectInput8Create\0".as_ptr());
    if create.is_null() {
        return;
    }
    let create: DirectInput8CreateFn = std::mem::transmute(create);
    let hinst = win32::GetModuleHandleA(std::ptr::null());
    let mut di: *mut c_void = std::ptr::null_mut();
    if create(
        hinst,
        0x800,
        IID_IDIRECTINPUT8A.as_ptr() as *const c_void,
        &mut di,
        std::ptr::null_mut(),
    ) != S_OK
        || di.is_null()
    {
        return;
    }
    let p_cd = *win32::vtable_of(di).add(DI8_CREATE_DEVICE);
    if !p_cd.is_null() {
        let cd: CreateDeviceFn = std::mem::transmute(p_cd);
        let mut dev: *mut c_void = std::ptr::null_mut();
        // `cd` may be our patched `CreateDevice`; flag the call so that hook does
        // not track this throwaway device.
        THROWAWAY.store(true, Ordering::Release);
        let hr = cd(
            di,
            GUID_SYSKEYBOARD.as_ptr(),
            &mut dev,
            std::ptr::null_mut(),
        );
        THROWAWAY.store(false, Ordering::Release);
        if hr == S_OK && !dev.is_null() {
            // Patch the shared vtable only; the device is released immediately.
            hook_device_vtable(dev);
            release_obj(dev);
        }
    }
    release_obj(di);
    crate::proxy::log_event("input: shared device vtable hooked");
}

unsafe fn release_obj(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    let p = *win32::vtable_of(obj).add(2);
    if !p.is_null() {
        let f: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(p);
        f(obj);
    }
}

unsafe fn resolve_originals() {
    // Only fill in an original we don't have yet: the inline hook installs a
    // trampoline as `ORIG_CREATE`, and clobbering it with the (now patched) real
    // function would make our hook call itself -> infinite recursion.
    let store = |slot: &AtomicUsize, v: usize| {
        if v != 0 && slot.load(Ordering::Acquire) == 0 {
            slot.store(v, Ordering::Release);
        }
    };
    let user32 = win32::GetModuleHandleA(b"user32.dll\0".as_ptr());
    if !user32.is_null() {
        store(
            &ORIG_GET_CURSOR_POS,
            win32::GetProcAddress(user32, b"GetCursorPos\0".as_ptr()) as usize,
        );
        store(
            &ORIG_SET_CURSOR_POS,
            win32::GetProcAddress(user32, b"SetCursorPos\0".as_ptr()) as usize,
        );
        store(
            &ORIG_CLIP_CURSOR,
            win32::GetProcAddress(user32, b"ClipCursor\0".as_ptr()) as usize,
        );
        store(
            &ORIG_GET_RAW_INPUT,
            win32::GetProcAddress(user32, b"GetRawInputData\0".as_ptr()) as usize,
        );
        store(
            &ORIG_GET_RAW_INPUT_BUFFER,
            win32::GetProcAddress(user32, b"GetRawInputBuffer\0".as_ptr()) as usize,
        );
    }
    let di8 = win32::GetModuleHandleA(b"dinput8.dll\0".as_ptr());
    if !di8.is_null() {
        store(
            &ORIG_CREATE,
            win32::GetProcAddress(di8, b"DirectInput8Create\0".as_ptr()) as usize,
        );
    }
}

unsafe fn our_module_base() -> *mut u8 {
    const FROM_ADDRESS: u32 = 0x0000_0004;
    const UNCHANGED_REFCOUNT: u32 = 0x0000_0002;
    let mut hmod: *mut c_void = std::ptr::null_mut();
    if win32::GetModuleHandleExA(
        FROM_ADDRESS | UNCHANGED_REFCOUNT,
        hook_get_cursor_pos as GetCursorPosFn as *const u8,
        &mut hmod,
    ) != 0
    {
        hmod as *mut u8
    } else {
        std::ptr::null_mut()
    }
}

/// Release (or re-acquire) the tracked mouse device as the overlay opens/closes,
/// and freeze the pointer position the game will see while it is open.
pub fn set_intercept(active: bool) {
    if active {
        // Re-scan in case an ASI plugin loaded after install.
        if INSTALLED.load(Ordering::Acquire) {
            unsafe { patch_all_modules(our_module_base()) };
        }
        let orig = ORIG_GET_CURSOR_POS.load(Ordering::Acquire);
        if orig != 0 {
            let f: GetCursorPosFn = unsafe { std::mem::transmute(orig) };
            let mut p = Point { x: 0, y: 0 };
            if f(&mut p) != 0 {
                FROZEN_X.store(p.x, Ordering::Release);
                FROZEN_Y.store(p.y, Ordering::Release);
            }
        }
    }
    // Release / re-acquire every DirectInput device while the overlay is open.
    let list: Vec<usize> = devices().lock().map(|g| g.clone()).unwrap_or_default();
    for &d in &list {
        let dev = d as *mut c_void;
        let act = unsafe {
            let vt = crate::win32::vtable_of(dev);
            *(vt.add(if active { 8 } else { 7 }))
        };
        if act.is_null() {
            continue;
        }
        let f: AcquireFn = unsafe { std::mem::transmute(act) };
        let _ = f(dev);
    }
    if !list.is_empty() {
        crate::proxy::log_event(&format!(
            "input: {} {} DirectInput device(s)",
            if active { "released" } else { "re-engaged" },
            list.len()
        ));
    }
}

extern "system" fn hook_get_cursor_pos(p: *mut Point) -> i32 {
    if crate::proxy::overlay_active() && !p.is_null() {
        log_once(
            &LOG_GETCUR,
            "input: blocked GetCursorPos while overlay open",
        );
        unsafe {
            (*p).x = FROZEN_X.load(Ordering::Relaxed);
            (*p).y = FROZEN_Y.load(Ordering::Relaxed);
        }
        return 1;
    }
    let orig = ORIG_GET_CURSOR_POS.load(Ordering::Acquire);
    if orig == 0 {
        return 0;
    }
    let f: GetCursorPosFn = unsafe { std::mem::transmute(orig) };
    f(p)
}

extern "system" fn hook_set_cursor_pos(x: i32, y: i32) -> i32 {
    if crate::proxy::overlay_active() {
        log_once(
            &LOG_SETCUR,
            "input: blocked SetCursorPos while overlay open",
        );
        return 1;
    }
    let orig = ORIG_SET_CURSOR_POS.load(Ordering::Acquire);
    if orig == 0 {
        return 0;
    }
    let f: SetCursorPosFn = unsafe { std::mem::transmute(orig) };
    f(x, y)
}

extern "system" fn hook_clip_cursor(rect: *const Rect) -> i32 {
    // While the overlay is open nothing (game or ASI plugin) may confine the
    // pointer; our own ClipCursor calls come from the proxy module we skip.
    if crate::proxy::overlay_active() {
        log_once(&LOG_CLIP, "input: blocked ClipCursor while overlay open");
        return 1;
    }
    let orig = ORIG_CLIP_CURSOR.load(Ordering::Acquire);
    if orig == 0 {
        return 0;
    }
    let f: ClipCursorFn = unsafe { std::mem::transmute(orig) };
    f(rect)
}

extern "system" fn hook_get_raw_input_data(
    raw: *mut c_void,
    command: u32,
    data: *mut c_void,
    size: *mut u32,
    header: u32,
) -> u32 {
    if crate::proxy::overlay_active() {
        log_once(
            &LOG_RAW,
            "input: blocked GetRawInputData while overlay open",
        );
        return u32::MAX; // (UINT)-1: no raw mouse data while the overlay is open
    }
    let orig = ORIG_GET_RAW_INPUT.load(Ordering::Acquire);
    if orig == 0 {
        return u32::MAX;
    }
    let f: GetRawInputDataFn = unsafe { std::mem::transmute(orig) };
    f(raw, command, data, size, header)
}

extern "system" fn hook_get_raw_input_buffer(
    data: *mut c_void,
    size: *mut u32,
    header: u32,
) -> u32 {
    if crate::proxy::overlay_active() {
        log_once(
            &LOG_RAW,
            "input: blocked GetRawInputBuffer while overlay open",
        );
        return u32::MAX;
    }
    let orig = ORIG_GET_RAW_INPUT_BUFFER.load(Ordering::Acquire);
    if orig == 0 {
        return u32::MAX;
    }
    let f: GetRawInputBufferFn = unsafe { std::mem::transmute(orig) };
    f(data, size, header)
}

extern "system" fn hook_direct_input8_create(
    hinst: *mut c_void,
    version: u32,
    riid: *const c_void,
    out: *mut *mut c_void,
    outer: *mut c_void,
) -> HRESULT {
    log_once(&LOG_CREATE, "input: DirectInput8Create intercepted");
    let orig = ORIG_CREATE.load(Ordering::Acquire);
    if orig == 0 {
        return -1;
    }
    let f: DirectInput8CreateFn = unsafe { std::mem::transmute(orig) };
    let hr = f(hinst, version, riid, out, outer);
    if hr == S_OK && !out.is_null() && !DI8_VT_HOOKED.swap(true, Ordering::AcqRel) {
        let obj = unsafe { *out };
        if !obj.is_null() {
            let vt = unsafe { win32::vtable_of(obj) };
            let old = unsafe {
                win32::patch_slot(vt, DI8_CREATE_DEVICE, hook_create_device as *mut c_void)
            };
            ORIG_CREATE_DEVICE.store(old as usize, Ordering::Release);
        }
    }
    hr
}

extern "system" fn hook_create_device(
    this: *mut c_void,
    rguid: *const u8,
    out: *mut *mut c_void,
    outer: *mut c_void,
) -> HRESULT {
    let orig = ORIG_CREATE_DEVICE.load(Ordering::Acquire);
    if orig == 0 {
        return -1;
    }
    let f: CreateDeviceFn = unsafe { std::mem::transmute(orig) };
    let hr = f(this, rguid, out, outer);
    if hr == S_OK && !out.is_null() {
        let dev = unsafe { *out };
        if !dev.is_null() {
            // Hook *every* device: while the overlay is open the game must get no
            // input from any of them (mouse, keyboard, gamepad). Do not *track*
            // our own throwaway probe device, which is released immediately.
            unsafe {
                if THROWAWAY.load(Ordering::Acquire) {
                    hook_device_vtable(dev);
                } else {
                    hook_device(dev);
                }
            }
        }
    }
    hr
}

unsafe fn hook_device(dev: *mut c_void) {
    if let Ok(mut d) = devices().lock() {
        if !d.contains(&(dev as usize)) {
            d.push(dev as usize);
        }
    }
    hook_device_vtable(dev);
}

/// Patch the shared `IDirectInputDevice8` vtable (once). Does not track the
/// device, so it is safe to call for a throwaway device that is then released.
unsafe fn hook_device_vtable(dev: *mut c_void) {
    let vt = win32::vtable_of(dev);
    if HOOKED_DEV_VT.swap(vt as usize, Ordering::AcqRel) == vt as usize {
        return; // already hooked (shared vtable)
    }
    let a = win32::patch_slot(vt, DI8_ACQUIRE, hook_acquire as *mut c_void);
    ORIG_ACQUIRE.store(a as usize, Ordering::Release);
    let s = win32::patch_slot(
        vt,
        DI8_GET_DEVICE_STATE,
        hook_get_device_state as *mut c_void,
    );
    ORIG_GET_STATE.store(s as usize, Ordering::Release);
    let d = win32::patch_slot(vt, DI8_GET_DEVICE_DATA, hook_get_device_data as *mut c_void);
    ORIG_GET_DATA.store(d as usize, Ordering::Release);
    crate::proxy::log_event("input: DirectInput device hooked");
}

extern "system" fn hook_acquire(this: *mut c_void) -> HRESULT {
    if crate::proxy::overlay_active() {
        log_once(
            &LOG_ACQ,
            "input: blocked DirectInput Acquire while overlay open",
        );
        return S_OK;
    }
    let orig = ORIG_ACQUIRE.load(Ordering::Acquire);
    if orig == 0 {
        return -1;
    }
    let f: AcquireFn = unsafe { std::mem::transmute(orig) };
    f(this)
}

extern "system" fn hook_get_device_state(this: *mut c_void, cb: u32, data: *mut c_void) -> HRESULT {
    if crate::proxy::overlay_active() {
        log_once(&LOG_STATE, "input: blanked DirectInput GetDeviceState");
        if !data.is_null() {
            unsafe { std::ptr::write_bytes(data as *mut u8, 0, cb as usize) };
        }
        return S_OK;
    }
    let orig = ORIG_GET_STATE.load(Ordering::Acquire);
    if orig == 0 {
        return -1;
    }
    let f: GetDeviceStateFn = unsafe { std::mem::transmute(orig) };
    f(this, cb, data)
}

extern "system" fn hook_get_device_data(
    this: *mut c_void,
    cb_object: u32,
    events: *mut c_void,
    inout: *mut u32,
    flags: u32,
) -> HRESULT {
    if crate::proxy::overlay_active() {
        log_once(&LOG_STATE, "input: blanked DirectInput GetDeviceData");
        if !inout.is_null() {
            unsafe { *inout = 0 };
        }
        return S_OK;
    }
    let orig = ORIG_GET_DATA.load(Ordering::Acquire);
    if orig == 0 {
        return -1;
    }
    let f: GetDeviceDataFn = unsafe { std::mem::transmute(orig) };
    f(this, cb_object, events, inout, flags)
}

// --- Modules + PE import-table patching ------------------------------------
//
// We match by *resolved* import address (the IAT value) rather than by parsing
// import names. Some modules (notably several in GTA SA) have a null
// OriginalFirstThunk, where the array holds resolved addresses, not name RVAs;
// reading those as names walked unmapped memory and crashed inside `strlen`.

unsafe fn patch_all_modules(our_base: *mut u8) {
    let targets: [(usize, usize); 6] = [
        (
            ORIG_GET_CURSOR_POS.load(Ordering::Acquire),
            hook_get_cursor_pos as GetCursorPosFn as usize,
        ),
        (
            ORIG_SET_CURSOR_POS.load(Ordering::Acquire),
            hook_set_cursor_pos as SetCursorPosFn as usize,
        ),
        (
            ORIG_CLIP_CURSOR.load(Ordering::Acquire),
            hook_clip_cursor as ClipCursorFn as usize,
        ),
        (
            ORIG_GET_RAW_INPUT.load(Ordering::Acquire),
            hook_get_raw_input_data as GetRawInputDataFn as usize,
        ),
        (
            ORIG_GET_RAW_INPUT_BUFFER.load(Ordering::Acquire),
            hook_get_raw_input_buffer as GetRawInputBufferFn as usize,
        ),
        (
            ORIG_CREATE.load(Ordering::Acquire),
            hook_direct_input8_create as DirectInput8CreateFn as usize,
        ),
    ];
    let snap = win32::CreateToolhelp32Snapshot(0x8 | 0x10, win32::GetCurrentProcessId());
    if snap as isize == -1 {
        return;
    }
    let mut entry: ModuleEntry32W = std::mem::zeroed();
    entry.dw_size = std::mem::size_of::<ModuleEntry32W>() as u32;
    let mut ok = win32::Module32FirstW(snap, &mut entry as *mut _ as *mut c_void) != 0;
    while ok {
        if !entry.mod_base_addr.is_null() && entry.mod_base_addr != our_base {
            patch_module_imports(entry.mod_base_addr, &targets);
        }
        entry.dw_size = std::mem::size_of::<ModuleEntry32W>() as u32;
        ok = win32::Module32NextW(snap, &mut entry as *mut _ as *mut c_void) != 0;
    }
    win32::CloseHandle(snap);
}

/// Early (DllMain-time) install: patch just the main module's IAT before the
/// game initialises DirectInput, so its devices go through our `CreateDevice`
/// hook from the start. Uses name matching (safe for the main module, whose
/// import names are always valid) so it works even when `dinput8.dll` has not
/// been resolved yet.
pub fn install_early() {
    if std::env::var_os("TEXMOD2_NO_DINPUT").is_some() {
        return;
    }
    unsafe {
        resolve_originals();
        install_inline_dinput8create();
        let main = win32::GetModuleHandleA(std::ptr::null()) as *mut u8;
        if !main.is_null() {
            patch_main_by_name(main);
        }
    }
    crate::proxy::log_event("input: early install (DllMain)");
}

/// Bounds-safe C string read from a module image (never walks past `size`).
unsafe fn cstr_bounded(base: *const u8, rva: usize, size: usize) -> &'static [u8] {
    if rva == 0 || rva >= size {
        return &[];
    }
    let p = base.add(rva);
    let max = size - rva;
    let mut n = 0usize;
    while n < max && *p.add(n) != 0 {
        n += 1;
    }
    std::slice::from_raw_parts(p, n)
}

/// Patch our input imports in the main module by name, storing the displaced
/// pointer as the original when it is not already known.
unsafe fn patch_main_by_name(base: *mut u8) {
    let e_lfanew = *(base.add(0x3C) as *const u32) as usize;
    if e_lfanew == 0 || e_lfanew > 0x1000 {
        return;
    }
    let opt = base.add(e_lfanew).add(0x18);
    let magic = *(opt as *const u16);
    // PE32 (0x10B) and PE32+ (0x20B) have the import directory at different
    // offsets and pointer-sized thunk entries.
    let (dd_off, ptr) = match magic {
        0x10B => (0x60usize, 4usize),
        0x20B => (0x70usize, 8usize),
        _ => return,
    };
    let size_of_image = *(opt.add(0x38) as *const u32) as usize;
    let import_rva = *(opt.add(dd_off).add(8) as *const u32) as usize;
    if import_rva == 0 || import_rva >= size_of_image {
        return;
    }
    let table: [(&[u8], &[u8], usize, *const AtomicUsize); 6] = [
        (
            b"user32.dll",
            b"GetCursorPos",
            hook_get_cursor_pos as GetCursorPosFn as usize,
            &ORIG_GET_CURSOR_POS,
        ),
        (
            b"user32.dll",
            b"SetCursorPos",
            hook_set_cursor_pos as SetCursorPosFn as usize,
            &ORIG_SET_CURSOR_POS,
        ),
        (
            b"user32.dll",
            b"ClipCursor",
            hook_clip_cursor as ClipCursorFn as usize,
            &ORIG_CLIP_CURSOR,
        ),
        (
            b"user32.dll",
            b"GetRawInputData",
            hook_get_raw_input_data as GetRawInputDataFn as usize,
            &ORIG_GET_RAW_INPUT,
        ),
        (
            b"user32.dll",
            b"GetRawInputBuffer",
            hook_get_raw_input_buffer as GetRawInputBufferFn as usize,
            &ORIG_GET_RAW_INPUT_BUFFER,
        ),
        (
            b"dinput8.dll",
            b"DirectInput8Create",
            hook_direct_input8_create as DirectInput8CreateFn as usize,
            &ORIG_CREATE,
        ),
    ];

    let mut desc = base.add(import_rva) as *const ImportDescriptor;
    loop {
        let d = &*desc;
        if d.name == 0 && d.first_thunk == 0 && d.original_first_thunk == 0 {
            break;
        }
        if d.first_thunk != 0 {
            let iat = base.add(d.first_thunk as usize);
            let has_names = d.original_first_thunk != 0;
            let int = if has_names {
                base.add(d.original_first_thunk as usize)
            } else {
                iat
            };
            let dll = cstr_bounded(base, d.name as usize, size_of_image);
            let mut i = 0usize;
            while i <= 0x4000 {
                let ent = if ptr == 8 {
                    *(int.add(i * ptr) as *const u64)
                } else {
                    *(int.add(i * ptr) as *const u32) as u64
                };
                let slot = iat.add(i * ptr) as *mut usize;
                let cur = *slot;
                if ent == 0 && cur == 0 {
                    break;
                }
                // On x64 the ordinal flag is bit 63, not bit 31.
                let ordinal = ent & (1u64 << 63) != 0;
                if has_names && ent != 0 && !ordinal {
                    let func = cstr_bounded(base, ent as usize + 2, size_of_image);
                    for &(tdll, tfunc, hook, orig) in table.iter() {
                        if dll.eq_ignore_ascii_case(tdll) && func.eq_ignore_ascii_case(tfunc) {
                            patch_import_slot(slot, cur, hook, orig, func);
                            break;
                        }
                    }
                } else if !has_names {
                    // Bound import: no name table, match by resolved address.
                    for &(_tdll, _tfunc, hook, orig) in table.iter() {
                        let o = (*orig).load(Ordering::Acquire);
                        if o != 0 && cur == o {
                            patch_import_slot(slot, cur, hook, orig, _tfunc);
                            break;
                        }
                    }
                }
                i += 1;
            }
        }
        desc = desc.add(1);
    }
}

/// Write our hook into an import slot, recording the displaced pointer.
unsafe fn patch_import_slot(
    slot: *mut usize,
    cur: usize,
    hook: usize,
    orig: *const AtomicUsize,
    name: &[u8],
) {
    if cur == hook {
        return;
    }
    if (*orig).load(Ordering::Acquire) == 0 && cur != 0 {
        (*orig).store(cur, Ordering::Release);
    }
    let size = std::mem::size_of::<usize>();
    let mut old = 0u32;
    win32::VirtualProtect(slot as *mut c_void, size, 0x40, &mut old);
    *slot = hook;
    let mut tmp = 0u32;
    win32::VirtualProtect(slot as *mut c_void, size, old, &mut tmp);
    crate::proxy::log_event(&format!(
        "input: early-patched {} (was {cur:#x})",
        String::from_utf8_lossy(name)
    ));
}

#[repr(C)]
struct ImportDescriptor {
    original_first_thunk: u32,
    _timestamp: u32,
    _forwarder_chain: u32,
    name: u32,
    first_thunk: u32,
}

unsafe fn patch_module_imports(base: *mut u8, targets: &[(usize, usize)]) {
    let e_lfanew = *(base.add(0x3C) as *const u32) as usize;
    if e_lfanew == 0 || e_lfanew > 0x1000 {
        return;
    }
    let opt = base.add(e_lfanew).add(0x18);
    let magic = *(opt as *const u16);
    let ptr = if magic == 0x20B { 8usize } else { 4usize };
    let dd = if magic == 0x20B {
        opt.add(0x70)
    } else {
        opt.add(0x60)
    };
    // Bound every read to the module's own image: some games load modules with
    // unusual/short import tables (wrappers, ASI plugins), and walking past the
    // image is an access violation that would crash the game.
    let size_of_image = *(opt.add(0x38) as *const u32) as usize;
    if size_of_image < 0x1000 {
        return;
    }
    let import_rva = *(dd.add(8) as *const u32) as usize;
    if import_rva == 0 || import_rva >= size_of_image {
        return;
    }

    let dsize = std::mem::size_of::<ImportDescriptor>();
    let mut desc_off = import_rva;
    loop {
        if desc_off + dsize > size_of_image {
            break;
        }
        let d = &*(base.add(desc_off) as *const ImportDescriptor);
        if d.name == 0 && d.first_thunk == 0 && d.original_first_thunk == 0 {
            break;
        }
        let ft_off = d.first_thunk as usize;
        if ft_off != 0 && ft_off < size_of_image {
            let ft = base.add(ft_off);
            let max_i = (size_of_image - ft_off) / ptr;
            let mut i = 0usize;
            while i <= 0x4000 && i < max_i {
                let resolved = *(ft.add(i * ptr) as *const usize);
                if resolved == 0 {
                    break;
                }
                for &(orig, hook) in targets {
                    if orig != 0 && resolved == orig {
                        write_slot(ft.add(i * ptr) as *mut usize, hook, ptr);
                        break;
                    }
                }
                i += 1;
            }
        }
        desc_off += dsize;
    }
}

unsafe fn write_slot(slot: *mut usize, value: usize, size: usize) {
    let mut old_protect = 0u32;
    win32::VirtualProtect(slot as *mut c_void, size, 0x40, &mut old_protect);
    *slot = value;
    let mut tmp = 0u32;
    win32::VirtualProtect(slot as *mut c_void, size, old_protect, &mut tmp);
}
