//! IPC server: accepts backend connections over a Windows named pipe or a
//! loopback TCP socket, tracks live games, and broadcasts replacement sets.
//!
//! Each connection is served by a single thread that owns the stream and
//! multiplexes: it drains queued outgoing messages, then peeks for incoming
//! bytes. This avoids concurrent use of one pipe handle (writing on a
//! duplicated handle blocks) and keeps the model simple.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use texmod_core::protocol::{ClientMessage, ServerMessage, PROTOCOL_VERSION};
use texmod_core::transport::{read_frame, write_frame};

use crate::net::{Listener, Stream, Transport};

/// Public identity of one connected game process.
#[derive(Debug, Clone)]
pub struct GameInfo {
    pub id: u64,
    pub pid: u32,
    pub exe: String,
    /// Full executable path reported by the backend (empty when unavailable).
    pub exe_path: String,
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

/// Settings pushed from the in-game overlay so the GUI can mirror them.
#[derive(Debug, Clone, Default)]
pub struct OverlaySettings {
    pub format: String,
    pub out_dir: String,
    pub filter_drawn: bool,
    pub opacity: u32,
    pub save_all: bool,
    pub test_pattern: bool,
    pub highlight: bool,
    pub rev: u32,
}

/// A running IPC server.
pub struct Server {
    games: Games,
    /// Messages sent to every client immediately after `Welcome`, so a game gets
    /// the current packages/settings at handshake (before it binds textures).
    greeting: Arc<Mutex<Vec<ServerMessage>>>,
    /// Per-executable greetings, so multiple running games keep their own package
    /// lists. Keyed by lowercase executable file name.
    greetings: Arc<Mutex<std::collections::HashMap<String, Vec<ServerMessage>>>>,
    /// Thumbnails received from games, drained by the GUI.
    thumb: Arc<Mutex<std::collections::VecDeque<Thumbnail>>>,
    /// Original-texture thumbnails, drained by the GUI.
    orig_thumb: Arc<Mutex<std::collections::VecDeque<Thumbnail>>>,
    /// The most recent overlay settings received from any game.
    settings: Arc<Mutex<Option<OverlaySettings>>>,
    /// Per-run secret required from TCP clients.
    token: String,
    /// Loopback address for TCP servers (`None` for named-pipe servers).
    tcp_addr: Option<SocketAddr>,
}

impl Server {
    /// Start accepting backend connections. On Windows this binds
    /// `\\.\pipe\<pipe_name>`; elsewhere it starts a loopback TCP server and
    /// ignores `pipe_name`.
    pub fn start(pipe_name: &str) -> std::io::Result<Self> {
        Self::start_in(pipe_name, crate::data_dir())
    }

    /// Like [`Server::start`] with an explicit data directory (tests, portable
    /// layouts).
    pub fn start_in(pipe_name: &str, data_dir: std::path::PathBuf) -> std::io::Result<Self> {
        #[cfg(windows)]
        {
            let listener = Listener::bind_pipe(pipe_name)?;
            Self::with_listener(listener, None, Transport::Pipe, data_dir)
        }
        #[cfg(not(windows))]
        {
            let _ = pipe_name;
            Self::start_tcp_in(data_dir)
        }
    }

    /// Bind `127.0.0.1:0` and start accepting TCP connections. Available on
    /// every platform (including Windows).
    pub fn start_tcp() -> std::io::Result<Self> {
        Self::start_tcp_in(crate::data_dir())
    }

    /// Like [`Server::start_tcp`] with an explicit data directory.
    pub fn start_tcp_in(data_dir: std::path::PathBuf) -> std::io::Result<Self> {
        let (listener, addr) = Listener::bind_tcp()?;
        Self::with_listener(listener, Some(addr), Transport::Tcp, data_dir)
    }

