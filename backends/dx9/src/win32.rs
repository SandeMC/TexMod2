//! Minimal, private Win32 FFI for the DX9 proxy.
//!
//! Deliberately limited to the handful of kernel32 entry points the proxy
//! needs, so the backend pulls in **no** external crate (not even `windows`).
//! The relevant Direct3D 9 entry points are resolved dynamically from the
//! system `d3d9.dll`, and COM methods are reached through vtables.

#![allow(non_camel_case_types, clippy::upper_case_acronyms)]

use std::ffi::c_void;
use std::sync::OnceLock;

pub type HRESULT = i32;
pub type DWORD = u32;
pub type UINT = u32;

pub const S_OK: HRESULT = 0;
pub const PAGE_EXECUTE_READWRITE: DWORD = 0x40;

extern "system" {
    pub fn LoadLibraryA(name: *const u8) -> *mut c_void;
    pub fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    pub fn GetModuleHandleA(name: *const u8) -> *mut c_void;
    pub fn GetSystemDirectoryA(buf: *mut u8, size: UINT) -> UINT;
    pub fn VirtualProtect(addr: *mut c_void, size: usize, new: DWORD, old: *mut DWORD) -> i32;
    pub fn GetModuleFileNameA(module: *mut c_void, buf: *mut u8, size: UINT) -> UINT;
    pub fn GetModuleHandleExA(flags: DWORD, name: *const u8, out: *mut *mut c_void) -> i32;
    pub fn GetCurrentProcessId() -> u32;
    pub fn GetCurrentProcess() -> *mut c_void;
    pub fn GetCurrentThreadId() -> u32;
    pub fn CreateFileA(
        name: *const u8,
        access: DWORD,
        share: DWORD,
        sa: *mut c_void,
        disposition: DWORD,
        flags: DWORD,
        template: *mut c_void,
    ) -> *mut c_void;
    pub fn SetUnhandledExceptionFilter(filter: *mut c_void) -> *mut c_void;
    pub fn AddVectoredExceptionHandler(first: u32, handler: *mut c_void) -> *mut c_void;
    pub fn VirtualAlloc(
        addr: *mut c_void,
        size: usize,
        alloc_type: DWORD,
        protect: DWORD,
    ) -> *mut c_void;
    pub fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
    pub fn Module32FirstW(snap: *mut c_void, entry: *mut c_void) -> i32;
    pub fn Module32NextW(snap: *mut c_void, entry: *mut c_void) -> i32;
    pub fn CloseHandle(handle: *mut c_void) -> i32;
    pub fn DisableThreadLibraryCalls(module: *mut c_void) -> i32;
    pub fn CreateThread(
        sa: *mut c_void,
        stack_size: usize,
        start: *mut c_void,
        param: *mut c_void,
        flags: DWORD,
        thread_id: *mut DWORD,
    ) -> *mut c_void;
    pub fn CreateMutexA(sa: *mut c_void, initial_owner: i32, name: *const u8) -> *mut c_void;
    pub fn GetLastError() -> u32;
    pub fn VirtualQuery(
        addr: *const c_void,
        info: *mut MemoryBasicInformation,
        len: usize,
    ) -> usize;
    pub fn VirtualFree(addr: *mut c_void, size: usize, free_type: DWORD) -> i32;
}

/// `MEMORY_BASIC_INFORMATION` (x86 and x64 layouts are both handled by using
/// pointer-sized fields, as the struct's padding follows the natural alignment).
#[repr(C)]
pub struct MemoryBasicInformation {
    pub base_address: *mut c_void,
    pub allocation_base: *mut c_void,
    pub allocation_protect: u32,
    pub region_size: usize,
    pub state: u32,
    pub protect: u32,
    pub typ: u32,
}

const MEM_COMMIT: u32 = 0x1000;
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_GUARD: u32 = 0x100;

/// Whether `[addr, addr+len)` is committed and readable. Used before following
/// an exported forwarder or decoding a prologue, so a bogus pointer can never
/// turn into an access violation in the game.
pub fn is_readable(addr: *const c_void, len: usize) -> bool {
    if addr.is_null() {
        return false;
    }
    let start = addr as usize;
    let Some(end) = start.checked_add(len) else {
        return false;
    };
    let mut cur = start;
    while cur < end {
        let mut info: MemoryBasicInformation = unsafe { std::mem::zeroed() };
        let n = unsafe {
            VirtualQuery(
                cur as *const c_void,
                &mut info,
                std::mem::size_of::<MemoryBasicInformation>(),
            )
        };
        if n == 0 || info.state != MEM_COMMIT || info.protect & (PAGE_NOACCESS | PAGE_GUARD) != 0 {
            return false;
        }
        let region_end = (info.base_address as usize).saturating_add(info.region_size);
        if region_end <= cur {
            return false;
        }
        cur = region_end.min(end);
    }
    true
}

