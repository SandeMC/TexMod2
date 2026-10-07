//! Backend-side IPC client: connects to the host pipe, announces itself, and
//! applies replacement sets as they arrive. Runs on a background thread and is
//! started lazily once the proxy is actually loaded by a game.

use std::time::Duration;

use texmod_core::protocol::{ClientMessage, ServerMessage, PROTOCOL_VERSION};
use texmod_core::transport::{read_frame, write_frame};

use crate::proxy;

static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();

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

fn run() {
    loop {
        if let Ok(mut stream) = texmod_host::pipe::connect_client(texmod_host::PIPE_NAME) {
            let hello = ClientMessage::Hello {
                protocol: PROTOCOL_VERSION,
                pid: std::process::id(),
                exe: exe_name(),
                x86: cfg!(target_pointer_width = "32"),
            };
            if write_frame(&mut stream, &hello).is_ok() {
                loop {
                    match read_frame::<ServerMessage, _>(&mut stream) {
                        Ok(Some(ServerMessage::SetReplacements { replacements })) => {
                            proxy::set_replacements(replacements);
                        }
                        Ok(Some(ServerMessage::SetFlags {
                            filter_drawn,
                            replace_overlay,
                            ..
                        })) => {
                            proxy::set_flags(filter_drawn, replace_overlay);
                        }
                        Ok(Some(ServerMessage::SetLogging {
                            enabled,
                            save_all,
                            output_dir,
                            log_key,
                            ..
                        })) => {
                            proxy::set_logging(enabled, save_all, output_dir, log_key);
                        }
                        Ok(Some(ServerMessage::Bye)) | Ok(None) | Err(_) => break,
                        Ok(Some(_)) => {}
                    }
                }
            }
        }
        // The host may not be running yet; retry.
        std::thread::sleep(Duration::from_millis(1000));
    }
}
