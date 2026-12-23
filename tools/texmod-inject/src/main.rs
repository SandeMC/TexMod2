//! Injection helper for TexMod2 (built for both x86 and x64).
//!
//! A process can only `CreateRemoteThread(LoadLibraryW)` a DLL of its own
//! bitness, so the helper is built for each supported game architecture and the
//! host launches the matching one:
//!
//! ```text
//! texmod-inject --exe <game.exe> --dll <texmod_dx9.dll> [-- <game args...>]
//! ```
//!
//! It starts the game suspended, lets the game's own main thread initialise its
//! loader and ASI plugins, then injects the DLL and runs its exported
//! `TexMod2InstallInjected` so the system `d3d9.dll` detour is in place before
//! the first frame. It prints `pid=<n>`, waits for the game to exit (exiting
//! with the game's exit code) and writes nothing into the game folder.

#![allow(
    non_snake_case,
    non_camel_case_types,
    clippy::upper_case_acronyms,
    clippy::manual_c_str_literals
)]

use std::ffi::c_void;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

type Handle = *mut c_void;
type HMODULE = *mut c_void;
type FARPROC = *mut c_void;

const CREATE_SUSPENDED: u32 = 0x0000_0004;
const MEM_COMMIT: u32 = 0x0000_1000;
const MEM_RESERVE: u32 = 0x0000_2000;
const PAGE_READWRITE: u32 = 0x04;
const INFINITE: u32 = 0xFFFF_FFFF;
const WAIT_TIMEOUT: u32 = 0x0000_0102;

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: u32,
    dw_y: u32,
    dw_x_size: u32,
    dw_y_size: u32,
    dw_x_chars: u32,
    dw_y_chars: u32,
    dw_fill_attribute: u32,
    dw_flags: u32,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: Handle,
    h_std_output: Handle,
    h_std_error: Handle,
}

#[repr(C)]
struct ProcessInformation {
    h_process: Handle,
    h_thread: Handle,
    dw_process_id: u32,
    dw_thread_id: u32,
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
    h_module: HMODULE,
    sz_module: [u16; 256],
    sz_exe_path: [u16; 260],
}

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

