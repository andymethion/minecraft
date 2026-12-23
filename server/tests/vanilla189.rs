//! Raw Minecraft Java 1.8.9 (protocol 47) wire test against the
//! Rust server: status/ping, offline login, Join Game, position,
//! chunk data, movement, keepalive and chat — all as hand-built
//! VarInt-framed packets, exactly like a real vanilla client.
//! Also checks the 26.4 (protocol 778) status flow; full 778
//! login/play is covered by `vanilla264.rs`.

use minecraft_common::player::GameMode;
use minecraft_common::version::TargetVersion;
use minecraft_server::{serve_with_ready, ServerConfig};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn write_varint(out: &mut Vec<u8>, value: i32) {
    let mut v = value as u32;
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn write_string(out: &mut Vec<u8>, s: &str) {
    write_varint(out, s.len() as i32);
    out.extend_from_slice(s.as_bytes());
}

fn frame(id: i32, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    write_varint(&mut body, id);
    body.extend_from_slice(payload);
    let mut out = Vec::new();
    write_varint(&mut out, body.len() as i32);
    out.extend_from_slice(&body);
    out
}

struct P<'a> {
    b: &'a [u8],
    p: usize,
}
impl<'a> P<'a> {
    fn varint(&mut self) -> i32 {
        let mut result: i32 = 0;
        let mut shift = 0;
        loop {
            let byte = self.b[self.p];
            self.p += 1;
            result |= (((byte & 0x7f) as i32) << shift) as i32;
            if byte & 0x80 == 0 {
                return result;
            }
            shift += 7;
        }
    }
    fn u8(&mut self) -> u8 {
        let v = self.b[self.p];
        self.p += 1;
        v
    }
    fn bool_(&mut self) -> bool {
        self.u8() != 0
    }
    fn i16be(&mut self) -> i16 {
        let v = i16::from_be_bytes([self.b[self.p], self.b[self.p + 1]]);
        self.p += 2;
        v
    }
    fn i32be(&mut self) -> i32 {
        let v = i32::from_be_bytes(self.b[self.p..self.p + 4].try_into().unwrap());
        self.p += 4;
        v
    }
    fn i64be(&mut self) -> i64 {
        let v = i64::from_be_bytes(self.b[self.p..self.p + 8].try_into().unwrap());
        self.p += 8;
        v
    }
    fn f64be(&mut self) -> f64 {
        let v = f64::from_be_bytes(self.b[self.p..self.p + 8].try_into().unwrap());
        self.p += 8;
        v
    }
    fn f32be(&mut self) -> f32 {
        let v = f32::from_be_bytes(self.b[self.p..self.p + 4].try_into().unwrap());
        self.p += 4;
        v
    }
    fn string(&mut self) -> String {
        let len = self.varint() as usize;
        let s = String::from_utf8_lossy(&self.b[self.p..self.p + len]).into_owned();
        self.p += len;
        s
    }
    fn take(&mut self, n: usize) -> Vec<u8> {
        let v = self.b[self.p..self.p + n].to_vec();
        self.p += n;
        v
    }
}

struct Raw {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl Raw {
    fn send(&mut self, id: i32, payload: &[u8]) {
        let f = frame(id, payload);
        self.stream.write_all(&f).unwrap();
        self.stream.flush().unwrap();
    }
    /// Read one packet; None on timeout (retryable), panics on EOF.
    fn read_packet(&mut self) -> Option<(i32, Vec<u8>)> {
        loop {
            // Try parse a frame from buf.
            let mut r = P { b: &self.buf, p: 0 };
            if r.p < self.buf.len() {
                if let Ok(len) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| r.varint())) {
                    let header = r.p;
                    if len >= 0 && self.buf.len() >= header + len as usize {
                        let payload = self.buf[header..header + len as usize].to_vec();
                        self.buf.drain(..header + len as usize);
                        let mut pr = P { b: &payload, p: 0 };
                        let id = pr.varint();
                        return Some((id, payload));
                    }
                }
            }
            let mut chunk = [0u8; 8192];
            match self.stream.read(&mut chunk) {
                Ok(0) => panic!("server closed the connection"),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(_) => return None, // timeout: caller decides
            }
        }
    }
    fn read_until<F: Fn(i32, &[u8]) -> bool>(
        &mut self,
        deadline: Instant,
        pred: F,
    ) -> Option<(i32, Vec<u8>)> {
        while Instant::now() < deadline {
            if let Some((id, payload)) = self.read_packet() {
                if pred(id, &payload) {
                    return Some((id, payload));
                }
            }
        }
        None
    }
}

fn handshake(proto: i32, next_state: i32) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, proto);
    write_string(&mut p, "localhost");
    p.extend_from_slice(&25565u16.to_be_bytes());
    write_varint(&mut p, next_state);
    p
}

