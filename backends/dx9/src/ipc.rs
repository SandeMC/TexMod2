//! Backend-side IPC client: connects to the host (loopback TCP via
//! `TEXMOD2_HOST` or the game folder's `texmod2-ipc.json`, then the Windows
//! named pipe), announces itself, applies server messages, and relays in-game
//! events (e.g. the selection) back to the host. Runs on a background thread and
//! is started lazily once the proxy is loaded by a game.
//!
//! A single thread owns the pipe handle and multiplexes: it drains queued
//! outbound messages, then peeks for inbound frames (writing on a *duplicated*
//! pipe handle blocks, so one handle is used for both directions).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;

use texmod_core::protocol::{ClientMessage, ServerMessage, PROTOCOL_VERSION};
use texmod_core::transport::{read_frame, write_frame};
use texmod_host::net::Stream;

use crate::proxy;

static STARTED: OnceLock<()> = OnceLock::new();
/// Whether a host is currently connected (portable mode waits briefly for one).
static CONNECTED: AtomicBool = AtomicBool::new(false);
static OUT: OnceLock<Mutex<Option<mpsc::Sender<ClientMessage>>>> = OnceLock::new();

/// Whether the desktop host is connected right now.
pub fn connected() -> bool {
    CONNECTED.load(Ordering::Acquire)
}

fn out_slot() -> &'static Mutex<Option<mpsc::Sender<ClientMessage>>> {
    OUT.get_or_init(|| Mutex::new(None))
}

/// Queue a message to the host (no-op when not connected).
pub fn send(msg: ClientMessage) {
    if let Ok(g) = out_slot().lock() {
        if let Some(tx) = g.as_ref() {
            let _ = tx.send(msg);
        }
    }
}

/// Start the IPC thread once (idempotent, non-blocking).
pub fn ensure_started() {
    STARTED.get_or_init(|| {
        std::thread::spawn(run);
    });
}

fn exe_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "<unknown>".into())
}

fn set_sender(tx: Option<mpsc::Sender<ClientMessage>>) {
    *out_slot().lock().unwrap_or_else(|e| e.into_inner()) = tx;
}

fn game_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(std::path::Path::to_path_buf)
}

/// Resolve the current host endpoint. Re-read on every reconnect so a restart
/// of the host on a new port is picked up.
fn connect_host() -> Option<(Stream, String)> {
    if let Ok(host) = std::env::var("TEXMOD2_HOST") {
        let host = host.trim();
        if !host.is_empty() {
            let token = std::env::var("TEXMOD2_TOKEN").unwrap_or_default();
            match Stream::connect_tcp(host) {
                Ok(stream) => return Some((stream, token)),
                Err(e) => proxy::log_event(&format!("ipc: TEXMOD2_HOST {host} failed: {e}")),
            }
        }
    }
    if let Some(dir) = game_dir() {
        match texmod_host::ipc::read_discovery(&dir) {
            Ok(Some(discovery)) => match Stream::connect_tcp(("127.0.0.1", discovery.port)) {
                Ok(stream) => return Some((stream, discovery.token)),
                Err(e) => proxy::log_event(&format!(
                    "ipc: discovery port {} failed: {e}",
                    discovery.port
                )),
            },
            Ok(None) => {}
            Err(e) => proxy::log_event(&format!("ipc: discovery unreadable: {e}")),
        }
    }
    #[cfg(windows)]
    {
        if let Ok(pipe) = texmod_host::pipe::connect_client(texmod_host::PIPE_NAME) {
            return Some((Stream::Pipe(pipe), String::new()));
        }
    }
    None
}

