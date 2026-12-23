//! Raw vanilla-client furnace GUI test for both wire adapters.
//!
//! Each protocol (1.8.9 and 26.4) gets a creative player who:
//! gives themselves a furnace through the creative-menu slot
//! packet, places it on the terrain, opens it (Use Item On /
//! Block Placement on the furnace block), moves cobblestone into
//! the input slot and planks into the fuel slot through real
//! container-click packets, then observes the
//! server-authoritative smelting output (stone) arriving in the
//! output slot — and closes/reopens the GUI cleanly.

use minecraft_common::player::GameMode;
use minecraft_common::version::TargetVersion;
use minecraft_common::worldgen::terrain_height;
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

/// slot189 bytes for a plain stack (no NBT).
fn slot189(id: i16, count: u8) -> Vec<u8> {
    let mut b = Vec::new();
    if id < 0 {
        b.extend_from_slice(&(-1i16).to_be_bytes());
    } else {
        b.extend_from_slice(&id.to_be_bytes());
        b.push(count);
        b.extend_from_slice(&0i16.to_be_bytes());
        b.push(0);
    }
    b
}

/// Modern slot bytes for a plain stack (no components).
fn slot264(item: i32, count: i32) -> Vec<u8> {
    let mut b = Vec::new();
    if count <= 0 {
        write_varint(&mut b, 0);
    } else {
        write_varint(&mut b, count);
        write_varint(&mut b, item);
        write_varint(&mut b, 0);
        write_varint(&mut b, 0);
    }
    b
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
            1 => { self.take(1); }
            2 => { self.take(2); }
            3 | 5 => { self.take(4); }
            4 | 6 => { self.take(8); }
            7 => { let n = self.i32be().max(0) as usize; self.take(n); }
            8 => { let n = self.u16be() as usize; self.take(n); }
            9 => {
                let elem = self.u8();
                let n = self.i32be().max(0);
                for _ in 0..n { self.skip_nbt_value(elem); }
            }
            10 => self.skip_nbt_payload(),
            11 => { let n = self.i32be().max(0) as usize; self.take(n * 4); }
            12 => { let n = self.i32be().max(0) as usize; self.take(n * 8); }
            other => panic!("bad nbt tag {other}"),
        }
    }
    fn skip_nbt_payload(&mut self) {
        loop {
            let tag = self.u8();
            if tag == 0 { return; }
            let nlen = self.u16be() as usize;
            self.take(nlen);
            self.skip_nbt_value(tag);
        }
    }
    /// (legacy item id, count); id -1 = empty.
    fn slot189(&mut self) -> (i16, i32) {
        let id = self.i16be();
        if id < 0 {
            return (-1, 0);
        }
        let count = self.u8() as i32;
        let _dmg = self.i16be();
        let tag = self.u8();
        if tag == 10 {
            self.skip_nbt_payload();
        } else {
            assert_eq!(tag, 0, "unexpected slot nbt tag");
        }
        (id, count)
    }
    /// (modern item id, count); id -1 = empty.
    fn slot264(&mut self) -> (i32, i32) {
        let count = self.varint();
        if count <= 0 {
            return (-1, 0);
        }
        let item = self.varint();
        assert_eq!(self.varint(), 0, "components to add");
        assert_eq!(self.varint(), 0, "components to remove");
        (item, count)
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

fn start_server(tag: &str, version: TargetVersion) -> std::net::SocketAddr {
    let dir = std::env::temp_dir().join(format!("mc-rust-furnace-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = ServerConfig::default();
    cfg.bind = "127.0.0.1:0".into();
    cfg.seed = Some(42);
    cfg.version = version;
    cfg.gamemode = GameMode::Creative;
    cfg.world_path = dir;
    cfg.view_distance = 2;
    cfg.lan_announce = false;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = serve_with_ready(cfg, Some(tx));
    });
    rx.recv_timeout(Duration::from_secs(10)).expect("server ready")
}

fn connect(addr: std::net::SocketAddr) -> Raw {
    let s = TcpStream::connect(addr).unwrap();
    s.set_nodelay(true).unwrap();
    s.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    Raw { stream: s, buf: Vec::new() }
}

fn dl(secs: u64) -> Instant {
    Instant::now() + Duration::from_secs(secs)
}

/// Ground-block candidates next to spawn (same-height first).
fn furnace_candidates(spawn: (f64, f64, f64)) -> Vec<(i32, i32, i32)> {
    let bx = spawn.0.floor() as i32;
    let bz = spawn.2.floor() as i32;
    let ground_spawn = spawn.1.floor() as i32 - 1;
    let offsets = [(2, 0), (0, 2), (-2, 0), (0, -2), (3, 0), (0, 3), (-3, 0), (0, -3)];
    let mut same: Vec<(i32, i32, i32)> = Vec::new();
    let mut rest: Vec<(i32, i32, i32)> = Vec::new();
    for (dx, dz) in offsets {
        let (x, z) = (bx + dx, bz + dz);
        let gy = terrain_height(42, x, z);
        if gy == ground_spawn {
            same.push((x, gy, z));
        } else {
            rest.push((x, gy, z));
        }
    }
    same.extend(rest);
    same
}

// ------------------------------------------------------------------ //
// 1.8.9 flow
// ------------------------------------------------------------------ //

fn packet189_window_items(payload: &[u8]) -> Option<(u8, Vec<(i16, i32)>)> {
    let mut r = P { b: payload, p: 0 };
    if r.varint() != 0x30 {
        return None;
    }
    let window = r.u8();
    let count = r.i16be();
    if count < 0 || count > 512 {
        return None;
    }
    let mut slots = Vec::new();
    for _ in 0..count {
        slots.push(r.slot189());
    }
    Some((window, slots))
}

fn test_189() {
    let addr = start_server("189", TargetVersion::Legacy189);
    let mut c = connect(addr);
    c.send(0x00, &handshake(47, 2));
    let mut login = Vec::new();
    write_string(&mut login, "FurnaceDev");
    c.send(0x00, &login);
    let _ = c.wait_for(dl(15), "login success", |id, _| id == 0x02);
    let _ = c.wait_for(dl(15), "join game", |id, _| id == 0x01);
    let (_, payload) = c.wait_for(dl(15), "spawn position", |id, _| id == 0x08);
    let spawn = {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        (r.f64be(), r.f64be(), r.f64be())
    };

    // Creative menu: put a furnace stack into hotbar slot 0
    // (container slot 36), then select it.
    let mut creative = Vec::new();
    creative.extend_from_slice(&36i16.to_be_bytes());
    creative.extend_from_slice(&slot189(61, 64));
    c.send(0x10, &creative);
    let (_, payload) = c.wait_for(dl(10), "window items after creative set", |id, p| {
        id == 0x30
            && packet189_window_items(p)
                .map(|(w, s)| w == 0 && s.len() > 36 && s[36].0 == 61)
                .unwrap_or(false)
    });
    let _ = payload;
    c.send(0x09, &0i16.to_be_bytes());

    // Place the furnace on the first workable ground column.
    let mut furnace_pos: Option<(i32, i32, i32)> = None;
    for (gx, gy, gz) in furnace_candidates(spawn) {
        let cell = (gx, gy + 1, gz);
        let mut place = Vec::new();
        place.extend_from_slice(&gx.to_be_bytes());
        place.extend_from_slice(&gy.to_be_bytes());
        place.extend_from_slice(&gz.to_be_bytes());
        place.push(1); // face: top
        place.extend_from_slice(&slot189(61, 1));
        place.extend_from_slice(&[0, 0, 0]); // cursor
        c.send(0x08, &place);
        let deadline = dl(3);
        while Instant::now() < deadline {
            if let Some((id, payload)) = c.read_packet() {
                if id == 0x23 {
                    let mut r = P { b: &payload, p: 0 };
                    let _ = r.varint();
                    let x = r.i32be();
                    let y = r.u8() as i32;
                    let z = r.i32be();
                    let state = r.varint();
                    if (x, y, z) == cell && (state >> 4) == 61 {
                        furnace_pos = Some(cell);
                        break;
                    }
                }
            }
        }
        if furnace_pos.is_some() {
            break;
        }
    }
    let furnace_pos = furnace_pos.expect("furnace placement succeeded somewhere");
    let (fx, fy, fz) = furnace_pos;

    let open_furnace = |c: &mut Raw| {
        let mut place = Vec::new();
        place.extend_from_slice(&fx.to_be_bytes());
        place.extend_from_slice(&fy.to_be_bytes());
        place.extend_from_slice(&fz.to_be_bytes());
        place.push(1);
        place.extend_from_slice(&slot189(1, 1));
        place.extend_from_slice(&[0, 0, 0]);
        c.send(0x08, &place);
    };
    open_furnace(&mut c);
    let (_, payload) = c.wait_for(dl(10), "open window", |id, _| id == 0x2d);
    let win = {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let w = r.u8();
        assert_eq!(r.string(), "minecraft:furnace");
        let _title = r.string();
        assert_eq!(r.u8(), 3, "furnace slot count");
        let _entity = r.i32be();
        w
    };

    // Initial furnace window contents: hotbar slot 33 holds cobble.
    let deadline = dl(10);
    loop {
        let (_, payload) = c.wait_for(deadline, "furnace window items", |id, p| {
            id == 0x30 && packet189_window_items(p).map(|(w, _)| w == win).unwrap_or(false)
        });
        let (_, slots) = packet189_window_items(&payload).unwrap();
        assert_eq!(slots.len(), 39);
        if slots[33] == (4, 64) {
            break;
        }
        // Earlier sync raced the creative furnace set; keep waiting
        // for a fuller snapshot.
        if slots[33].0 == 4 {
            break;
        }
    }

    let click = |c: &mut Raw, slot: i16, action: i16| {
        let mut p = Vec::new();
        p.push(win);
        p.extend_from_slice(&slot.to_be_bytes());
        p.push(0); // left click
        p.extend_from_slice(&action.to_be_bytes());
        p.push(0); // mode: mouse
        p.extend_from_slice(&slot189(-1, 0));
        c.send(0x0e, &p);
        // Confirm Transaction with accepted=true.
        let (_, payload) = c.wait_for(dl(10), "confirm transaction", |id, _| id == 0x32);
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        assert_eq!(r.u8(), win);
        assert_eq!(r.i16be(), action);
        assert!(r.bool_(), "click accepted");
    };
    let furnace_slots = |c: &mut Raw| -> Vec<(i16, i32)> {
        let (_, payload) = c.wait_for(dl(10), "furnace resync", |id, p| {
            id == 0x30 && packet189_window_items(p).map(|(w, _)| w == win).unwrap_or(false)
        });
        packet189_window_items(&payload).unwrap().1
    };

    // Pick up cobblestone (hotbar internal 3 = furnace slot 33),
    // put it in the input slot (2), then planks (internal 4 =
    // furnace slot 34) into the fuel slot (1).
    click(&mut c, 33, 1);
    let slots = furnace_slots(&mut c);
    assert_eq!(slots[33], (-1, 0), "cobble picked up: {slots:?}");
    click(&mut c, 2, 2);
    let slots = furnace_slots(&mut c);
    assert_eq!(slots[2], (4, 64), "cobble in input: {slots:?}");
    click(&mut c, 34, 3);
    let _ = furnace_slots(&mut c);
    click(&mut c, 1, 4);
    let slots = furnace_slots(&mut c);
    assert_eq!(slots[1], (5, 64), "planks in fuel: {slots:?}");

    // Observe smelting: output slot 0 gains stone (legacy id 1)
    // through Set Slot packets driven by the server furnace tick.
    let deadline = dl(35);
    let mut smelted = false;
    while Instant::now() < deadline && !smelted {
        if let Some((id, payload)) = c.read_packet() {
            if id == 0x2f {
                let mut r = P { b: &payload, p: 0 };
                let _ = r.varint();
                if r.u8() == win && r.i16be() == 0 {
                    let (item, count) = r.slot189();
                    if item == 1 && count >= 1 {
                        smelted = true;
                    }
                }
            }
        }
    }
    assert!(smelted, "smelted stone observed in furnace output (1.8.9)");

    // Close and reopen: a fresh window id is assigned.
    c.send(0x0d, &[win]);
    open_furnace(&mut c);
    let (_, payload) = c.wait_for(dl(10), "reopen window", |id, _| id == 0x2d);
    let mut r = P { b: &payload, p: 0 };
    let _ = r.varint();
    assert_ne!(r.u8(), win, "reopen assigns a new window id");
    let _ = win;
}

// ------------------------------------------------------------------ //
// 26.4 flow
// ------------------------------------------------------------------ //

fn packet264_content(payload: &[u8]) -> Option<(i32, i32, Vec<(i32, i32)>, (i32, i32))> {
    let mut r = P { b: payload, p: 0 };
    if r.varint() != 0x12 {
        return None;
    }
    let window = r.varint();
    let state = r.varint();
    let count = r.varint();
    if count < 0 || count > 512 {
        return None;
    }
    let mut slots = Vec::new();
    for _ in 0..count {
        slots.push(r.slot264());
    }
    let carried = r.slot264();
    Some((window, state, slots, carried))
}

fn test_264() {
    let addr = start_server("264", TargetVersion::Modern264);
    let mut c = connect(addr);
    c.send(0x00, &handshake(778, 2));
    let uuid: [u8; 16] = [7u8; 16];
    let mut hello = Vec::new();
    write_string(&mut hello, "ModernFurn");
    hello.extend_from_slice(&uuid);
    c.send(0x00, &hello);
    let _ = c.wait_for(dl(15), "login success", |id, _| id == 0x02);
    c.send(0x03, &[]); // Login Acknowledged
    let _ = c.wait_for(dl(15), "known packs", |id, _| id == 0x0f);
    c.send(0x07, &[0]); // known packs response: none shared
    // Configuration -> Finish (0x03 in config state).
    let _ = c.wait_for(dl(15), "finish configuration", |id, _| id == 0x03);
    c.send(0x03, &[]); // acknowledge finish -> play
    let _ = c.wait_for(dl(15), "login (play)", |id, _| id == 0x32);
    let _ = c.wait_for(dl(15), "player info", |id, _| id == 0x47);
    let _ = c.wait_for(dl(15), "center chunk", |id, _| id == 0x60);
    let (_, payload) = c.wait_for(dl(15), "synchronize position", |id, _| id == 0x49);
    let spawn = {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let _tid = r.varint();
        (r.f64be(), r.f64be(), r.f64be())
    };

    // Creative menu: furnace item (316) into hotbar slot 0
    // (container slot 36), then select it.
    let mut creative = Vec::new();
    creative.extend_from_slice(&36i16.to_be_bytes());
    creative.extend_from_slice(&slot264(316, 64));
    c.send(0x39, &creative);
    let _ = c.wait_for(dl(10), "window0 content with furnace", |id, p| {
        id == 0x12
            && packet264_content(p)
                .map(|(w, _, s, _)| w == 0 && s.len() > 36 && s[36] == (316, 64))
                .unwrap_or(false)
    });
    c.send(0x36, &0i16.to_be_bytes());

    let use_on = |c: &mut Raw, pos: (i32, i32, i32), face: i32, seq: i32| {
        let mut p = Vec::new();
        write_varint(&mut p, 0); // main hand
        p.extend_from_slice(&pack_position(pos.0, pos.1, pos.2).to_be_bytes());
        write_varint(&mut p, face);
        for v in [0.5f32, 0.5, 0.5] {
            p.extend_from_slice(&v.to_be_bytes());
        }
        p.push(0); // inside block
        p.push(0); // world border hit
        write_varint(&mut p, seq);
        c.send(0x42, &p);
    };

    // Place the furnace on the first workable ground column.
    let mut furnace_pos: Option<(i32, i32, i32)> = None;
    let mut seq = 1;
    for (gx, gy, gz) in furnace_candidates(spawn) {
        let cell = (gx, gy + 1, gz);
        use_on(&mut c, (gx, gy, gz), 1, seq);
        seq += 1;
        let deadline = dl(3);
        while Instant::now() < deadline {
            if let Some((id, payload)) = c.read_packet() {
                if id == 0x08 {
                    let mut r = P { b: &payload, p: 0 };
                    let _ = r.varint();
                    let pos = unpack_position(r.i64be());
                    let state = r.varint();
                    if pos == cell && state == 4350 {
                        furnace_pos = Some(cell);
                        break;
                    }
                }
            }
        }
        if furnace_pos.is_some() {
            break;
        }
    }
    let furnace_pos = furnace_pos.expect("furnace placement succeeded somewhere");

    use_on(&mut c, furnace_pos, 1, seq);
    seq += 1;
    let (_, payload) = c.wait_for(dl(10), "open screen", |id, _| id == 0x3c);
    let win = {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let w = r.varint();
        assert_eq!(r.varint(), 14, "furnace menu type");
        assert_eq!(r.u8(), 8, "title text component string tag");
        let len = r.u16be() as usize;
        let title = String::from_utf8_lossy(&r.take(len)).into_owned();
        assert_eq!(title, "Furnace");
        w
    };

    let mut last_state: i32 = -1;
    // Initial furnace content: hotbar slot 33 holds cobblestone.
    let deadline = dl(10);
    loop {
        let (_, payload) = c.wait_for(deadline, "furnace content", |id, p| {
            id == 0x12 && packet264_content(p).map(|(w, _, _, _)| w == win).unwrap_or(false)
        });
        let (_, state, slots, _) = packet264_content(&payload).unwrap();
        last_state = state;
        if slots.len() == 39 && slots[33].0 == 35 {
            break;
        }
        if slots.len() == 39 && slots[33].0 == 35 && slots[33].1 == 64 {
            break;
        }
    }

    let click = |c: &mut Raw, slot: i16, last_state: &mut i32| {
        let mut p = Vec::new();
        write_varint(&mut p, win);
        write_varint(&mut p, *last_state);
        p.extend_from_slice(&slot.to_be_bytes());
        p.push(0); // left button
        write_varint(&mut p, 0); // mode: mouse
        write_varint(&mut p, 0); // changed slots: none
        p.push(0); // carried hashed slot: empty
        c.send(0x12, &p);
        let deadline = dl(10);
        loop {
            let (_, payload) = c.wait_for(deadline, "furnace click resync", |id, p| {
                id == 0x12 && packet264_content(p).map(|(w, _, _, _)| w == win).unwrap_or(false)
            });
            let (_, state, slots, carried) = packet264_content(&payload).unwrap();
            *last_state = state;
            if slots.len() == 39 {
                return (slots, carried);
            }
        }
    };

    // Pick up cobblestone (slot 33), put it in the input slot (0),
    // then planks (slot 34) into the fuel slot (1).
    let (slots, carried) = click(&mut c, 33, &mut last_state);
    assert_eq!(slots[33], (-1, 0), "cobble picked up: {slots:?}");
    assert_eq!(carried, (35, 64), "cobble on cursor: {carried:?}");
    let (slots, carried) = click(&mut c, 0, &mut last_state);
    assert_eq!(slots[0], (35, 64), "cobble in input: {slots:?}");
    assert_eq!(carried, (-1, 0));
    let _ = click(&mut c, 34, &mut last_state);
    let (slots, _) = click(&mut c, 1, &mut last_state);
    assert_eq!(slots[1], (36, 64), "planks in fuel: {slots:?}");

    // Observe smelting: output slot 2 gains stone (modern item 1)
    // through Set Container Slot packets from the furnace tick.
    let deadline = dl(35);
    let mut smelted = false;
    while Instant::now() < deadline && !smelted {
        if let Some((id, payload)) = c.read_packet() {
            if id == 0x14 {
                let mut r = P { b: &payload, p: 0 };
                let _ = r.varint();
                let w = r.varint();
                let _state = r.varint();
                let slot = r.i16be();
                if w == win && slot == 2 {
                    let (item, count) = r.slot264();
                    if item == 1 && count >= 1 {
                        smelted = true;
                    }
                }
            } else if id == 0x12 {
                if let Some((w, _, slots, _)) = packet264_content(&payload) {
                    if w == win && slots.len() == 39 && slots[2] == (1, 1) {
                        smelted = true;
                    }
                }
            }
        }
    }
    assert!(smelted, "smelted stone observed in furnace output (26.4)");

    // Close and reopen: a fresh window id is assigned.
    let mut close = Vec::new();
    write_varint(&mut close, win);
    c.send(0x13, &close);
    use_on(&mut c, furnace_pos, 1, seq);
    let (_, payload) = c.wait_for(dl(10), "reopen screen", |id, _| id == 0x3c);
    let mut r = P { b: &payload, p: 0 };
    let _ = r.varint();
    assert_ne!(r.varint(), win, "reopen assigns a new window id");
}

#[test]
fn furnace_gui_189_and_264() {
    test_189();
    test_264();
}
