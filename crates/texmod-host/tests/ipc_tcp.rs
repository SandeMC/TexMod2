//! Loopback-TCP IPC tests that run on Windows and Linux without a game or GUI:
//! handshake, token rejection, broadcasts, TextureSeen/address cache, and the
//! discovery file.

use std::io::Write;
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use texmod_core::address_cache::{self, CacheStatus};
use texmod_core::protocol::{ClientMessage, Replacement, ServerMessage, PROTOCOL_VERSION};
use texmod_core::transport::{read_frame, write_frame};
use texmod_host::{ipc, Server};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "texmod2-ipc-tcp-{tag}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn hello(token: &str, exe: &str, exe_path: &str) -> ClientMessage {
    ClientMessage::Hello {
        protocol: PROTOCOL_VERSION,
        pid: 4242,
        exe: exe.into(),
        x86: true,
        exe_path: exe_path.into(),
        token: token.into(),
    }
}

fn connect(server: &Server) -> TcpStream {
    TcpStream::connect(server.tcp_addr().expect("TCP server")).unwrap()
}

fn replacements(hashes: &[u32]) -> ServerMessage {
    ServerMessage::SetReplacements {
        replacements: hashes
            .iter()
            .map(|&hash| Replacement {
                hash,
                name: format!("{hash}.dds"),
                dds: Vec::new(),
            })
            .collect(),
    }
}

