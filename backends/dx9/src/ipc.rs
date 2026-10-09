//! Backend-side IPC client: connects to the host pipe, announces itself,
//! applies server messages, and relays in-game events (e.g. the selection) back
//! to the host. Runs on a background thread and is started lazily once the proxy
//! is loaded by a game.
//!
//! A single thread owns the pipe handle and multiplexes: it drains queued
//! outbound messages, then peeks for inbound frames (writing on a *duplicated*
//! pipe handle blocks, so one handle is used for both directions).

use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;

use texmod_core::protocol::{ClientMessage, ServerMessage, PROTOCOL_VERSION};
use texmod_core::transport::{read_frame, write_frame};

use crate::proxy;

static STARTED: OnceLock<()> = OnceLock::new();
static OUT: OnceLock<Mutex<Option<mpsc::Sender<ClientMessage>>>> = OnceLock::new();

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

fn run() {
    loop {
        if let Ok(mut stream) = texmod_host::pipe::connect_client(texmod_host::PIPE_NAME) {
            proxy::log_event("ipc: connected");
            let hello = ClientMessage::Hello {
                protocol: PROTOCOL_VERSION,
                pid: std::process::id(),
                exe: exe_name(),
                x86: cfg!(target_pointer_width = "32"),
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
        ServerMessage::SetLogging { .. } => "SetLogging".into(),
        ServerMessage::SetTestPattern { enabled } => format!("SetTestPattern({enabled})"),
        ServerMessage::RequestThumbnail { hash } => format!("RequestThumbnail(0x{hash:08X})"),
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
            replace_overlay,
            ..
        } => proxy::set_flags(filter_drawn, replace_overlay),
        ServerMessage::SetLogging {
            enabled,
            save_all,
            output_dir,
            log_key,
            ..
        } => proxy::set_logging(enabled, save_all, output_dir, log_key),
        ServerMessage::SetTestPattern { enabled } => proxy::set_test_pattern(enabled),
        ServerMessage::RequestThumbnail { hash } => proxy::request_thumbnail(hash),
        ServerMessage::SaveTexture { hash, format, dir } => {
            proxy::save_texture(hash, &format, &dir)
        }
        ServerMessage::SaveAll { format, dir } => proxy::save_all(&format, &dir),
        ServerMessage::Bye | ServerMessage::Welcome { .. } | ServerMessage::Reload => {}
    }
}
