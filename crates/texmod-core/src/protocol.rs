//! IPC protocol between the GUI/host server and the injected graphics backend.
//!
//! Frames are length-prefixed JSON: a little-endian `u32` length followed by a
//! UTF-8 JSON body. Keeping the wire format textual makes debugging trivial and
//! keeps the payload language-agnostic for future backends.

use serde::{Deserialize, Serialize};

/// Protocol revision. Bump on any breaking change to the message set.
///
/// v2: added `SelectTexture` and the `SaveAll` size/format filters.
pub const PROTOCOL_VERSION: u32 = 2;

/// Maximum accepted frame body size (guards against corrupt/hostile length
/// prefixes). 64 MiB is comfortably above the largest single texture.
pub const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Replacement {
    /// Hash of the original target texture.
    pub hash: u32,
    /// Human-readable name (archive entry / source file).
    pub name: String,
    /// Replacement texture bytes (DDS).
    pub dds: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClientMessage {
    /// First message from the backend after it attaches to a game process.
    Hello {
        protocol: u32,
        pid: u32,
        exe: String,
        x86: bool,
        /// Full executable path when the backend can provide it (used by the
        /// per-game address cache); empty for older backends.
        #[serde(default)]
        exe_path: String,
        /// Per-run secret written to the discovery file. Required on loopback
        /// TCP; empty for older proxies on the Windows named pipe.
        #[serde(default)]
        token: String,
    },
    /// A texture was created/tracked; used to populate the GUI.
    TextureSeen {
        hash: u32,
        width: u32,
        height: u32,
        format: u32,
        /// Unix seconds when the texture was first captured.
        #[serde(default)]
        time: u64,
    },
    /// The backend discarded its texture list (e.g. a device reset): drop the
    /// stale host-side rows so the desktop list matches the in-game overlay.
    TexturesCleared,
    /// The in-game selection changed (backend-side numpad navigation).
    Selection {
        hash: u32,
        /// 1-based position of the selected texture.
        index: u32,
        /// Total textures tracked this session.
        count: u32,
    },
    /// A texture was saved by the backend (logged path).
    Logged { path: String },
    /// A downscaled RGBA preview of a requested texture.
    Thumbnail {
        hash: u32,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    /// A downscaled RGBA preview of the *original* game texture (not a package
    /// replacement), for side-by-side comparison in the explorer.
    OriginalThumbnail {
        hash: u32,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    /// Settings changed inside the in-game overlay, so the desktop GUI can mirror
    /// them (parity). The GUI applies these to its config.
    Settings {
        #[serde(default)]
        format: String,
        #[serde(default)]
        out_dir: String,
        #[serde(default)]
        filter_drawn: bool,
        /// Overlay background opacity percent (100 = fully opaque).
        #[serde(default = "default_opacity")]
        opacity: u32,
        #[serde(default)]
        save_all: bool,
        #[serde(default)]
        test_pattern: bool,
        #[serde(default)]
        highlight: bool,
        /// Monotonic revision for filter/overlay flags. The proxy ignores stale
        /// host SetFlags messages so an in-game toggle is never reverted.
        #[serde(default)]
        rev: u32,
    },
}

/// Default in-game key that toggles the explorer overlay (VK_F8).
pub const DEFAULT_OVERLAY_KEY: u32 = 0x77;
/// Default keys that step the selection (`VK_NUMPAD_SUBTRACT` / `VK_NUMPAD_ADD`).
pub const DEFAULT_PREV_KEY: u32 = 0x6D;
pub const DEFAULT_NEXT_KEY: u32 = 0x6B;
/// Default in-game key that re-reads edited packages (`VK_OEM_COMMA`, like the
/// original TexMod).
pub const DEFAULT_RELOAD_KEY: u32 = 0xBC;

fn default_overlay_key() -> u32 {
    DEFAULT_OVERLAY_KEY
}

fn default_prev_key() -> u32 {
    DEFAULT_PREV_KEY
}

fn default_next_key() -> u32 {
    DEFAULT_NEXT_KEY
}

fn default_reload_key() -> u32 {
    DEFAULT_RELOAD_KEY
}

fn default_opacity() -> u32 {
    100
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ServerMessage {
    /// Reply to `Hello`; carries the server's protocol revision.
    Welcome { protocol: u32 },
    /// Replace the full replacement set (order matters: first wins).
    SetReplacements { replacements: Vec<Replacement> },
    /// Read these `.tpf` packages on the backend side (avoids shipping hundreds
    /// of MB of texture data over the IPC pipe). Order = priority, first wins.
    SetPackages { paths: Vec<String> },
    /// Configure capture/logging behaviour.
    SetLogging {
        enabled: bool,
        save_all: bool,
        output_dir: String,
        format: String,
        log_key: u32,
        /// In-game key (VK code) that shows/hides the explorer overlay.
        /// `0` disables the hotkey.
        #[serde(default = "default_overlay_key")]
        overlay_key: u32,
        /// In-game keys (VK codes) that step the selection; hold to repeat.
        #[serde(default = "default_prev_key")]
        prev_key: u32,
        #[serde(default = "default_next_key")]
        next_key: u32,
        /// In-game key (VK code) that re-reads edited packages; `0` disables it.
        #[serde(default = "default_reload_key")]
        reload_key: u32,
    },
    /// Toggle overlay/cycling behaviour.
    SetFlags {
        filter_drawn: bool,
        /// Overlay background opacity percent (100 = fully opaque).
        #[serde(default = "default_opacity")]
        opacity: u32,
        replace_overlay: bool,
        #[serde(default)]
        rev: u32,
    },
    /// Highlight a texture in-game (green tint) so the user can identify it.
    /// `hash == 0` or `enabled == false` clears the highlight.
    SetHighlight { hash: u32, enabled: bool },
    /// Debug: replace every tracked texture with a solid colour, to confirm the
    /// replacement pipeline works end to end.
    SetTestPattern { enabled: bool },
    /// Re-read replacement data from the host.
    Reload,
    /// Enable/disable the on-disk original-texture cache used by the explorer.
    SetCache { enabled: bool, dir: String },
    /// Ask the backend for a downscaled RGBA preview of a texture.
    RequestThumbnail { hash: u32 },
    /// Ask for the original (unreplaced) texture preview.
    RequestOriginalThumbnail { hash: u32 },
    /// Ask the backend to save a texture's original data in `format` (dds/png/
    /// bmp/tga/jpg) into `dir`. `name` is the desired file stem (without
    /// extension); empty means `0xHASH`. The backend also appends a
    /// `0xHASH|<file>` line to `texmod.log` so the hash is preserved.
    SaveTexture {
        hash: u32,
        format: String,
        dir: String,
        #[serde(default)]
        name: String,
    },
    /// Make `hash` the current in-game selection (desktop -> overlay sync). The
    /// backend also tints it green, so clicking a texture on the desktop shows
    /// exactly which one it is in the world.
    SelectTexture { hash: u32 },
    /// Save every tracked texture (that has surface data) in `format` into `dir`.
    /// The optional filters mirror uMod's size/format filters: zero means "no
    /// minimum", an empty `formats` list means "every format".
    SaveAll {
        format: String,
        dir: String,
        #[serde(default)]
        min_width: u32,
        #[serde(default)]
        min_height: u32,
        #[serde(default)]
        formats: Vec<String>,
    },
    /// Detach and unload.
    Bye,
}

/// Encode a message as a length-prefixed JSON frame.
pub fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap_or_default();
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Decode a length-prefixed JSON frame. Returns the message and the number of
/// bytes consumed, or `None` if the buffer does not yet hold a full frame.
pub fn decode<T: for<'de> Deserialize<'de>>(buf: &[u8]) -> Option<(T, usize)> {
    if buf.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if buf.len() < 4 + len {
        return None;
    }
    let msg = serde_json::from_slice(&buf[4..4 + len]).ok()?;
    Some((msg, 4 + len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip() {
        let msg = ServerMessage::SetReplacements {
            replacements: vec![Replacement {
                hash: 1,
                name: "a.dds".into(),
                dds: vec![0, 1, 2, 3],
            }],
        };
        let frame = encode(&msg);
        let (back, used) = decode::<ServerMessage>(&frame).unwrap();
        assert_eq!(used, frame.len());
        match back {
            ServerMessage::SetReplacements { replacements } => {
                assert_eq!(replacements.len(), 1);
                assert_eq!(replacements[0].hash, 1);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn textures_cleared_round_trips() {
        let frame = encode(&ClientMessage::TexturesCleared);
        let (back, used) = decode::<ClientMessage>(&frame).unwrap();
        assert_eq!(used, frame.len());
        assert!(matches!(back, ClientMessage::TexturesCleared));
    }

    #[test]
    fn partial_frame_is_none() {
        let msg = ClientMessage::Hello {
            protocol: 1,
            pid: 42,
            exe: "game.exe".into(),
            x86: true,
            exe_path: String::new(),
            token: String::new(),
        };
        let frame = encode(&msg);
        assert!(decode::<ClientMessage>(&frame[..frame.len() - 1]).is_none());
    }

    #[test]
    fn old_hello_without_token_defaults_to_empty() {
        let old = r#"{"Hello":{"protocol":2,"pid":7,"exe":"game.exe","x86":true}}"#;
        let msg: ClientMessage = serde_json::from_str(old).unwrap();
        match msg {
            ClientMessage::Hello {
                token, exe_path, ..
            } => {
                assert_eq!(token, "");
                assert_eq!(exe_path, "");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn save_all_filters_are_optional() {
        let old = r#"{"SaveAll":{"format":"dds","dir":"out"}}"#;
        let msg: ServerMessage = serde_json::from_str(old).unwrap();
        match msg {
            ServerMessage::SaveAll {
                min_width,
                min_height,
                formats,
                ..
            } => {
                assert_eq!(min_width, 0);
                assert_eq!(min_height, 0);
                assert!(formats.is_empty());
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn selection_sync_round_trips() {
        let frame = encode(&ServerMessage::SelectTexture { hash: 0xABCD_1234 });
        let (back, _) = decode::<ServerMessage>(&frame).unwrap();
        assert!(matches!(
            back,
            ServerMessage::SelectTexture { hash: 0xABCD_1234 }
        ));
    }

    #[test]
    fn old_logging_message_defaults_the_reload_key() {
        let old = r#"{"SetLogging":{"enabled":true,"save_all":false,"output_dir":"out","format":"dds","log_key":0,"overlay_key":119,"prev_key":109,"next_key":107}}"#;
        let msg: ServerMessage = serde_json::from_str(old).unwrap();
        match msg {
            ServerMessage::SetLogging { reload_key, .. } => {
                assert_eq!(reload_key, DEFAULT_RELOAD_KEY);
            }
            _ => panic!("wrong variant"),
        }
    }
}
