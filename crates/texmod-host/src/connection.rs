//! A backend session over any byte stream: handshake, then message exchange.
//!
//! Generic over `Read + Write` so it works with the Windows named-pipe transport
//! ([`crate::pipe`]) and with in-memory/TCP streams in tests.

use std::io::{self, Read, Write};

use texmod_core::protocol::{ClientMessage, ServerMessage, PROTOCOL_VERSION};
use texmod_core::transport::{read_frame, write_frame};

/// An established, handshaken connection to one injected backend.
pub struct Connection<S: Read + Write> {
    stream: S,
    pub pid: u32,
    pub exe: String,
    pub x86: bool,
    /// Protocol revision the client announced.
    pub protocol: u32,
}

impl<S: Read + Write> Connection<S> {
    /// Perform the `Hello`/`Welcome` handshake. Returns `Ok(None)` if the peer
    /// closed before sending a hello, and `Err` on a protocol mismatch.
    pub fn handshake(stream: S) -> io::Result<Option<Self>> {
        let mut stream = stream;
        let hello = match read_frame::<ClientMessage, _>(&mut stream)? {
            Some(ClientMessage::Hello {
                protocol,
                pid,
                exe,
                x86,
                ..
            }) => (protocol, pid, exe, x86),
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "expected Hello as the first message",
                ))
            }
            None => return Ok(None),
        };

        let (protocol, pid, exe, x86) = hello;
        if protocol != PROTOCOL_VERSION {
            // Fail safe: tell the client and refuse the session.
            let _ = write_frame(&mut stream, &ServerMessage::Bye);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("protocol mismatch: client {protocol}, server {PROTOCOL_VERSION}"),
            ));
        }
        write_frame(
            &mut stream,
            &ServerMessage::Welcome {
                protocol: PROTOCOL_VERSION,
            },
        )?;
        Ok(Some(Self {
            stream,
            pid,
            exe,
            x86,
            protocol,
        }))
    }

    pub fn send(&mut self, msg: &ServerMessage) -> io::Result<()> {
        write_frame(&mut self.stream, msg)
    }

    /// Read the next client message (blocking). `Ok(None)` on clean EOF.
    pub fn poll(&mut self) -> io::Result<Option<ClientMessage>> {
        read_frame(&mut self.stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use texmod_core::protocol::Replacement;

    #[test]
    fn handshake_and_exchange() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let client = thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            write_frame(
                &mut s,
                &ClientMessage::Hello {
                    protocol: PROTOCOL_VERSION,
                    pid: 4242,
                    exe: "game.exe".into(),
                    x86: true,
                    exe_path: String::new(),
                    token: String::new(),
                },
            )
            .unwrap();
            // Expect Welcome.
            let welcome = read_frame::<ServerMessage, _>(&mut s).unwrap().unwrap();
            matches!(welcome, ServerMessage::Welcome { .. });
            // Expect a replacement set.
            match read_frame::<ServerMessage, _>(&mut s).unwrap().unwrap() {
                ServerMessage::SetReplacements { replacements } => {
                    assert_eq!(replacements.len(), 1);
                    assert_eq!(replacements[0].hash, 0xABCD);
                }
                _ => panic!("expected SetReplacements"),
            }
        });

        let (stream, _) = listener.accept().unwrap();
        let mut conn = Connection::handshake(stream).unwrap().unwrap();
        assert_eq!(conn.pid, 4242);
        assert!(conn.x86);
        conn.send(&ServerMessage::SetReplacements {
            replacements: vec![Replacement {
                hash: 0xABCD,
                name: "t.dds".into(),
                dds: vec![1, 2, 3],
            }],
        })
        .unwrap();

        client.join().unwrap();
    }

    #[test]
    fn rejects_protocol_mismatch() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            write_frame(
                &mut s,
                &ClientMessage::Hello {
                    protocol: 999,
                    pid: 1,
                    exe: "g.exe".into(),
                    x86: false,
                    exe_path: String::new(),
                    token: String::new(),
                },
            )
            .unwrap();
            let _ = read_frame::<ServerMessage, _>(&mut s);
        });
        let (stream, _) = listener.accept().unwrap();
        assert!(Connection::handshake(stream).is_err());
        client.join().unwrap();
    }
}
