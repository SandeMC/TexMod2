//! Named-pipe server: accepts backend connections, tracks live games, and
//! broadcasts replacement sets to them.
//!
//! Each connection is served by a single thread that owns the pipe handle and
//! multiplexes: it drains queued outgoing messages, then peeks for incoming
//! bytes. This avoids concurrent use of one pipe handle (writing on a
//! duplicated handle blocks) and keeps the model simple.

#![cfg(windows)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use texmod_core::protocol::{ClientMessage, ServerMessage, PROTOCOL_VERSION};
use texmod_core::transport::{read_frame, write_frame};

use crate::pipe::{PipeListener, PipeStream};

/// Public identity of one connected game process.
#[derive(Debug, Clone)]
pub struct GameInfo {
    pub id: u64,
    pub pid: u32,
    pub exe: String,
    /// In-game selection reported by the backend: (hash, 1-based index, count).
    pub selection: Option<(u32, u32, u32)>,
}

struct GameHandle {
    info: GameInfo,
    tx: mpsc::Sender<ServerMessage>,
    /// Textures reported by this game: (hash, width, height, format, time).
    textures: Vec<(u32, u32, u32, u32, u64)>,
}

type Games = Arc<Mutex<Vec<GameHandle>>>;

/// (hash, width, height, RGBA) preview received from a game.
type Thumbnail = (u32, u32, u32, Vec<u8>);

/// A running pipe server.
pub struct Server {
    games: Games,
    /// Messages sent to every client immediately after `Welcome`, so a game gets
    /// the current packages/settings at handshake (before it binds textures).
    greeting: Arc<Mutex<Vec<ServerMessage>>>,
    /// The most recent thumbnail received from any game.
    thumb: Arc<Mutex<Option<Thumbnail>>>,
}

