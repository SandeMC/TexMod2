//! Minimal synthetic Direct3D 9 host used to exercise the TexMod2 proxy
//! (`d3d9.dll`) without a game.
//!
//! It links `d3d9.dll` by name; place our proxy as `d3d9.dll` next to this exe
//! so the loader picks it up (exe directory is searched first). It creates a
//! real (hidden-ish) window, uploads one texture, then drives many
//! BeginScene -> EndScene -> Present frames while pumping messages, so the
//! proxy's Dear ImGui overlay (forced on via `TEXMOD2_OSD=1`) runs exactly as it
//! would in a game. It prints HRESULTs; the proxy's log records how far the
//! hooks fired.

#![allow(non_snake_case, clippy::manual_c_str_literals)]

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
/// `D3DFVF_XYZRHW | D3DFVF_DIFFUSE | D3DFVF_TEX1`.
#[repr(C)]
struct QuadVertex {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
    color: u32,
    u: f32,
    v: f32,
}

const QUAD_A: [QuadVertex; 4] = [
    QuadVertex { x: 40.0, y: 40.0, z: 0.0, w: 1.0, color: 0xFFFF_FFFF, u: 0.0, v: 0.0 },
    QuadVertex { x: 300.0, y: 40.0, z: 0.0, w: 1.0, color: 0xFFFF_FFFF, u: 1.0, v: 0.0 },
    QuadVertex { x: 300.0, y: 300.0, z: 0.0, w: 1.0, color: 0xFFFF_FFFF, u: 1.0, v: 1.0 },
    QuadVertex { x: 40.0, y: 300.0, z: 0.0, w: 1.0, color: 0xFFFF_FFFF, u: 0.0, v: 1.0 },
];
const QUAD_B: [QuadVertex; 4] = [
    QuadVertex { x: 200.0, y: 160.0, z: 0.0, w: 1.0, color: 0xFFFF_FFFF, u: 0.0, v: 0.0 },
    QuadVertex { x: 460.0, y: 160.0, z: 0.0, w: 1.0, color: 0xFFFF_FFFF, u: 1.0, v: 0.0 },
    QuadVertex { x: 460.0, y: 420.0, z: 0.0, w: 1.0, color: 0xFFFF_FFFF, u: 1.0, v: 1.0 },
    QuadVertex { x: 200.0, y: 420.0, z: 0.0, w: 1.0, color: 0xFFFF_FFFF, u: 0.0, v: 1.0 },
];

#[repr(C)]
struct LockedRect {
    pitch: i32,
    bits: *mut c_void,
}

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct Msg {
    hwnd: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt_x: i32,
    pt_y: i32,
}

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: *mut c_void,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: *mut c_void,
    h_icon: *mut c_void,
    h_cursor: *mut c_void,
    h_br_background: *mut c_void,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: *mut c_void,
}

