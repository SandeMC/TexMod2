//! Framed message transport over any byte stream (named pipe, socket, or an
//! in-memory duplex).
//!
//! Uses the length-prefixed JSON framing from [`crate::protocol`] so the same
//! codec works on Windows named pipes and future Unix-socket backends.

use crate::protocol::{encode, MAX_FRAME_LEN};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::{self, Read, Write};

/// Write one length-prefixed JSON frame and flush it.
pub fn write_frame<T: Serialize, W: Write>(w: &mut W, msg: &T) -> io::Result<()> {
    let frame = encode(msg);
    w.write_all(&frame)?;
    w.flush()
}

/// Read one frame. Returns `Ok(None)` on a clean EOF at a frame boundary.
pub fn read_frame<T: DeserializeOwned, R: Read>(r: &mut R) -> io::Result<Option<T>> {
    let mut lenb = [0u8; 4];
    match r.read_exact(&mut lenb) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(lenb) as usize;
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame too large: {len} bytes"),
        ));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    let msg =
        serde_json::from_slice(&buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ClientMessage, ServerMessage};
    use std::io::Cursor;

    #[test]
    fn round_trips_multiple_messages() {
        let mut buf: Vec<u8> = Vec::new();
        write_frame(&mut buf, &ServerMessage::Welcome { protocol: 1 }).unwrap();
        write_frame(
            &mut buf,
            &ServerMessage::SetLogging {
                enabled: true,
                save_all: false,
                output_dir: "C:\\out".into(),
                format: "dds".into(),
                log_key: 13,
                overlay_key: 0x77,
                prev_key: 0x6D,
                next_key: 0x6B,
                reload_key: 0xBC,
            },
        )
        .unwrap();

        let mut cur = Cursor::new(buf);
        match read_frame::<ServerMessage, _>(&mut cur).unwrap().unwrap() {
            ServerMessage::Welcome { protocol } => assert_eq!(protocol, 1),
            _ => panic!("wrong first message"),
        }
        match read_frame::<ServerMessage, _>(&mut cur).unwrap().unwrap() {
            ServerMessage::SetLogging { log_key, .. } => assert_eq!(log_key, 13),
            _ => panic!("wrong second message"),
        }
        assert!(read_frame::<ServerMessage, _>(&mut cur).unwrap().is_none());
    }

    #[test]
    fn client_message_round_trip() {
        let mut buf: Vec<u8> = Vec::new();
        let msg = ClientMessage::Hello {
            protocol: 1,
            pid: 7,
            exe: "game.exe".into(),
            x86: true,
            exe_path: String::new(),
            token: String::new(),
        };
        write_frame(&mut buf, &msg).unwrap();
        let mut cur = Cursor::new(buf);
        let back = read_frame::<ClientMessage, _>(&mut cur).unwrap().unwrap();
        match back {
            ClientMessage::Hello { pid, x86, .. } => {
                assert_eq!(pid, 7);
                assert!(x86);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn rejects_oversized_frame() {
        let mut bytes = (MAX_FRAME_LEN as u32 + 1).to_le_bytes().to_vec();
        bytes.extend_from_slice(&[0u8; 8]);
        let mut cur = Cursor::new(bytes);
        assert!(read_frame::<ServerMessage, _>(&mut cur).is_err());
    }
}