fn run() {
    loop {
        if let Some((mut stream, token)) = connect_host() {
            CONNECTED.store(true, Ordering::Release);
            proxy::log_event("ipc: connected");
            let hello = ClientMessage::Hello {
                protocol: PROTOCOL_VERSION,
                pid: std::process::id(),
                exe: exe_name(),
                x86: cfg!(target_pointer_width = "32"),
                exe_path: crate::win32::process_path(),
                token,
            };
            if write_frame(&mut stream, &hello).is_ok() {
                proxy::log_event("ipc: hello sent");
                let (tx, rx) = mpsc::channel::<ClientMessage>();
                set_sender(Some(tx));

                'session: loop {
                    // 1. Flush queued outbound messages.
                    loop {
                        match rx.try_recv() {
                            Ok(msg) => {
                                if write_frame(&mut stream, &msg).is_err() {
                                    break 'session;
                                }
                            }
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => break 'session,
                        }
                    }
                    // 2. Drain inbound frames (non-blocking peek first).
                    match stream.bytes_available() {
                        Ok(0) => std::thread::sleep(Duration::from_millis(15)),
                        Ok(_) => match read_frame::<ServerMessage, _>(&mut stream) {
                            Ok(Some(msg)) => {
                                proxy::log_event(&format!("ipc: recv {}", msg_name(&msg)));
                                handle(msg);
                            }
                            Ok(None) | Err(_) => break 'session,
                        },
                        Err(_) => break 'session,
                    }
                }

                proxy::log_event("ipc: disconnected");
                CONNECTED.store(false, Ordering::Release);
                set_sender(None);
            }
        }
        // The host may not be running yet; retry.
        std::thread::sleep(Duration::from_millis(1000));
    }
}

fn msg_name(m: &ServerMessage) -> String {
    match m {
        ServerMessage::Welcome { .. } => "Welcome".into(),
        ServerMessage::SetReplacements { replacements } => {
            format!("SetReplacements({})", replacements.len())
        }
        ServerMessage::SetPackages { paths } => format!("SetPackages({})", paths.len()),
        ServerMessage::SetFlags { .. } => "SetFlags".into(),
        ServerMessage::SetHighlight { hash, enabled } => {
            format!("SetHighlight(0x{hash:08X}, {enabled})")
        }
        ServerMessage::SetLogging { .. } => "SetLogging".into(),
        ServerMessage::SetCache { enabled, .. } => format!("SetCache({enabled})"),
        ServerMessage::SetTestPattern { enabled } => format!("SetTestPattern({enabled})"),
        ServerMessage::RequestThumbnail { hash } => format!("RequestThumbnail(0x{hash:08X})"),
        ServerMessage::RequestOriginalThumbnail { hash } => {
            format!("RequestOriginalThumbnail(0x{hash:08X})")
        }
        ServerMessage::SelectTexture { hash } => format!("SelectTexture(0x{hash:08X})"),
        ServerMessage::SaveTexture { hash, .. } => format!("SaveTexture(0x{hash:08X})"),
        ServerMessage::SaveAll { .. } => "SaveAll".into(),
        ServerMessage::Reload => "Reload".into(),
        ServerMessage::Bye => "Bye".into(),
    }
}

fn handle(msg: ServerMessage) {
    match msg {
        ServerMessage::SetReplacements { replacements } => proxy::set_replacements(replacements),
        ServerMessage::SetPackages { paths } => proxy::set_packages(paths),
        ServerMessage::SetFlags {
            filter_drawn,
            opacity,
            replace_overlay,
            rev,
            ..
        } => proxy::set_flags(filter_drawn, opacity, replace_overlay, rev),
        ServerMessage::SetHighlight { hash, enabled } => proxy::set_highlight(hash, enabled),
        ServerMessage::SetCache { enabled, dir } => proxy::set_cache(enabled, dir),
        ServerMessage::SetLogging {
            enabled,
            save_all,
            output_dir,
            format,
            log_key,
            overlay_key,
            prev_key,
            next_key,
            reload_key,
            ..
        } => proxy::set_logging(
            enabled,
            save_all,
            output_dir,
            format,
            log_key,
            overlay_key,
            prev_key,
            next_key,
            reload_key,
        ),
        ServerMessage::SetTestPattern { enabled } => proxy::set_test_pattern(enabled),
        ServerMessage::RequestThumbnail { hash } => proxy::request_thumbnail(hash),
        ServerMessage::RequestOriginalThumbnail { hash } => proxy::request_original_thumbnail(hash),
        ServerMessage::SelectTexture { hash } => proxy::overlay_select(hash, false),
        ServerMessage::SaveTexture {
            hash,
            format,
            dir,
            name,
        } => proxy::save_texture(hash, &format, &dir, &name),
        ServerMessage::SaveAll {
            format,
            dir,
            min_width,
            min_height,
            formats,
        } => proxy::save_all_filtered(&format, &dir, min_width, min_height, &formats),
        ServerMessage::Reload => proxy::reload_packages(),
        ServerMessage::Bye | ServerMessage::Welcome { .. } => {}
    }
}