    fn with_listener(
        listener: Listener,
        tcp_addr: Option<SocketAddr>,
        transport: Transport,
        data_dir: std::path::PathBuf,
    ) -> std::io::Result<Self> {
        let games: Games = Arc::new(Mutex::new(Vec::new()));
        let greeting: Arc<Mutex<Vec<ServerMessage>>> = Arc::new(Mutex::new(Vec::new()));
        let greetings = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let thumb: Arc<Mutex<std::collections::VecDeque<Thumbnail>>> =
            Arc::new(Mutex::new(std::collections::VecDeque::new()));
        let orig_thumb: Arc<Mutex<std::collections::VecDeque<Thumbnail>>> =
            Arc::new(Mutex::new(std::collections::VecDeque::new()));
        let settings: Arc<Mutex<Option<OverlaySettings>>> = Arc::new(Mutex::new(None));
        let data_dir = Arc::new(data_dir);
        let token = crate::net::random_token();
        let games_for_thread = games.clone();
        let greeting_for_thread = greeting.clone();
        let greetings_for_thread = greetings.clone();
        let thumb_for_thread = thumb.clone();
        let orig_thumb_for_thread = orig_thumb.clone();
        let settings_for_thread = settings.clone();
        let data_dir_for_thread = data_dir.clone();
        let token_for_thread = token.clone();
        std::thread::spawn(move || loop {
            match listener.accept() {
                Ok(stream) => {
                    let games = games_for_thread.clone();
                    let greeting = greeting_for_thread.clone();
                    let greetings = greetings_for_thread.clone();
                    let thumb = thumb_for_thread.clone();
                    let orig_thumb = orig_thumb_for_thread.clone();
                    let settings = settings_for_thread.clone();
                    let data_dir = data_dir_for_thread.clone();
                    let token = token_for_thread.clone();
                    std::thread::spawn(move || {
                        handle_client(
                            stream, token, transport, games, greeting, greetings, thumb,
                            orig_thumb, settings, data_dir,
                        )
                    });
                }
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        });
        Ok(Self {
            games,
            greeting,
            greetings,
            thumb,
            orig_thumb,
            settings,
            token,
            tcp_addr,
        })
    }

    /// `host:port` of the loopback listener (`None` for named pipes).
    pub fn endpoint(&self) -> Option<String> {
        self.tcp_addr.map(|addr| addr.to_string())
    }

    /// Loopback address of the TCP listener (`None` for named pipes).
    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.tcp_addr
    }