#[test]
fn tcp_handshake_broadcast_selection_and_textures() {
    let dir = temp_dir("handshake");
    let server = Server::start_tcp_in(dir.clone()).unwrap();
    let addr = server.tcp_addr().expect("TCP address");
    assert_eq!(server.endpoint(), Some(addr.to_string()));
    assert!(server.token().len() >= 16);
    assert_eq!(
        server.write_discovery(&dir).unwrap(),
        dir.join(ipc::DISCOVERY_FILE)
    );

    server.set_greeting(vec![replacements(&[7])]);
    let mut client = connect(&server);
    write_frame(&mut client, &hello(server.token(), "game.exe", "")).unwrap();
    match read_frame::<ServerMessage, _>(&mut client)
        .unwrap()
        .unwrap()
    {
        ServerMessage::Welcome { protocol } => assert_eq!(protocol, PROTOCOL_VERSION),
        other => panic!("expected Welcome, got {other:?}"),
    }
    match read_frame::<ServerMessage, _>(&mut client)
        .unwrap()
        .unwrap()
    {
        ServerMessage::SetReplacements { replacements } => {
            assert_eq!(replacements.len(), 1);
            assert_eq!(replacements[0].hash, 7);
        }
        other => panic!("expected greeting SetReplacements, got {other:?}"),
    }

    assert!(wait_until(Duration::from_secs(2), || server.games().len() == 1));
    let game = server.games()[0].clone();
    assert_eq!(game.pid, 4242);
    assert_eq!(game.exe, "game.exe");

    // TextureSeen populates the game's list.
    write_frame(
        &mut client,
        &ClientMessage::TextureSeen {
            hash: 0xABCD,
            width: 64,
            height: 32,
            format: 21,
            time: 0,
        },
    )
    .unwrap();
    assert!(wait_until(Duration::from_secs(2), || !server
        .textures(game.id)
        .is_empty()));
    assert_eq!(server.textures(game.id)[0], (0xABCD, 64, 32, 21, 0));

    // Selection is recorded on GameInfo.
    write_frame(
        &mut client,
        &ClientMessage::Selection {
            hash: 0xABCD,
            index: 1,
            count: 3,
        },
    )
    .unwrap();
    assert!(wait_until(Duration::from_secs(2), || server
        .games()
        .first()
        .and_then(|g| g.selection)
        == Some((0xABCD, 1, 3))));

    // Broadcast reaches the connected client.
    server.broadcast(replacements(&[9]));
    match read_frame::<ServerMessage, _>(&mut client)
        .unwrap()
        .unwrap()
    {
        ServerMessage::SetReplacements { replacements } => {
            assert_eq!(replacements.len(), 1);
            assert_eq!(replacements[0].hash, 9);
        }
        other => panic!("expected broadcast SetReplacements, got {other:?}"),
    }
    drop(client);
    assert!(wait_until(Duration::from_secs(2), || server
        .games()
        .is_empty()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tcp_rejects_missing_and_wrong_token() {
    let dir = temp_dir("token");
    let server = Server::start_tcp_in(dir.clone()).unwrap();
    for token in ["", "definitely-wrong"] {
        let mut client = connect(&server);
        write_frame(&mut client, &hello(token, "intruder.exe", "")).unwrap();
        let reply = read_frame::<ServerMessage, _>(&mut client);
        assert!(
            !matches!(reply, Ok(Some(_))),
            "server accepted token {token:?}: {reply:?}"
        );
    }
    // An older proxy's Hello has no `token` field at all; it must also be
    // rejected over TCP.
    let mut client = connect(&server);
    let body = br#"{"Hello":{"protocol":2,"pid":1,"exe":"old.exe","x86":true}}"#;
    let mut frame = (body.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(body);
    client.write_all(&frame).unwrap();
    let reply = read_frame::<ServerMessage, _>(&mut client);
    assert!(
        !matches!(reply, Ok(Some(_))),
        "server accepted a Hello without a token: {reply:?}"
    );
    assert!(server.games().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discovery_file_connects_the_proxy_path() {
    let dir = temp_dir("discovery");
    let server = Server::start_tcp_in(dir.clone()).unwrap();
    let path = server.write_discovery(&dir).unwrap();
    assert_eq!(path.file_name().unwrap(), ipc::DISCOVERY_FILE);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("\"port\":"), "{text}");
    assert!(text.contains("\"token\":\""), "{text}");
    let discovery = ipc::read_discovery(&dir).unwrap().expect("discovery");
    assert_eq!(discovery.port, server.tcp_addr().unwrap().port());
    assert_eq!(discovery.token, server.token());

    let mut client = TcpStream::connect(("127.0.0.1", discovery.port)).unwrap();
    write_frame(&mut client, &hello(&discovery.token, "proton-game.exe", "")).unwrap();
    match read_frame::<ServerMessage, _>(&mut client).unwrap() {
        Some(ServerMessage::Welcome { .. }) => {}
        other => panic!("expected Welcome, got {other:?}"),
    }
    drop(client);
    ipc::remove_discovery(&dir);
    assert!(!path.exists());
    assert_eq!(ipc::read_discovery(&dir).unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tcp_records_per_game_address_cache_in_data_dir() {
    let data_dir = temp_dir("data");
    let game_dir = temp_dir("game");
    let exe = game_dir.join("Game.exe");
    std::fs::write(&exe, b"fake exe bytes").unwrap();
    let exe_path = exe.to_string_lossy().into_owned();
    let server = Server::start_tcp_in(data_dir.clone()).unwrap();
    let mut client = connect(&server);
    write_frame(&mut client, &hello(server.token(), "Game.exe", &exe_path)).unwrap();
    match read_frame::<ServerMessage, _>(&mut client).unwrap() {
        Some(ServerMessage::Welcome { .. }) => {}
        other => panic!("expected Welcome, got {other:?}"),
    }
    write_frame(
        &mut client,
        &ClientMessage::TextureSeen {
            hash: 0x1234_5678,
            width: 64,
            height: 64,
            format: 21,
            time: 0,
        },
    )
    .unwrap();
    assert!(wait_until(Duration::from_secs(2), || !server
        .games()
        .is_empty()));
    drop(client);
    let wrote = wait_until(Duration::from_secs(3), || {
        matches!(
            address_cache::load(&data_dir, &exe_path),
            CacheStatus::Valid(_)
        )
    });
    assert!(wrote, "address cache was not written");
    match address_cache::load(&data_dir, &exe_path) {
        CacheStatus::Valid(cache) => assert!(cache.addresses.iter().any(|a| a.hash == 0x1234_5678)),
        other => panic!("unexpected cache status: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&data_dir);
    let _ = std::fs::remove_dir_all(&game_dir);
}

#[test]
fn start_tcp_is_available_on_every_platform() {
    let server = Server::start_tcp().unwrap();
    assert!(server.tcp_addr().is_some());
    assert!(server.endpoint().is_some());
    assert!(!server.token().is_empty());
}

#[cfg(not(windows))]
#[test]
fn start_uses_tcp_on_non_windows() {
    let server = Server::start("ignored-name").unwrap();
    assert!(server.tcp_addr().is_some());
    assert!(server.endpoint().is_some());
}

#[cfg(not(windows))]
#[test]
fn linux_host_translates_wine_hello_paths() {
    let dir = temp_dir("wine");
    let server = Server::start_tcp_in(dir.clone()).unwrap();
    let mut client = connect(&server);
    write_frame(
        &mut client,
        &hello(
            server.token(),
            r"Z:\home\user\Games\Game.exe",
            r"Z:\home\user\Games\Game.exe",
        ),
    )
    .unwrap();
    match read_frame::<ServerMessage, _>(&mut client).unwrap() {
        Some(ServerMessage::Welcome { .. }) => {}
        other => panic!("expected Welcome, got {other:?}"),
    }
    assert!(wait_until(Duration::from_secs(2), || server.games().len() == 1));
    let game = server.games().remove(0);
    assert_eq!(game.exe_path, "/home/user/Games/Game.exe");
    assert_eq!(game.exe, "/home/user/Games/Game.exe");
    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}