#[test]
fn vanilla_189_status_login_chunks_movement_keepalive_chat() {
    let dir = std::env::temp_dir().join(format!("mc-rust-vanilla189-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = ServerConfig::default();
    cfg.bind = "127.0.0.1:0".into();
    cfg.seed = Some(42);
    cfg.version = TargetVersion::Legacy189;
    cfg.gamemode = GameMode::Survival;
    cfg.world_path = dir;
    cfg.view_distance = 2;
    cfg.lan_announce = false;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = serve_with_ready(cfg, Some(tx));
    });
    let addr = rx.recv_timeout(Duration::from_secs(10)).expect("server ready");
    let connect = || {
        let s = TcpStream::connect(addr).unwrap();
        s.set_nodelay(true).unwrap();
        s.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        Raw { stream: s, buf: Vec::new() }
    };

    // ---- Status flow (server list ping) ----
    {
        let mut c = connect();
        c.send(0x00, &handshake(47, 1));
        c.send(0x00, &[]);
        let (id, payload) = c
            .read_until(Instant::now() + Duration::from_secs(10), |id, _| id == 0x00)
            .expect("status response");
        assert_eq!(id, 0x00);
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let json = r.string();
        assert!(json.contains("\"protocol\":47"), "status json: {json}");
        assert!(json.contains("1.8.9"), "status json: {json}");
        // Ping -> Pong echoes the payload.
        let mut ping = Vec::new();
        ping.extend_from_slice(&0x1122_3344_5566_7788i64.to_be_bytes());
        c.send(0x01, &ping);
        let (_, payload) = c
            .read_until(Instant::now() + Duration::from_secs(10), |id, _| id == 0x01)
            .expect("pong");
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        assert_eq!(r.i64be(), 0x1122_3344_5566_7788);
    }

    // ---- Login flow ----
    let mut c = connect();
    c.send(0x00, &handshake(47, 2));
    let mut login = Vec::new();
    write_string(&mut login, "VanillaTester");
    c.send(0x00, &login);

    // Login Success (0x02): UUID as dashed string + username
    // (the real 1.8.9 format — verified against the vanilla
    // client, which rejects the raw-16-byte form).
    let (_, payload) = c
        .read_until(Instant::now() + Duration::from_secs(10), |id, _| id == 0x02)
        .expect("login success");
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let uuid = r.string();
        assert_eq!(uuid.len(), 36, "dashed UUID string: {uuid}");
        assert_eq!(r.string(), "VanillaTester");
    }
    // Join Game (0x01).
    let (_, payload) = c
        .read_until(Instant::now() + Duration::from_secs(10), |id, _| id == 0x01)
        .expect("join game");
    let mut spawn_pos = (0.0f64, 0.0f64, 0.0f64);
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let eid = r.i32be();
        assert!(eid > 0, "entity id should be positive");
        // Real 1.8.9 order: dimension-type byte (hardcore bit),
        // dimension id byte, gamemode, max players, difficulty
        // string, reduced-debug bool.
        assert_eq!(r.u8(), 0, "overworld dimension type");
        assert_eq!(r.u8(), 0, "overworld dimension id");
        let _gamemode = r.u8();
        let _max = r.u8();
        assert_eq!(r.string(), "NORMAL");
        let _ = r.bool_();
    }
    // Player Position And Look (0x08).
    let (_, payload) = c
        .read_until(Instant::now() + Duration::from_secs(10), |id, _| id == 0x08)
        .expect("position and look");
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        spawn_pos = (r.f64be(), r.f64be(), r.f64be());
        let _yaw = r.f32be();
        let _pitch = r.f32be();
        let _ground = r.bool_();
        assert!(spawn_pos.1 > 20.0 && spawn_pos.1 < 200.0, "spawn y={}", spawn_pos.1);
    }
    // Chunk Data (0x21) with a non-empty section bitmask.
    let (_, payload) = c
        .read_until(Instant::now() + Duration::from_secs(15), |id, _| id == 0x21)
        .expect("chunk data");
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let _cx = r.i32be();
        let _cz = r.i32be();
        assert_eq!(r.u8(), 1, "ground-up continuous");
        let mask = r.i16be();
        assert_ne!(mask, 0, "chunk must contain sections");
        let size = r.varint() as usize;
        // Size covers sections + light + biome array (1.8.9 layout).
        assert_eq!(size, r.b.len() - r.p, "chunk size must cover the rest");
    }

    // Movement: Player Position and Look +2x, then expect movement
    // to be accepted (no kick) and a keepalive within ~12s.
    let mut mv = Vec::new();
    mv.extend_from_slice(&(spawn_pos.0 + 2.0).to_be_bytes());
    mv.extend_from_slice(&spawn_pos.1.to_be_bytes());
    mv.extend_from_slice(&spawn_pos.2.to_be_bytes());
    mv.extend_from_slice(&90.0f32.to_be_bytes());
    mv.extend_from_slice(&0.0f32.to_be_bytes());
    mv.push(1);
    c.send(0x05, &mv);

    // Chat round-trip through the shared chat pipeline.
    let mut chat = Vec::new();
    write_string(&mut chat, "hello from raw vanilla");
    c.send(0x01, &chat);
    let (_, payload) = c
        .read_until(Instant::now() + Duration::from_secs(12), |id, p| {
            id == 0x02 && String::from_utf8_lossy(p).contains("hello from raw vanilla")
        })
        .expect("chat echo");
    let mut r = P { b: &payload, p: 0 };
    let _ = r.varint();
    assert!(r.string().contains("hello from raw vanilla"));

    // KeepAlive (0x00) arrives ~every 10s; answer it like a client.
    let (_, payload) = c
        .read_until(Instant::now() + Duration::from_secs(15), |id, _| id == 0x00)
        .expect("keepalive");
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let kid = r.varint();
        assert!(kid > 0);
        let mut reply = Vec::new();
        write_varint(&mut reply, kid);
        c.send(0x00, &reply);
    }

    // ---- 26.4 (protocol 778) status still answers on this server ----
    // (Full 778 login/play is covered by tests/vanilla264.rs.)
    {
        let mut c = connect();
        c.send(0x00, &handshake(778, 1));
        c.send(0x00, &[]);
        let (id, payload) = c
            .read_until(Instant::now() + Duration::from_secs(10), |id, _| id == 0x00)
            .expect("778 status response");
        assert_eq!(id, 0x00);
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let json = r.string();
        assert!(json.contains("\"protocol\":778"), "status json: {json}");
        assert!(json.contains("26.4"), "status json: {json}");
    }
}
