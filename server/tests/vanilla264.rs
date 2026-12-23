//! Raw Minecraft Java 26.4 (protocol 778) wire test against the
//! Rust server: status/ping, offline login (Login Start ->
//! Login Success -> Login Acknowledged), the Configuration phase
//! (Known Packs negotiation, synchronized Registry Data, Feature
//! Flags, Finish Configuration), Login (play), Player Info,
//! Synchronize Player Position, Chunk Data and Update Light,
//! movement, mining (Player Action), chat and keepalive — all as
//! hand-built VarInt-framed packets.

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

fn pack_position(x: i32, y: i32, z: i32) -> i64 {
    (((x & 0x3ff_ffff) as i64) << 38) | (((z & 0x3ff_ffff) as i64) << 12) | ((y & 0xfff) as i64)
}

fn unpack_position(v: i64) -> (i32, i32, i32) {
    ((v >> 38) as i32, ((v << 52) >> 52) as i32, ((v << 26) >> 38) as i32)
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
    fn u16be(&mut self) -> u16 {
        let v = u16::from_be_bytes([self.b[self.p], self.b[self.p + 1]]);
        self.p += 2;
        v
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
    fn skip_nbt_value(&mut self, tag: u8) {
        match tag {
            1 => {
                self.take(1);
            }
            2 => {
                self.take(2);
            }
            3 | 5 => {
                self.take(4);
            }
            4 | 6 => {
                self.take(8);
            }
            7 => {
                let n = self.i32be();
                self.take(n.max(0) as usize);
            }
            8 => {
                let n = self.u16be() as usize;
                self.take(n);
            }
            9 => {
                let elem = self.u8();
                let n = self.i32be();
                for _ in 0..n.max(0) {
                    self.skip_nbt_value(elem);
                }
            }
            10 => self.skip_nbt_compound(),
            11 => {
                let n = self.i32be();
                self.take(n.max(0) as usize * 4);
            }
            12 => {
                let n = self.i32be();
                self.take(n.max(0) as usize * 8);
            }
            other => panic!("bad nbt tag {other}"),
        }
    }
    fn skip_nbt_compound(&mut self) {
        loop {
            let tag = self.u8();
            if tag == 0 {
                return;
            }
            let nlen = self.u16be() as usize;
            self.take(nlen);
            self.skip_nbt_value(tag);
        }
    }
    /// Skip one unnamed root NBT tag (type byte + payload).
    fn skip_nbt_root(&mut self) {
        let tag = self.u8();
        assert_eq!(tag, 10, "registry entries must be compound NBT");
        self.skip_nbt_compound();
    }
}

fn try_varint(buf: &[u8]) -> Option<(i32, usize)> {
    let mut result: i32 = 0;
    let mut shift = 0;
    for (i, byte) in buf.iter().enumerate() {
        result |= (((byte & 0x7f) as i32) << shift) as i32;
        if byte & 0x80 == 0 {
            return Some((result, i + 1));
        }
        shift += 7;
        if shift > 28 {
            return None;
        }
    }
    None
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
    fn read_packet(&mut self) -> Option<(i32, Vec<u8>)> {
        loop {
            if let Some((len, header)) = try_varint(&self.buf) {
                if len >= 0 && self.buf.len() >= header + len as usize {
                    let payload = self.buf[header..header + len as usize].to_vec();
                    self.buf.drain(..header + len as usize);
                    let mut pr = P { b: &payload, p: 0 };
                    let id = pr.varint();
                    return Some((id, payload));
                }
            }
            let mut chunk = [0u8; 16384];
            match self.stream.read(&mut chunk) {
                Ok(0) => panic!("server closed the connection"),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(_) => return None,
            }
        }
    }
    fn wait_for<F: Fn(i32, &[u8]) -> bool>(
        &mut self,
        deadline: Instant,
        what: &str,
        pred: F,
    ) -> (i32, Vec<u8>) {
        while Instant::now() < deadline {
            if let Some((id, payload)) = self.read_packet() {
                if pred(id, &payload) {
                    return (id, payload);
                }
            }
        }
        panic!("timed out waiting for {what}");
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

fn skip_container(r: &mut P) -> u8 {
    let bpe = r.u8();
    match bpe {
        0 => {
            r.varint();
        }
        4 => {
            let n = r.varint();
            for _ in 0..n {
                r.varint();
            }
            r.take(256 * 8);
        }
        15 => {
            r.take(1024 * 8);
        }
        other => panic!("unexpected bits-per-entry {other}"),
    }
    bpe
}

fn parse_chunk_packet(payload: &[u8]) -> i32 {
    let mut r = P { b: payload, p: 0 };
    assert_eq!(r.varint(), 0x2e, "chunk data id");
    let _cx = r.i32be();
    let _cz = r.i32be();
    assert_eq!(r.varint(), 0, "heightmaps");
    let size = r.varint() as usize;
    let data_start = r.p;
    let mut non_air: i32 = 0;
    for _section in 0..16 {
        non_air += r.i16be() as i32; // block count
        let _fluids = r.i16be();
        skip_container(&mut r); // blocks
        skip_container(&mut r); // biomes (single-valued)
    }
    assert_eq!(r.p - data_start, size, "section data size field");
    assert_eq!(r.varint(), 0, "block entities");
    // Light data: 4 bitsets then sky/block light arrays.
    let mut sky_arrays = -1i32;
    for (i, which) in ["sky mask", "block mask", "empty sky", "empty block"].iter().enumerate() {
        let n = r.varint();
        for _ in 0..n {
            r.i64be();
        }
        if i == 0 {
            assert_eq!(n, 1, "{which} longs");
        } else if i < 2 {
            assert_eq!(n, 1, "{which} longs");
        } else {
            assert_eq!(n, 0, "{which} longs");
        }
    }
    for pass in 0..2 {
        let count = r.varint();
        if pass == 0 {
            sky_arrays = count;
        }
        assert_eq!(count, 16, "light arrays per pass");
        for _ in 0..count {
            let len = r.varint() as usize;
            assert_eq!(len, 2048);
            r.take(len);
        }
    }
    assert_eq!(r.p, payload.len(), "chunk packet fully consumed");
    assert_eq!(sky_arrays, 16);
    non_air
}

#[test]
fn vanilla_264_status_login_configuration_play() {
    let dir = std::env::temp_dir().join(format!("mc-rust-vanilla264-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = ServerConfig::default();
    cfg.bind = "127.0.0.1:0".into();
    cfg.seed = Some(42);
    cfg.version = TargetVersion::Modern264;
    cfg.gamemode = GameMode::Creative;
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
    let dl = || Instant::now() + Duration::from_secs(15);

    // ---- Status flow (protocol 778) ----
    {
        let mut c = connect();
        c.send(0x00, &handshake(778, 1));
        c.send(0x00, &[]);
        let (_, payload) = c.wait_for(dl(), "status response", |id, _| id == 0x00);
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let json = r.string();
        assert!(json.contains("\"protocol\":778"), "status json: {json}");
        assert!(json.contains("26.4"), "status json: {json}");
        let mut ping = Vec::new();
        ping.extend_from_slice(&0x0102_0304_0506_0708i64.to_be_bytes());
        c.send(0x01, &ping);
        let (_, payload) = c.wait_for(dl(), "pong", |id, _| id == 0x01);
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        assert_eq!(r.i64be(), 0x0102_0304_0506_0708);
    }

    // ---- Login flow ----
    let mut c = connect();
    c.send(0x00, &handshake(778, 2));
    let client_uuid: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x46, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];
    let mut hello = Vec::new();
    write_string(&mut hello, "ModernTester");
    hello.extend_from_slice(&client_uuid);
    c.send(0x00, &hello); // Login Start

    // Login Success (0x02): Game Profile { UUID, name, properties }.
    let (_, payload) = c.wait_for(dl(), "login success", |id, _| id == 0x02);
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        assert_eq!(r.take(16).as_slice(), client_uuid.as_slice());
        assert_eq!(r.string(), "ModernTester");
        assert_eq!(r.varint(), 0, "profile properties");
        assert_eq!(r.p, payload.len());
    }
    c.send(0x03, &[]); // Login Acknowledged -> Configuration state

    // Known Packs (clientbound config 0x0f).
    let (_, payload) = c.wait_for(dl(), "known packs", |id, _| id == 0x0f);
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        assert_eq!(r.varint(), 1);
        assert_eq!(r.string(), "minecraft");
        assert_eq!(r.string(), "core");
        assert_eq!(r.string(), "5136");
    }
    c.send(0x07, &[0]); // Known Packs (serverbound): no shared packs

    // Configuration bundle: registries, feature flags, finish.
    let mut got_dim_types: Vec<String> = Vec::new();
    let mut got_biomes: Vec<String> = Vec::new();
    let mut got_features = false;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let (id, payload) = c.wait_for(deadline, "configuration bundle", |id, _| {
            id == 0x07 || id == 0x0d || id == 0x03
        });
        if id == 0x03 {
            break; // Finish Configuration
        }
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        if id == 0x0d {
            let n = r.varint();
            for _ in 0..n {
                if r.string() == "minecraft:vanilla" {
                    got_features = true;
                }
            }
            continue;
        }
        // Registry Data (0x07).
        let registry = r.string();
        let count = r.varint();
        assert!(count > 0, "registry {registry} must not be empty");
        for _ in 0..count {
            let entry = r.string();
            assert!(r.bool_(), "entry {entry} must carry inline NBT data");
            r.skip_nbt_root();
            match registry.as_str() {
                "minecraft:dimension_type" => got_dim_types.push(entry),
                "minecraft:worldgen/biome" => got_biomes.push(entry),
                _ => {}
            }
        }
        assert_eq!(r.p, payload.len(), "registry packet {registry} consumed");
    }
    assert!(got_features, "minecraft:vanilla feature flag expected");
    assert_eq!(
        got_dim_types,
        ["minecraft:overworld", "minecraft:the_nether", "minecraft:the_end"]
    );
    assert!(got_biomes.contains(&"minecraft:plains".to_string()), "biomes: {got_biomes:?}");
    assert!(
        got_biomes.contains(&"minecraft:nether_wastes".to_string()),
        "biomes: {got_biomes:?}"
    );

    c.send(0x03, &[]); // Acknowledge Finish Configuration -> Play

    // Login (play) (0x32).
    let (_, payload) = c.wait_for(dl(), "login (play)", |id, _| id == 0x32);
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        assert!(r.i32be() > 0, "entity id");
        assert!(!r.bool_(), "not hardcore");
        let dims: Vec<String> = (0..r.varint()).map(|_| r.string()).collect();
        assert!(dims.contains(&"minecraft:overworld".to_string()), "dims: {dims:?}");
        assert!(dims.contains(&"minecraft:the_nether".to_string()), "dims: {dims:?}");
        assert!(r.varint() > 0, "max players");
        assert_eq!(r.varint(), 2, "view distance");
        assert_eq!(r.varint(), 2, "simulation distance");
        assert!(!r.bool_(), "reduced debug info");
        assert!(r.bool_(), "respawn screen enabled");
        assert!(!r.bool_(), "limited crafting off");
        assert_eq!(r.varint(), 0, "dimension type: overworld");
        assert_eq!(r.string(), "minecraft:overworld");
        let _hashed_seed = r.i64be();
        assert_eq!(r.varint(), 1, "creative game mode");
        assert_eq!(r.varint(), 0, "previous game mode undefined");
        assert!(!r.bool_(), "not debug");
        assert!(!r.bool_(), "not flat");
        assert!(!r.bool_(), "no death location");
        assert_eq!(r.varint(), 0, "portal cooldown");
        assert_eq!(r.varint(), 64, "sea level");
        assert!(!r.bool_(), "secure chat not enforced (offline)");
        assert!(!r.bool_(), "offline mode");
        assert_eq!(r.p, payload.len(), "login (play) fully consumed");
    }

    // Player Info Update (0x47) for self.
    let (_, payload) = c.wait_for(dl(), "player info update", |id, _| id == 0x47);
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let actions = r.u8();
        assert_eq!(actions & 0x01, 0x01, "add-player action present");
        assert_eq!(r.varint(), 1, "one player entry");
        let _uuid = r.take(16);
        assert_eq!(r.string(), "ModernTester");
        assert_eq!(r.varint(), 0, "profile properties");
        if actions & 0x04 != 0 {
            assert_eq!(r.varint(), 1, "creative");
        }
        if actions & 0x08 != 0 {
            assert!(r.bool_(), "listed");
        }
        if actions & 0x10 != 0 {
            let _ping = r.varint();
        }
        if actions & 0x80 != 0 {
            let _hat = r.bool_();
        }
    }

    // Set Center Chunk (0x60), then Synchronize Player Position (0x49).
    let _ = c.wait_for(dl(), "set center chunk", |id, _| id == 0x60);
    let (_, payload) = c.wait_for(dl(), "synchronize position", |id, _| id == 0x49);
    let mut spawn = (0.0f64, 0.0f64, 0.0f64);
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        assert!(r.varint() > 0, "teleport id");
        spawn = (r.f64be(), r.f64be(), r.f64be());
        let _vel = (r.f64be(), r.f64be(), r.f64be());
        let _yaw = r.f32be();
        let _pitch = r.f32be();
        assert_eq!(r.i32be(), 0, "teleport flags absolute");
        assert_eq!(r.p, payload.len());
        assert!(spawn.1 > 20.0 && spawn.1 < 200.0, "spawn y={}", spawn.1);
    }

    // Chunk Data and Update Light (0x2e) with parseable sections/light.
    let (_, payload) = c.wait_for(dl(), "chunk data", |id, _| id == 0x2e);
    let non_air = parse_chunk_packet(&payload);
    assert!(non_air > 0, "chunk must contain terrain");

    // Movement: Set Player Position and Rotation (0x1f) +2x.
    let mut mv = Vec::new();
    mv.extend_from_slice(&(spawn.0 + 2.0).to_be_bytes());
    mv.extend_from_slice(&spawn.1.to_be_bytes());
    mv.extend_from_slice(&spawn.2.to_be_bytes());
    mv.extend_from_slice(&90.0f32.to_be_bytes());
    mv.extend_from_slice(&0.0f32.to_be_bytes());
    mv.push(1); // on ground
    c.send(0x1f, &mv);

    // Mining: Player Action (0x29) start+finish on the block below
    // the feet (creative: instant break -> Block Update to air).
    let bx = spawn.0.floor() as i32;
    let by = spawn.1.floor() as i32;
    let bz = spawn.2.floor() as i32;
    let below = (bx, by - 1, bz);
    for (status, seq) in [(0i32, 1i32), (2, 2)] {
        let mut p = Vec::new();
        write_varint(&mut p, status);
        p.extend_from_slice(&pack_position(below.0, below.1, below.2).to_be_bytes());
        p.push(1); // face: top
        write_varint(&mut p, seq);
        c.send(0x29, &p);
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let (_, payload) = c.wait_for(deadline, "block update (mined)", |id, _| id == 0x08);
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let pos = unpack_position(r.i64be());
        let state = r.varint();
        if pos == below && state == 0 {
            break;
        }
    }

    // Chat Message (0x09) -> System Chat Message (0x7c) echo.
    let mut chat = Vec::new();
    write_string(&mut chat, "hello from 26.4");
    chat.extend_from_slice(&1_700_000_000_000i64.to_be_bytes()); // timestamp
    chat.extend_from_slice(&42i64.to_be_bytes()); // salt
    chat.push(0); // no signature
    write_varint(&mut chat, 0); // message count
    chat.extend_from_slice(&[0, 0, 0]); // acknowledged bitset (20 bits)
    chat.push(0); // checksum
    c.send(0x09, &chat);
    let (_, payload) = c.wait_for(dl(), "system chat echo", |id, p| {
        id == 0x7c && String::from_utf8_lossy(p).contains("hello from 26.4")
    });
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        assert_eq!(r.u8(), 8, "text component is an NBT string tag");
        let len = r.u16be() as usize;
        let text = String::from_utf8_lossy(&r.take(len)).into_owned();
        assert!(text.contains("ModernTester"), "chat text: {text}");
        assert!(text.contains("hello from 26.4"), "chat text: {text}");
        assert!(!r.bool_(), "not overlay");
    }

    // KeepAlive (play clientbound 0x2d): Long id; answer with the
    // serverbound keepalive (0x1c).
    let (_, payload) = c.wait_for(
        Instant::now() + Duration::from_secs(20),
        "keepalive",
        |id, _| id == 0x2d,
    );
    {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let kid = r.i64be();
        assert!(kid > 0, "keepalive id");
        c.send(0x1c, &kid.to_be_bytes());
    }
}