#[link(name = "d3d9")]
extern "system" {
    fn Direct3DCreate9(version: u32) -> *mut c_void;
    fn Direct3DCreate9Ex(version: u32, out: *mut *mut c_void) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(wc: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: *mut c_void,
        menu: *mut c_void,
        instance: *mut c_void,
        param: *mut c_void,
    ) -> *mut c_void;
    fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn GetClientRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
    fn PeekMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
    fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

// DirectInput8 (statically imported so the proxy's IAT hook intercepts it).
#[link(name = "dinput8")]
extern "system" {
    fn DirectInput8Create(
        hinst: *mut c_void,
        version: u32,
        riid: *const c_void,
        out: *mut *mut c_void,
        outer: *mut c_void,
    ) -> i32;
}

const IID_IDIRECTINPUT8A: [u8; 16] = [
    0x30, 0x80, 0x79, 0xBF, 0x3A, 0x48, 0xA2, 0x4D, 0xAA, 0x99, 0x5D, 0x64, 0xED, 0x36, 0x97, 0x00,
];
const GUID_SYSMOUSE: [u8; 16] = [
    0x60, 0x2B, 0x1D, 0x6F, 0xA0, 0xD5, 0xCF, 0x11, 0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00,
];

#[repr(C)]
struct DIMouseState {
    lx: i32,
    ly: i32,
    lz: i32,
    buttons: [u8; 4],
}

#[repr(C)]
struct Guid([u8; 16]);

#[repr(C)]
struct DioObjectDataFormat {
    pguid: *const Guid,
    dw_ofs: u32,
    dw_type: u32,
    dw_flags: u32,
}

#[repr(C)]
struct DataFormat {
    dw_size: u32,
    dw_obj_size: u32,
    dw_flags: u32,
    dw_data_size: u32,
    dw_num_objs: u32,
    rgodf: *const DioObjectDataFormat,
}

const DIDFT_AXIS: u32 = 0x03;
const DIDFT_BUTTON: u32 = 0x0C;
const DIDFT_ANYINSTANCE: u32 = 0x00FF_FF00;
const DIDFT_OPTIONAL: u32 = 0x8000_0000;
const DIDF_RELAXIS: u32 = 0x2;

static GUID_XAXIS: Guid = Guid([
    0xE0, 0x02, 0x6D, 0xA3, 0xF3, 0xC9, 0xCF, 0x11, 0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00,
]);
static GUID_YAXIS: Guid = Guid([
    0xE1, 0x02, 0x6D, 0xA3, 0xF3, 0xC9, 0xCF, 0x11, 0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00,
]);
static GUID_ZAXIS: Guid = Guid([
    0xE2, 0x02, 0x6D, 0xA3, 0xF3, 0xC9, 0xCF, 0x11, 0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00,
]);
static GUID_BUTTON: Guid = Guid([
    0xF0, 0x02, 0x6D, 0xA3, 0xF3, 0xC9, 0xCF, 0x11, 0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00,
]);

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const SW_SHOW: i32 = 5;
const CW_USEDEFAULT: i32 = 0x8000_0000u32 as i32;
const PM_REMOVE: u32 = 1;
const D3D_SDK_VERSION: u32 = 0x20;

type CreateDeviceFn = extern "system" fn(
    *mut c_void,
    u32,
    u32,
    *mut c_void,
    u32,
    *mut PresentParams,
    *mut *mut c_void,
) -> i32;
type CreateDeviceExFn = extern "system" fn(
    *mut c_void,
    u32,
    u32,
    *mut c_void,
    u32,
    *mut PresentParams,
    *mut c_void,
    *mut *mut c_void,
) -> i32;
type CreateTextureFn = extern "system" fn(
    *mut c_void,
    u32,
    u32,
    u32,
    u32,
    u32,
    u32,
    *mut *mut c_void,
    *mut c_void,
) -> i32;
type LockRectFn = extern "system" fn(*mut c_void, u32, *mut LockedRect, *const c_void, u32) -> i32;
type UnlockRectFn = extern "system" fn(*mut c_void, u32) -> i32;
type SetTextureFn = extern "system" fn(*mut c_void, u32, *mut c_void) -> i32;
type NoArgFn = extern "system" fn(*mut c_void) -> i32;
type ClearFn =
    extern "system" fn(*mut c_void, u32, *const c_void, u32, u32, f32, u32) -> i32;
type SetFvfFn = extern "system" fn(*mut c_void, u32) -> i32;
type SetRenderStateFn = extern "system" fn(*mut c_void, u32, u32) -> i32;
type SetTextureStageStateFn = extern "system" fn(*mut c_void, u32, u32, u32) -> i32;
type DrawPrimitiveUpFn =
    extern "system" fn(*mut c_void, u32, u32, *const c_void, u32) -> i32;
type PickBeginFn = extern "system" fn() -> i32;
type PickStateFn = extern "system" fn() -> i32;
type PickAtFn = extern "system" fn(i32, i32) -> u32;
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

extern "system" fn wnd_proc(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn pump_messages() {
    let mut msg: Msg = std::mem::zeroed();
    while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

fn main() {
    unsafe {
        // Force the in-game overlay on in this harness too (unless a test wants
        // the host-controlled disabled path).
        if std::env::var_os("TEXMOD2_NO_OSD").is_none() {
            std::env::set_var("TEXMOD2_OSD", "1");
        }

        // A real window so the proxy subclasses this and not the desktop window.
        let hinstance = GetModuleHandleW(std::ptr::null());
        let class_name = wide("TexMod2D3D9Test");
        let wc = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: wnd_proc as *mut c_void,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinstance,
            h_icon: std::ptr::null_mut(),
            h_cursor: std::ptr::null_mut(),
            h_br_background: std::ptr::null_mut(),
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: std::ptr::null_mut(),
        };
        let atom = RegisterClassExW(&wc);
        println!("RegisterClassExW atom={atom}");
        let title = wide("TexMod2 d3d9test");
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1020,
            740,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null_mut(),
        );
        println!("CreateWindowExW hwnd={hwnd:?}");
        if hwnd.is_null() {
            return;
        }
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        let mut rc: Rect = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let cw = (rc.right - rc.left).max(64) as u32;
        let ch = (rc.bottom - rc.top).max(64) as u32;
        println!("client {cw}x{ch}");

        // Injected delivery mode: this exe was linked against the SYSTEM d3d9
        // (no local d3d9.dll), so load our proxy by path, force its injected
        // detour, then call the imported Direct3DCreate9 — which now runs through
        // our hook because the system function body was patched.
        if std::env::var_os("TEXMOD2_INJECTED").is_some() {
            match std::env::var("TEXMOD2_PROXY") {
                Ok(path) => {
                    let w = wide(&path);
                    let h = LoadLibraryW(w.as_ptr());
                    println!("injected: LoadLibraryW({path}) -> {h:?}");
                    if !h.is_null() {
                        let p = GetProcAddress(h, b"TexMod2InstallInjected\0".as_ptr());
                        println!("injected: TexMod2InstallInjected -> {p:?}");
                        if !p.is_null() {
                            let f: extern "system" fn() -> i32 = std::mem::transmute(p);
                            println!("injected: install returned {}", f());
                        }
                    }
                }
                Err(_) => println!("TEXMOD2_INJECTED set but TEXMOD2_PROXY not set"),
            }
        }

        // A game may use only the Ex entry point. `TEXMOD2_CALL_EX=1` exercises
        // that path; the default is the non-Ex `Direct3DCreate9` used by the two
        // games in the bug report.
        let d3d9 = if std::env::var_os("TEXMOD2_CALL_EX").is_some() {
            let mut obj: *mut c_void = std::ptr::null_mut();
            let hr = Direct3DCreate9Ex(D3D_SDK_VERSION, &mut obj);
            println!("Direct3DCreate9Ex hr={hr:#010X} -> {obj:?}");
            obj
        } else {
            let obj = Direct3DCreate9(D3D_SDK_VERSION);
            println!("Direct3DCreate9 -> {obj:?}");
            obj
        };
        if d3d9.is_null() {
            return;
        }

        let mut pp: PresentParams = std::mem::zeroed();
        pp.back_buffer_width = cw;
        pp.back_buffer_height = ch;
        pp.back_buffer_format = 22; // D3DFMT_X8R8G8B8
        pp.back_buffer_count = 1;
        pp.swap_effect = 1; // DISCARD
        pp.device_window = hwnd;
        pp.windowed = 1;
        pp.presentation_interval = 0x8000_0000; // IMMEDIATE

        let mut dev: *mut c_void = std::ptr::null_mut();
        let hr = if std::env::var_os("TEXMOD2_EX_CREATE_DEVICE").is_some() {
            let create_device_ex: CreateDeviceExFn = std::mem::transmute(slot(d3d9, 20));
            create_device_ex(
                d3d9,
                0,
                1,
                hwnd,
                0x20,
                &mut pp,
                std::ptr::null_mut(),
                &mut dev,
            )
        } else {
            let create_device: CreateDeviceFn = std::mem::transmute(slot(d3d9, 16));
            create_device(d3d9, 0, 1, hwnd, 0x20, &mut pp, &mut dev) // HAL, SOFTWARE_VP
        };
        println!("CreateDevice hr={hr:#010X} dev={dev:?}");
        if hr != 0 || dev.is_null() {
            return;
        }

        // Upload a few differently-sized textures so the explorer grid has cells.
        let sizes: [(u32, u32); 3] = [(64, 64), (128, 64), (32, 32)];
        let mut textures: Vec<*mut c_void> = Vec::new();
        let create_texture: CreateTextureFn = std::mem::transmute(slot(dev, 23));
        for (i, (tw, th)) in sizes.iter().enumerate() {
            let mut tex: *mut c_void = std::ptr::null_mut();
            let hr = create_texture(dev, *tw, *th, 1, 0, 21, 1, &mut tex, std::ptr::null_mut());
            println!("CreateTexture({tw}x{th}) hr={hr:#010X} tex={tex:?}");
            if hr == 0 && !tex.is_null() {
                let lock: LockRectFn = std::mem::transmute(slot(tex, 19));
                let mut lr = LockedRect {
                    pitch: 0,
                    bits: std::ptr::null_mut(),
                };
                let hr = lock(tex, 0, &mut lr, std::ptr::null(), 0);
                if hr == 0 && !lr.bits.is_null() {
                    // Distinct fill per texture so hashes differ.
                    std::ptr::write_bytes(
                        lr.bits as *mut u8,
                        0x11 * (i as u8 + 1),
                        lr.pitch as usize * *th as usize,
                    );
                }
                let unlock: UnlockRectFn = std::mem::transmute(slot(tex, 20));
                unlock(tex, 0);
                textures.push(tex);
            }
        }

        // Optional: a large DXT5 texture (2048x2048), like the car textures that
        // exercise the replacement path. `TEXMOD2_BIG_DXT5=1`.
        if std::env::var_os("TEXMOD2_BIG_DXT5").is_some() {
            let (tw, th) = (2048u32, 2048u32);
            let mut tex: *mut c_void = std::ptr::null_mut();
            let hr = create_texture(
                dev,
                tw,
                th,
                1,
                0,
                0x3554_5844, // D3DFMT_DXT5
                1,
                &mut tex,
                std::ptr::null_mut(),
            );
            println!("CreateTexture(DXT5 {tw}x{th}) hr={hr:#010X} tex={tex:?}");
            if hr == 0 && !tex.is_null() {
                let lock: LockRectFn = std::mem::transmute(slot(tex, 19));
                let mut lr = LockedRect {
                    pitch: 0,
                    bits: std::ptr::null_mut(),
                };
                let hr = lock(tex, 0, &mut lr, std::ptr::null(), 0);
                if hr == 0 && !lr.bits.is_null() {
                    // DXT5: pitch is bytes per 4-row block row; rows = ceil(h/4).
                    let rows = th.div_ceil(4);
                    let n = lr.pitch as usize * rows as usize;
                    std::ptr::write_bytes(lr.bits as *mut u8, 0x5A, n);
                    println!(
                        "  locked big DXT5 pitch={} rows={} bytes={n}",
                        lr.pitch, rows
                    );
                }
                let unlock: UnlockRectFn = std::mem::transmute(slot(tex, 20));
                unlock(tex, 0);
                textures.push(tex);
            }
        }

        // DirectInput8 mouse, to exercise the proxy's mouse-interception hook.
        let mut di8: *mut c_void = std::ptr::null_mut();
        let hr = DirectInput8Create(
            hinstance,
            0x800,
            IID_IDIRECTINPUT8A.as_ptr() as *const c_void,
            &mut di8,
            std::ptr::null_mut(),
        );
        println!("DirectInput8Create hr={hr:#010X} di8={di8:?}");
        let mut mouse_dev: *mut c_void = std::ptr::null_mut();
        if hr == 0 && !di8.is_null() {
            let create_di_device: extern "system" fn(
                *mut c_void,
                *const u8,
                *mut *mut c_void,
                *mut c_void,
            ) -> i32 = std::mem::transmute(slot(di8, 3));
            let hr = create_di_device(
                di8,
                GUID_SYSMOUSE.as_ptr(),
                &mut mouse_dev,
                std::ptr::null_mut(),
            );
            println!("IDirectInput8::CreateDevice(mouse) hr={hr:#010X} dev={mouse_dev:?}");
            if hr == 0 && !mouse_dev.is_null() {
                let mouse_objects: &'static [DioObjectDataFormat; 7] = Box::leak(Box::new([
                    DioObjectDataFormat {
                        pguid: &GUID_XAXIS,
                        dw_ofs: 0,
                        dw_type: DIDFT_AXIS | DIDFT_OPTIONAL | DIDFT_ANYINSTANCE,
                        dw_flags: 0,
                    },
                    DioObjectDataFormat {
                        pguid: &GUID_YAXIS,
                        dw_ofs: 4,
                        dw_type: DIDFT_AXIS | DIDFT_OPTIONAL | DIDFT_ANYINSTANCE,
                        dw_flags: 0,
                    },
                    DioObjectDataFormat {
                        pguid: &GUID_ZAXIS,
                        dw_ofs: 8,
                        dw_type: DIDFT_AXIS | DIDFT_OPTIONAL | DIDFT_ANYINSTANCE,
                        dw_flags: 0,
                    },
                    DioObjectDataFormat {
                        pguid: &GUID_BUTTON,
                        dw_ofs: 12,
                        dw_type: DIDFT_BUTTON | DIDFT_OPTIONAL | DIDFT_ANYINSTANCE,
                        dw_flags: 0,
                    },
                    DioObjectDataFormat {
                        pguid: &GUID_BUTTON,
                        dw_ofs: 13,
                        dw_type: DIDFT_BUTTON | DIDFT_OPTIONAL | DIDFT_ANYINSTANCE,
                        dw_flags: 0,
                    },
                    DioObjectDataFormat {
                        pguid: &GUID_BUTTON,
                        dw_ofs: 14,
                        dw_type: DIDFT_BUTTON | DIDFT_OPTIONAL | DIDFT_ANYINSTANCE,
                        dw_flags: 0,
                    },
                    DioObjectDataFormat {
                        pguid: &GUID_BUTTON,
                        dw_ofs: 15,
                        dw_type: DIDFT_BUTTON | DIDFT_OPTIONAL | DIDFT_ANYINSTANCE,
                        dw_flags: 0,
                    },
                ]));
                let mouse_format: &'static DataFormat = Box::leak(Box::new(DataFormat {
                    dw_size: std::mem::size_of::<DataFormat>() as u32,
                    dw_obj_size: std::mem::size_of::<DioObjectDataFormat>() as u32,
                    dw_flags: DIDF_RELAXIS,
                    dw_data_size: 16,
                    dw_num_objs: 7,
                    rgodf: mouse_objects.as_ptr(),
                }));
                let set_format: extern "system" fn(*mut c_void, *const c_void) -> i32 =
                    std::mem::transmute(slot(mouse_dev, 11));
                println!(
                    "SetDataFormat hr={:#010X}",
                    set_format(
                        mouse_dev,
                        mouse_format as *const DataFormat as *const c_void
                    )
                );
                let set_coop: extern "system" fn(*mut c_void, *mut c_void, u32) -> i32 =
                    std::mem::transmute(slot(mouse_dev, 13));
                println!(
                    "SetCooperativeLevel hr={:#010X}",
                    set_coop(mouse_dev, hwnd, 6)
                );
                let acquire: extern "system" fn(*mut c_void) -> i32 =
                    std::mem::transmute(slot(mouse_dev, 7));
                println!("Acquire hr={:#010X}", acquire(mouse_dev));
            }
        }

        if !mouse_dev.is_null() {
            println!(
                "harness reads slot9={:?} slot10={:?}",
                slot(mouse_dev, 9),
                slot(mouse_dev, 10)
            );
        }

        // Viewport-picking test seam: our proxy exports these; the system d3d9
        // does not, in which case the pick test is skipped.
        let mut proxy_module = GetModuleHandleW(wide("d3d9.dll").as_ptr());
        if proxy_module.is_null() {
            proxy_module = GetModuleHandleW(wide("texmod2.asi").as_ptr());
        }
        let pick_begin: Option<PickBeginFn> = if proxy_module.is_null() {
            None
        } else {
            let p = GetProcAddress(proxy_module, b"TexMod2PickBegin\0".as_ptr());
            (!p.is_null()).then(|| std::mem::transmute(p))
        };
        let pick_state: Option<PickStateFn> = if proxy_module.is_null() {
            None
        } else {
            let p = GetProcAddress(proxy_module, b"TexMod2PickState\0".as_ptr());
            (!p.is_null()).then(|| std::mem::transmute(p))
        };
        let pick_at: Option<PickAtFn> = if proxy_module.is_null() {
            None
        } else {
            let p = GetProcAddress(proxy_module, b"TexMod2PickAt\0".as_ptr());
            (!p.is_null()).then(|| std::mem::transmute(p))
        };
        let pick_coords: Vec<(i32, i32)> = std::env::var("TEXMOD2_PICK_AT")
            .ok()
            .map(|v| {
                v.split(';')
                    .filter_map(|pair| {
                        let mut it = pair.split(',');
                        let x = it.next()?.trim().parse().ok()?;
                        let y = it.next()?.trim().parse().ok()?;
                        Some((x, y))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut pick_started = false;
        let mut pick_reported = false;
        let mut pick_resume_frames = 0usize;

        let begin_scene: NoArgFn = std::mem::transmute(slot(dev, 41));
        let end_scene: NoArgFn = std::mem::transmute(slot(dev, 42));
        let set_tex: SetTextureFn = std::mem::transmute(slot(dev, 65));
        let present: PresentFn = std::mem::transmute(slot(dev, 17));
        let clear: ClearFn = std::mem::transmute(slot(dev, 43));
        let set_fvf: SetFvfFn = std::mem::transmute(slot(dev, 89));
        let set_state: SetRenderStateFn = std::mem::transmute(slot(dev, 57));
        let set_stage: SetTextureStageStateFn = std::mem::transmute(slot(dev, 67));
        let draw_up: DrawPrimitiveUpFn = std::mem::transmute(slot(dev, 83));
        let no_quads = std::env::var_os("TEXMOD2_QUADS").is_none();

        // Drive frames with a message pump, like a game loop. The count is
        // configurable so the window can stay up for manual/screenshot checks.
        let frames: usize = std::env::var("TEXMOD2_TEST_FRAMES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(600);
        for frame in 0..frames {
            pump_messages();
            if !mouse_dev.is_null() {
                let get_state: extern "system" fn(*mut c_void, u32, *mut c_void) -> i32 =
                    std::mem::transmute(slot(mouse_dev, 9));
                let mut ms: DIMouseState = std::mem::zeroed();
                let hs = get_state(
                    mouse_dev,
                    std::mem::size_of::<DIMouseState>() as u32,
                    &mut ms as *mut _ as *mut c_void,
                );
                let get_data: extern "system" fn(
                    *mut c_void,
                    u32,
                    *mut c_void,
                    *mut u32,
                    u32,
                ) -> i32 = std::mem::transmute(slot(mouse_dev, 10));
                let mut count: u32 = 8;
                let mut buf = [0u8; 8 * 16];
                let hd = get_data(
                    mouse_dev,
                    16,
                    buf.as_mut_ptr() as *mut c_void,
                    &mut count,
                    0,
                );
                if frame == 0 || frame == 10 {
                    println!(
                        "mouse GetDeviceState hr={hs:#X} lx={} ly={} | GetDeviceData hr={hd:#X} count={count}",
                        ms.lx, ms.ly
                    );
                }
            }
            // Bind a texture every frame (the capture/replacement path is driven
            // by SetTexture; this must happen even without the optional quads).
            if let Some(&t) = textures.get(frame / 3 % textures.len().max(1)) {
                set_tex(dev, 0, t);
            }
            let hr_b = begin_scene(dev);
            // A small scene with two overlapping, differently-filled quads so the
            // viewport picker has something deterministic to identify.
            if !no_quads {
                // Clear(Count, pRects, Flags, Color, Z, Stencil); TARGET only.
                let _ = clear(dev, 0, std::ptr::null(), 1, 0x0020_3040, 1.0, 0);
                let _ = set_state(dev, 7, 0); // ZENABLE
                let _ = set_state(dev, 22, 1); // CULLMODE = NONE
                let _ = set_state(dev, 137, 0); // LIGHTING off
                let _ = set_state(dev, 27, 0); // ALPHABLENDENABLE off
                // Stage 0: COLOROP/ALPHAOP = SELECTARG1 (2), ARG1 = TEXTURE (2).
                let _ = set_stage(dev, 0, 1, 2);
                let _ = set_stage(dev, 0, 2, 2);
                let _ = set_stage(dev, 0, 3, 2);
                let _ = set_stage(dev, 0, 4, 2);
                let _ = set_fvf(dev, 0x144); // XYZRHW | DIFFUSE | TEX1
                let stride = std::mem::size_of::<QuadVertex>() as u32;
                if let Some(&t) = textures.first() {
                    let _ = set_tex(dev, 0, t);
                    let _ = draw_up(dev, 6, 2, QUAD_A.as_ptr() as *const c_void, stride);
                }
                if let Some(&t) = textures.get(1) {
                    let _ = set_tex(dev, 0, t);
                    let _ = draw_up(dev, 6, 2, QUAD_B.as_ptr() as *const c_void, stride);
                }
            }
            let hr_e = end_scene(dev);
            let hr_p = present(
                dev,
                std::ptr::null(),
                std::ptr::null(),
                hwnd,
                std::ptr::null(),
            );
            if frame == 0 || frame == 1 {
                println!("frame {frame}: Begin={hr_b:#X} End={hr_e:#X} Present={hr_p:#X}");
            }
            // Viewport-picking self-test (used by viewport_pick_e2e).
            if !pick_coords.is_empty() {
                if let (Some(begin), Some(state), Some(at)) = (pick_begin, pick_state, pick_at) {
                    if !pick_started && frame >= 6 {
                        pick_started = true;
                        println!("pick: begin");
                        begin();
                    }
                    if pick_started && !pick_reported {
                        let st = state();
                        if st == 2 || st == 3 {
                            pick_reported = true;
                            println!("pick: state={st}");
                            for &(x, y) in &pick_coords {
                                println!("pick {x},{y} -> 0x{:08X}", at(x, y));
                            }
                            // A click outside the image must resolve to nothing.
                            println!("pick -1,-1 -> 0x{:08X}", at(-1, -1));
                        } else if frame > 120 {
                            pick_reported = true;
                            println!("pick: timed out (state={st})");
                        }
                    }
                    if pick_reported && hr_p == 0 {
                        // Prove the game resumes normally after the scan.
                        pick_resume_frames += 1;
                        if pick_resume_frames == 5 {
                            println!("pick: resumed frames ok");
                        }
                    }
                }
            }
            if hr_p != 0 {
                println!("Present returned {hr_p:#010X} at frame {frame}; stopping");
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        println!("done");
    }
}