extern "system" {
    fn CreateProcessW(
        app_name: *const u16,
        command_line: *mut u16,
        process_attrs: *mut c_void,
        thread_attrs: *mut c_void,
        inherit: i32,
        creation_flags: u32,
        environment: *mut c_void,
        current_dir: *const u16,
        startup_info: *mut StartupInfoW,
        process_information: *mut ProcessInformation,
    ) -> i32;
    fn VirtualAllocEx(
        h: Handle,
        addr: *mut c_void,
        size: usize,
        alloc_type: u32,
        protect: u32,
    ) -> *mut c_void;
    fn WriteProcessMemory(
        h: Handle,
        base: *mut c_void,
        buf: *const c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
    fn ReadProcessMemory(
        h: Handle,
        base: *const c_void,
        buf: *mut c_void,
        size: usize,
        read: *mut usize,
    ) -> i32;
    fn GetModuleHandleW(name: *const u16) -> HMODULE;
    fn GetProcAddress(module: HMODULE, name: *const u8) -> FARPROC;
    fn CreateRemoteThread(
        h: Handle,
        attrs: *mut c_void,
        stack: usize,
        start: FARPROC,
        param: *mut c_void,
        flags: u32,
        thread_id: *mut u32,
    ) -> Handle;
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
    fn ResumeThread(h: Handle) -> u32;
    fn TerminateProcess(h: Handle, code: u32) -> i32;
    fn GetExitCodeThread(h: Handle, code: *mut u32) -> i32;
    fn GetExitCodeProcess(h: Handle, code: *mut u32) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> Handle;
    fn Process32FirstW(snap: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snap: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn Module32FirstW(snap: Handle, entry: *mut ModuleEntry32W) -> i32;
    fn Module32NextW(snap: Handle, entry: *mut ModuleEntry32W) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn wide_path(p: &std::path::Path) -> Vec<u16> {
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Quote one command-line argument using the MSVCRT rules.
fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => {
                backslashes += 1;
                out.push('\\');
            }
            '"' => {
                // Escape the backslashes and the quote itself.
                for _ in 0..backslashes {
                    out.push('\\');
                }
                out.push('\\');
                out.push('"');
                backslashes = 0;
            }
            _ => {
                backslashes = 0;
                out.push(c);
            }
        }
    }
    // Trailing backslashes before the closing quote must be doubled.
    for _ in 0..backslashes {
        out.push('\\');
    }
    out.push('"');
    out
}

struct Args {
    exe: PathBuf,
    launcher: Option<PathBuf>,
    dll: PathBuf,
    game_args: Vec<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut exe = None;
    let mut launcher = None;
    let mut dll = None;
    let mut game_args = Vec::new();
    let mut it = std::env::args().skip(1);
    let mut after_sep = false;
    while let Some(a) = it.next() {
        if after_sep {
            game_args.push(a);
            continue;
        }
        match a.as_str() {
            "--exe" => exe = it.next().map(PathBuf::from),
            "--launcher" => launcher = it.next().map(PathBuf::from),
            "--dll" => dll = it.next().map(PathBuf::from),
            "--" => after_sep = true,
            other => return Err(format!("unexpected argument '{other}'")),
        }
    }
    let exe = exe.ok_or("missing --exe <game.exe>")?;
    let dll = dll.ok_or("missing --dll <texmod_dx9.dll>")?;
    Ok(Args {
        exe,
        launcher,
        dll,
        game_args,
    })
}

fn fail(msg: &str) -> ! {
    println!("error={msg}");
    let _ = std::io::stdout().flush();
    std::process::exit(2);
}

/// Absolute path in the plain (non-verbatim) form.
///
/// The executable path becomes the game's `lpApplicationName`, `argv[0]` and
/// working directory. A `\\?\D:\...` verbatim path makes games that derive
/// their install directory from it (NFSU2, GTA SA) crash during startup, so
/// never hand one to `CreateProcessW` even when the caller passed one.
fn plain_path(path: PathBuf) -> PathBuf {
    let abs = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    };
    let wide: Vec<u16> = abs.as_os_str().encode_wide().collect();
    const PREFIX: [u16; 4] = [92, 92, 63, 92]; // \\?\
    const UNC: [u16; 4] = [85, 78, 67, 92]; // UNC\
    if wide.len() > PREFIX.len() && wide[..4] == PREFIX {
        let rest = &wide[4..];
        if rest.len() > UNC.len() && rest[..4] == UNC {
            let mut out = vec![92u16, 92u16];
            out.extend_from_slice(&rest[4..]);
            return PathBuf::from(std::ffi::OsString::from_wide(&out));
        }
        return PathBuf::from(std::ffi::OsString::from_wide(rest));
    }
    abs
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => fail(&e),
    };
    let args = Args {
        exe: plain_path(args.exe),
        launcher: args.launcher.map(plain_path),
        dll: plain_path(args.dll),
        game_args: args.game_args,
    };
    if !args.exe.exists() {
        fail(&format!(
            "game executable not found: {}",
            args.exe.display()
        ));
    }
    if !args.dll.exists() {
        fail(&format!("proxy DLL not found: {}", args.dll.display()));
    }

    let exe_w = wide_path(&args.exe);
    let dir = args
        .exe
        .parent()
        .map(wide_path)
        .unwrap_or_else(|| wide("."));
    let dll_w = wide_path(&args.dll);

    if let Some(launcher) = &args.launcher {
        run_launcher(&args, launcher, &dll_w);
        return;
    }

    // Build the child command line: "<exe>" <quoted args>.
    let mut cmdline = quote_arg(&args.exe.to_string_lossy());
    for a in &args.game_args {
        cmdline.push(' ');
        cmdline.push_str(&quote_arg(a));
    }
    let mut cmdline_w: Vec<u16> = cmdline.encode_utf16().chain(std::iter::once(0)).collect();

    // 1. Start the game suspended and inject while it has not executed a single
    // instruction. This is what makes the delivery deterministic: the proxy's
    // `TexMod2InstallInjected` has run before the game's first frame, so no
    // `Direct3DCreate9` call can slip past the hook (a game that creates its
    // device in the first few hundred milliseconds would otherwise miss it).
    let mut si: StartupInfoW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<StartupInfoW>() as u32;
    let mut pi: ProcessInformation = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        CreateProcessW(
            exe_w.as_ptr(),
            cmdline_w.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
            CREATE_SUSPENDED,
            std::ptr::null_mut(),
            dir.as_ptr(),
            &mut si,
            &mut pi,
        )
    };
    if ok == 0 {
        fail(&format!(
            "CreateProcess failed for {} (error {})",
            args.exe.display(),
            std::io::Error::last_os_error()
        ));
    }

    let pid = pi.dw_process_id;
    match unsafe { inject(pi.h_process, pid, &dll_w, &args.dll) } {
        Ok(()) => {
            println!("pid={pid}");
            let _ = std::io::stdout().flush();
        }
        Err(e) => {
            // The game has not run yet, so stopping it is invisible and leaves no
            // half-started game behind for the host's fallback.
            unsafe {
                TerminateProcess(pi.h_process, 1);
                WaitForSingleObject(pi.h_process, 5000);
                CloseHandle(pi.h_thread);
                CloseHandle(pi.h_process);
            }
            fail(&e);
        }
    }

    // 2. Resume and wait for the game to exit, reporting its exit code.
    unsafe {
        ResumeThread(pi.h_thread);
        CloseHandle(pi.h_thread);
        WaitForSingleObject(pi.h_process, INFINITE);
        let mut code: u32 = 0;
        GetExitCodeProcess(pi.h_process, &mut code);
        CloseHandle(pi.h_process);
        std::process::exit(code as i32);
    }
}

