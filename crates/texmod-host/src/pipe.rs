//! Windows named-pipe transport for the backend session.
//!
//! Small private `kernel32` FFI (no `windows` crate). The GUI/host creates a
//! listener; each injected `d3d9.dll` connects as a client and exchanges
//! length-prefixed frames (see `texmod_core::transport`).

#![cfg(windows)]

use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::ptr::null_mut;

type Handle = *mut c_void;

const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
const PIPE_WAIT: u32 = 0x0000_0000;
const PIPE_UNLIMITED_INSTANCES: u32 = 255;
const ERROR_PIPE_CONNECTED: u32 = 535;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const OPEN_EXISTING: u32 = 3;
const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;

extern "system" {
    fn CreateNamedPipeW(
        name: *const u16,
        open_mode: u32,
        pipe_mode: u32,
        max_instances: u32,
        out_buffer: u32,
        in_buffer: u32,
        timeout: u32,
        security: *mut c_void,
    ) -> Handle;
    fn ConnectNamedPipe(h: Handle, overlapped: *mut c_void) -> i32;
    fn DisconnectNamedPipe(h: Handle) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn ReadFile(h: Handle, buf: *mut u8, n: u32, read: *mut u32, ov: *mut c_void) -> i32;
    fn WriteFile(h: Handle, buf: *const u8, n: u32, written: *mut u32, ov: *mut c_void) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: *mut c_void,
    ) -> Handle;
    fn GetLastError() -> u32;
    fn GetCurrentProcess() -> Handle;
    fn DuplicateHandle(
        source_process: Handle,
        source: Handle,
        target_process: Handle,
        target: *mut Handle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    fn PeekNamedPipe(
        h: Handle,
        buf: *mut u8,
        buf_len: u32,
        read: *mut u32,
        avail: *mut u32,
        left: *mut u32,
    ) -> i32;
}

fn invalid_handle() -> Handle {
    -1isize as Handle
}

fn last_error() -> io::Error {
    io::Error::from_raw_os_error(unsafe { GetLastError() } as i32)
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A duplex byte stream backed by a connected named-pipe handle.
pub struct PipeStream {
    handle: Handle,
}

unsafe impl Send for PipeStream {}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut n: u32 = 0;
        let ok = unsafe {
            ReadFile(
                self.handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut n,
                null_mut(),
            )
        };
        if ok == 0 {
            // A closed pipe surfaces as an error; treat broken pipe as EOF so
            // callers see a clean disconnect.
            let e = last_error();
            if e.raw_os_error() == Some(109) {
                // ERROR_BROKEN_PIPE
                return Ok(0);
            }
            return Err(e);
        }
        Ok(n as usize)
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut n: u32 = 0;
        let ok = unsafe {
            WriteFile(
                self.handle,
                buf.as_ptr(),
                buf.len() as u32,
                &mut n,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(n as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for PipeStream {
    fn drop(&mut self) {
        unsafe {
            DisconnectNamedPipe(self.handle);
            CloseHandle(self.handle);
        }
    }
}

impl PipeStream {
    /// Duplicate the underlying handle so one thread can read while another
    /// writes (a named pipe is full-duplex at the OS level).
    #[allow(dead_code)]
    pub fn try_clone(&self) -> io::Result<PipeStream> {
        let mut new: Handle = std::ptr::null_mut();
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                self.handle,
                GetCurrentProcess(),
                &mut new,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 || new.is_null() {
            return Err(last_error());
        }
        Ok(PipeStream { handle: new })
    }

    /// Number of bytes currently readable without blocking.
    pub fn bytes_available(&self) -> io::Result<u32> {
        let mut avail: u32 = 0;
        let ok = unsafe {
            PeekNamedPipe(
                self.handle,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut avail,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(avail)
    }
}

/// A named-pipe listener producing connected [`PipeStream`]s.
pub struct PipeListener {
    name: Vec<u16>,
}

impl PipeListener {
    /// Bind a listener to `\\.\pipe\<name>`.
    pub fn bind(name: &str) -> io::Result<Self> {
        Ok(Self {
            name: to_wide(&format!("\\\\.\\pipe\\{name}")),
        })
    }

    /// Block until a client connects, returning a duplex stream for it.
    pub fn accept(&self) -> io::Result<PipeStream> {
        let handle = unsafe {
            CreateNamedPipeW(
                self.name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                1 << 16,
                1 << 16,
                0,
                null_mut(),
            )
        };
        if handle == invalid_handle() || handle.is_null() {
            return Err(last_error());
        }
        let ok = unsafe { ConnectNamedPipe(handle, null_mut()) };
        if ok == 0 {
            let e = last_error();
            if e.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                unsafe { CloseHandle(handle) };
                return Err(e);
            }
        }
        Ok(PipeStream { handle })
    }
}

/// Connect to a server pipe as a client (used by the injected backend).
pub fn connect_client(name: &str) -> io::Result<PipeStream> {
    let wide = to_wide(&format!("\\\\.\\pipe\\{name}"));
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null_mut(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == invalid_handle() || handle.is_null() {
        return Err(last_error());
    }
    Ok(PipeStream { handle })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Connection;
    use std::thread;
    use texmod_core::protocol::{ClientMessage, PROTOCOL_VERSION};

    #[test]
    fn round_trip_over_pipe() {
        let name = format!("texmod2-test-{}", std::process::id());
        let listener = PipeListener::bind(&name).unwrap();

        let client = thread::spawn({
            let name = name.clone();
            move || {
                let mut s = connect_client(&name).unwrap();
                std::io::Write::write_all(
                    &mut s,
                    &texmod_core::protocol::encode(&ClientMessage::Hello {
                        protocol: PROTOCOL_VERSION,
                        pid: 1,
                        exe: "g.exe".into(),
                        x86: true,
                        exe_path: String::new(),
                        token: String::new(),
                    }),
                )
                .unwrap();
                // Read the Welcome frame back.
                use std::io::Read;
                let mut len = [0u8; 4];
                s.read_exact(&mut len).unwrap();
                let n = u32::from_le_bytes(len) as usize;
                let mut body = vec![0u8; n];
                s.read_exact(&mut body).unwrap();
            }
        });

        let stream = listener.accept().unwrap();
        let mut conn = Connection::handshake(stream).unwrap().unwrap();
        assert_eq!(conn.pid, 1);
        assert!(conn.x86);
        let _ = conn.send(&texmod_core::protocol::ServerMessage::Bye);
        client.join().unwrap();
    }
}
