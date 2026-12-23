use minecraft_common::player::GameMode;
use minecraft_common::protocol::{decode_server, encode_client, read_frame, write_frame, ClientMessage, ServerMessage};
use minecraft_common::version::TargetVersion;
use minecraft_server::{serve_with_ready, ServerConfig};
use std::io::Write;
use std::net::TcpStream;
use std::sync::mpsc::channel;
use std::time::Duration;

#[test]
fn server_handshake_and_chunks() {
    let dir = std::env::temp_dir().join(format!("mc-rust-smoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = ServerConfig::default();
    cfg.bind = "127.0.0.1:0".into();
    cfg.seed = Some(4242);
    cfg.version = TargetVersion::Modern264;
    cfg.gamemode = GameMode::Creative;
    cfg.world_path = dir;
    cfg.view_distance = 1;
    cfg.lan_announce = false;
    cfg.owner = Some("Tester".into());

    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = serve_with_ready(cfg, Some(tx));
    });
    let addr = rx.recv_timeout(Duration::from_secs(10)).expect("server ready");

    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let hello = encode_client(&ClientMessage::Hello {
        username: "Tester".into(),
        version: TargetVersion::Modern264,
        skin_png: vec![],
    });
    write_frame(&mut stream, &hello).unwrap();
    stream.flush().unwrap();

    let mut saw_welcome = false;
    let mut chunks = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline && (!saw_welcome || chunks < 3) {
        let frame = read_frame(&mut stream).expect("frame").expect("server closed");
        match decode_server(&frame).unwrap() {
            ServerMessage::Welcome { seed, gamemode, .. } => {
                assert_eq!(seed, 4242);
                assert_eq!(gamemode, GameMode::Creative);
                saw_welcome = true;
            }
            ServerMessage::ChunkData { .. } => chunks += 1,
            ServerMessage::Kick { reason } => panic!("kicked: {reason}"),
            _ => {}
        }
    }
    assert!(saw_welcome, "never received Welcome");
    assert!(chunks >= 3, "received only {chunks} chunks");

    // Movement intent must be accepted without disconnecting us.
    let mv = encode_client(&ClientMessage::MoveInput {
        seq: 1,
        forward: 1.0,
        strafe: 0.0,
        jump: false,
        sneak: false,
        sprint: false,
        fly_up: false,
        fly_down: false,
        fly_toggle: false,
        yaw: 0.0,
        pitch: 0.0,
        client_pos: minecraft_common::Vec3::new(0.5, 80.0, 0.5),
    });
    write_frame(&mut stream, &mv).unwrap();
    stream.flush().unwrap();

    // A second player joins: the first must be told about them (and
    // about their skin placeholder), proving broadcast multiplayer.
    let mut stream2 = TcpStream::connect(addr).unwrap();
    stream2.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let hello2 = encode_client(&ClientMessage::Hello {
        username: "Second".into(),
        version: TargetVersion::Legacy189,
        skin_png: vec![],
    });
    write_frame(&mut stream2, &hello2).unwrap();
    stream2.flush().unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut saw_second_on_first = false;
    while std::time::Instant::now() < deadline && !saw_second_on_first {
        let frame = read_frame(&mut stream).expect("frame").expect("server closed first client");
        if let ServerMessage::PlayerJoined { username, .. } = decode_server(&frame).unwrap() {
            if username == "Second" {
                saw_second_on_first = true;
            }
        }
    }
    assert!(saw_second_on_first, "first player never saw the second join");
}
