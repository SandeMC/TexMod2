//! Minimal synthetic Direct3D 9 host used to exercise the TexMod2 proxy
//! (`d3d9.dll`) without a game.
//!
//! It links `d3d9.dll` by name; place our proxy as `d3d9.dll` next to this exe
//! so the loader picks it up (exe directory is searched first). It then performs
//! CreateDevice -> CreateTexture -> LockRect -> UnlockRect -> SetTexture ->
//! EndScene -> Present and prints HRESULTs. The proxy's log records how far the
//! hooks fired.

#![allow(non_snake_case)]

use std::ffi::c_void;

#[repr(C)]
struct PresentParams {
    back_buffer_width: u32,
    back_buffer_height: u32,
    back_buffer_format: u32,
    back_buffer_count: u32,
    multi_sample_type: u32,
    multi_sample_quality: u32,
    swap_effect: u32,
    device_window: *mut c_void,
    windowed: i32,
    enable_auto_depth_stencil: i32,
    auto_depth_stencil_format: u32,
    flags: u32,
    fullscreen_refresh_rate: u32,
    presentation_interval: u32,
}

#[repr(C)]
struct LockedRect {
    pitch: i32,
    bits: *mut c_void,
}

#[link(name = "d3d9")]
extern "system" {
    fn Direct3DCreate9(version: u32) -> *mut c_void;
}
#[link(name = "user32")]
extern "system" {
    fn GetDesktopWindow() -> *mut c_void;
}

type CreateDeviceFn =
    extern "system" fn(*mut c_void, u32, u32, *mut c_void, u32, *mut PresentParams, *mut *mut c_void) -> i32;
type CreateTextureFn =
    extern "system" fn(*mut c_void, u32, u32, u32, u32, u32, u32, *mut *mut c_void, *mut c_void) -> i32;
type LockRectFn = extern "system" fn(*mut c_void, u32, *mut LockedRect, *const c_void, u32) -> i32;
type UnlockRectFn = extern "system" fn(*mut c_void, u32) -> i32;
type SetTextureFn = extern "system" fn(*mut c_void, u32, *mut c_void) -> i32;
type EndSceneFn = extern "system" fn(*mut c_void) -> i32;
type NoArgFn = extern "system" fn(*mut c_void) -> i32;
type PresentFn = extern "system" fn(
    *mut c_void,
    *const c_void,
    *const c_void,
    *mut c_void,
    *const c_void,
) -> i32;

unsafe fn vtbl(obj: *mut c_void) -> *mut *mut c_void {
    *(obj as *mut *mut *mut c_void)
}
unsafe fn slot(obj: *mut c_void, i: usize) -> *mut c_void {
    *vtbl(obj).add(i)
}

fn main() {
    unsafe {
        // Exercise the in-game overlay in this harness too.
        std::env::set_var("TEXMOD2_OSD", "1");
        let d3d9 = Direct3DCreate9(0x20); // D3D_SDK_VERSION
        println!("Direct3DCreate9 -> {d3d9:?}");
        if d3d9.is_null() {
            return;
        }
        let hwnd = GetDesktopWindow();

        let mut pp: PresentParams = std::mem::zeroed();
        pp.back_buffer_width = 64;
        pp.back_buffer_height = 64;
        pp.back_buffer_format = 22; // D3DFMT_X8R8G8B8
        pp.back_buffer_count = 1;
        pp.swap_effect = 1; // DISCARD
        pp.device_window = hwnd;
        pp.windowed = 1;
        pp.presentation_interval = 0x8000_0000; // IMMEDIATE

        let create_device: CreateDeviceFn = std::mem::transmute(slot(d3d9, 16));
        let mut dev: *mut c_void = std::ptr::null_mut();
        let hr = create_device(d3d9, 0, 1, hwnd, 0x20, &mut pp, &mut dev); // HAL, SOFTWARE_VP
        println!("CreateDevice hr={hr:#010X} dev={dev:?}");
        if hr != 0 || dev.is_null() {
            return;
        }

        // CreateTexture via the base device vtable (slot 23).
        let create_texture: CreateTextureFn = std::mem::transmute(slot(dev, 23));
        let mut tex: *mut c_void = std::ptr::null_mut();
        let hr = create_texture(dev, 64, 64, 1, 0, 21, 1, &mut tex, std::ptr::null_mut()); // A8R8G8B8, MANAGED
        println!("CreateTexture(vtable) hr={hr:#010X} tex={tex:?}");

        if hr == 0 && !tex.is_null() {
            let lock: LockRectFn = std::mem::transmute(slot(tex, 19));
            let mut lr = LockedRect {
                pitch: 0,
                bits: std::ptr::null_mut(),
            };
            let hr = lock(tex, 0, &mut lr, std::ptr::null(), 0);
            println!("LockRect hr={hr:#010X} pitch={} bits={:?}", lr.pitch, lr.bits);
            if hr == 0 && !lr.bits.is_null() {
                std::ptr::write_bytes(lr.bits as *mut u8, 0xAB, lr.pitch as usize * 64);
            }
            let unlock: UnlockRectFn = std::mem::transmute(slot(tex, 20));
            println!("UnlockRect hr={:#010X}", unlock(tex, 0));

            let set_tex: SetTextureFn = std::mem::transmute(slot(dev, 65));
            println!("SetTexture hr={:#010X}", set_tex(dev, 0, tex));
        }

        let begin_scene: NoArgFn = std::mem::transmute(slot(dev, 41));
        println!("BeginScene hr={:#010X}", begin_scene(dev));

        let end_scene: EndSceneFn = std::mem::transmute(slot(dev, 42));
        println!("EndScene hr={:#010X}", end_scene(dev));

        let present: PresentFn = std::mem::transmute(slot(dev, 17));
        println!(
            "Present hr={:#010X}",
            present(
                dev,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        );

        // Stay alive so the proxy's IPC thread can connect to the host.
        std::thread::sleep(std::time::Duration::from_secs(4));
    }
}