fn target_pids(image: &str) -> Vec<u32> {
    let want = image.to_ascii_lowercase();
    let mut found = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(0x0000_0002, 0);
        if snap as isize == -1 || snap.is_null() {
            return found;
        }
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            let len = entry
                .sz_exe_file
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.sz_exe_file.len());
            let name = String::from_utf16_lossy(&entry.sz_exe_file[..len]).to_ascii_lowercase();
            if name == want {
                found.push(entry.th32_process_id);
            }
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
    }
    found
}

fn run_launcher(args: &Args, launcher: &std::path::Path, dll_w: &[u16]) {
    let Some(target_name) = args.exe.file_name().map(|n| n.to_string_lossy().to_string()) else {
        fail("target exe has no file name");
    };
    let before = target_pids(&target_name);
    let launcher_w = wide_path(launcher);
    let dir = launcher.parent().map(wide_path).unwrap_or_else(|| wide("."));
    let mut cmdline = quote_arg(&launcher.to_string_lossy());
    for a in &args.game_args {
        cmdline.push(' ');
        cmdline.push_str(&quote_arg(a));
    }
    let mut cmdline_w: Vec<u16> = cmdline.encode_utf16().chain(std::iter::once(0)).collect();
    let mut si: StartupInfoW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<StartupInfoW>() as u32;
    let mut pi: ProcessInformation = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        CreateProcessW(
            launcher_w.as_ptr(),
            cmdline_w.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
            0,
            std::ptr::null_mut(),
            dir.as_ptr(),
            &mut si,
            &mut pi,
        )
    };
    if ok == 0 {
        fail(&format!(
            "CreateProcess failed for launcher {} (error {})",
            launcher.display(),
            std::io::Error::last_os_error()
        ));
    }
    unsafe {
        CloseHandle(pi.h_thread);
        CloseHandle(pi.h_process);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        if let Some(pid) = target_pids(&target_name)
            .into_iter()
            .find(|p| !before.contains(p))
        {
            let process = unsafe { OpenProcess(0x001F_0FFF, 0, pid) };
            if !process.is_null() {
                if let Err(e) = unsafe { inject(process, pid, dll_w, &args.dll) } {
                    unsafe { CloseHandle(process) };
                    fail(&e);
                }
                println!("pid={pid}");
                let _ = std::io::stdout().flush();
                unsafe {
                    WaitForSingleObject(process, INFINITE);
                    let mut code: u32 = 0;
                    GetExitCodeProcess(process, &mut code);
                    CloseHandle(process);
                    std::process::exit(code as i32);
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            fail(&format!(
                "launcher started but {target_name} was not found within 120s"
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// Inject `dll` into the target and force its deterministic init. Fail-open:
/// returns `Err` so the host can fall back to the drop-in proxy.
unsafe fn inject(
    process: Handle,
    pid: u32,
    dll_w: &[u16],
    dll_path: &std::path::Path,
) -> Result<(), String> {
    let kernel32 = GetModuleHandleW(wide("kernel32.dll").as_ptr());
    if kernel32.is_null() {
        return Err("kernel32 not found".into());
    }
    let load_library = GetProcAddress(kernel32, b"LoadLibraryW\0".as_ptr());
    if load_library.is_null() {
        return Err("LoadLibraryW not found".into());
    }

    // Write the DLL path into the target.
    let bytes = std::mem::size_of_val(dll_w);
    let remote = VirtualAllocEx(
        process,
        std::ptr::null_mut(),
        bytes,
        MEM_COMMIT | MEM_RESERVE,
        PAGE_READWRITE,
    );
    if remote.is_null() {
        return Err("VirtualAllocEx failed".into());
    }
    let mut written = 0usize;
    if WriteProcessMemory(
        process,
        remote,
        dll_w.as_ptr() as *const c_void,
        bytes,
        &mut written,
    ) == 0
        || written != bytes
    {
        return Err("WriteProcessMemory failed".into());
    }

    // CreateRemoteThread(LoadLibraryW(path)).
    let th = CreateRemoteThread(
        process,
        std::ptr::null_mut(),
        0,
        load_library,
        remote,
        0,
        std::ptr::null_mut(),
    );
    if th.is_null() {
        return Err("CreateRemoteThread(LoadLibraryW) failed".into());
    }
    let wait = WaitForSingleObject(th, 20_000);
    let mut exit_code: u32 = 0;
    GetExitCodeThread(th, &mut exit_code);
    CloseHandle(th);
    if wait == WAIT_TIMEOUT {
        return Err("LoadLibrary timed out in the target".into());
    }

    // The remote HMODULE is pointer-sized, so `GetExitCodeThread`'s 32-bit exit
    // code can carry it on x86 but not on x64. Prefer the exact x86 value; on x64
    // (and as a fallback) find the module by name and validate that the address
    // really is our PE image before calling into it.
    let mut module = if cfg!(target_pointer_width = "32") && exit_code != 0 {
        Some(exit_code as usize)
    } else {
        None
    };
    if module.is_none() {
        for _ in 0..40 {
            module = remote_module_base(pid, dll_path);
            if module.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    let module = module
        .or_else(|| (exit_code != 0).then_some(exit_code as usize))
        .ok_or_else(|| {
            format!(
                "LoadLibrary failed in target pid {pid} (remote thread exit 0x{exit_code:08X}, \
                 dll {}). The game may block DLL injection (anti-tamper/DRM); ASI or the \
                 drop-in proxy can still work",
                dll_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| dll_path.display().to_string())
            )
        })?;
    if module == 0 {
        return Err(format!(
            "LoadLibrary returned a null module in target pid {pid}"
        ));
    }
    if !remote_is_image(process, module) {
        return Err(format!(
            "the module base 0x{module:X} in target pid {pid} is not a loaded PE image"
        ));
    }

    // Force the injected detour now, before the game runs its first frame.
    // Resolve the export in the *loaded* image (the file on disk may not be the
    // image the loader mapped, e.g. after an in-place rebuild) and fall back to
    // the file's export table only when the remote lookup is unavailable.
    let init_rva = remote_export_rva(process, module, b"TexMod2InstallInjected")
        .or_else(|| export_rva(dll_path, "TexMod2InstallInjected"));
    match init_rva {
        Some(rva) => {
            let remote_init = (module + rva) as FARPROC;
            let th2 = CreateRemoteThread(
                process,
                std::ptr::null_mut(),
                0,
                remote_init,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
            );
            if th2.is_null() {
                return Err("CreateRemoteThread(TexMod2InstallInjected) failed".into());
            }
            WaitForSingleObject(th2, 20_000);
            CloseHandle(th2);
        }
        None => {
            return Err(format!(
                "TexMod2InstallInjected export not found in target pid {pid}"
            ))
        }
    }

    Ok(())
}

/// Base address of the module whose file name matches `dll_path` in `pid`.
unsafe fn remote_module_base(pid: u32, dll_path: &std::path::Path) -> Option<usize> {
    const TH32CS_SNAPMODULE: u32 = 0x0000_0008;
    let want = dll_path.file_name()?.to_string_lossy().to_ascii_lowercase();
    let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid);
    if snap as isize == -1 || snap.is_null() {
        return None;
    }
    let mut entry: ModuleEntry32W = std::mem::zeroed();
    entry.dw_size = std::mem::size_of::<ModuleEntry32W>() as u32;
    let mut ok = Module32FirstW(snap, &mut entry) != 0;
    let mut base = None;
    while ok {
        let len = entry
            .sz_module
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.sz_module.len());
        let name = String::from_utf16_lossy(&entry.sz_module[..len]).to_ascii_lowercase();
        if name == want {
            base = Some(entry.mod_base_addr as usize);
            break;
        }
        entry.dw_size = std::mem::size_of::<ModuleEntry32W>() as u32;
        ok = Module32NextW(snap, &mut entry) != 0;
    }
    CloseHandle(snap);
    base
}

/// Read `size` bytes from the target; `None` when the range is not readable.
unsafe fn read_remote(process: Handle, addr: usize, size: usize) -> Option<Vec<u8>> {
    if addr == 0 || size == 0 || size > 0x1000 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let mut got = 0usize;
    if ReadProcessMemory(
        process,
        addr as *const c_void,
        buf.as_mut_ptr() as *mut c_void,
        size,
        &mut got,
    ) == 0
        || got != size
    {
        return None;
    }
    Some(buf)
}

/// True when `base` in the target starts with an `MZ`/`PE\0\0` image header.
unsafe fn remote_is_image(process: Handle, base: usize) -> bool {
    let Some(dos) = read_remote(process, base, 0x40) else {
        return false;
    };
    if &dos[0..2] != b"MZ" {
        return false;
    }
    let Some(e) = u32_at(&dos, 0x3C) else {
        return false;
    };
    let e = e as usize;
    if e == 0 || e > 0x1000 {
        return false;
    }
    matches!(read_remote(process, base + e, 4), Some(sig) if &sig == b"PE\0\0")
}

/// RVA of `name` in the export table of the image loaded at `base` in the target.
///
/// Resolving against the *loaded* image (rather than the file on disk) keeps the
/// second remote thread's entry point exact even when the file was rebuilt after
/// the loader mapped it.
unsafe fn remote_export_rva(process: Handle, base: usize, name: &[u8]) -> Option<usize> {
    let dos = read_remote(process, base, 0x40)?;
    if &dos[0..2] != b"MZ" {
        return None;
    }
    let e = u32_at(&dos, 0x3C)? as usize;
    if e == 0 || e > 0x1000 {
        return None;
    }
    let pe = read_remote(process, base + e, 0x18)?;
    if &pe[0..4] != b"PE\0\0" {
        return None;
    }
    let opt_size = u16_at(&pe, 0x14)? as usize;
    let opt = read_remote(process, base + e + 0x18, opt_size.min(0x200))?;
    let dd = match u16_at(&opt, 0)? {
        0x20B => 112usize,
        0x10B => 96usize,
        _ => return None,
    };
    let exp_rva = u32_at(&opt, dd)? as usize;
    if exp_rva == 0 {
        return None;
    }
    let exp = read_remote(process, base + exp_rva, 40)?;
    let num_names = u32_at(&exp, 24)? as usize;
    let funcs = u32_at(&exp, 28)? as usize;
    let names = u32_at(&exp, 32)? as usize;
    let ords = u32_at(&exp, 36)? as usize;
    if num_names == 0 || num_names > 0x1_0000 {
        return None;
    }
    for i in 0..num_names {
        let name_rva = u32_at(&read_remote(process, base + names + i * 4, 4)?, 0)? as usize;
        let raw = read_remote(process, base + name_rva, 64)?;
        let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        if &raw[..end] == name {
            let ord = u16_at(&read_remote(process, base + ords + i * 2, 2)?, 0)? as usize;
            let frva = u32_at(&read_remote(process, base + funcs + ord * 4, 4)?, 0)? as usize;
            return Some(frva);
        }
    }
    None
}

// --- minimal PE export lookup ---------------------------------------------

fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(off)?, *b.get(off + 1)?]))
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *b.get(off)?,
        *b.get(off + 1)?,
        *b.get(off + 2)?,
        *b.get(off + 3)?,
    ]))
}