// Key state and window helpers for the in-game overlay.
#[link(name = "user32")]
extern "system" {
    pub fn GetAsyncKeyState(vk: i32) -> i16;
    pub fn GetForegroundWindow() -> *mut c_void;
}

#[link(name = "psapi")]
extern "system" {
    fn GetMappedFileNameA(process: *mut c_void, addr: *mut c_void, buf: *mut u8, size: u32) -> u32;
    fn EnumProcessModules(
        process: *mut c_void,
        modules: *mut *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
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

/// Leaf module name and load base containing `addr`, for `name+0xoffset` labels.
///
/// The file that actually backs the page (`GetMappedFileNameA`) is authoritative:
/// the loader's module table can name a different image for the same code (seen
/// with `apphelp.dll` shim functions on Windows 11), which made lifecycle logs
/// point at the wrong module.
pub fn module_info(addr: *mut c_void) -> (String, usize) {
    if let Some(info) = mapped_file_info(addr) {
        return info;
    }
    const FROM_ADDRESS: DWORD = 0x0000_0004;
    const UNCHANGED_REFCOUNT: DWORD = 0x0000_0002;
    let mut hmod: *mut c_void = std::ptr::null_mut();
    // SAFETY: addr is a code/data pointer; hmod is a valid out-slot.
    let ok = unsafe {
        GetModuleHandleExA(
            FROM_ADDRESS | UNCHANGED_REFCOUNT,
            addr as *const u8,
            &mut hmod,
        )
    };
    if ok == 0 || hmod.is_null() {
        return (String::new(), 0);
    }
    let mut buf = [0u8; 260];
    let n = unsafe { GetModuleFileNameA(hmod, buf.as_mut_ptr(), 260) };
    let leaf = if n == 0 {
        String::new()
    } else {
        String::from_utf8_lossy(&buf[..n as usize])
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_string()
    };
    (leaf, hmod as usize)
}

const MEM_IMAGE: u32 = 0x0100_0000;

/// `(leaf, image base)` of the file backing `addr`, when it is a mapped image.
fn mapped_file_info(addr: *mut c_void) -> Option<(String, usize)> {
    if addr.is_null() {
        return None;
    }
    let mut info: MemoryBasicInformation = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid out-struct of the expected size.
    let n = unsafe {
        VirtualQuery(
            addr as *const c_void,
            &mut info,
            std::mem::size_of::<MemoryBasicInformation>(),
        )
    };
    if n == 0 || info.typ != MEM_IMAGE || info.allocation_base.is_null() {
        return None;
    }
    let mut buf = [0u8; 520];
    // SAFETY: the address belongs to this process and the buffer is valid.
    let len = unsafe {
        GetMappedFileNameA(
            GetCurrentProcess(),
            info.allocation_base,
            buf.as_mut_ptr(),
            520,
        )
    } as usize;
    if len == 0 {
        return None;
    }
    let leaf = String::from_utf8_lossy(&buf[..len])
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_string();
    Some((leaf, info.allocation_base as usize))
}

/// File names of the graphics modules loaded in this process, for diagnosing a
/// game that never creates a D3D9 device (e.g. it really renders with D3D11).
pub fn loaded_graphics_modules() -> Vec<String> {
    const NAMES: [&str; 8] = [
        "d3d9.dll",
        "d3d9on12.dll",
        "d3d10.dll",
        "d3d11.dll",
        "d3d12.dll",
        "d3d8.dll",
        "dxgi.dll",
        "ddraw.dll",
    ];
    let mut mods = [std::ptr::null_mut::<c_void>(); 512];
    let mut needed: u32 = 0;
    // SAFETY: `mods` is a valid array and `needed` a valid out-slot.
    let ok = unsafe {
        EnumProcessModules(
            GetCurrentProcess(),
            mods.as_mut_ptr(),
            (mods.len() * std::mem::size_of::<*mut c_void>()) as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    let count = (needed as usize / std::mem::size_of::<*mut c_void>()).min(mods.len());
    let mut found: Vec<String> = Vec::new();
    for m in mods.iter().take(count) {
        let mut buf = [0u8; 260];
        let n = unsafe { GetModuleFileNameA(*m, buf.as_mut_ptr(), 260) } as usize;
        if n == 0 {
            continue;
        }
        let leaf = String::from_utf8_lossy(&buf[..n])
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_string();
        if NAMES.iter().any(|g| g.eq_ignore_ascii_case(&leaf)) {
            found.push(leaf);
        }
    }
    found
}

/// Full path of the process executable, for attributing a lifecycle log to the
/// process TexMod2 actually attached to (game vs launcher).
pub fn process_path() -> String {
    let mut buf = [0u8; 520];
    let n = unsafe { GetModuleFileNameA(std::ptr::null_mut(), buf.as_mut_ptr(), 520) } as usize;
    String::from_utf8_lossy(&buf[..n]).into_owned()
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

/// A loaded `d3d9.dll` (system or the game's local copy).
#[derive(Clone, Debug)]
pub struct D3d9Source {
    pub module: usize,
    pub path: String,
    /// True when this is the `d3d9.dll` in the game's own folder (a wrapper,
    /// ENB/DXVK/HelixMod, or a leftover foreign proxy).
    pub local: bool,
}

/// Result of picking the `d3d9.dll` the game actually calls, plus diagnostics.
#[derive(Clone, Debug)]
pub struct D3d9Resolution {
    pub source: Option<D3d9Source>,
    pub notes: Vec<String>,
}

/// Base address of our own module (the proxy/ASI), for excluding ourselves when
/// choosing a `d3d9.dll` to detour.
pub fn own_module_base() -> usize {
    module_info(is_readable as *mut c_void).1
}

fn path_string(path: &[u8]) -> String {
    let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
    String::from_utf8_lossy(&path[..end]).into_owned()
}

fn load_source(path: &str, local: bool) -> Option<D3d9Source> {
    let mut c = path.as_bytes().to_vec();
    c.push(0);
    // SAFETY: `c` is a null-terminated path.
    let module = unsafe { LoadLibraryA(c.as_ptr()) } as usize;
    if module == 0 || module == own_module_base() {
        return None;
    }
    Some(D3d9Source {
        module,
        path: path.to_string(),
        local,
    })
}

/// The real system `d3d9.dll` (never the game's local wrapper).
pub fn system_source() -> Option<&'static D3d9Source> {
    static SYSTEM: OnceLock<Option<D3d9Source>> = OnceLock::new();
    SYSTEM
        .get_or_init(|| load_source(&path_string(&system_d3d9_path()), false))
        .as_ref()
}

/// Pick the `d3d9.dll` the game will import. Windows resolves `d3d9.dll` from
/// the executable's folder first, so a game that ships a wrapper (ENB, DXVK,
/// HelixMod, ReShade) calls that module and hooking System32 would miss every
/// call. Prefer the local file; fall back to the system one when it is absent,
/// unloadable, or is TexMod2 itself (drop-in mode).
pub fn d3d9_module(game_dir: Option<&str>) -> &'static D3d9Resolution {
    static RESOLUTION: OnceLock<D3d9Resolution> = OnceLock::new();
    RESOLUTION.get_or_init(|| {
        let mut notes = Vec::new();
        if let Some(dir) = game_dir {
            let path = format!("{dir}\\d3d9.dll");
            if std::path::Path::new(&path).exists() {
                if let Some(src) = load_source(&path, true) {
                    notes.push(format!("injected: d3d9 source {} (local)", src.path));
                    return D3d9Resolution {
                        source: Some(src),
                        notes,
                    };
                }
                if module_basename_is_ours(&path) {
                    notes.push(
                        "injected: local d3d9.dll is TexMod2 itself; using the system d3d9"
                            .to_string(),
                    );
                } else {
                    notes.push(
                        "injected: local d3d9.dll could not be loaded; using the system d3d9"
                            .to_string(),
                    );
                }
            }
        }
        let source = system_source().cloned();
        match &source {
            Some(s) => notes.push(format!("injected: d3d9 source {} (system)", s.path)),
            None => notes.push("injected: system d3d9.dll could not be loaded".into()),
        }
        D3d9Resolution { source, notes }
    })
}

fn module_basename_is_ours(path: &str) -> bool {
    let own = own_module_base();
    if own == 0 {
        return false;
    }
    let mut buf = [0u8; 260];
    // SAFETY: buf is a valid 260-byte buffer.
    let n = unsafe { GetModuleFileNameA(own as *mut c_void, buf.as_mut_ptr(), 260) };
    if n == 0 {
        return false;
    }
    path_string(&buf[..n as usize]).eq_ignore_ascii_case(path)
}

/// Resolve `export` in a specific `d3d9.dll`.
///
/// # Safety
/// `source.module` must be a module handle returned by the loader.
pub unsafe fn get_proc(source: &D3d9Source, export: &[u8]) -> *mut c_void {
    GetProcAddress(source.module as *mut c_void, export.as_ptr())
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
