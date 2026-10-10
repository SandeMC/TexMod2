//! IPC protocol between the GUI/host server and the injected graphics backend.
//!
//! Frames are length-prefixed JSON: a little-endian `u32` length followed by a
//! UTF-8 JSON body. Keeping the wire format textual makes debugging trivial and
//! keeps the payload language-agnostic for future backends.

use serde::{Deserialize, Serialize};

/// Protocol revision. Bump on any breaking change to the message set.
pub const PROTOCOL_VERSION: u32 = 1;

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
    },
    /// Toggle overlay/cycling behaviour.
    SetFlags {
        filter_drawn: bool,
        translucent: bool,
        replace_overlay: bool,
    },
    /// Debug: replace every tracked texture with a solid colour, to confirm the
    /// replacement pipeline works end to end.
    SetTestPattern { enabled: bool },
    /// Re-read replacement data from the host.
    Reload,
    /// Ask the backend for a downscaled RGBA preview of a texture.
    RequestThumbnail { hash: u32 },
    /// Ask the backend to save a texture's original data in `format` (dds/png/
    /// bmp/tga/jpg) into `dir`.
    SaveTexture {
        hash: u32,
        format: String,
        dir: String,
    },
    /// Save every tracked texture (that has surface data) in `format` into `dir`.
    SaveAll { format: String, dir: String },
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
    fn partial_frame_is_none() {
        let msg = ClientMessage::Hello {
            protocol: 1,
            pid: 42,
            exe: "game.exe".into(),
            x86: true,
        };
        let frame = encode(&msg);
        assert!(decode::<ClientMessage>(&frame[..frame.len() - 1]).is_none());
    }
}
