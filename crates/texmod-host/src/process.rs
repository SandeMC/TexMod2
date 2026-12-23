//! Find and wait for a game process that TexMod2 did not start itself.
//!
//! Needed for "launch through Steam": Steam creates the game process, so the
//! library's `Child` handle belongs to `steam.exe`, not to the game. We locate
//! the game by image name and wait on its PID instead.

use std::path::Path;
use std::time::{Duration, Instant};

/// Wait until a process whose executable file name is `image` (e.g.
/// `BatmanOrigins.exe`, case-insensitive) exists. Returns its PID.
pub fn wait_for_image(image: &str, timeout: Duration) -> Option<u32> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(pid) = find_image(image) {
            return Some(pid);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Wait for a process with this image name that is not in `exclude` (the PIDs
/// that already existed before the launch), so a game that was already running is
/// never mistaken for the one we just started.
pub fn wait_for_new_image(image: &str, exclude: &[u32], timeout: Duration) -> Option<u32> {
    wait_for_new_image_while(image, exclude, timeout, || true)
}

/// Like [`wait_for_new_image`], but `keep_going` is polled so the caller can
/// abandon the wait (e.g. a newer launch superseded this one).
pub fn wait_for_new_image_while<F>(
    image: &str,
    exclude: &[u32],
    timeout: Duration,
    keep_going: F,
) -> Option<u32>
where
    F: Fn() -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(pid) = find_images(image)
            .into_iter()
            .find(|p| !exclude.contains(p))
        {
            return Some(pid);
        }
        if Instant::now() >= deadline || !keep_going() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Wait for `pid` to exit and return its exit code.
pub fn wait_for_exit(pid: u32) -> Option<u32> {
    imp::wait_for_exit(pid)
}

/// Force-terminate `pid` (used by the GUI's "Force stop" while a game runs).
pub fn terminate(pid: u32) -> bool {
    imp::terminate(pid)
}

/// First running process with this image name.
pub fn find_image(image: &str) -> Option<u32> {
    imp::find_image(image)
}

/// Every running process with this image name.
pub fn find_images(image: &str) -> Vec<u32> {
    imp::find_images(image)
}

/// Every running process whose executable lives under `dir` (used to follow a
/// Steam-launched game when the configured stub is not the renderer).
pub fn find_images_in_dir(dir: &Path) -> Vec<u32> {
    imp::find_images_in_dir(dir)
}

/// Full image path of a running process, when the OS allows querying it.
pub fn image_path(pid: u32) -> Option<String> {
    imp::image_path(pid)
}

/// Wait for a process under `dir` that was not in `exclude`.
pub fn wait_for_new_process_in_dir<F>(
    dir: &Path,
    exclude: &[u32],
    timeout: Duration,
    keep_going: F,
) -> Option<u32>
where
    F: Fn() -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(pid) = find_images_in_dir(dir)
            .into_iter()
            .find(|p| !exclude.contains(p))
        {
            return Some(pid);
        }
        if Instant::now() >= deadline || !keep_going() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    /// `SYNCHRONIZE` to wait; `PROCESS_QUERY_LIMITED_INFORMATION` is what
    /// `GetExitCodeProcess` requires on Vista and later.
    const WAIT_ACCESS: u32 = 0x0010_0000 | 0x0000_1000;
    const QUERY_LIMITED: u32 = 0x0000_1000;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_FAILED: u32 = 0xFFFF_FFFF;

    #[repr(C)]
    struct ProcessEntry32 {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u8; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Process32First(snapshot: *mut c_void, entry: *mut ProcessEntry32) -> i32;
        fn Process32Next(snapshot: *mut c_void, entry: *mut ProcessEntry32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
        fn GetExitCodeProcess(handle: *mut c_void, code: *mut u32) -> i32;
        fn TerminateProcess(handle: *mut c_void, code: u32) -> i32;
        fn QueryFullProcessImageNameW(
            handle: *mut c_void,
            flags: u32,
            name: *mut u16,
            size: *mut u32,
        ) -> i32;
    }

    pub fn find_image(image: &str) -> Option<u32> {
        find_images(image).into_iter().next()
    }

    pub fn find_images(image: &str) -> Vec<u32> {
        let want = image.to_ascii_lowercase();
        let mut found = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap as isize == -1 || snap.is_null() {
                return found;
            }
            let mut entry: ProcessEntry32 = std::mem::zeroed();
            entry.dw_size = std::mem::size_of::<ProcessEntry32>() as u32;
            let mut ok = Process32First(snap, &mut entry);
            while ok != 0 {
                let len = entry
                    .sz_exe_file
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.sz_exe_file.len());
                let name = String::from_utf8_lossy(&entry.sz_exe_file[..len]).to_ascii_lowercase();
                if name == want {
                    found.push(entry.th32_process_id);
                }
                ok = Process32Next(snap, &mut entry);
            }
            CloseHandle(snap);
        }
        found
    }

    pub fn wait_for_exit(pid: u32) -> Option<u32> {
        unsafe {
            let handle = OpenProcess(WAIT_ACCESS, 0, pid);
            if handle.is_null() {
                return None;
            }
            let waited = WaitForSingleObject(handle, INFINITE);
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            if waited == WAIT_FAILED || ok == 0 {
                None
            } else {
                Some(code)
            }
        }
    }

    pub fn terminate(pid: u32) -> bool {
        const PROCESS_TERMINATE: u32 = 0x0001;
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if handle.is_null() {
                return false;
            }
            let ok = TerminateProcess(handle, 1);
            CloseHandle(handle);
            ok != 0
        }
    }

    pub fn find_images_in_dir(dir: &std::path::Path) -> Vec<u32> {
        let want = dir
            .canonicalize()
            .unwrap_or_else(|_| dir.to_path_buf())
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_ascii_lowercase();
        let mut found = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap as isize == -1 || snap.is_null() {
                return found;
            }
            let mut entry: ProcessEntry32 = std::mem::zeroed();
            entry.dw_size = std::mem::size_of::<ProcessEntry32>() as u32;
            let mut ok = Process32First(snap, &mut entry);
            while ok != 0 {
                let pid = entry.th32_process_id;
                if pid != 0 {
                    let h = OpenProcess(QUERY_LIMITED, 0, pid);
                    if !h.is_null() {
                        let mut buf = [0u16; 1024];
                        let mut len = buf.len() as u32;
                        if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 {
                            let path = String::from_utf16_lossy(&buf[..len as usize])
                                .trim_start_matches(r"\\?\")
                                .to_ascii_lowercase();
                            if path.starts_with(&want) {
                                found.push(pid);
                            }
                        }
                        CloseHandle(h);
                    }
                }
                ok = Process32Next(snap, &mut entry);
            }
            CloseHandle(snap);
        }
        found
    }

    pub fn image_path(pid: u32) -> Option<String> {
        unsafe {
            let h = OpenProcess(QUERY_LIMITED, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(h);
            (ok != 0).then(|| {
                String::from_utf16_lossy(&buf[..len as usize])
                    .trim_start_matches(r"\\?\")
                    .to_string()
            })
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    const SIGKILL: i32 = 9;

    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }

    fn proc_dir(pid: u32) -> PathBuf {
        PathBuf::from("/proc").join(pid.to_string())
    }

    fn all_pids() -> Vec<u32> {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut pids: Vec<u32> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse().ok()))
            .collect();
        pids.sort_unstable();
        pids
    }

    fn cmdline_args(dir: &Path) -> Vec<String> {
        let Ok(bytes) = std::fs::read(dir.join("cmdline")) else {
            return Vec::new();
        };
        bytes
            .split(|&b| b == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect()
    }

    fn basename(image: &str) -> &str {
        crate::winepath::windows_basename(image).unwrap_or("")
    }

    fn matches_image(dir: &Path, want: &str) -> bool {
        if let Ok(comm) = std::fs::read_to_string(dir.join("comm")) {
            if comm.trim().eq_ignore_ascii_case(want) {
                return true;
            }
        }
        if let Ok(exe) = std::fs::read_link(dir.join("exe")) {
            if exe
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(want))
            {
                return true;
            }
        }
        cmdline_args(dir).iter().any(|arg| {
            let name = basename(arg);
            !name.is_empty() && name.eq_ignore_ascii_case(want)
        })
    }

    pub fn find_image(image: &str) -> Option<u32> {
        find_images(image).into_iter().next()
    }

    pub fn find_images(image: &str) -> Vec<u32> {
        let want = basename(image).to_ascii_lowercase();
        if want.is_empty() {
            return Vec::new();
        }
        all_pids()
            .into_iter()
            .filter(|pid| matches_image(&proc_dir(*pid), &want))
            .collect()
    }

    fn is_wine_loader(path: &str) -> bool {
        let name = Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        name.starts_with("wine")
    }

    /// Linux path of the executable behind `pid`. For a Proton/Wine process the
    /// `/proc/<pid>/exe` link often names the Wine loader, so the first `.exe`
    /// argument of the command line wins when it can be mapped to Linux.
    pub fn image_path(pid: u32) -> Option<String> {
        let dir = proc_dir(pid);
        for arg in cmdline_args(&dir) {
            let raw = arg.trim().trim_matches('"');
            if !raw.to_ascii_lowercase().ends_with(".exe") {
                continue;
            }
            if raw.starts_with('/') {
                return Some(raw.to_string());
            }
            if raw.as_bytes().get(1) == Some(&b':') {
                let drive_c = crate::winepath::find_drive_c(pid, raw);
                if let Some(path) = crate::winepath::wine_to_linux_with(raw, drive_c.as_deref()) {
                    return Some(path.to_string_lossy().into_owned());
                }
            }
        }
        let target = std::fs::read_link(dir.join("exe")).ok()?;
        let text = target.to_string_lossy().into_owned();
        let text = text.strip_suffix(" (deleted)").unwrap_or(&text);
        if is_wine_loader(text) {
            None
        } else {
            Some(text.to_string())
        }
    }

    pub fn find_images_in_dir(dir: &Path) -> Vec<u32> {
        let want = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        all_pids()
            .into_iter()
            .filter(|pid| {
                let Some(path) = image_path(*pid) else {
                    return false;
                };
                let path = PathBuf::from(path);
                let path = path.canonicalize().unwrap_or(path);
                path.starts_with(&want)
            })
            .collect()
    }

    fn is_zombie(dir: &Path) -> bool {
        let Ok(stat) = std::fs::read_to_string(dir.join("stat")) else {
            return false;
        };
        let Some(close) = stat.rfind(')') else {
            return false;
        };
        stat[close + 1..]
            .trim_start()
            .chars()
            .next()
            .is_some_and(|state| state == 'Z' || state == 'X')
    }

    pub fn wait_for_exit(pid: u32) -> Option<u32> {
        let dir = proc_dir(pid);
        if !dir.exists() {
            return None;
        }
        while dir.exists() {
            if is_zombie(&dir) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Some(0)
    }

    pub fn terminate(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        unsafe { kill(pid as i32, SIGKILL) == 0 }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_its_own_process_by_image_name() {
        let own = std::env::current_exe().expect("current exe");
        let name = own.file_name().unwrap().to_string_lossy().to_string();
        let pid = super::find_image(&name).expect("own process in the snapshot");
        assert_eq!(pid, std::process::id());
        assert!(super::find_image("definitely-not-a-real-process.exe").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn finds_processes_in_this_executables_folder() {
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap();
        let pids = super::find_images_in_dir(dir);
        assert!(pids.contains(&std::process::id()), "{pids:?}");
    }

    #[cfg(windows)]
    #[test]
    fn waits_for_a_process_exit_code() {
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit", "7"])
            .spawn()
            .expect("spawn cmd");
        let code = super::wait_for_exit(child.id());
        let _ = child.wait();
        assert_eq!(code, Some(7));
    }

    #[cfg(not(windows))]
    #[test]
    fn finds_processes_in_this_executables_folder() {
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap();
        let pids = super::find_images_in_dir(dir);
        assert!(pids.contains(&std::process::id()), "{pids:?}");
        let own_path = super::image_path(std::process::id()).expect("own image path");
        let own = std::fs::canonicalize(&own_path).unwrap_or_else(|_| own_path.into());
        let expected = std::fs::canonicalize(&exe).unwrap_or(exe);
        assert_eq!(own, expected);
    }

    #[cfg(not(windows))]
    #[test]
    fn terminates_a_process() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        assert!(super::terminate(child.id()));
        let _ = child.wait();
    }

    #[cfg(not(windows))]
    #[test]
    fn waits_for_a_process_to_exit() {
        let mut child = std::process::Command::new("sleep")
            .arg("0.2")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        let code = super::wait_for_exit(pid);
        let _ = child.wait();
        assert_eq!(code, Some(0));
    }
}