/// RVA of the named export in the PE file at `path`.
fn export_rva(path: &std::path::Path, name: &str) -> Option<usize> {
    let b = std::fs::read(path).ok()?;
    if b.len() < 0x40 || &b[0..2] != b"MZ" {
        return None;
    }
    let e = u32_at(&b, 0x3C)? as usize;
    if b.get(e..e + 4)? != b"PE\0\0" {
        return None;
    }
    let coff = e + 4;
    let nsec = u16_at(&b, coff + 2)? as usize;
    let opt_size = u16_at(&b, coff + 16)? as usize;
    let opt = coff + 20;
    let magic = u16_at(&b, opt)?;
    let dd = match magic {
        0x20B => opt + 112,
        0x10B => opt + 96,
        _ => return None,
    };
    let exp_rva = u32_at(&b, dd)?;
    if exp_rva == 0 {
        return None;
    }
    let sections: Vec<(u32, u32, u32, u32)> = (0..nsec)
        .filter_map(|i| {
            let s = opt + opt_size + i * 40;
            Some((
                u32_at(&b, s + 12)?,
                u32_at(&b, s + 8)?,
                u32_at(&b, s + 20)?,
                u32_at(&b, s + 16)?,
            ))
        })
        .collect();
    let rva_to_off = |rva: u32| -> Option<usize> {
        for &(va, vsize, raw, raw_size) in &sections {
            let span = vsize.max(raw_size);
            if rva >= va && rva < va.saturating_add(span) {
                let delta = rva - va;
                if delta >= raw_size {
                    return None;
                }
                return Some(raw.saturating_add(delta) as usize);
            }
        }
        None
    };
    let exp = rva_to_off(exp_rva)?;
    let num_names = u32_at(&b, exp + 24)?;
    let funcs = u32_at(&b, exp + 28)?;
    let names = u32_at(&b, exp + 32)?;
    let ords = u32_at(&b, exp + 36)?;
    let names_off = rva_to_off(names)?;
    let ords_off = rva_to_off(ords)?;
    let funcs_off = rva_to_off(funcs)?;
    for i in 0..num_names.min(65536) as usize {
        let name_rva = u32_at(&b, names_off + i * 4)?;
        let off = rva_to_off(name_rva)?;
        let end = b[off..].iter().position(|&c| c == 0)? + off;
        if &b[off..end] == name.as_bytes() {
            let ord = u16_at(&b, ords_off + i * 2)? as usize;
            return u32_at(&b, funcs_off + ord * 4).map(|v| v as usize);
        }
    }
    None
}