impl Server {
    /// Bind `\\.\pipe\<pipe_name>` and start accepting connections.
    pub fn start(pipe_name: &str) -> std::io::Result<Self> {
        let games: Games = Arc::new(Mutex::new(Vec::new()));
        let greeting: Arc<Mutex<Vec<ServerMessage>>> = Arc::new(Mutex::new(Vec::new()));
        let thumb: Arc<Mutex<Option<Thumbnail>>> = Arc::new(Mutex::new(None));
        let listener = PipeListener::bind(pipe_name)?;
        let games_for_thread = games.clone();
        let greeting_for_thread = greeting.clone();
        let thumb_for_thread = thumb.clone();
        std::thread::spawn(move || loop {
            match listener.accept() {
                Ok(stream) => {
                    let games = games_for_thread.clone();
                    let greeting = greeting_for_thread.clone();
                    let thumb = thumb_for_thread.clone();
                    std::thread::spawn(move || handle_client(stream, games, greeting, thumb));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        });
        Ok(Self {
            games,
            greeting,
            thumb,
        })
    }

    /// Take the most recent thumbnail (hash, width, height, RGBA).
    pub fn take_thumbnail(&self) -> Option<Thumbnail> {
        lock(&self.thumb).take()
    }

    /// Set the messages sent to each client right after `Welcome`.
    pub fn set_greeting(&self, msgs: Vec<ServerMessage>) {
        *lock(&self.greeting) = msgs;
    }

    /// Snapshot of currently connected games.
    pub fn games(&self) -> Vec<GameInfo> {
        lock(&self.games).iter().map(|h| h.info.clone()).collect()
    }

    /// Textures reported by one connected game (by id).
    pub fn textures(&self, id: u64) -> Vec<(u32, u32, u32, u32, u64)> {
        lock(&self.games)
            .iter()
            .find(|h| h.info.id == id)
            .map(|h| h.textures.clone())
            .unwrap_or_default()
    }

    /// Send a message to every connected game.
    pub fn broadcast(&self, msg: ServerMessage) {
        let g = lock(&self.games);
        for h in g.iter() {
            let _ = h.tx.send(msg.clone());
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn handle_client(
    mut stream: PipeStream,
    games: Games,
    greeting: Arc<Mutex<Vec<ServerMessage>>>,
    thumb: Arc<Mutex<Option<Thumbnail>>>,
) {
    let (pid, exe) = match read_frame::<ClientMessage, _>(&mut stream) {
        Ok(Some(ClientMessage::Hello { pid, exe, .. })) => (pid, exe),
        _ => return,
    };
    if write_frame(
        &mut stream,
        &ServerMessage::Welcome {
            protocol: PROTOCOL_VERSION,
        },
    )
    .is_err()
    {
        return;
    }

    // Deliver the current packages/settings immediately, before the game binds
    // its textures.
    let initial: Vec<ServerMessage> = lock(&greeting).clone();
    for msg in &initial {
        if write_frame(&mut stream, msg).is_err() {
            return;
        }
    }

    let (tx, rx) = mpsc::channel::<ServerMessage>();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    lock(&games).push(GameHandle {
        info: GameInfo {
            id,
            pid,
            exe,
            selection: None,
        },
        tx,
        textures: Vec::new(),
    });

    loop {
        // 1. Flush any queued outgoing messages.
        loop {
            match rx.try_recv() {
                Ok(msg) => {
                    if write_frame(&mut stream, &msg).is_err() {
                        lock(&games).retain(|h| h.info.id != id);
                        return;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    lock(&games).retain(|h| h.info.id != id);
                    return;
                }
            }
        }
        // 2. Drain incoming frames (non-blocking peek first).
        match stream.bytes_available() {
            Ok(0) => std::thread::sleep(Duration::from_millis(5)),
            Ok(_) => match read_frame::<ClientMessage, _>(&mut stream) {
                Ok(Some(ClientMessage::Selection { hash, index, count })) => {
                    let mut g = lock(&games);
                    if let Some(h) = g.iter_mut().find(|h| h.info.id == id) {
                        h.info.selection = Some((hash, index, count));
                    }
                }
                Ok(Some(ClientMessage::TextureSeen {
                    hash,
                    width,
                    height,
                    format,
                    time,
                })) => {
                    let mut g = lock(&games);
                    if let Some(h) = g.iter_mut().find(|h| h.info.id == id) {
                        if h.textures.len() < 20_000 {
                            h.textures.push((hash, width, height, format, time));
                        }
                    }
                }
                Ok(Some(ClientMessage::Thumbnail {
                    hash,
                    width,
                    height,
                    rgba,
                })) => {
                    *lock(&thumb) = Some((hash, width, height, rgba));
                }
                Ok(Some(_)) => {}
                _ => break,
            },
            Err(_) => break,
        }
    }

    lock(&games).retain(|h| h.info.id != id);
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
mod tests {
    use super::*;
    use texmod_core::protocol::Replacement;

    #[test]
    fn broadcast_reaches_connected_client() {
        let name = format!("texmod2-srv-{}", std::process::id());
        let server = Server::start(&name).unwrap();

        let client = std::thread::spawn({
            let name = name.clone();
            move || {
                let mut s = loop {
                    if let Ok(s) = crate::pipe::connect_client(&name) {
                        break s;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                };
                write_frame(
                    &mut s,
                    &ClientMessage::Hello {
                        protocol: PROTOCOL_VERSION,
                        pid: 9,
                        exe: "g.exe".into(),
                        x86: true,
                    },
                )
                .unwrap();
                match read_frame::<ServerMessage, _>(&mut s).unwrap().unwrap() {
                    ServerMessage::Welcome { .. } => {}
                    _ => panic!("expected Welcome"),
                }
                match read_frame::<ServerMessage, _>(&mut s).unwrap().unwrap() {
                    ServerMessage::SetReplacements { replacements } => {
                        assert_eq!(replacements.len(), 1);
                        assert_eq!(replacements[0].hash, 7);
                    }
                    _ => panic!("expected SetReplacements"),
                }
            }
        });

        for _ in 0..200 {
            if !server.games().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(server.games().len(), 1);
        assert_eq!(server.games()[0].pid, 9);

        server.broadcast(ServerMessage::SetReplacements {
            replacements: vec![Replacement {
                hash: 7,
                name: "a.dds".into(),
                dds: vec![],
            }],
        });

        client.join().unwrap();
    }
}
