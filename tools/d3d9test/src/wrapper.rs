//! Synthetic local `d3d9.dll` used by the module-selection test.
//!
//! It is a *foreign* d3d9 wrapper (like ENB/DXVK/HelixMod): it exports the D3D9
//! entry points and forwards them to `%SystemRoot%\System32\d3d9.dll`. Staged next
//! to the test executable it reproduces the H2 case where the game imports the
//! local `d3d9.dll` and a hook installed only on System32 never fires.

#![allow(
    non_snake_case,
    clippy::missing_safety_doc,
    clippy::manual_c_str_literals
)]

use std::ffi::c_void;

extern "system" {
    fn GetSystemDirectoryA(buf: *mut u8, size: u32) -> u32;
    fn LoadLibraryA(name: *const u8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

fn system_proc(name: &'static [u8]) -> *mut c_void {
    let mut buf = [0u8; 260];
    // SAFETY: buf is a valid 260-byte buffer.
    let n = unsafe { GetSystemDirectoryA(buf.as_mut_ptr(), 260) };
    let mut path = if n == 0 {
        b"C:\\Windows\\System32".to_vec()
    } else {
        buf[..n as usize].to_vec()
    };
    path.extend_from_slice(b"\\d3d9.dll\0");
    // SAFETY: null-terminated ASCII path.
    let module = unsafe { LoadLibraryA(path.as_ptr()) };
    if module.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: export is a null-terminated ASCII name.
    unsafe { GetProcAddress(module, name.as_ptr()) }
}

#[export_name = "Direct3DCreate9"]
pub extern "system" fn direct3d_create9(sdk_version: u32) -> *mut c_void {
    let proc = system_proc(b"Direct3DCreate9\0");
    if proc.is_null() {
        return std::ptr::null_mut();
    }
    let f: extern "system" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(proc) };
    f(sdk_version)
}

#[export_name = "Direct3DCreate9Ex"]
pub extern "system" fn direct3d_create9_ex(sdk_version: u32, out: *mut *mut c_void) -> i32 {
    let proc = system_proc(b"Direct3DCreate9Ex\0");
    if proc.is_null() {
        return -1;
    }
    let f: extern "system" fn(u32, *mut *mut c_void) -> i32 = unsafe { std::mem::transmute(proc) };
    f(sdk_version, out)
}
