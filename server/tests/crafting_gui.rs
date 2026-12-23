//! Raw vanilla-client crafting-table test for both wire
//! adapters (1.8.9 and 26.4): a creative player places a
//! crafting table, opens it, fills the 3x3 grid for a wooden
//! pickaxe (planks across the top row, sticks down the middle)
//! with right-click single placements, verifies the derived
//! result, closes the GUI (ingredients returned to inventory),
//! reopens, refills, takes the result through the result slot,
//! and verifies the grid is consumed - all against
//! server-authoritative state echoed in resync packets.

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
// Shared packet parsers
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

// ------------------------------------------------------------------ //
// 1.8.9 flow
// ------------------------------------------------------------------ //

fn test_189() {
    let addr = start_server("table189", TargetVersion::Legacy189);
    let mut c = connect(addr);
    c.send(0x00, &handshake(47, 2));
    let mut login = Vec::new();
    write_string(&mut login, "TableDev");
    c.send(0x00, &login);
    let _ = c.wait_for(dl(15), "login success", |id, _| id == 0x02);
    let _ = c.wait_for(dl(15), "join game", |id, _| id == 0x01);
    let (_, payload) = c.wait_for(dl(15), "spawn position", |id, _| id == 0x08);
    let spawn = {
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        (r.f64be(), r.f64be(), r.f64be())
    };

    // Creative menu: crafting table (58) in hotbar 0, sticks (280) in hotbar 1.
    for (slot, item) in [(36i16, 58i16), (37i16, 280i16)] {
        let mut creative = Vec::new();
        creative.extend_from_slice(&slot.to_be_bytes());
        creative.extend_from_slice(&slot189(item, 64));
        c.send(0x10, &creative);
    }
    let _ = c.wait_for(dl(10), "window items with table+sticks", |id, p| {
        id == 0x30
            && packet189_window_items(p)
                .map(|(w, s)| w == 0 && s.len() > 37 && s[36].0 == 58 && s[37].0 == 280)
                .unwrap_or(false)
    });
    c.send(0x09, &0i16.to_be_bytes());

    // Place the crafting table.
    let mut table_pos: Option<(i32, i32, i32)> = None;
    for (gx, gy, gz) in furnace_candidates(spawn) {
        let cell = (gx, gy + 1, gz);
        let mut place = Vec::new();
        place.extend_from_slice(&gx.to_be_bytes());
        place.extend_from_slice(&gy.to_be_bytes());
        place.extend_from_slice(&gz.to_be_bytes());
        place.push(1);
        place.extend_from_slice(&slot189(58, 1));
        place.extend_from_slice(&[0, 0, 0]);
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
                    if (x, y, z) == cell && (state >> 4) == 58 {
                        table_pos = Some(cell);
                        break;
                    }
                }
            }
        }
        if table_pos.is_some() {
            break;
        }
    }
    let (fx, fy, fz) = table_pos.expect("table placement succeeded somewhere");

    let open_table = |c: &mut Raw| {
        let mut place = Vec::new();
        place.extend_from_slice(&fx.to_be_bytes());
        place.extend_from_slice(&fy.to_be_bytes());
        place.extend_from_slice(&fz.to_be_bytes());
        place.push(1);
        place.extend_from_slice(&slot189(1, 1));
        place.extend_from_slice(&[0, 0, 0]);
        c.send(0x08, &place);
        let (_, payload) = c.wait_for(dl(10), "open crafting window", |id, _| id == 0x2d);
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let w = r.u8();
        assert_eq!(r.string(), "minecraft:crafting_table");
        let _title = r.string();
        assert_eq!(r.u8(), 10, "crafting slot count");
        let _entity = r.i32be();
        w
    };
    let win = open_table(&mut c);

    let slots189 = |c: &mut Raw, window: u8, count: usize| -> Vec<(i16, i32)> {
        let (_, payload) = c.wait_for(dl(10), "window items resync", |id, p| {
            id == 0x30 && packet189_window_items(p).map(|(w, s)| w == window && s.len() == count).unwrap_or(false)
        });
        packet189_window_items(&payload).unwrap().1
    };
    let mut action189 = 0i16;
    let click189 = |c: &mut Raw, window: u8, slot: i16, right: bool, action: &mut i16| -> bool {
        *action += 1;
        let mut p = Vec::new();
        p.push(window);
        p.extend_from_slice(&slot.to_be_bytes());
        p.push(right as u8);
        p.extend_from_slice(&action.to_be_bytes());
        p.push(0); // mode: mouse
        p.extend_from_slice(&slot189(-1, 0));
        c.send(0x0e, &p);
        let (_, payload) = c.wait_for(dl(10), "confirm transaction", |id, _| id == 0x32);
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        assert_eq!(r.u8(), window);
        assert_eq!(r.i16be(), *action);
        r.bool_()
    };
    // Fill the pickaxe pattern (window slots): planks in 1,2,3;
    // sticks in 5,8. Planks live at hotbar slot 41, sticks at 38.
    let fill189 = |c: &mut Raw, win: u8, action: &mut i16| {
        assert!(click189(c, win, 41, false, action));
        let _ = slots189(c, win, 46);
        for slot in [1i16, 2, 3] {
            assert!(click189(c, win, slot, true, action));
            let _ = slots189(c, win, 46);
        }
        assert!(click189(c, win, 41, false, action));
        let _ = slots189(c, win, 46);
        assert!(click189(c, win, 38, false, action));
        let _ = slots189(c, win, 46);
        for slot in [5i16, 8] {
            assert!(click189(c, win, slot, true, action));
            let _ = slots189(c, win, 46);
        }
        assert!(click189(c, win, 38, false, action));
        slots189(c, win, 46)
    };

    let slots = slots189(&mut c, win, 46);
    assert_eq!(slots[41], (5, 64), "planks in hotbar view: {slots:?}");
    assert_eq!(slots[38], (280, 64), "sticks in hotbar view");

    // Forged window id is rejected.
    assert!(!click189(&mut c, 99, 1, false, &mut action189));

    let slots = fill189(&mut c, win, &mut action189);
    assert_eq!(slots[0], (274, 1), "pickaxe result derived: {slots:?}");
    assert_eq!(slots[1], (5, 1));
    assert_eq!(slots[2], (5, 1));
    assert_eq!(slots[3], (5, 1));
    assert_eq!(slots[5], (280, 1));
    assert_eq!(slots[8], (280, 1));

    // Closing returns the grid ingredients to the inventory.
    c.send(0x0d, &[win]);
    std::thread::sleep(Duration::from_millis(200));
    let win2 = open_table(&mut c);
    assert_ne!(win2, win);
    let slots = slots189(&mut c, win2, 46);
    assert_eq!(slots[0], (-1, 0), "result empty after close-return");
    for i in 1..=9 {
        assert_eq!(slots[i], (-1, 0), "grid slot {i} returned on close");
    }
    assert_eq!(slots[41], (5, 64), "planks merged back");
    assert_eq!(slots[38], (280, 64), "sticks merged back");

    // Refill and take the result; collect resync + cursor together.
    let slots = fill189(&mut c, win2, &mut action189);
    assert_eq!(slots[0], (274, 1));
    assert!(click189(&mut c, win2, 0, false, &mut action189));
    let mut got_slots: Option<Vec<(i16, i32)>> = None;
    let mut got_cursor: Option<(i16, i32)> = None;
    let deadline = dl(10);
    while (got_slots.is_none() || got_cursor.is_none()) && Instant::now() < deadline {
        if let Some((id, payload)) = c.read_packet() {
            if id == 0x30 {
                if let Some((w, s)) = packet189_window_items(&payload) {
                    if w == win2 && s.len() == 46 {
                        got_slots = Some(s);
                    }
                }
            } else if id == 0x2f && got_cursor.is_none() {
                let mut r = P { b: &payload, p: 0 };
                let _ = r.varint();
                if r.u8() == 255 {
                    let _slot = r.i16be();
                    got_cursor = Some(r.slot189());
                }
            }
        }
    }
    assert_eq!(got_cursor, Some((274, 1)), "pickaxe taken from result");
    let slots = got_slots.expect("table resync after craft");
    for i in 1..=9 {
        assert_eq!(slots[i], (-1, 0), "grid slot {i} consumed");
    }
    assert_eq!(slots[0], (-1, 0), "result empty after craft");
}