    /// Per-run authentication token that TCP clients must include in `Hello`.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Write this server's discovery file (`texmod2-ipc.json`) into `game_dir`.
    /// Returns an error for a named-pipe server, which has no TCP endpoint.
    pub fn write_discovery(&self, game_dir: &Path) -> std::io::Result<std::path::PathBuf> {
        let addr = self.tcp_addr.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "a named-pipe server has no TCP discovery endpoint",
            )
        })?;
        crate::ipc::write_discovery(game_dir, addr.port(), &self.token)
    }

    /// Take the most recent thumbnail (hash, width, height, RGBA).
    pub fn take_thumbnail(&self) -> Option<Thumbnail> {
        lock(&self.thumb).pop_front()
    }

    /// Drain every queued thumbnail.
    pub fn take_thumbnails(&self) -> Vec<Thumbnail> {
        let mut q = lock(&self.thumb);
        q.drain(..).collect()
    }

    /// Take the most recent original-texture thumbnail.
    pub fn take_original_thumbnail(&self) -> Option<Thumbnail> {
        lock(&self.orig_thumb).pop_front()
    }

    /// Drain every queued original-texture thumbnail.
    pub fn take_original_thumbnails(&self) -> Vec<Thumbnail> {
        let mut q = lock(&self.orig_thumb);
        q.drain(..).collect()
    }

    /// Take the most recent overlay settings pushed by a game.
    pub fn take_settings(&self) -> Option<OverlaySettings> {
        lock(&self.settings).take()
    }

    /// Set the messages sent to each client right after `Welcome`.
    pub fn set_greeting(&self, msgs: Vec<ServerMessage>) {
        *lock(&self.greeting) = msgs;
    }

    /// Greeting for one executable (lowercase file name).
    pub fn set_greeting_for(&self, exe: &str, msgs: Vec<ServerMessage>) {
        lock(&self.greetings).insert(exe.to_ascii_lowercase(), msgs);
    }

    /// Send a message only to connected processes with this executable name.
    pub fn broadcast_to_exe(&self, exe: &str, msg: ServerMessage) {
        let want = exe.to_ascii_lowercase();
        let g = lock(&self.games);
        for h in g.iter() {
            let name = std::path::Path::new(&h.info.exe)
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_else(|| h.info.exe.to_ascii_lowercase());
            if name == want {
                let _ = h.tx.send(msg.clone());
            }
        }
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

struct AddressRecorder {
    data_dir: Arc<std::path::PathBuf>,
    exe_path: String,
    addresses: Vec<texmod_core::address_cache::TextureAddress>,
}

impl AddressRecorder {
    fn new(data_dir: Arc<std::path::PathBuf>, exe_path: String) -> Self {
        Self {
            data_dir,
            exe_path,
            addresses: Vec::new(),
        }
    }

    fn note(&mut self, hash: u32, width: u32, height: u32, format: u32) {
        if self.exe_path.is_empty() || width == 0 || height == 0 {
            return;
        }
        let item = texmod_core::address_cache::TextureAddress {
            hash,
            width,
            height,
            format,
        };
        if let Some(existing) = self.addresses.iter_mut().find(|a| a.hash == hash) {
            *existing = item;
        } else {
            self.addresses.push(item);
        }
    }
}

impl Drop for AddressRecorder {
    fn drop(&mut self) {
        if self.exe_path.is_empty() || self.addresses.is_empty() {
            return;
        }
        let _ = texmod_core::address_cache::record_run(
            self.data_dir.as_ref(),
            &self.exe_path,
            &self.addresses,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_client(
    mut stream: Stream,
    expected_token: String,
    transport: Transport,
    games: Games,
    greeting: Arc<Mutex<Vec<ServerMessage>>>,
    greetings: Arc<Mutex<std::collections::HashMap<String, Vec<ServerMessage>>>>,
    thumb: Arc<Mutex<std::collections::VecDeque<Thumbnail>>>,
    orig_thumb: Arc<Mutex<std::collections::VecDeque<Thumbnail>>>,
    settings: Arc<Mutex<Option<OverlaySettings>>>,
    data_dir: Arc<std::path::PathBuf>,
) {
    let (pid, exe, exe_path) = match read_frame::<ClientMessage, _>(&mut stream) {
        Ok(Some(ClientMessage::Hello {
            pid,
            exe,
            exe_path,
            token,
            ..
        })) => {
            if transport == Transport::Tcp && token != expected_token {
                return;
            }
            let exe_path = if !exe_path.is_empty() {
                exe_path
            } else {
                crate::process::image_path(pid).unwrap_or_default()
            };
            (pid, exe, exe_path)
        }
        _ => return,
    };
    #[cfg(not(windows))]
    let (exe, exe_path) = translate_for_linux(pid, exe, exe_path);
    let mut recorder = AddressRecorder::new(data_dir, exe_path.clone());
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
    // its textures. Per-exe greetings keep multiple running games independent.
    let exe_key = std::path::Path::new(&exe)
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| exe.to_ascii_lowercase());
    let initial: Vec<ServerMessage> = lock(&greetings)
        .get(&exe_key)
        .cloned()
        .unwrap_or_else(|| lock(&greeting).clone());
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
            exe_path,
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
                    recorder.note(hash, width, height, format);
                    let mut g = lock(&games);
                    if let Some(h) = g.iter_mut().find(|h| h.info.id == id) {
                        if h.textures.len() < 20_000 {
                            h.textures.push((hash, width, height, format, time));
                        }
                    }
                }
                Ok(Some(ClientMessage::TexturesCleared)) => {
                    let mut g = lock(&games);
                    if let Some(h) = g.iter_mut().find(|h| h.info.id == id) {
                        h.textures.clear();
                    }
                }
                Ok(Some(ClientMessage::Thumbnail {
                    hash,
                    width,
                    height,
                    rgba,
                })) => {
                    let mut q = lock(&thumb);
                    q.push_back((hash, width, height, rgba));
                    while q.len() > 4096 {
                        q.pop_front();
                    }
                }
                Ok(Some(ClientMessage::OriginalThumbnail {
                    hash,
                    width,
                    height,
                    rgba,
                })) => {
                    let mut q = lock(&orig_thumb);
                    q.push_back((hash, width, height, rgba));
                    while q.len() > 4096 {
                        q.pop_front();
                    }
                }
                Ok(Some(ClientMessage::Settings {
                    format,
                    out_dir,
                    filter_drawn,
                    opacity,
                    save_all,
                    test_pattern,
                    highlight,
                    rev,
                })) => {
                    *lock(&settings) = Some(OverlaySettings {
                        format,
                        out_dir,
                        filter_drawn,
                        opacity,
                        save_all,
                        test_pattern,
                        highlight,
                        rev,
                    });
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

/// Map Wine-style `Hello` paths to Linux paths on a native Linux host, so
/// `GameInfo` and the address cache agree with the host's own paths.
#[cfg(not(windows))]
fn translate_for_linux(pid: u32, exe: String, exe_path: String) -> (String, String) {
    let drive_c = crate::winepath::find_drive_c(pid, &exe_path);
    let exe_path = if exe_path.is_empty() {
        exe_path
    } else {
        crate::winepath::wine_to_linux_with(&exe_path, drive_c.as_deref())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(exe_path)
    };
    let exe = if exe.contains('\\') || exe.as_bytes().get(1) == Some(&b':') {
        crate::winepath::wine_to_linux_with(&exe, drive_c.as_deref())
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| crate::winepath::windows_basename(&exe).map(str::to_string))
            .unwrap_or(exe)
    } else {
        exe
    };
    (exe, exe_path)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use texmod_core::protocol::Replacement;

    #[cfg(windows)]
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
                        exe_path: String::new(),
                        token: String::new(),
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
