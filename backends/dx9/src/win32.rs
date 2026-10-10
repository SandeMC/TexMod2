//! Minimal, private Win32 FFI for the DX9 proxy.
//!
//! Deliberately limited to the handful of kernel32 entry points the proxy
//! needs, so the backend pulls in **no** external crate (not even `windows`).
//! The relevant Direct3D 9 entry points are resolved dynamically from the
//! system `d3d9.dll`, and COM methods are reached through vtables.

#![allow(non_camel_case_types, clippy::upper_case_acronyms)]

use std::ffi::c_void;

pub type HRESULT = i32;
pub type DWORD = u32;
pub type UINT = u32;

pub const S_OK: HRESULT = 0;
pub const PAGE_EXECUTE_READWRITE: DWORD = 0x40;

extern "system" {
    pub fn LoadLibraryA(name: *const u8) -> *mut c_void;
    pub fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    pub fn GetSystemDirectoryA(buf: *mut u8, size: UINT) -> UINT;
    pub fn VirtualProtect(addr: *mut c_void, size: usize, new: DWORD, old: *mut DWORD) -> i32;
    pub fn GetModuleFileNameA(module: *mut c_void, buf: *mut u8, size: UINT) -> UINT;
    pub fn GetModuleHandleExA(flags: DWORD, name: *const u8, out: *mut *mut c_void) -> i32;
}

// Key state and mouse/window helpers for the in-game overlay.
#[repr(C)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[link(name = "user32")]
extern "system" {
    pub fn GetAsyncKeyState(vk: i32) -> i16;
    pub fn GetCursorPos(p: *mut Point) -> i32;
    pub fn ScreenToClient(hwnd: *mut c_void, p: *mut Point) -> i32;
    pub fn GetForegroundWindow() -> *mut c_void;
}

/// Name of the module that owns `addr`, for diagnosing which module overwrote a
/// hook. Empty when it cannot be resolved.
pub fn module_for_address(addr: *mut c_void) -> String {
    const FROM_ADDRESS: DWORD = 0x0000_0004;
    const UNCHANGED_REFCOUNT: DWORD = 0x0000_0002;
    let mut hmod: *mut c_void = std::ptr::null_mut();
    // SAFETY: `addr` is a code pointer and `hmod` is a valid out-slot.
    let ok = unsafe {
        GetModuleHandleExA(
            FROM_ADDRESS | UNCHANGED_REFCOUNT,
            addr as *const u8,
            &mut hmod,
        )
    };
    if ok == 0 || hmod.is_null() {
        return String::new();
    }
    let mut buf = [0u8; 260];
    let n = unsafe { GetModuleFileNameA(hmod, buf.as_mut_ptr(), 260) };
    if n == 0 {
        return String::new();
    }
    String::from_utf8_lossy(&buf[..n as usize]).into_owned()
}

/// Full path to the real system `d3d9.dll` (never our own proxy).
pub fn system_d3d9_path() -> Vec<u8> {
    let mut buf = [0u8; 260];
    // SAFETY: buf is a valid 260-byte buffer.
    let n = unsafe { GetSystemDirectoryA(buf.as_mut_ptr(), 260) };
    let mut path = if n == 0 {
        b"C:\\Windows\\System32".to_vec()
    } else {
        buf[..n as usize].to_vec()
    };
    path.extend_from_slice(b"\\d3d9.dll\0");
    path
}

/// Load the system `d3d9.dll` and resolve a named export.
pub fn resolve_system(export: &[u8]) -> *mut c_void {
    static MODULE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let module = *MODULE.get_or_init(|| {
        let path = system_d3d9_path();
        // SAFETY: null-terminated ASCII path.
        unsafe { LoadLibraryA(path.as_ptr()) as usize }
    }) as *mut c_void;
    if module.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: export is a null-terminated ASCII name.
    unsafe { GetProcAddress(module, export.as_ptr()) }
}

/// The vtable of a COM object: `*mut` to an array of method pointers.
pub unsafe fn vtable_of(object: *mut c_void) -> *mut *mut c_void {
    *(object as *mut *mut *mut c_void)
}

/// Replace a vtable slot, returning the original pointer. The operation
/// temporarily makes the vtable writable.
pub unsafe fn patch_slot(vt: *mut *mut c_void, index: usize, new: *mut c_void) -> *mut c_void {
    let slot = vt.add(index);
    let size = (index + 1) * std::mem::size_of::<*mut c_void>();
    let mut old_protect: DWORD = 0;
    VirtualProtect(
        vt as *mut c_void,
        size,
        PAGE_EXECUTE_READWRITE,
        &mut old_protect,
    );
    let original = *slot;
    *slot = new;
    let mut tmp: DWORD = 0;
    VirtualProtect(vt as *mut c_void, size, old_protect, &mut tmp);
    original
}