// ------------------------------------------------------------------ //
// 26.4 flow
// ------------------------------------------------------------------ //

fn test_264() {
    let addr = start_server("table264", TargetVersion::Modern264);
    let mut c = connect(addr);
    c.send(0x00, &handshake(778, 2));
    let mut hello = Vec::new();
    write_string(&mut hello, "ModernTable");
    hello.extend_from_slice(&[11u8; 16]);
    c.send(0x00, &hello);
    let _ = c.wait_for(dl(15), "login success", |id, _| id == 0x02);
    c.send(0x03, &[]);
    let _ = c.wait_for(dl(15), "known packs", |id, _| id == 0x0f);
    c.send(0x07, &[0]);
    let _ = c.wait_for(dl(15), "finish configuration", |id, _| id == 0x03);
    c.send(0x03, &[]);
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

    // Creative menu: crafting table (314) in hotbar 0, sticks (879) in hotbar 1.
    for (slot, item) in [(36i16, 314i32), (37i16, 879i32)] {
        let mut creative = Vec::new();
        creative.extend_from_slice(&slot.to_be_bytes());
        creative.extend_from_slice(&slot264(item, 64));
        c.send(0x39, &creative);
    }
    let _ = c.wait_for(dl(10), "window0 content with table+sticks", |id, p| {
        id == 0x12
            && packet264_content(p)
                .map(|(w, _, s, _)| w == 0 && s.len() > 37 && s[36] == (314, 64) && s[37] == (879, 64))
                .unwrap_or(false)
    });
    c.send(0x36, &0i16.to_be_bytes());

    let use_on = |c: &mut Raw, pos: (i32, i32, i32), face: i32, seq: i32| {
        let mut p = Vec::new();
        write_varint(&mut p, 0);
        p.extend_from_slice(&pack_position(pos.0, pos.1, pos.2).to_be_bytes());
        write_varint(&mut p, face);
        for v in [0.5f32, 0.5, 0.5] {
            p.extend_from_slice(&v.to_be_bytes());
        }
        p.push(0);
        p.push(0);
        write_varint(&mut p, seq);
        c.send(0x42, &p);
    };

    let mut table_pos: Option<(i32, i32, i32)> = None;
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
                    if pos == cell && state == 4332 {
                        table_pos = Some(cell);
                        break;
                    }
                }
            }
        }
        if table_pos.is_some() {
            break;
        }
    }
    let table_pos = table_pos.expect("table placement succeeded somewhere");

    let open_table = |c: &mut Raw, seq: &mut i32| -> i32 {
        use_on(c, table_pos, 1, *seq);
        *seq += 1;
        let (_, payload) = c.wait_for(dl(10), "open screen", |id, _| id == 0x3c);
        let mut r = P { b: &payload, p: 0 };
        let _ = r.varint();
        let w = r.varint();
        assert_eq!(r.varint(), 12, "crafting menu type");
        assert_eq!(r.u8(), 8);
        let len = r.u16be() as usize;
        let title = String::from_utf8_lossy(&r.take(len)).into_owned();
        assert_eq!(title, "Crafting Table");
        w
    };
    let win = open_table(&mut c, &mut seq);

    let mut last_state: i32 = -1;
    // Wait for the first matching content, then briefly drain
    // (30 ms quiet) keeping the LATEST: one click can queue an
    // inventory-sync content plus the handler's explicit resync,
    // and only the last reflects the click. A plain read timeout
    // would also work but keepalives could starve it, hence the
    // short drain window.
    let content264 = |c: &mut Raw, window: i32, count: usize, last_state: &mut i32| -> (Vec<(i32, i32)>, (i32, i32)) {
        let (_, payload) = c.wait_for(dl(10), "container content", |id, p| {
            id == 0x12 && packet264_content(p).map(|(w, _, s, _)| w == window && s.len() == count).unwrap_or(false)
        });
        let (_, state, slots, carried) = packet264_content(&payload).unwrap();
        *last_state = state;
        let mut latest = (slots, carried);
        let _ = c.stream.set_read_timeout(Some(Duration::from_millis(30)));
        let drain_deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < drain_deadline {
            match c.read_packet() {
                Some((id, payload)) if id == 0x12 => {
                    if let Some((w, st, slots, carried)) = packet264_content(&payload) {
                        if w == window && slots.len() == count {
                            *last_state = st;
                            latest = (slots, carried);
                        }
                    }
                }
                Some(_) => {}
                None => break,
            }
        }
        let _ = c.stream.set_read_timeout(Some(Duration::from_millis(300)));
        latest
    };
    let click264 = |c: &mut Raw, window: i32, slot: i16, button: u8, mode: i32, last_state: &mut i32| {
        let mut p = Vec::new();
        write_varint(&mut p, window);
        write_varint(&mut p, *last_state);
        p.extend_from_slice(&slot.to_be_bytes());
        p.push(button);
        write_varint(&mut p, mode);
        write_varint(&mut p, 0);
        p.push(0);
        c.send(0x12, &p);
    };



    let click264 = |c: &mut Raw, window: i32, slot: i16, button: u8, mode: i32, last_state: &mut i32| {
        let mut p = Vec::new();
        write_varint(&mut p, window);
        write_varint(&mut p, *last_state);
        p.extend_from_slice(&slot.to_be_bytes());
        p.push(button);
        write_varint(&mut p, mode);
        write_varint(&mut p, 0);
        p.push(0);
        c.send(0x12, &p);
    };
    // Fill the pickaxe pattern: planks in 1,2,3 (hotbar slot 41),
    // sticks in 5,8 (hotbar slot 38).
    let fill264 = |c: &mut Raw, win: i32, last_state: &mut i32| {
        click264(c, win, 41, 0, 0, last_state);
        let _ = content264(c, win, 46, last_state);
        for slot in [1i16, 2, 3] {
            click264(c, win, slot, 1, 0, last_state);
            let _ = content264(c, win, 46, last_state);
        }
        click264(c, win, 41, 0, 0, last_state);
        let _ = content264(c, win, 46, last_state);
        click264(c, win, 38, 0, 0, last_state);
        let _ = content264(c, win, 46, last_state);
        for slot in [5i16, 8] {
            click264(c, win, slot, 1, 0, last_state);
            let _ = content264(c, win, 46, last_state);
        }
        click264(c, win, 38, 0, 0, last_state);
        content264(c, win, 46, last_state).0
    };

    let (slots, _) = content264(&mut c, win, 46, &mut last_state);
    assert_eq!(slots[41], (36, 64), "planks in hotbar view: {slots:?}");
    assert_eq!(slots[38], (879, 64), "sticks in hotbar view");

    // Forged window id is ignored (proved by the successful
    // fill that follows).
    click264(&mut c, 99, 1, 0, 0, &mut last_state);

    let slots = fill264(&mut c, win, &mut last_state);
    assert_eq!(slots[0], (851, 1), "pickaxe result derived: {slots:?}");
    assert_eq!(slots[1], (36, 1));
    assert_eq!(slots[2], (36, 1));
    assert_eq!(slots[3], (36, 1));
    assert_eq!(slots[5], (879, 1));
    assert_eq!(slots[8], (879, 1));

    // Closing returns the grid ingredients to the inventory.
    let mut close = Vec::new();
    write_varint(&mut close, win);
    c.send(0x13, &close);
    std::thread::sleep(Duration::from_millis(200));
    let win2 = open_table(&mut c, &mut seq);
    assert_ne!(win2, win);
    let (slots, _) = content264(&mut c, win2, 46, &mut last_state);
    assert_eq!(slots[0], (-1, 0), "result empty after close-return");
    for i in 1..=9 {
        assert_eq!(slots[i], (-1, 0), "grid slot {i} returned on close");
    }
    assert_eq!(slots[41], (36, 64), "planks merged back");
    assert_eq!(slots[38], (879, 64), "sticks merged back");

    // Refill and take the result.
    let slots = fill264(&mut c, win2, &mut last_state);
    assert_eq!(slots[0], (851, 1));
    click264(&mut c, win2, 0, 0, 0, &mut last_state);
    let (slots, carried) = content264(&mut c, win2, 46, &mut last_state);
    assert_eq!(carried, (851, 1), "pickaxe taken from result");
    for i in 1..=9 {
        assert_eq!(slots[i], (-1, 0), "grid slot {i} consumed");
    }
    assert_eq!(slots[0], (-1, 0), "result empty after craft");
}

#[test]
fn crafting_table_gui_189_and_264() {
    test_189();
    test_264();
}
