//! Authoritative multiplayer server for the Rust reimplementation.
//!
//! One thread, non-blocking sockets, a fixed 20 TPS tick. Clients
//! send movement *intent* and interaction *requests*; this crate
//! simulates physics with the shared `minecraft-common` code,
//! validates reach/line-of-sight/mining-time, owns inventories, and
//! broadcasts only state it computed itself. A tampered client
//! therefore cannot fly, speed-hack, nuke blocks from across the
//! map, or duplicate items: every effect is re-derived here.
//!
//! The same server runs embedded inside the client for singleplayer
//! (loopback port), so solo and multiplayer share one code path.

pub mod vanilla;
#[allow(dead_code)]
pub mod vanilla26;

use minecraft_common::anticheat;
use minecraft_common::crafting;
use minecraft_common::entity::MobKind;
use minecraft_common::block;
use minecraft_common::physics::{self, Body, MoveIntent};
use minecraft_common::player::{death_outcome, GameMode, Inventory, ItemStack};
use minecraft_common::protocol::{self, ClientMessage, ServerMessage};
use minecraft_common::version::TargetVersion;
use minecraft_common::world::{BlockPos, World};
use minecraft_common::Vec3;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind: String,
    pub seed: Option<i64>,
    pub version: TargetVersion,
    pub gamemode: GameMode,
    /// Hardcore flag on survival: first death = permanent spectator.
    pub hardcore: bool,
    pub world_path: PathBuf,
    pub view_distance: i32,
    pub max_players: usize,
    pub motd: String,
    /// Username treated as owner/operator (integrated solo server).
    pub owner: Option<String>,
    pub lan_announce: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            bind: "0.0.0.0:25565".into(),
            seed: None,
            version: TargetVersion::Modern264,
            gamemode: GameMode::Survival,
            hardcore: false,
            world_path: PathBuf::from("world"),
            view_distance: 5,
            max_players: 20,
            motd: "A Rust Minecraft".into(),
            owner: None,
            lan_announce: true,
        }
    }
}

struct Player {
    id: u32,
    username: String,
    body: Body,
    gamemode: GameMode,
    health: f32,
    hunger: u8,
    inventory: Inventory,
    flying: bool,
    intent: MoveIntent,
    last_client_pos: Vec3,
    mining: Option<(BlockPos, u64)>,
    skin_png: Vec<u8>,
    op: bool,
    dead: bool,
    violations: Vec<Instant>,
    chat_limiter: anticheat::RateLimiter,
    action_limiter: anticheat::RateLimiter,
    sent_chunks: HashSet<(i32, i32)>,
    last_correction_tick: u64,
    hunger_acc: u32,
    xp_level: u32,
    xp_progress: f32,
    last_attack_tick: u64,
    armor: [Option<ItemStack>; 4],
    cursor: Option<ItemStack>,
    open_furnace: Option<(i32, BlockPos)>,
    open_chest: Option<(i32, BlockPos)>,
    open_table: Option<(i32, BlockPos)>,
    craft_grid: [Option<ItemStack>; 4],
    table_grid: [Option<ItemStack>; 9],
    dimension: i32,
    portal_time: u32,
    portal_cooldown_until: u64,
}

#[derive(Default)]
struct FurnaceUnit {
    input: Option<ItemStack>,
    fuel: Option<ItemStack>,
    output: Option<ItemStack>,
    cook: f32,
    burn: f32,
    burn_max: f32,
    last_player: u32,
}

struct MobUnit {
    id: u32,
    kind: MobKind,
    dimension: i32,
    body: Body,
    home: Vec3,
    health: f32,
    target: Option<Vec3>,
    think: u32,
    stall: u32,
    last_pos: Vec3,
    attack_tick: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtoKind {
    Undecided,
    Custom,
    Vanilla189,
    Vanilla264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VanillaState {
    Status,
    Login,
    LoginAck,
    Configuration,
    Play,
    Done,
}

struct VanillaSession {
    state: VanillaState,
    proto_version: i32,
    player_id: u32,
    uuid: [u8; 16],
    spawned_players: HashSet<u32>,
    spawned_mobs: HashSet<u32>,
    keepalive_id: i64,
    pending_dimension: Option<i32>,
    login_name: String,
    login_uuid: [u8; 16],
    config_stage: u8,
    teleport_id: i32,
    container_state: i32,
    furnace_window: i32,
    furnace_pos: Option<BlockPos>,
    chest_window: i32,
    chest_pos: Option<BlockPos>,
    table_window: i32,
    table_pos: Option<BlockPos>,
    next_window: i32,
    last_center: Option<(i32, i32)>,
    player_uuids: HashMap<u32, [u8; 16]>,
    target: Option<Vec3>,
    yaw: f32,
    pitch: f32,
    sneak: bool,
}

impl Default for VanillaSession {
    fn default() -> Self {
        VanillaSession {
            state: VanillaState::Login,
            proto_version: 47,
            player_id: 0,
            uuid: [0; 16],
            spawned_players: HashSet::new(),
            spawned_mobs: HashSet::new(),
            keepalive_id: 0,
            pending_dimension: None,
            login_name: String::new(),
            login_uuid: [0; 16],
            config_stage: 0,
            teleport_id: 0,
            container_state: 0,
            furnace_window: 0,
            furnace_pos: None,
            chest_window: 0,
            chest_pos: None,
            table_window: 0,
            table_pos: None,
            next_window: 1,
            last_center: None,
            player_uuids: HashMap::new(),
            target: None,
            yaw: 0.0,
            pitch: 0.0,
            sneak: false,
        }
    }
}

/// Build the fixed End structures (arrival platform + return
/// portal fountain) the first time an End world is materialized.
/// Idempotent: once the return portal exists, nothing is touched
/// (player edits are respected).
fn ensure_end_features(w: &mut World) {
    w.ensure_chunk(0, 0);
    w.ensure_chunk(6, 0);
    if w.get_block(BlockPos::new(0, 61, 0)) == block::END_PORTAL {
        return;
    }
    // Arrival platform (obsidian) at the vanilla spot.
    for x in 98..=102 {
        for z in -2..=2 {
            w.set_block(BlockPos::new(x, 49, z), block::OBSIDIAN);
            w.set_block(BlockPos::new(x, 50, z), block::AIR);
            w.set_block(BlockPos::new(x, 51, z), block::AIR);
        }
    }
    // Return-portal fountain: bedrock pillar with a 5x5 top,
    // portal blocks filling the inner 3x3 at y=61.
    for y in 44..=60 {
        w.set_block(BlockPos::new(0, y, 0), block::BEDROCK);
    }
    for dx in -2i32..=2 {
        for dz in -2i32..=2 {
            let edge = dx.abs().max(dz.abs()) == 2;
            w.set_block(
                BlockPos::new(dx, 61, dz),
                if edge { block::BEDROCK } else { block::END_PORTAL },
            );
        }
    }
}

const END_PORTAL_RING: [(i32, i32); 12] = [
    (-1, -2), (0, -2), (1, -2),
    (-2, -1), (-2, 0), (-2, 1),
    (-1, 2), (0, 2), (1, 2),
    (2, -1), (2, 0), (2, 1),
];

fn uuid_for_name(name: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    let h1 = minecraft_common::worldgen::hash64(name.bytes().fold(0xcbf2_9ce4u64, |a, b| {
        (a ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3)
    }));
    let h2 = minecraft_common::worldgen::hash64(h1 ^ 0x9e37_79b9_7f4a_7c15);
    out[0..8].copy_from_slice(&h1.to_be_bytes());
    out[8..16].copy_from_slice(&h2.to_be_bytes());
    out[6] = (out[6] & 0x0f) | 0x30;
    out[8] = (out[8] & 0x3f) | 0x80;
    out
}

fn uuid_string(u: &[u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        u[0], u[1], u[2], u[3], u[4], u[5], u[6], u[7], u[8], u[9], u[10], u[11], u[12], u[13], u[14], u[15]
    )
}

enum Detect {
    Pending,
    Custom,
    Vanilla { proto: i32, next_state: i32, consumed: usize },
}

fn detect_proto(buf: &[u8]) -> Detect {
    if buf.len() < 3 {
        return Detect::Pending;
    }
    let mut r = vanilla::Reader::new(buf);
    let len = match r.varint() {
        Ok(v) => v,
        Err(_) => return Detect::Pending,
    };
    if !(0..=1_000_000).contains(&len) {
        return Detect::Custom;
    }
    let header_len = r.pos;
    if buf.len() < header_len + len as usize {
        return Detect::Pending;
    }
    let packet = &buf[header_len..header_len + len as usize];
    let consumed = header_len + len as usize;
    let mut pr = vanilla::Reader::new(packet);
    let Ok(id) = pr.varint() else { return Detect::Custom };
    if id != 0 {
        return Detect::Custom;
    }
    let Ok(proto) = pr.varint() else { return Detect::Custom };
    if proto != 47 && proto != 778 {
        return Detect::Custom;
    }
    if pr.string().is_err() {
        return Detect::Custom;
    }
    if pr.take(2).is_err() {
        return Detect::Custom;
    }
    let Ok(next_state) = pr.varint() else { return Detect::Custom };
    if next_state != 1 && next_state != 2 {
        return Detect::Custom;
    }
    Detect::Vanilla { proto, next_state, consumed }
}

struct Conn {
    stream: TcpStream,
    inbound: Vec<u8>,
    outbound: Vec<u8>,
    player_id: Option<u32>,
    dead: bool,
    closing_after_flush: bool,
    proto: ProtoKind,
    vanilla: Option<VanillaSession>,
}

pub struct Engine {
    config: ServerConfig,
    world: World,
    players: HashMap<u32, Player>,
    conns: Vec<Conn>,
    next_id: u32,
    entities: std::collections::HashMap<u32, MobUnit>,
    furnaces: std::collections::HashMap<(i32, BlockPos), FurnaceUnit>,
    chests: std::collections::HashMap<(i32, BlockPos), [Option<ItemStack>; 27]>,
    wires: HashSet<(i32, BlockPos)>,
    components: HashSet<(i32, BlockPos)>,
    sources: HashSet<(i32, BlockPos)>,
    button_timers: HashMap<(i32, BlockPos), u64>,
    tracked_chunks: HashSet<(i32, i32, i32)>,
    wire_power: HashMap<(i32, BlockPos), u8>,
    portals: HashSet<(i32, BlockPos)>,
    nether: Option<World>,
    end: Option<World>,
    next_entity_id: u32,
    tick: u64,
    time_of_day: u32,
    ops: HashSet<String>,
    started: Instant,
}

pub fn serve(config: ServerConfig) -> Result<(), String> {
    serve_with_ready(config, None)
}

pub fn serve_with_ready(
    mut config: ServerConfig,
    ready: Option<Sender<SocketAddr>>,
) -> Result<(), String> {
    let listener = TcpListener::bind(&config.bind)
        .map_err(|e| format!("bind {} failed: {e}", config.bind))?;
    listener.set_nonblocking(true).ok();
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    if let Some(tx) = ready {
        let _ = tx.send(addr);
    }

    // World: load saved diffs if present, else fresh from seed.
    let world_file = config.world_path.join("world.dat");
    let mut world = match World::load(&world_file)? {
        Some(w) => {
            println!("[server] loaded world seed={} ({} edits)", w.seed, w.diffs.len());
            config.gamemode = w.gamemode;
            config.hardcore = w.hardcore;
            w
        }
        None => {
            let seed = config.seed.unwrap_or_else(|| {
                let n = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as i64)
                    .unwrap_or(42);
                n
            });
            let mut w = World::new(seed, config.version);
            w.gamemode = config.gamemode;
            w.hardcore = config.hardcore;
            w
        }
    };
    world.ensure_chunk(0, 0);

    let ops = load_ops(&config.world_path.join("ops.txt"));

    // Console commands thread.
    let (console_tx, console_rx) = channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(l) => {
                    if console_tx.send(l).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    // LAN announcement socket (UDP broadcast, clients can scan it).
    let lan_socket = if config.lan_announce {
        UdpSocket::bind("0.0.0.0:0").ok()
    } else {
        None
    };
    if let Some(s) = &lan_socket {
        s.set_broadcast(true).ok();
        s.set_nonblocking(true).ok();
    }

    let end_world = match World::load(&config.world_path.join("end").join("world.dat")) {
        Ok(Some(mut w)) => {
            w.end = true;
            println!("[server] loaded the_end ({} edits)", w.diffs.len());
            Some(w)
        }
        _ => None,
    };
    let nether_world = match World::load(&config.world_path.join("nether").join("world.dat")) {
        Ok(Some(mut w)) => {
            w.nether = true;
            println!("[server] loaded nether ({} edits)", w.diffs.len());
            Some(w)
        }
        _ => None,
    };
    let mut engine = Engine {
        config,
        world,
        players: HashMap::new(),
        conns: Vec::new(),
        next_id: 1,
        entities: std::collections::HashMap::new(),
        furnaces: std::collections::HashMap::new(),
        chests: std::collections::HashMap::new(),
        nether: nether_world,
        end: end_world,
        portals: HashSet::new(),
        wires: HashSet::new(),
        components: HashSet::new(),
        sources: HashSet::new(),
        button_timers: HashMap::new(),
        tracked_chunks: HashSet::new(),
        wire_power: HashMap::new(),
        next_entity_id: 10_000,
        tick: 0,
        time_of_day: 1000,
        ops,
        started: Instant::now(),
    };
    engine.load_furnaces();
    engine.load_chests();
    engine.scan_chunk_redstone(0, 0, 0);
    {
        let pressed: Vec<(i32, BlockPos)> = engine
            .sources
            .iter()
            .copied()
            .filter(|(d, p)| engine.world_for(*d).get_block(*p) == block::BUTTON_PRESSED)
            .collect();
        for (dim, pos) in pressed {
            engine.dimension_world_mut(dim).set_block(pos, block::BUTTON);
        }
    }
    engine.recompute_redstone();
    println!("[server] listening on {addr} (version {}, mode {})", engine.config.version.display(), engine.config.gamemode.label());
    println!("[server] type 'stop', 'save', 'list', 'seed', 'say <msg>'");

    let tick_len = Duration::from_millis(50);
    let mut last_announce = Instant::now() - Duration::from_secs(10);

    'main: loop {
        let tick_start = engine.started + engine.tick.max(1) as u32 * tick_len;
        let now = Instant::now();
        if tick_start > now {
            std::thread::sleep((tick_start - now).min(Duration::from_millis(10)));
        }

        // Console commands.
        while let Ok(cmd) = console_rx.try_recv() {
            if engine.handle_console(&cmd) {
                break 'main;
            }
        }

        // Accept new connections.
        loop {
            match listener.accept() {
                Ok((stream, peer)) => {
                    stream.set_nonblocking(true).ok();
                    stream.set_nodelay(true).ok();
                    println!("[server] connection from {peer}");
                    engine.conns.push(Conn {
                        stream,
                        inbound: Vec::new(),
                        outbound: Vec::new(),
                        player_id: None,
                        dead: false,
                        closing_after_flush: false,
                        proto: ProtoKind::Undecided,
                        vanilla: None,
                    });
                }
                Err(ref e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        // LAN announcement every 5s.
        if lan_socket.is_some() && last_announce.elapsed() > Duration::from_secs(5) {
            last_announce = Instant::now();
            if let Some(s) = &lan_socket {
                let payload = format!(
                    "MCRUSTLAN1|{}|{}|{}",
                    addr.port(),
                    engine.config.version.label(),
                    engine.config.motd
                );
                let _ = s.send_to(payload.as_bytes(), "255.255.255.255:25585");
            }
        }

        // Read + dispatch per connection.
        let conn_count = engine.conns.len();
        for idx in 0..conn_count {
            engine.pump_reads(idx);
        }
        // (messages were handled inside pump_reads)

        engine.tick_simulation();
        engine.flush_all();
        engine.sweep_dead();

        // Periodic autosave (every 5 minutes of ticks).
        if engine.tick > 0 && engine.tick % 6000 == 0 {
            engine.save_world();
        }
        engine.tick += 1;
    }

    engine.save_world();
    println!("[server] shut down cleanly after {} ticks", engine.tick);
    Ok(())
}

fn armor_points(p: &Player) -> u8 {
    p.armor
        .iter()
        .filter_map(|s| *s)
        .map(|s| crafting::armor_points_of(s.block_id))
        .sum()
}

fn add_xp(p: &mut Player, points: f32) {
    if points <= 0.0 {
        return;
    }
    loop {
        let need = 2.0 * p.xp_level as f32 + 7.0;
        p.xp_progress += points / need;
        if p.xp_progress >= 1.0 {
            p.xp_progress -= 1.0;
            p.xp_level += 1;
        } else {
            break;
        }
    }
}


/// Find a valid portal frame rectangle containing a clicked bottom
/// obsidian block. Returns inclusive interior corners (min, max).
fn find_portal_frame(world: &World, clicked: BlockPos) -> Option<(BlockPos, BlockPos)> {
    for (ux, uz) in [(1, 0), (0, 1)] {
        let mut lo = clicked;
        while world.get_block(lo.offset(-ux, 0, -uz)) == block::OBSIDIAN {
            lo = lo.offset(-ux, 0, -uz);
        }
        let mut hi = clicked;
        while world.get_block(hi.offset(ux, 0, uz)) == block::OBSIDIAN {
            hi = hi.offset(ux, 0, uz);
        }
        let width = (hi.x - lo.x).abs() + (hi.z - lo.z).abs() + 1;
        if width < 4 {
            continue;
        }
        // Find the top frame row: the first row at/above y+4 that is
        // solid obsidian across the whole width, with obsidian side
        // columns on every row below it (corners belong to both).
        let mut found_top: Option<i32> = None;
        for top_y in (clicked.y + 4)..=(clicked.y + 16) {
            let mut row_ok = true;
            let mut c = lo;
            loop {
                if world.get_block(BlockPos::new(c.x, top_y, c.z)) != block::OBSIDIAN {
                    row_ok = false;
                    break;
                }
                if c == hi {
                    break;
                }
                c = c.offset(ux, 0, uz);
            }
            if !row_ok {
                continue;
            }
            let mut sides_ok = true;
            for y in (clicked.y + 1)..top_y {
                if world.get_block(BlockPos::new(lo.x, y, lo.z)) != block::OBSIDIAN
                    || world.get_block(BlockPos::new(hi.x, y, hi.z)) != block::OBSIDIAN
                {
                    sides_ok = false;
                    break;
                }
            }
            if sides_ok {
                found_top = Some(top_y);
                break;
            }
        }
        let Some(top_y) = found_top else { continue };
        let top_side = top_y - 1;
        // Interior must be all air/portal.
        let mut interior_ok = true;
        let mut cx = lo.x + ux;
        let mut cz = lo.z + uz;
        loop {
            for y in (clicked.y + 1)..=top_side {
                let cell = BlockPos::new(cx, y, cz);
                let id = world.get_block(cell);
                if id != block::AIR && id != block::NETHER_PORTAL {
                    interior_ok = false;
                }
            }
            if cx == hi.x - ux && cz == hi.z - uz {
                break;
            }
            cx += ux;
            cz += uz;
            if interior_ok == false {
                break;
            }
        }
        if !interior_ok {
            continue;
        }
        let min = BlockPos::new(lo.x + ux, clicked.y + 1, lo.z + uz);
        let max = BlockPos::new(hi.x - ux, top_side, hi.z - uz);
        return Some((min, max));
    }
    None
}

/// Validate that a connected set of portal cells is still framed by obsidian.
fn portal_frame_valid(world: &World, cells: &[BlockPos]) -> bool {
    if cells.is_empty() {
        return false;
    }
    let min_x = cells.iter().map(|c| c.x).min().unwrap();
    let max_x = cells.iter().map(|c| c.x).max().unwrap();
    let min_y = cells.iter().map(|c| c.y).min().unwrap();
    let max_y = cells.iter().map(|c| c.y).max().unwrap();
    let min_z = cells.iter().map(|c| c.z).min().unwrap();
    let max_z = cells.iter().map(|c| c.z).max().unwrap();
    // Determine the thin axis (all cells share x or all share z).
    let (wmin, wmax, fixed_is_x) = if min_x == max_x {
        (min_z, max_z, true)
    } else if min_z == max_z {
        (min_x, max_x, false)
    } else {
        return false;
    };
    let fixed = if fixed_is_x { min_x } else { min_z };
    let at = |w: i32, y: i32| {
        if fixed_is_x {
            BlockPos::new(fixed, y, w)
        } else {
            BlockPos::new(w, y, fixed)
        }
    };
    // Bottom and top frame rows.
    for w in (wmin - 1)..=(wmax + 1) {
        if world.get_block(at(w, min_y - 1)) != block::OBSIDIAN {
            return false;
        }
        if world.get_block(at(w, max_y + 1)) != block::OBSIDIAN {
            return false;
        }
    }
    // Side columns.
    for y in (min_y - 1)..=(max_y + 1) {
        if world.get_block(at(wmin - 1, y)) != block::OBSIDIAN {
            return false;
        }
        if world.get_block(at(wmax + 1, y)) != block::OBSIDIAN {
            return false;
        }
    }
    true
}

fn load_ops(path: &std::path::Path) -> HashSet<String> {
    let mut ops = HashSet::new();
    if let Ok(text) = std::fs::read_to_string(path) {
        for line in text.lines() {
            let name = line.trim().to_lowercase();
            if !name.is_empty() {
                ops.insert(name);
            }
        }
    }
    ops
}

impl Engine {
    fn world_for(&self, dim: i32) -> &World {
        if dim == -1 {
            self.nether.as_ref().unwrap_or(&self.world)
        } else if dim == 1 {
            self.end.as_ref().unwrap_or(&self.world)
        } else {
            &self.world
        }
    }

    fn dimension_world_mut(&mut self, dim: i32) -> &mut World {
        if dim == 1 {
            if self.end.is_none() {
                let mut w = World::new(
                    minecraft_common::worldgen::end_seed(self.world.seed),
                    self.world.version,
                );
                w.end = true;
                w.gamemode = self.world.gamemode;
                w.hardcore = self.world.hardcore;
                self.end = Some(w);
            }
            ensure_end_features(self.end.as_mut().unwrap());
            self.ensure_end_dragon();
            self.end.as_mut().unwrap()
        } else if dim == -1 {
            if self.nether.is_none() {
                let mut w = World::new(
                    minecraft_common::worldgen::nether_seed(self.world.seed),
                    self.world.version,
                );
                w.nether = true;
                w.gamemode = self.world.gamemode;
                w.hardcore = self.world.hardcore;
                self.nether = Some(w);
            }
            self.nether.as_mut().unwrap()
        } else {
            &mut self.world
        }
    }

    fn broadcast_in_dimension(&mut self, dim: i32, msg: ServerMessage) {
        let targets: Vec<usize> = self
            .conns
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.player_id
                    .and_then(|pid| self.players.get(&pid))
                    .map(|p| p.dimension == dim)
                    .unwrap_or(false)
            })
            .map(|(i, _)| i)
            .collect();
        for idx in targets {
            self.append_msg(idx, &msg);
        }
    }

    fn save_path(&self) -> PathBuf {
        self.config.world_path.join("world.dat")
    }

    fn save_world(&mut self) {
        self.save_furnaces();
        self.save_chests();
        if let Some(nw) = &self.nether {
            let nether_path = self.config.world_path.join("nether").join("world.dat");
            if let Err(e) = nw.save(&nether_path) {
                eprintln!("[server] nether save failed: {e}");
            }
        }
        if let Some(ew) = &self.end {
            let end_path = self.config.world_path.join("end").join("world.dat");
            if let Err(e) = ew.save(&end_path) {
                eprintln!("[server] end save failed: {e}");
            }
        }
        match self.world.save(&self.save_path()) {
            Ok(()) => println!("[server] world saved ({} edits)", self.world.diffs.len()),
            Err(e) => eprintln!("[server] save failed: {e}"),
        }
    }

    fn sync_vitals(&mut self, pid: u32) {
        // (armor points computed below in the message)
        if let Some(p) = self.players.get(&pid) {
            let msg = ServerMessage::PlayerVitals {
                health: p.health,
                hunger: p.hunger,
                xp_level: p.xp_level.min(255) as u8,
                xp_progress: p.xp_progress.clamp(0.0, 1.0),
                armor: armor_points(p),
            };
            self.send_to_player(pid, msg);
        }
    }

    fn handle_console(&mut self, raw: &str) -> bool {
        let line = raw.trim();
        if line.is_empty() {
            return false;
        }
        let mut parts = line.splitn(2, ' ');
        let cmd = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("");
        match cmd {
            "stop" | "exit" | "quit" => return true,
            "save" => self.save_world(),
            "list" => {
                let names: Vec<String> = self.players.values().map(|p| p.username.clone()).collect();
                println!("[server] {} player(s): {}", names.len(), names.join(", "));
            }
            "seed" => println!("[server] seed = {}", self.world.seed),
            "say" => self.broadcast_system(&format!("[Server] {rest}")),
            "gamemode" => {
                let mut it = rest.split_whitespace();
                if let (Some(who), Some(mode_s)) = (it.next(), it.next()) {
                    if let Some(mode) = GameMode::parse(mode_s) {
                        if self.set_gamemode_by_name(who, mode) {
                            println!("[server] {who} -> {}", mode.label());
                        } else {
                            println!("[server] no player named {who}");
                        }
                    } else {
                        println!("[server] unknown gamemode {mode_s}");
                    }
                }
            }
            "kick" => {
                let mut it = rest.split_whitespace();
                if let Some(who) = it.next() {
                    let reason = it.collect::<Vec<_>>().join(" ");
                    if let Some(p) = self.players.values().find(|p| p.username.eq_ignore_ascii_case(who)).map(|p| p.id) {
                        self.kick(p, if reason.is_empty() { "Kicked by console" } else { &reason });
                    }
                }
            }
            "time" => {
                if let Ok(t) = rest.trim().parse::<u32>() {
                    self.time_of_day = t % 24000;
                    self.broadcast(ServerMessage::TimeSync { time: self.time_of_day });
                }
            }
            _ => println!("[server] unknown command '{cmd}' (try stop/save/list/seed/say/gamemode/kick/time)"),
        }
        false
    }

    fn set_gamemode_by_name(&mut self, name: &str, mode: GameMode) -> bool {
        let id = self
            .players
            .values()
            .find(|p| p.username.eq_ignore_ascii_case(name))
            .map(|p| p.id);
        match id {
            Some(id) => {
                self.apply_gamemode(id, mode);
                true
            }
            None => false,
        }
    }

    fn apply_gamemode(&mut self, player_id: u32, mode: GameMode) {
        if let Some(p) = self.players.get_mut(&player_id) {
            p.gamemode = mode;
            p.flying = mode.can_fly();
            if mode == GameMode::Creative {
                p.health = 20.0;
            }
        }
        self.broadcast(ServerMessage::PlayerGamemode {
            player_id,
            gamemode: mode.id(),
        });
        self.send_to_player(
            player_id,
            ServerMessage::System {
                text: format!("Gamemode set to {}", mode.label()),
            },
        );
    }

    fn append_packet(&mut self, idx: usize, payload: &[u8]) {
        if self.conns[idx].proto == ProtoKind::Vanilla189
            && std::env::var("RS_DEBUG").is_ok()
        {
            let mut r = vanilla::Reader::new(payload);
            let id = r.varint().unwrap_or(-1);
            eprintln!("[vanilla189-out] id={id:#04x} len={}", payload.len());
        }
        let framed = vanilla::frame_packet(payload);
        self.conns[idx].outbound.extend_from_slice(&framed);
    }

    fn append_msg(&mut self, idx: usize, msg: &ServerMessage) {
        match self.conns[idx].proto {
            ProtoKind::Vanilla189 => {
                let packets = self.translate_vanilla(idx, msg);
                for pkt in packets {
                    self.append_packet(idx, &pkt);
                }
            }
            ProtoKind::Vanilla264 => {
                let packets = self.translate_vanilla264(idx, msg);
                for pkt in packets {
                    self.append_packet(idx, &pkt);
                }
            }
            _ => {
                let payload = protocol::encode_server(msg);
                let conn = &mut self.conns[idx];
                conn.outbound.extend_from_slice(&(payload.len() as u32).to_le_bytes());
                conn.outbound.extend_from_slice(&payload);
            }
        }
    }

    fn send_to_player(&mut self, player_id: u32, msg: ServerMessage) {
        let targets: Vec<usize> = self
            .conns
            .iter()
            .enumerate()
            .filter(|(_, c)| c.player_id == Some(player_id))
            .map(|(i, _)| i)
            .collect();
        for idx in targets {
            self.append_msg(idx, &msg);
        }
    }

    fn broadcast(&mut self, msg: ServerMessage) {
        let targets: Vec<usize> = self
            .conns
            .iter()
            .enumerate()
            .filter(|(_, c)| c.player_id.is_some())
            .map(|(i, _)| i)
            .collect();
        for idx in targets {
            self.append_msg(idx, &msg);
        }
    }

    fn broadcast_system(&mut self, text: &str) {
        self.broadcast(ServerMessage::System { text: text.to_string() });
    }

    fn broadcast_chat(&mut self, sender: &str, text: &str) {
        self.broadcast(ServerMessage::Chat {
            sender: sender.to_string(),
            text: text.to_string(),
        });
    }

    fn broadcast_except(&mut self, except_id: u32, msg: ServerMessage) {
        let targets: Vec<usize> = self
            .conns
            .iter()
            .enumerate()
            .filter(|(_, c)| c.player_id.map(|pid| pid != except_id).unwrap_or(false))
            .map(|(i, _)| i)
            .collect();
        for idx in targets {
            self.append_msg(idx, &msg);
        }
    }

    fn kick(&mut self, player_id: u32, reason: &str) {
        self.send_to_player(player_id, ServerMessage::Kick { reason: reason.to_string() });
        for conn in self.conns.iter_mut() {
            if conn.player_id == Some(player_id) {
                conn.closing_after_flush = true;
            }
        }
    }

    fn register_violation(&mut self, player_id: u32) -> bool {
        // returns true if the player should be kicked now
        let now = Instant::now();
        let kick = if let Some(p) = self.players.get_mut(&player_id) {
            p.violations.retain(|t| now.duration_since(*t) < Duration::from_millis(anticheat::VIOLATION_WINDOW_MS));
            p.violations.push(now);
            p.violations.len() as u32 > anticheat::MAX_VIOLATIONS
        } else {
            false
        };
        if kick {
            let name = self.players.get(&player_id).map(|p| p.username.clone()).unwrap_or_default();
            self.broadcast_system(&format!("{name} was kicked (anti-cheat: movement mismatch)"));
            self.kick(player_id, "Anti-cheat: movement mismatch");
        }
        kick
    }

    fn pump_reads(&mut self, idx: usize) {
        let mut read_buf = [0u8; 65536];
        let mut to_disconnect = false;
        loop {
            // Read available bytes without holding a borrow of self.
            let n = {
                let conn = &mut self.conns[idx];
                match conn.stream.read(&mut read_buf) {
                    Ok(0) => {
                        to_disconnect = true;
                        0
                    }
                    Ok(n) => n,
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => 0,
                    Err(_) => {
                        to_disconnect = true;
                        0
                    }
                }
            };
            if n > 0 {
                self.conns[idx].inbound.extend_from_slice(&read_buf[..n]);
                if n < read_buf.len() {
                    break;
                }
            } else {
                break;
            }
        }

        // Protocol detection on the first bytes of the stream:
        // vanilla handshake (VarInt framed) vs our u32 framing.
        if self.conns[idx].proto == ProtoKind::Undecided {
            match detect_proto(&self.conns[idx].inbound) {
                Detect::Pending => {
                    return;
                }
                Detect::Custom => {
                    self.conns[idx].proto = ProtoKind::Custom;
                }
                Detect::Vanilla { proto, next_state, consumed } => {
                    self.conns[idx].inbound.drain(..consumed);
                    let mut session = VanillaSession::default();
                    session.proto_version = proto;
                    session.state = if next_state == 1 {
                        VanillaState::Status
                    } else {
                        VanillaState::Login
                    };
                    if proto == 47 {
                        self.conns[idx].proto = ProtoKind::Vanilla189;
                    } else {
                        self.conns[idx].proto = ProtoKind::Vanilla264;
                    }
                    self.conns[idx].vanilla = Some(session);
                }
            }
        }

        match self.conns[idx].proto {
            ProtoKind::Vanilla189 | ProtoKind::Vanilla264 => {
                // VarInt-framed vanilla packets.
                loop {
                    let frame: Option<Vec<u8>> = {
                        let inbound = &self.conns[idx].inbound;
                        let mut r = vanilla::Reader::new(inbound);
                        match r.varint() {
                            Ok(len) => {
                                if len < 0 || len as usize > 2_000_000 {
                                    to_disconnect = true;
                                    None
                                } else if r.pos + len as usize <= inbound.len() {
                                    Some(inbound[r.pos..r.pos + len as usize].to_vec())
                                } else {
                                    None
                                }
                            }
                            Err(_) => None,
                        }
                    };
                    let Some(payload) = frame else { break };
                    // Drain header+payload (recompute header size).
                    let header_len = {
                        let mut r = vanilla::Reader::new(&self.conns[idx].inbound);
                        let _ = r.varint();
                        r.pos
                    };
                    self.conns[idx].inbound.drain(..header_len + payload.len());
                    self.handle_vanilla_packet(idx, &payload);
                    if self.conns[idx].dead {
                        break;
                    }
                }
            }
            _ => {
                // Parse complete custom frames.
                let mut messages: Vec<ClientMessage> = Vec::new();
                {
                    let inbound = &mut self.conns[idx].inbound;
                    loop {
                        if inbound.len() < 4 {
                            break;
                        }
                        let len = u32::from_le_bytes(inbound[0..4].try_into().unwrap()) as usize;
                        if len > protocol::MAX_FRAME {
                            to_disconnect = true;
                            break;
                        }
                        if inbound.len() < 4 + len {
                            break;
                        }
                        let payload: Vec<u8> = inbound.drain(..4 + len).collect();
                        match protocol::decode_client(&payload[4..]) {
                            Ok(m) => messages.push(m),
                            Err(e) => {
                                eprintln!("[server] bad packet from conn {idx}: {e}");
                                to_disconnect = true;
                                break;
                            }
                        }
                    }
                }
                for msg in messages {
                    self.handle_client_message(idx, msg);
                    if self.conns[idx].dead {
                        break;
                    }
                }
            }
        }
        if to_disconnect {
            self.conns[idx].dead = true;
        }
    }

    /// Translate one custom-protocol server message into zero or
    /// more vanilla 1.8.9 play packets for this connection.
    // ------------------------------------------------------------------ //
    // Vanilla container helpers (shared slot-location model)
    //
    // Internal locations: 0..=35 inventory (0..9 hotbar, 9..36 main),
    // 40 furnace input, 41 furnace fuel, 42 furnace output,
    // 50 cursor, 60..=63 armor (helmet, chestplate, leggings, boots).
    // ------------------------------------------------------------------ //

    fn stack_tuple(s: &Option<ItemStack>) -> Option<(u16, u8)> {
        s.map(|st| (st.block_id, st.count))
    }

    /// 1.8.9 player window (0): 45 slots in vanilla order.
    fn window0_slots189(&self, pid: u32) -> Vec<Option<(u16, u8)>> {
        let mut out: Vec<Option<(u16, u8)>> = vec![None; 45];
        if let Some(p) = self.players.get(&pid) {
            out[0] = Self::stack_tuple(&self.grid_result_stack(pid));
            for i in 0..4 {
                out[1 + i] = Self::stack_tuple(&p.craft_grid[i]);
            }
            for i in 0..4 {
                out[5 + i] = Self::stack_tuple(&p.armor[i]);
            }
            for i in 9..36 {
                out[i] = Self::stack_tuple(&p.inventory.slots[i]);
            }
            for i in 0..9 {
                out[36 + i] = Self::stack_tuple(&p.inventory.slots[i]);
            }
        }
        out
    }

    /// 1.8.9 furnace window (39): 0 result, 1 fuel, 2 input,
    /// 3..30 main inventory, 30..39 hotbar.
    fn furnace_slots189(&self, pid: u32) -> Vec<Option<(u16, u8)>> {
        let mut out: Vec<Option<(u16, u8)>> = vec![None; 39];
        let open = self.players.get(&pid).and_then(|p| p.open_furnace);
        if let Some((dim, pos)) = open {
            if let Some(f) = self.furnaces.get(&(dim, pos)) {
                out[0] = Self::stack_tuple(&f.output);
                out[1] = Self::stack_tuple(&f.fuel);
                out[2] = Self::stack_tuple(&f.input);
            }
        }
        if let Some(p) = self.players.get(&pid) {
            for i in 9..36 {
                out[3 + (i - 9)] = Self::stack_tuple(&p.inventory.slots[i]);
            }
            for i in 0..9 {
                out[30 + i] = Self::stack_tuple(&p.inventory.slots[i]);
            }
        }
        out
    }

    /// Modern (26.4) player window (0): 46 slots in container order.
    fn window0_slots264(&self, pid: u32) -> Vec<(u16, u8)> {
        let mut out: Vec<(u16, u8)> = vec![(block::AIR, 0); 46];
        if let Some(p) = self.players.get(&pid) {
            let conv = |s: &Option<ItemStack>| -> (u16, u8) {
                match s {
                    Some(st) => (st.block_id, st.count),
                    None => (block::AIR, 0),
                }
            };
            for i in 9..36 {
                out[i] = conv(&p.inventory.slots[i]);
            }
            for i in 0..9 {
                out[36 + i] = conv(&p.inventory.slots[i]);
            }
            out[0] = match self.grid_result_stack(pid) {
                Some(s) => (s.block_id, s.count),
                None => (block::AIR, 0),
            };
            for i in 0..4 {
                out[1 + i] = conv(&p.craft_grid[i]);
            }
            out[5] = conv(&p.armor[3]); // boots
            out[6] = conv(&p.armor[2]); // leggings
            out[7] = conv(&p.armor[1]); // chestplate
            out[8] = conv(&p.armor[0]); // helmet
        }
        out
    }

    /// Modern furnace window (39): 0 ingredient, 1 fuel, 2 output,
    /// 3..30 main inventory, 30..39 hotbar.
    fn furnace_slots264(&self, pid: u32) -> Vec<(u16, u8)> {
        let mut out: Vec<(u16, u8)> = vec![(block::AIR, 0); 39];
        let open = self.players.get(&pid).and_then(|p| p.open_furnace);
        if let Some((dim, pos)) = open {
            if let Some(f) = self.furnaces.get(&(dim, pos)) {
                out[0] = match f.input {
                    Some(s) => (s.block_id, s.count),
                    None => (block::AIR, 0),
                };
                out[1] = match f.fuel {
                    Some(s) => (s.block_id, s.count),
                    None => (block::AIR, 0),
                };
                out[2] = match f.output {
                    Some(s) => (s.block_id, s.count),
                    None => (block::AIR, 0),
                };
            }
        }
        if let Some(p) = self.players.get(&pid) {
            for i in 9..36 {
                out[3 + (i - 9)] = match p.inventory.slots[i] {
                    Some(s) => (s.block_id, s.count),
                    None => (block::AIR, 0),
                };
            }
            for i in 0..9 {
                out[30 + i] = match p.inventory.slots[i] {
                    Some(s) => (s.block_id, s.count),
                    None => (block::AIR, 0),
                };
            }
        }
        out
    }

    /// Chest window (63 slots, both protocols): 0..27 chest,
    /// 27..54 main inventory, 54..63 hotbar. Internal locations
    /// for chest slots are 80..107.
    fn chest_slots189(&self, pid: u32) -> Vec<Option<(u16, u8)>> {
        let mut out: Vec<Option<(u16, u8)>> = vec![None; 63];
        if let Some((dim, pos)) = self.players.get(&pid).and_then(|p| p.open_chest) {
            if let Some(slots) = self.chests.get(&(dim, pos)) {
                for i in 0..27 {
                    out[i] = Self::stack_tuple(&slots[i]);
                }
            }
        }
        if let Some(p) = self.players.get(&pid) {
            for i in 9..36 {
                out[27 + (i - 9)] = Self::stack_tuple(&p.inventory.slots[i]);
            }
            for i in 0..9 {
                out[54 + i] = Self::stack_tuple(&p.inventory.slots[i]);
            }
        }
        out
    }

    fn chest_slots264(&self, pid: u32) -> Vec<(u16, u8)> {
        self.chest_slots189(pid)
            .into_iter()
            .map(|s| s.unwrap_or((block::AIR, 0)))
            .collect()
    }

    fn loc_from_slot_chest(slot: i16) -> Option<u8> {
        match slot {
            0..=26 => Some((80 + slot) as u8),
            27..=53 => Some((9 + (slot - 27)) as u8),
            54..=62 => Some((slot - 54) as u8),
            _ => None,
        }
    }

    /// Crafting-table window (46 slots, both protocols):
    /// 0 result, 1..10 grid (1 + x + 3*y), 10..37 main,
    /// 37..46 hotbar. Grid locations are 110..119 (119 = result).
    fn table_slots189(&self, pid: u32) -> Vec<Option<(u16, u8)>> {
        let mut out: Vec<Option<(u16, u8)>> = vec![None; 46];
        out[0] = Self::stack_tuple(&self.table_result_stack(pid));
        if let Some(p) = self.players.get(&pid) {
            for i in 0..9 {
                out[1 + i] = Self::stack_tuple(&p.table_grid[i]);
            }
            for i in 9..36 {
                out[10 + (i - 9)] = Self::stack_tuple(&p.inventory.slots[i]);
            }
            for i in 0..9 {
                out[37 + i] = Self::stack_tuple(&p.inventory.slots[i]);
            }
        }
        out
    }

    fn table_slots264(&self, pid: u32) -> Vec<(u16, u8)> {
        self.table_slots189(pid)
            .into_iter()
            .map(|s| s.unwrap_or((block::AIR, 0)))
            .collect()
    }

    fn loc_from_slot_table(slot: i16) -> Option<u8> {
        match slot {
            0 => Some(119),
            1..=9 => Some((110 + (slot - 1)) as u8),
            10..=36 => Some((9 + (slot - 10)) as u8),
            37..=45 => Some((slot - 37) as u8),
            _ => None,
        }
    }

    fn loc_from_slot_189(furnace: bool, slot: i16) -> Option<u8> {
        if furnace {
            match slot {
                0 => Some(42),
                1 => Some(41),
                2 => Some(40),
                3..=29 => Some((9 + (slot - 3)) as u8),
                30..=38 => Some((slot - 30) as u8),
                _ => None,
            }
        } else {
            match slot {
                0 => Some(74),
                1..=4 => Some((70 + (slot - 1)) as u8),
                5 => Some(60),
                6 => Some(61),
                7 => Some(62),
                8 => Some(63),
                9..=35 => Some(slot as u8),
                36..=44 => Some((slot - 36) as u8),
                _ => None,
            }
        }
    }

    fn loc_from_slot_264(furnace: bool, slot: i16) -> Option<u8> {
        if furnace {
            match slot {
                0 => Some(40),
                1 => Some(41),
                2 => Some(42),
                3..=29 => Some((9 + (slot - 3)) as u8),
                30..=38 => Some((slot - 30) as u8),
                _ => None,
            }
        } else {
            match slot {
                0 => Some(74),
                1..=4 => Some((70 + (slot - 1)) as u8),
                5 => Some(63),
                6 => Some(62),
                7 => Some(61),
                8 => Some(60),
                9..=35 => Some(slot as u8),
                36..=44 => Some((slot - 36) as u8),
                _ => None,
            }
        }
    }

    fn furnace_click_ok(&self, pid: u32, loc: u8) -> bool {
        let Some(p) = self.players.get(&pid) else { return false };
        if p.gamemode == GameMode::Spectator {
            return false;
        }
        if (40..=42).contains(&loc) {
            let Some((odim, opos)) = p.open_furnace else { return false };
            if self.world_for(odim).get_block(opos) != block::FURNACE {
                return false;
            }
            let centre = Vec3::new(opos.x as f32 + 0.5, opos.y as f32 + 0.5, opos.z as f32 + 0.5);
            if p.body.pos.distance(centre) > 8.0 {
                return false;
            }
        }
        if (110..=119).contains(&loc) {
            let Some((odim, opos)) = p.open_table else { return false };
            if self.world_for(odim).get_block(opos) != block::CRAFTING_TABLE {
                return false;
            }
            let centre = Vec3::new(opos.x as f32 + 0.5, opos.y as f32 + 0.5, opos.z as f32 + 0.5);
            if p.body.pos.distance(centre) > 8.0 {
                return false;
            }
        }
        if (80..=106).contains(&loc) {
            let Some((odim, opos)) = p.open_chest else { return false };
            if self.world_for(odim).get_block(opos) != block::CHEST {
                return false;
            }
            let centre = Vec3::new(opos.x as f32 + 0.5, opos.y as f32 + 0.5, opos.z as f32 + 0.5);
            if p.body.pos.distance(centre) > 8.0 {
                return false;
            }
        }
        true
    }

    /// Mouse click on an internal location (50 = cursor). Left-click
    /// swaps/merges through the validated swap path; right-click
    /// moves a single item (or half a picked-up stack).
    fn handle_container_click_loc(&mut self, pid: u32, loc: u8, right_click: bool) {
        if loc == 74 {
            self.handle_craft_result_click_for(pid, false);
            return;
        }
        if loc == 119 {
            self.handle_craft_result_click_for(pid, true);
            return;
        }
        if !right_click {
            self.handle_swap_slots(pid, 50, loc);
            return;
        }
        if !self.furnace_click_ok(pid, loc) {
            return;
        }
        let cursor = self.get_stack(pid, 50);
        let slot = self.get_stack(pid, loc);
        if loc == 42 && cursor.is_some() {
            return; // never place into the output slot
        }
        if (60..=63).contains(&loc) {
            if let Some(c) = cursor {
                let expect = (loc - 60) as usize;
                match crafting::armor_slot(c.block_id) {
                    Some((s, _)) if s == expect => {}
                    _ => return,
                }
            }
        }
        match (cursor, slot) {
            (None, Some(s)) => {
                let take = (s.count + 1) / 2;
                let rest = s.count - take;
                let _ = self.set_stack(
                    pid,
                    loc,
                    if rest == 0 { None } else { Some(ItemStack { count: rest, ..s }) },
                );
                let _ = self.set_stack(pid, 50, Some(ItemStack { count: take, ..s }));
            }
            (Some(c), None) => {
                let _ = self.set_stack(pid, loc, Some(ItemStack { count: 1, ..c }));
                let _ = self.set_stack(
                    pid,
                    50,
                    if c.count <= 1 { None } else { Some(ItemStack { count: c.count - 1, ..c }) },
                );
            }
            (Some(c), Some(s)) if c.block_id == s.block_id => {
                if s.count < 64 {
                    let _ = self.set_stack(pid, loc, Some(ItemStack { count: s.count + 1, ..s }));
                    let _ = self.set_stack(
                        pid,
                        50,
                        if c.count <= 1 { None } else { Some(ItemStack { count: c.count - 1, ..c }) },
                    );
                }
            }
            (Some(_), Some(_)) => {
                self.handle_swap_slots(pid, 50, loc);
                return;
            }
            (None, None) => return,
        }
        if (40..=42).contains(&loc) {
            if let Some(p) = self.players.get(&pid) {
                if let Some(key) = p.open_furnace {
                    if let Some(f) = self.furnaces.get_mut(&key) {
                        f.last_player = pid;
                    }
                    self.send_furnace_state(pid, key.0, key.1);
                }
            }
        }
        if (80..=106).contains(&loc) {
            if let Some((cdim, cpos)) = self.players.get(&pid).and_then(|p| p.open_chest) {
                self.send_chest_state(pid, cdim, cpos);
            }
        }
        if (110..=118).contains(&loc) {
            if let Some((tdim, tpos)) = self.players.get(&pid).and_then(|p| p.open_table) {
                self.send_crafting_state(pid, tdim, tpos);
            }
        }
        self.send_inventory_sync(pid);
    }

    /// Shift-click: move a stack into the furnace (input if
    /// smeltable, else fuel slot if it burns) or back to the
    /// player inventory. Other modes (drag, double-click) are
    /// resync-only for vanilla clients.
    fn handle_shift_click_loc(&mut self, pid: u32, loc: u8) {
        if !self.furnace_click_ok(pid, loc) {
            return;
        }
        if loc == 74 {
            self.handle_craft_result_click_for(pid, false);
            return;
        }
        if loc == 119 {
            self.handle_craft_result_click_for(pid, true);
            return;
        }
        let Some(mut remaining) = self.get_stack(pid, loc) else { return };
        if (60..=63).contains(&loc) {
            return;
        }
        let targets: Vec<u8> = if (40..=42).contains(&loc)
            || (80..=106).contains(&loc)
            || (110..=118).contains(&loc)
        {
            (0..36u8).collect()
        } else if self.players.get(&pid).and_then(|p| p.open_chest).is_some() {
            (80..=106u8).collect()
        } else {
            let mut v = Vec::new();
            if crafting::smelt_output(remaining.block_id).is_some() {
                let can_open = self.players.get(&pid).and_then(|p| p.open_furnace).is_some();
                if can_open {
                    v.push(40);
                }
            }
            if crafting::fuel_ticks(remaining.block_id) > 0 {
                let can_open = self.players.get(&pid).and_then(|p| p.open_furnace).is_some();
                if can_open {
                    v.push(41);
                }
            }
            v
        };
        let mut moved = false;
        for t in targets {
            if remaining.count == 0 {
                break;
            }
            match self.get_stack(pid, t) {
                None => {
                    let _ = self.set_stack(pid, t, Some(remaining));
                    remaining = ItemStack { count: 0, ..remaining };
                    moved = true;
                }
                Some(s) if s.block_id == remaining.block_id && s.count < 64 => {
                    let mv = remaining.count.min(64 - s.count);
                    let _ = self.set_stack(pid, t, Some(ItemStack { count: s.count + mv, ..s }));
                    remaining.count -= mv;
                    moved = true;
                }
                _ => {}
            }
        }
        if !moved {
            return;
        }
        let _ = self.set_stack(pid, loc, if remaining.count == 0 { None } else { Some(remaining) });
        if (40..=42).contains(&loc) || loc <= 35 {
            if let Some(key) = self.players.get(&pid).and_then(|p| p.open_furnace) {
                if let Some(f) = self.furnaces.get_mut(&key) {
                    f.last_player = pid;
                }
                self.send_furnace_state(pid, key.0, key.1);
            }
        }
        if (80..=106).contains(&loc) || loc <= 35 {
            if let Some((cdim, cpos)) = self.players.get(&pid).and_then(|p| p.open_chest) {
                self.send_chest_state(pid, cdim, cpos);
            }
        }
        if (110..=118).contains(&loc) || loc <= 35 {
            if let Some((tdim, tpos)) = self.players.get(&pid).and_then(|p| p.open_table) {
                self.send_crafting_state(pid, tdim, tpos);
            }
        }
        self.send_inventory_sync(pid);
    }

    /// Creative-menu slot assignment (validated to creative players
    /// and real inventory/armor locations only).
    fn apply_creative_slot(&mut self, pid: u32, loc: u8, stack: Option<ItemStack>) {
        let creative = self
            .players
            .get(&pid)
            .map(|p| p.gamemode == GameMode::Creative)
            .unwrap_or(false);
        if !creative {
            return;
        }
        let valid = loc <= 35 || (60..=63).contains(&loc);
        if !valid {
            return;
        }
        let stack = stack.and_then(|s| {
            if s.count == 0 || s.count > 64 {
                None
            } else {
                Some(s)
            }
        });
        if let Some(s) = stack {
            if (60..=63).contains(&loc) {
                let expect = (loc - 60) as usize;
                match crafting::armor_slot(s.block_id) {
                    Some((slot, _)) if slot == expect => {}
                    _ => return,
                }
            }
        }
        let _ = self.set_stack(pid, loc, stack);
        self.send_inventory_sync(pid);
        if let Some(key) = self.players.get(&pid).and_then(|p| p.open_furnace) {
            self.send_furnace_state(pid, key.0, key.1);
        }
    }

    fn next_container_state(&mut self, idx: usize) -> i32 {
        let s = self.conns[idx].vanilla.as_mut().unwrap();
        s.container_state += 1;
        s.container_state
    }

    fn read_slot189(r: &mut vanilla::Reader) -> Option<Option<ItemStack>> {
        let id = r.i16().ok()?;
        if id < 0 {
            return Some(None);
        }
        let count = r.u8().ok()?;
        let _dmg = r.i16().ok()?;
        let tag = r.u8().ok()?;
        if tag == 10 {
            vanilla::skip_nbt_compound(r).ok()?;
        } else if tag != 0 {
            return None;
        }
        let our = vanilla::from_legacy_id(id as u16)?;
        Some(Some(ItemStack { block_id: our, count: count.clamp(1, 64) }))
    }

    fn read_hashed_slot264(r: &mut vanilla::Reader) -> Option<Option<(u16, u8)>> {
        let has = r.bool_().ok()?;
        if !has {
            return Some(None);
        }
        let item = r.varint().ok()?;
        let count = r.varint().ok()?;
        let n_add = r.varint().ok()?;
        for _ in 0..n_add.max(0) {
            let _component = r.varint().ok()?;
            let _hash = r.i32().ok()?;
        }
        let n_rem = r.varint().ok()?;
        for _ in 0..n_rem.max(0) {
            let _component = r.varint().ok()?;
        }
        let our = vanilla26::from_item_id(item)?;
        Some(Some((our, (count.clamp(1, 64)) as u8)))
    }


    fn translate_vanilla(&mut self, idx: usize, msg: &ServerMessage) -> Vec<Vec<u8>> {
        let Some(session) = &self.conns[idx].vanilla else { return Vec::new() };
        let self_id = session.player_id;
        match msg {
            ServerMessage::Welcome {
                player_id,
                gamemode,
                hardcore,
                dimension,
                spawn,
                ..
            } => {
                let maxp = self.config.max_players.min(255) as u8;
                let mode_byte = gamemode.id() | if *hardcore && *gamemode == GameMode::Survival { 8 } else { 0 };
                if let Some(s) = &mut self.conns[idx].vanilla {
                    s.player_id = *player_id;
                    s.state = VanillaState::Play;
                    s.target = Some(*spawn);
                }
                vec![
                    vanilla::join_game_packet(*player_id, mode_byte, *dimension, maxp),
                    vanilla::position_packet(*spawn, 0.0, 0.0, true),
                ]
            }
            ServerMessage::ChunkData { cx, cz, data } => {
                match minecraft_common::world::Chunk::deserialize(data) {
                    Ok(chunk) => {
                        let dim = self
                            .players
                            .get(&self_id)
                            .map(|p| p.dimension)
                            .unwrap_or(0);
                        vec![vanilla::chunk_data_packet(*cx, *cz, &chunk, dim)]
                    }
                    Err(_) => Vec::new(),
                }
            }
            ServerMessage::ChunkUnload { .. } => Vec::new(),
            ServerMessage::BlockUpdate { pos, block_id } => {
                vec![vanilla::block_change_packet(*pos, *block_id)]
            }
            ServerMessage::PlayerJoined {
                player_id,
                username,
                pos,
                yaw,
                ..
            } => {
                if *player_id == self_id {
                    return Vec::new();
                }
                if let Some(s) = &mut self.conns[idx].vanilla {
                    s.spawned_players.insert(*player_id);
                }
                vec![vanilla::spawn_player_packet(
                    *player_id,
                    &uuid_for_name(username),
                    *pos,
                    *yaw,
                    0.0,
                )]
            }
            ServerMessage::PlayerLeft { player_id } => {
                let was = self
                    .conns[idx]
                    .vanilla
                    .as_mut()
                    .map(|s| s.spawned_players.remove(player_id))
                    .unwrap_or(false);
                if was {
                    vec![vanilla::destroy_entities_packet(&[*player_id])]
                } else {
                    Vec::new()
                }
            }
            ServerMessage::PlayerMoved {
                player_id,
                pos,
                yaw,
                pitch,
                on_ground,
                ..
            } => {
                if *player_id == self_id {
                    return Vec::new();
                }
                let spawned = self
                    .conns[idx]
                    .vanilla
                    .as_ref()
                    .map(|s| s.spawned_players.contains(player_id))
                    .unwrap_or(false);
                if spawned {
                    vec![vanilla::entity_teleport_packet(*player_id, *pos, *yaw, *pitch, *on_ground)]
                } else {
                    Vec::new()
                }
            }
            ServerMessage::Chat { sender, text } => {
                vec![vanilla::chat_packet(&format!("<{sender}> {text}"))]
            }
            ServerMessage::System { text } => vec![vanilla::chat_packet(text)],
            ServerMessage::Correction { pos, yaw, pitch, .. } => {
                if let Some(dim) = self
                    .conns[idx]
                    .vanilla
                    .as_mut()
                    .and_then(|s| s.pending_dimension.take())
                {
                    let mode = self
                        .conns[idx]
                        .vanilla
                        .as_ref()
                        .and_then(|s| self.players.get(&s.player_id))
                        .map(|p| p.gamemode.id())
                        .unwrap_or(0);
                    vec![
                        vanilla::respawn_packet(dim, mode),
                        vanilla::position_packet(*pos, *yaw, *pitch, true),
                    ]
                } else {
                    vec![vanilla::position_packet(*pos, *yaw, *pitch, true)]
                }
            }
            ServerMessage::DimensionChange { dimension } => {
                if let Some(s) = &mut self.conns[idx].vanilla {
                    s.pending_dimension = Some(*dimension);
                }
                Vec::new()
            }
            ServerMessage::PlayerVitals { health, hunger, .. } => {
                vec![vanilla::update_health_packet(*health, *hunger)]
            }
            ServerMessage::InventorySync { inventory, .. } => {
                // Window Items (window 0, 45 slots) + held-slot change.
                let slots = self.window0_slots189(self_id);
                // Fall back to the message inventory if the player
                // record is somehow absent (defensive; normally set).
                let slots = if self.players.contains_key(&self_id) {
                    slots
                } else {
                    inventory
                        .slots
                        .iter()
                        .map(|s| s.map(|st| (st.block_id, st.count)))
                        .collect()
                };
                vec![
                    vanilla::window_items_packet(0, &slots),
                    vanilla::held_item_change_packet(inventory.selected as u8),
                ]
            }
            ServerMessage::FurnaceState {
                pos,
                input,
                fuel,
                output,
                cook_progress,
                burn_progress,
            } => {
                let key = (*pos, *input, *fuel, *output);
                let (window, first_open) = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    if s.furnace_pos == Some(*pos) && s.furnace_window != 0 {
                        (s.furnace_window as u8, false)
                    } else {
                        let w = s.next_window;
                        s.next_window = if w >= 100 { 1 } else { w + 1 };
                        s.furnace_window = w;
                        s.furnace_pos = Some(*pos);
                        (w as u8, true)
                    }
                };
                let mut out: Vec<Vec<u8>> = Vec::new();
                if first_open {
                    out.push(vanilla::open_window_packet(window, "minecraft:furnace", "Furnace", 3));
                    out.push(vanilla::window_items_packet(window, &self.furnace_slots189(self_id)));
                } else {
                    out.push(vanilla::set_slot_packet(window, 0, &Self::stack_tuple(&output)));
                    out.push(vanilla::set_slot_packet(window, 1, &Self::stack_tuple(&fuel)));
                    out.push(vanilla::set_slot_packet(window, 2, &Self::stack_tuple(&input)));
                }
                let _ = key;
                out.push(vanilla::window_property_packet(window, 0, (burn_progress * 200.0) as i16));
                out.push(vanilla::window_property_packet(window, 1, 200));
                out.push(vanilla::window_property_packet(window, 2, (cook_progress * 200.0) as i16));
                out.push(vanilla::window_property_packet(window, 3, 200));
                out
            }
            ServerMessage::FurnaceClose { pos } => {
                let win = {
                    let s = &mut self.conns[idx].vanilla.as_mut().unwrap();
                    if s.furnace_pos == Some(*pos) {
                        let w = s.furnace_window;
                        s.furnace_pos = None;
                        s.furnace_window = 0;
                        Some(w as u8)
                    } else {
                        None
                    }
                };
                match win {
                    Some(w) => vec![vanilla::close_window_packet(w)],
                    None => Vec::new(),
                }
            }
            ServerMessage::ChestState { pos, .. } => {
                let (window, first_open) = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    if s.chest_pos == Some(*pos) && s.chest_window != 0 {
                        (s.chest_window as u8, false)
                    } else {
                        let w = s.next_window;
                        s.next_window = if w >= 100 { 1 } else { w + 1 };
                        s.chest_window = w;
                        s.chest_pos = Some(*pos);
                        (w as u8, true)
                    }
                };
                let mut out: Vec<Vec<u8>> = Vec::new();
                if first_open {
                    out.push(vanilla::open_window_packet(window, "minecraft:chest", "Chest", 27));
                }
                out.push(vanilla::window_items_packet(window, &self.chest_slots189(self_id)));
                out
            }
            ServerMessage::ChestClose { pos } => {
                let win = {
                    let s = &mut self.conns[idx].vanilla.as_mut().unwrap();
                    if s.chest_pos == Some(*pos) {
                        let w = s.chest_window;
                        s.chest_pos = None;
                        s.chest_window = 0;
                        Some(w as u8)
                    } else {
                        None
                    }
                };
                match win {
                    Some(w) => vec![vanilla::close_window_packet(w)],
                    None => Vec::new(),
                }
            }
            ServerMessage::CraftingState { pos, .. } => {
                let (window, first_open) = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    if s.table_pos == Some(*pos) && s.table_window != 0 {
                        (s.table_window as u8, false)
                    } else {
                        let w = s.next_window;
                        s.next_window = if w >= 100 { 1 } else { w + 1 };
                        s.table_window = w;
                        s.table_pos = Some(*pos);
                        (w as u8, true)
                    }
                };
                let mut out: Vec<Vec<u8>> = Vec::new();
                if first_open {
                    out.push(vanilla::open_window_packet(window, "minecraft:crafting_table", "Crafting Table", 10));
                }
                out.push(vanilla::window_items_packet(window, &self.table_slots189(self_id)));
                out
            }
            ServerMessage::CraftingClose { pos } => {
                let win = {
                    let s = &mut self.conns[idx].vanilla.as_mut().unwrap();
                    if s.table_pos == Some(*pos) {
                        let w = s.table_window;
                        s.table_pos = None;
                        s.table_window = 0;
                        Some(w as u8)
                    } else {
                        None
                    }
                };
                match win {
                    Some(w) => vec![vanilla::close_window_packet(w)],
                    None => Vec::new(),
                }
            }
            ServerMessage::TimeSync { time } => vec![vanilla::time_update_packet(*time)],
            ServerMessage::EntitySpawn {
                entity_id,
                kind,
                pos,
                yaw,
            } => {
                let mob_type = match MobKind::from_id(*kind) {
                    Some(MobKind::Pig) => 90u8,
                    Some(MobKind::Cow) => 92,
                    Some(MobKind::Sheep) => 91,
                    Some(MobKind::Chicken) => 93,
                    _ => 54, // zombie / piglin zombie
                };
                if let Some(s) = &mut self.conns[idx].vanilla {
                    s.spawned_mobs.insert(*entity_id);
                }
                vec![vanilla::spawn_mob_packet(*entity_id, mob_type, *pos, *yaw, 0.0)]
            }
            ServerMessage::EntityMove {
                entity_id,
                pos,
                yaw,
                pitch,
                on_ground,
                ..
            } => {
                let spawned = self
                    .conns[idx]
                    .vanilla
                    .as_ref()
                    .map(|s| s.spawned_mobs.contains(entity_id))
                    .unwrap_or(false);
                if spawned {
                    vec![vanilla::entity_teleport_packet(*entity_id, *pos, *yaw, *pitch, *on_ground)]
                } else {
                    Vec::new()
                }
            }
            ServerMessage::EntityDespawn { entity_id } => {
                let was_mob = self
                    .conns[idx]
                    .vanilla
                    .as_mut()
                    .map(|s| s.spawned_mobs.remove(entity_id))
                    .unwrap_or(false);
                let was_player = self
                    .conns[idx]
                    .vanilla
                    .as_mut()
                    .map(|s| s.spawned_players.remove(entity_id))
                    .unwrap_or(false);
                if was_mob || was_player {
                    vec![vanilla::destroy_entities_packet(&[*entity_id])]
                } else {
                    Vec::new()
                }
            }
            ServerMessage::Kick { reason } => vec![vanilla::disconnect_packet(reason)],
            _ => Vec::new(),
        }
    }

    fn vanilla_status_json(&self, proto_version: i32) -> String {
        let version_name = if proto_version == 47 { "1.8.9" } else { "26.4" };
        let mut sample = String::new();
        for p in self.players.values().take(4) {
            if !sample.is_empty() {
                sample.push(',');
            }
            sample.push_str(&format!(
                "{{\"name\":\"{}\",\"id\":\"{}\"}}",
                vanilla::escape_json(&p.username),
                uuid_string(&uuid_for_name(&p.username))
            ));
        }
        format!(
            "{{\"version\":{{\"name\":\"{version_name}\",\"protocol\":{proto_version}}},\"players\":{{\"max\":{},\"online\":{},\"sample\":[{}]}},\"description\":{{\"text\":\"{}\"}}}}",
            self.config.max_players,
            self.players.len(),
            sample,
            vanilla::escape_json(&self.config.motd)
        )
    }

    /// Translate one custom-protocol server message into vanilla
    /// 26.4 (protocol 778) play packets for this connection.
    fn translate_vanilla264(&mut self, idx: usize, msg: &ServerMessage) -> Vec<Vec<u8>> {
        let Some(session) = &self.conns[idx].vanilla else { return Vec::new() };
        let self_id = session.player_id;
        let next_teleport = |s: &mut VanillaSession| -> i32 {
            s.teleport_id += 1;
            s.teleport_id
        };
        match msg {
            ServerMessage::Welcome {
                player_id,
                gamemode,
                hardcore,
                dimension,
                spawn,
                ..
            } => {
                let uuid = {
                    let s = &self.conns[idx].vanilla.as_ref().unwrap();
                    if s.login_uuid.iter().any(|b| *b != 0) {
                        s.login_uuid
                    } else {
                        uuid_for_name(&s.login_name)
                    }
                };
                let name = self.conns[idx].vanilla.as_ref().unwrap().login_name.clone();
                let spawn_yaw = self
                    .players
                    .get(player_id)
                    .map(|p| p.body.yaw)
                    .unwrap_or(0.0);
                let center = (
                    (spawn.x.floor() as i32).div_euclid(16),
                    (spawn.z.floor() as i32).div_euclid(16),
                );
                let tid = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    s.player_id = *player_id;
                    s.state = VanillaState::Play;
                    s.target = Some(*spawn);
                    s.last_center = Some(center);
                    s.player_uuids.insert(*player_id, uuid);
                    next_teleport(s)
                };
                vec![
                    vanilla26::login_play_packet(
                        *player_id as i32,
                        *hardcore && *gamemode == GameMode::Survival,
                        gamemode.id(),
                        *dimension,
                        self.world.seed,
                        self.config.max_players as i32,
                        self.config.view_distance,
                    ),
                    vanilla26::player_info_add_packet(&uuid, &name, gamemode.id()),
                    vanilla26::set_center_chunk_packet(center.0, center.1),
                    vanilla26::synchronize_position_packet(tid, *spawn, Vec3::ZERO, spawn_yaw, 0.0),
                ]
            }
            ServerMessage::ChunkData { cx, cz, data } => {
                let dim = self
                    .players
                    .get(&self_id)
                    .map(|p| p.dimension)
                    .unwrap_or(0);
                let mut out = Vec::new();
                if let Some(p) = self.players.get(&self_id) {
                    let center = (
                        (p.body.pos.x.floor() as i32).div_euclid(16),
                        (p.body.pos.z.floor() as i32).div_euclid(16),
                    );
                    let need = {
                        let s = self.conns[idx].vanilla.as_mut().unwrap();
                        if s.last_center != Some(center) {
                            s.last_center = Some(center);
                            true
                        } else {
                            false
                        }
                    };
                    if need {
                        out.push(vanilla26::set_center_chunk_packet(center.0, center.1));
                    }
                }
                if let Ok(chunk) = minecraft_common::world::Chunk::deserialize(data) {
                    out.push(vanilla26::chunk_data_light_packet(*cx, *cz, &chunk, if dim == -1 { 1 } else if dim == 1 { 2 } else { 0 }));
                }
                out
            }
            ServerMessage::ChunkUnload { cx, cz } => {
                vec![vanilla26::forget_chunk_packet(*cx, *cz)]
            }
            ServerMessage::BlockUpdate { pos, block_id } => {
                vec![vanilla26::block_update_packet(*pos, *block_id)]
            }
            ServerMessage::PlayerJoined {
                player_id,
                username,
                pos,
                yaw,
                ..
            } => {
                if *player_id == self_id {
                    return Vec::new();
                }
                let uuid = uuid_for_name(username);
                {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    s.spawned_players.insert(*player_id);
                    s.player_uuids.insert(*player_id, uuid);
                }
                vec![
                    vanilla26::player_info_add_packet(&uuid, username, 0),
                    vanilla26::add_entity_packet(
                        *player_id as i32,
                        &uuid,
                        147, // minecraft:player
                        *pos,
                        *yaw,
                        0.0,
                    ),
                ]
            }
            ServerMessage::PlayerLeft { player_id } => {
                let mut out = Vec::new();
                let (was, uuid) = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    (
                        s.spawned_players.remove(player_id),
                        s.player_uuids.remove(player_id),
                    )
                };
                if was {
                    if let Some(u) = uuid {
                        out.push(vanilla26::player_info_remove_packet(&[u]));
                    }
                    out.push(vanilla26::remove_entities_packet(&[*player_id as i32]));
                }
                out
            }
            ServerMessage::PlayerMoved {
                player_id,
                pos,
                yaw,
                pitch,
                on_ground,
                ..
            } => {
                if *player_id == self_id {
                    return Vec::new();
                }
                let spawned = self
                    .conns[idx]
                    .vanilla
                    .as_ref()
                    .map(|s| s.spawned_players.contains(player_id))
                    .unwrap_or(false);
                if spawned {
                    vec![vanilla26::entity_position_sync_packet(
                        *player_id as i32,
                        *pos,
                        *yaw,
                        *pitch,
                        *on_ground,
                    )]
                } else {
                    Vec::new()
                }
            }
            ServerMessage::PlayerGamemode {
                player_id,
                gamemode,
            } => {
                if *player_id == self_id {
                    vec![vanilla26::game_event_gamemode_packet(*gamemode)]
                } else if let Some(u) = self
                    .conns[idx]
                    .vanilla
                    .as_ref()
                    .and_then(|s| s.player_uuids.get(player_id).copied())
                {
                    vec![vanilla26::player_info_gamemode_packet(&u, *gamemode)]
                } else {
                    Vec::new()
                }
            }
            ServerMessage::Chat { sender, text } => {
                vec![vanilla26::system_chat_packet(&format!("<{sender}> {text}"))]
            }
            ServerMessage::System { text } => vec![vanilla26::system_chat_packet(text)],
            ServerMessage::Correction { pos, vel, yaw, pitch } => {
                let pending = self
                    .conns[idx]
                    .vanilla
                    .as_mut()
                    .and_then(|s| s.pending_dimension.take());
                let tid = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    next_teleport(s)
                };
                let mut out = Vec::new();
                if let Some(dim) = pending {
                    let mode = self
                        .conns[idx]
                        .vanilla
                        .as_ref()
                        .and_then(|s| self.players.get(&s.player_id))
                        .map(|p| p.gamemode.id())
                        .unwrap_or(0);
                    out.push(vanilla26::respawn_play_packet(dim, mode, self.world.seed));
                    let center = (
                        (pos.x.floor() as i32).div_euclid(16),
                        (pos.z.floor() as i32).div_euclid(16),
                    );
                    if let Some(s) = &mut self.conns[idx].vanilla {
                        s.last_center = Some(center);
                    }
                    out.push(vanilla26::set_center_chunk_packet(center.0, center.1));
                }
                out.push(vanilla26::synchronize_position_packet(
                    tid, *pos, *vel, *yaw, *pitch,
                ));
                out
            }
            ServerMessage::DimensionChange { dimension } => {
                if let Some(s) = &mut self.conns[idx].vanilla {
                    s.pending_dimension = Some(*dimension);
                }
                Vec::new()
            }
            ServerMessage::PlayerVitals {
                health,
                hunger,
                xp_level,
                xp_progress,
                ..
            } => vec![
                vanilla26::set_health_packet(*health, *hunger),
                vanilla26::set_experience_packet(*xp_level as i32, *xp_progress),
            ],
            ServerMessage::InventorySync { inventory, armor: _ } => {
                // Modern container order (window 0, 46 slots incl.
                // off-hand): 0 result, 1-4 crafting, 5-8 armor
                // (boots..helmet), 9-35 main, 36-44 hotbar, 45 off-hand.
                let slots = self.window0_slots264(self_id);
                let carried = self
                    .players
                    .get(&self_id)
                    .and_then(|p| p.cursor)
                    .map(|s| (s.block_id, s.count));
                let state = self.next_container_state(idx);
                vec![
                    vanilla26::container_content_packet(0, state, &slots, carried),
                    vanilla26::set_held_slot_packet(inventory.selected as u8),
                ]
            }
            ServerMessage::FurnaceState {
                pos,
                input,
                fuel,
                output,
                cook_progress,
                burn_progress,
            } => {
                let (window, first_open) = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    if s.furnace_pos == Some(*pos) && s.furnace_window != 0 {
                        (s.furnace_window, false)
                    } else {
                        let w = s.next_window;
                        s.next_window = if w >= 100 { 1 } else { w + 1 };
                        s.furnace_window = w;
                        s.furnace_pos = Some(*pos);
                        (w, true)
                    }
                };
                let state = self.next_container_state(idx);
                let mut out: Vec<Vec<u8>> = Vec::new();
                if first_open {
                    out.push(vanilla26::open_screen_packet(window, vanilla26::MENU_FURNACE, "Furnace"));
                    let carried = self
                        .players
                        .get(&self_id)
                        .and_then(|p| p.cursor)
                        .map(|s| (s.block_id, s.count));
                    out.push(vanilla26::container_content_packet(
                        window,
                        state,
                        &self.furnace_slots264(self_id),
                        carried,
                    ));
                } else {
                    out.push(vanilla26::container_set_slot_packet(window, state, 0, Self::stack_tuple(&input)));
                    out.push(vanilla26::container_set_slot_packet(window, state, 1, Self::stack_tuple(&fuel)));
                    out.push(vanilla26::container_set_slot_packet(window, state, 2, Self::stack_tuple(&output)));
                }
                out.push(vanilla26::container_set_property_packet(window, 0, (burn_progress * 200.0) as i16));
                out.push(vanilla26::container_set_property_packet(window, 1, 200));
                out.push(vanilla26::container_set_property_packet(window, 2, (cook_progress * 200.0) as i16));
                out.push(vanilla26::container_set_property_packet(window, 3, 200));
                out
            }
            ServerMessage::FurnaceClose { pos } => {
                let win = {
                    let s = &mut self.conns[idx].vanilla.as_mut().unwrap();
                    if s.furnace_pos == Some(*pos) {
                        let w = s.furnace_window;
                        s.furnace_pos = None;
                        s.furnace_window = 0;
                        Some(w)
                    } else {
                        None
                    }
                };
                match win {
                    Some(w) => vec![vanilla26::container_close_packet(w)],
                    None => Vec::new(),
                }
            }
            ServerMessage::ChestState { pos, .. } => {
                let (window, first_open) = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    if s.chest_pos == Some(*pos) && s.chest_window != 0 {
                        (s.chest_window, false)
                    } else {
                        let w = s.next_window;
                        s.next_window = if w >= 100 { 1 } else { w + 1 };
                        s.chest_window = w;
                        s.chest_pos = Some(*pos);
                        (w, true)
                    }
                };
                let state = self.next_container_state(idx);
                let mut out: Vec<Vec<u8>> = Vec::new();
                if first_open {
                    // Menu type 2 = generic_9x3 (single chest).
                    out.push(vanilla26::open_screen_packet(window, 2, "Chest"));
                }
                let carried = self
                    .players
                    .get(&self_id)
                    .and_then(|p| p.cursor)
                    .map(|s| (s.block_id, s.count));
                out.push(vanilla26::container_content_packet(
                    window,
                    state,
                    &self.chest_slots264(self_id),
                    carried,
                ));
                out
            }
            ServerMessage::ChestClose { pos } => {
                let win = {
                    let s = &mut self.conns[idx].vanilla.as_mut().unwrap();
                    if s.chest_pos == Some(*pos) {
                        let w = s.chest_window;
                        s.chest_pos = None;
                        s.chest_window = 0;
                        Some(w)
                    } else {
                        None
                    }
                };
                match win {
                    Some(w) => vec![vanilla26::container_close_packet(w)],
                    None => Vec::new(),
                }
            }
            ServerMessage::CraftingState { pos, .. } => {
                let (window, first_open) = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    if s.table_pos == Some(*pos) && s.table_window != 0 {
                        (s.table_window, false)
                    } else {
                        let w = s.next_window;
                        s.next_window = if w >= 100 { 1 } else { w + 1 };
                        s.table_window = w;
                        s.table_pos = Some(*pos);
                        (w, true)
                    }
                };
                let state = self.next_container_state(idx);
                let mut out: Vec<Vec<u8>> = Vec::new();
                if first_open {
                    // Menu type 12 = crafting table.
                    out.push(vanilla26::open_screen_packet(window, 12, "Crafting Table"));
                }
                let carried = self
                    .players
                    .get(&self_id)
                    .and_then(|p| p.cursor)
                    .map(|s| (s.block_id, s.count));
                out.push(vanilla26::container_content_packet(
                    window,
                    state,
                    &self.table_slots264(self_id),
                    carried,
                ));
                out
            }
            ServerMessage::CraftingClose { pos } => {
                let win = {
                    let s = &mut self.conns[idx].vanilla.as_mut().unwrap();
                    if s.table_pos == Some(*pos) {
                        let w = s.table_window;
                        s.table_pos = None;
                        s.table_window = 0;
                        Some(w)
                    } else {
                        None
                    }
                };
                match win {
                    Some(w) => vec![vanilla26::container_close_packet(w)],
                    None => Vec::new(),
                }
            }
            ServerMessage::TimeSync { time } => vec![vanilla26::set_time_packet(*time)],
            ServerMessage::EntitySpawn {
                entity_id,
                kind,
                pos,
                yaw,
            } => {
                if let Some(s) = &mut self.conns[idx].vanilla {
                    s.spawned_mobs.insert(*entity_id);
                }
                vec![vanilla26::add_entity_packet(
                    *entity_id as i32,
                    &vanilla26::uuid_for_entity(*entity_id),
                    vanilla26::entity_type_id(*kind),
                    *pos,
                    *yaw,
                    0.0,
                )]
            }
            ServerMessage::EntityMove {
                entity_id,
                pos,
                yaw,
                pitch,
                on_ground,
                ..
            } => {
                let spawned = self
                    .conns[idx]
                    .vanilla
                    .as_ref()
                    .map(|s| s.spawned_mobs.contains(entity_id))
                    .unwrap_or(false);
                if spawned {
                    vec![vanilla26::entity_position_sync_packet(
                        *entity_id as i32,
                        *pos,
                        *yaw,
                        *pitch,
                        *on_ground,
                    )]
                } else {
                    Vec::new()
                }
            }
            ServerMessage::EntityDespawn { entity_id } => {
                let (was_mob, was_player, uuid) = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    (
                        s.spawned_mobs.remove(entity_id),
                        s.spawned_players.remove(entity_id),
                        s.player_uuids.remove(entity_id),
                    )
                };
                let mut out = Vec::new();
                if was_player {
                    if let Some(u) = uuid {
                        out.push(vanilla26::player_info_remove_packet(&[u]));
                    }
                }
                if was_mob || was_player {
                    out.push(vanilla26::remove_entities_packet(&[*entity_id as i32]));
                }
                out
            }
            ServerMessage::Kick { reason } => vec![vanilla26::play_disconnect_packet(reason)],
            _ => Vec::new(),
        }
    }

    fn consume_client_information(r: &mut vanilla::Reader) {
        let _ = r.string(); // locale
        let _ = r.u8(); // view distance
        let _ = r.varint(); // chat mode
        let _ = r.bool_(); // chat colours
        let _ = r.u8(); // skin parts
        let _ = r.varint(); // main hand
        let _ = r.bool_(); // text filtering
        let _ = r.bool_(); // allow server listings
        let _ = r.varint(); // particle status
    }

    fn handle_vanilla264_play(&mut self, idx: usize, id: i32, r: &mut vanilla::Reader) {
        let Some(pid) = self.conns[idx].player_id else { return };
        match id {
            0x00 => {
                let _ = r.varint(); // confirm teleportation: ignore
            }
            0x01 => {
                if let Ok(eid) = r.varint() {
                    if eid > 0 {
                        self.handle_attack(pid, eid as u32);
                    }
                }
            }
            0x07 => {
                if let Ok(cmd) = r.string() {
                    self.handle_chat(pid, &format!("/{cmd}"));
                }
            }
            0x09 => {
                if let Ok(text) = r.string() {
                    self.handle_chat(pid, &text);
                }
            }
            0x0c => {
                if let Ok(action) = r.varint() {
                    if action == 0 {
                        self.handle_respawn(pid);
                    }
                }
            }
            0x0e => Self::consume_client_information(r),
            0x13 => {
                let _ = r.varint(); // close container
                self.return_table_grid(pid);
                if let Some(p) = self.players.get_mut(&pid) {
                    p.open_furnace = None;
                    p.open_chest = None;
                    p.open_table = None;
                }
                if let Some(s) = &mut self.conns[idx].vanilla {
                    s.furnace_pos = None;
                    s.furnace_window = 0;
                    s.chest_pos = None;
                    s.chest_window = 0;
                    s.table_pos = None;
                    s.table_window = 0;
                }
            }
            0x12 => {
                // Click Container: window, state, slot, button,
                // mode, changed slots + carried (hashed; contents
                // are advisory only - server state wins).
                let window = r.varint().unwrap_or(-1);
                let _state_id = r.varint().unwrap_or(-1);
                let slot = r.i16().unwrap_or(-999);
                let button = r.u8().unwrap_or(0);
                let mode = r.varint().unwrap_or(-1);
                if let Ok(n) = r.varint() {
                    for _ in 0..n.max(0) {
                        let _slot_no = r.i16().unwrap_or(0);
                        let _claimed = Self::read_hashed_slot264(r);
                    }
                }
                let _carried_claimed = Self::read_hashed_slot264(r);
                let (furnace_active, chest_active, table_active) = {
                    let pl = self.players.get(&pid);
                    (
                        pl.map(|p| p.open_furnace.is_some()).unwrap_or(false),
                        pl.map(|p| p.open_chest.is_some()).unwrap_or(false),
                        pl.map(|p| p.open_table.is_some()).unwrap_or(false),
                    )
                };
                let (session_furnace_window, session_chest_window, session_table_window) = {
                    let s = self.conns[idx].vanilla.as_ref().unwrap();
                    (s.furnace_window, s.chest_window, s.table_window)
                };
                let use_furnace =
                    furnace_active && session_furnace_window != 0 && window == session_furnace_window;
                let use_chest = chest_active
                    && session_chest_window != 0
                    && window == session_chest_window;
                let use_table = table_active
                    && session_table_window != 0
                    && window == session_table_window;
                let valid = if furnace_active {
                    use_furnace
                } else if chest_active {
                    use_chest
                } else if table_active {
                    use_table
                } else {
                    window == 0
                };
                if valid && slot >= 0 {
                    let loc = if use_furnace {
                        Self::loc_from_slot_264(true, slot)
                    } else if use_chest {
                        Self::loc_from_slot_chest(slot)
                    } else if use_table {
                        Self::loc_from_slot_table(slot)
                    } else {
                        Self::loc_from_slot_264(false, slot)
                    };
                    if let Some(loc) = loc {
                        match mode {
                            0 => self.handle_container_click_loc(pid, loc, button == 1),
                            1 => self.handle_shift_click_loc(pid, loc),
                            2 => {
                                // Number-key swap with a hotbar slot.
                                if button < 9 && loc != button && loc != 74 && loc != 99 {
                                    self.handle_swap_slots(pid, loc, button);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                // Full authoritative resync of the clicked window.
                let state = self.next_container_state(idx);
                let carried = self
                    .players
                    .get(&pid)
                    .and_then(|p| p.cursor)
                    .map(|s| (s.block_id, s.count));
                if use_furnace {
                    let content = vanilla26::container_content_packet(
                        window,
                        state,
                        &self.furnace_slots264(pid),
                        carried,
                    );
                    self.append_packet(idx, &content);
                } else if use_chest {
                    let content = vanilla26::container_content_packet(
                        window,
                        state,
                        &self.chest_slots264(pid),
                        carried,
                    );
                    self.append_packet(idx, &content);
                } else if use_table {
                    let content = vanilla26::container_content_packet(
                        window,
                        state,
                        &self.table_slots264(pid),
                        carried,
                    );
                    self.append_packet(idx, &content);
                } else if valid {
                    let content = vanilla26::container_content_packet(
                        0,
                        state,
                        &self.window0_slots264(pid),
                        carried,
                    );
                    self.append_packet(idx, &content);
                }
            }
            0x39 => {
                // Set Creative Mode Slot: slot + slot data.
                let slot = r.i16().unwrap_or(-1);
                let mut claimed: Option<ItemStack> = None;
                if let Ok(count) = r.varint() {
                    if count > 0 {
                        if let (Ok(item), Ok(_add), Ok(_rem)) = (r.varint(), r.varint(), r.varint()) {
                            // Component payloads beyond empty are not
                            // skipped: only plain stacks are accepted.
                            if let Some(our) = vanilla26::from_item_id(item) {
                                claimed = Some(ItemStack {
                                    block_id: our,
                                    count: count.clamp(1, 64) as u8,
                                });
                            }
                        }
                    }
                }
                if let Some(loc) = Self::loc_from_slot_264(false, slot) {
                    self.apply_creative_slot(pid, loc, claimed);
                }
            }
            0x1a => {
                // Interact: entity id, type (0 interact, 1 attack,
                // 2 interact-at). Our attack handler covers all.
                let eid = r.varint().unwrap_or(0);
                let _ty = r.varint().unwrap_or(-1);
                if eid > 0 {
                    self.handle_attack(pid, eid as u32);
                }
            }
            0x1c => {
                let _ = r.i64(); // keepalive echo: ignore
            }
            0x1e => {
                if let (Ok(x), Ok(y), Ok(z)) = (r.f64(), r.f64(), r.f64()) {
                    let _flags = r.u8();
                    if let Some(s) = &mut self.conns[idx].vanilla {
                        s.target = Some(Vec3::new(x as f32, y as f32, z as f32));
                    }
                }
            }
            0x1f => {
                if let (Ok(x), Ok(y), Ok(z), Ok(yaw), Ok(pitch)) =
                    (r.f64(), r.f64(), r.f64(), r.f32(), r.f32())
                {
                    let _flags = r.u8();
                    if let Some(s) = &mut self.conns[idx].vanilla {
                        s.target = Some(Vec3::new(x as f32, y as f32, z as f32));
                        s.yaw = yaw.to_radians();
                        s.pitch = pitch.to_radians();
                    }
                }
            }
            0x20 => {
                if let (Ok(yaw), Ok(pitch)) = (r.f32(), r.f32()) {
                    let _flags = r.u8();
                    if let Some(s) = &mut self.conns[idx].vanilla {
                        s.yaw = yaw.to_radians();
                        s.pitch = pitch.to_radians();
                        if s.target.is_none() {
                            if let Some(p) = self.players.get(&pid) {
                                s.target = Some(p.body.pos);
                            }
                        }
                    }
                }
            }
            0x21 => {
                let _ = r.u8(); // status-only movement flags
            }
            0x26 => {
                let _entity = r.varint().unwrap_or(0);
                let action = r.varint().unwrap_or(-1);
                let _jump = r.varint().unwrap_or(0);
                if let Some(s) = &mut self.conns[idx].vanilla {
                    match action {
                        0 => s.sneak = true,
                        1 => s.sneak = false,
                        _ => {}
                    }
                }
            }
            0x28 => {
                if let Ok(flags) = r.u8() {
                    let fly = flags & 0x02 != 0;
                    if let Some(p) = self.players.get_mut(&pid) {
                        if fly && p.gamemode.can_fly() {
                            p.flying = true;
                        } else if !fly {
                            p.flying = false;
                        }
                    }
                }
            }
            0x29 => {
                let status = r.varint().unwrap_or(-1);
                let packed = r.i64().unwrap_or(0);
                let pos = vanilla26::unpack_position(packed);
                let face = r.u8().unwrap_or(0);
                let _seq = r.varint().unwrap_or(0);
                match status {
                    0 => self.handle_start_mining(pid, pos),
                    2 => self.handle_finish_mining(pid, pos, face),
                    _ => {}
                }
            }
            0x2b => {
                if let Ok(flags) = r.u8() {
                    if let Some(s) = &mut self.conns[idx].vanilla {
                        s.sneak = flags & 0x20 != 0;
                    }
                }
            }
            0x36 => {
                if let Ok(slot) = r.i16() {
                    if let Some(p) = self.players.get_mut(&pid) {
                        p.inventory.select((slot.max(0) as usize).min(8));
                    }
                }
            }
            0x42 => {
                // Use Item On: hand, location, face, cursor xyz,
                // inside-block, world-border hit, sequence.
                let _hand = r.varint().unwrap_or(0);
                let packed = r.i64().unwrap_or(0);
                let pos = vanilla26::unpack_position(packed);
                let face = r.varint().unwrap_or(-1);
                if face >= 0 {
                    let dim = self.players[&pid].dimension;
                    let target_id = self.world_for(dim).get_block(pos);
                    if target_id == block::FURNACE {
                        self.handle_open_furnace(pid, pos);
                    } else if target_id == block::CHEST {
                        self.handle_open_chest(pid, pos);
                    } else if target_id == block::CRAFTING_TABLE {
                        self.handle_open_crafting(pid, pos);
                    } else if matches!(
                        target_id,
                        block::LEVER | block::LEVER_ON | block::BUTTON | block::BUTTON_PRESSED
                    ) {
                        self.handle_interact(pid, pos);
                    } else {
                        let sel = self
                            .players
                            .get(&pid)
                            .and_then(|p| p.inventory.selected_stack())
                            .map(|s| s.block_id)
                            .filter(|bid| *bid < 1000);
                        if let Some(our_id) = sel {
                            // Packet pos is the clicked block; the
                            // shared placement path takes the
                            // target cell (clicked + face).
                            let (dx, dy, dz) = block::FACE_DIRS[(face as usize).min(5)];
                            let target = pos.offset(dx, dy, dz);
                            self.handle_place(pid, target, face as u8, our_id);
                        }
                    }
                }
            }
            _ => {}
        }
    }


    fn handle_vanilla_packet(&mut self, idx: usize, payload: &[u8]) {
        let (state, proto_version) = match &self.conns[idx].vanilla {
            Some(s) => (s.state, s.proto_version),
            None => return,
        };
        let mut r = vanilla::Reader::new(payload);
        let id = match r.varint() {
            Ok(v) => v,
            Err(_) => return,
        };
        match state {
            VanillaState::Status => match id {
                0x00 => {
                    let json = self.vanilla_status_json(proto_version);
                    let mut p = Vec::new();
                    vanilla::write_varint(&mut p, 0x00);
                    vanilla::write_string(&mut p, &json);
                    self.append_packet(idx, &p);
                }
                0x01 => {
                    if let Ok(v) = r.i64() {
                        let mut p = Vec::new();
                        vanilla::write_varint(&mut p, 0x01);
                        p.extend_from_slice(&v.to_be_bytes());
                        self.append_packet(idx, &p);
                    }
                    if let Some(s) = &mut self.conns[idx].vanilla {
                        s.state = VanillaState::Done;
                    }
                    self.conns[idx].closing_after_flush = true;
                }
                _ => {}
            },
            VanillaState::Login => {
                if id != 0x00 {
                    return;
                }
                if proto_version == 778 {
                    // Modern Login Start: name + client UUID.
                    let Ok(name_raw) = r.string() else { return };
                    let name: String = name_raw.chars().take(16).collect();
                    if name.is_empty() {
                        return;
                    }
                    let mut uuid = uuid_for_name(&name);
                    if r.remaining() >= 16 {
                        if let Ok(b) = r.take(16) {
                            uuid.copy_from_slice(b);
                        }
                    }
                    if let Some(s) = &mut self.conns[idx].vanilla {
                        s.login_name = name.clone();
                        s.login_uuid = uuid;
                        s.state = VanillaState::LoginAck;
                    }
                    let pkt = vanilla26::login_success_packet(&uuid, &name);
                    self.append_packet(idx, &pkt);
                    return;
                }
                let Ok(name) = r.string() else { return };
                let name: String = name.chars().take(16).collect();
                if name.is_empty() {
                    return;
                }
                let uuid = uuid_for_name(&name);
                if let Some(s) = &mut self.conns[idx].vanilla {
                    s.uuid = uuid;
                    s.state = VanillaState::Play;
                }
                // Login Success (login state 0x02): UUID as a
                // dashed 36-char string (1.8.9 format), then name.
                let mut p = Vec::new();
                vanilla::write_varint(&mut p, 0x02);
                vanilla::write_string(&mut p, &uuid_string(&uuid));
                vanilla::write_string(&mut p, &name);
                self.append_packet(idx, &p);
                // Create the player through the shared hello path;
                // the Welcome translation sends Join Game + spawn.
                let version = if proto_version == 47 {
                    TargetVersion::Legacy189
                } else {
                    TargetVersion::Modern264
                };
                self.handle_hello(idx, &name, version, Vec::new());
            }
            VanillaState::LoginAck => {
                if id == 0x03 {
                    if let Some(s) = &mut self.conns[idx].vanilla {
                        s.state = VanillaState::Configuration;
                        s.config_stage = 0;
                    }
                    let pkt = vanilla26::known_packs_packet();
                    self.append_packet(idx, &pkt);
                }
            }
            VanillaState::Configuration => match id {
                0x00 => Self::consume_client_information(&mut r),
                0x04 => {
                    let _ = r.i64(); // keepalive echo
                }
                0x07 => {
                    // Known packs response: consume it, then send
                    // the synchronized configuration bundle once.
                    if let Ok(count) = r.varint() {
                        for _ in 0..count.max(0) {
                            let _ = r.string();
                            let _ = r.string();
                            let _ = r.string();
                        }
                    }
                    let stage = self
                        .conns[idx]
                        .vanilla
                        .as_ref()
                        .map(|s| s.config_stage)
                        .unwrap_or(0);
                    if stage == 0 {
                        if let Some(s) = &mut self.conns[idx].vanilla {
                            s.config_stage = 1;
                        }
                        for pkt in vanilla26::configuration_packets() {
                            self.append_packet(idx, &pkt);
                        }
                    }
                }
                0x03 => {
                    // Acknowledge finish configuration: enter play
                    // and create the player through the shared path.
                    let name = {
                        let s = self.conns[idx].vanilla.as_mut().unwrap();
                        s.state = VanillaState::Play;
                        s.login_name.clone()
                    };
                    if !name.is_empty() {
                        self.handle_hello(idx, &name, TargetVersion::Modern264, Vec::new());
                    }
                }
                _ => {}
            },
            VanillaState::Play => {
                if proto_version == 778 {
                    self.handle_vanilla264_play(idx, id, &mut r);
                    return;
                }
                let Some(pid) = self.conns[idx].player_id else { return };
                match id {
                    0x00 => {
                        let _ = r.varint(); // keepalive echo: ignore
                    }
                    0x01 => {
                        if let Ok(text) = r.string() {
                            self.handle_chat(pid, &text);
                        }
                    }
                    0x03 => {
                        let _ = r.bool_();
                    }
                    0x04 => {
                        if let (Ok(x), Ok(y), Ok(z)) = (r.f64(), r.f64(), r.f64()) {
                            let _ = r.bool_();
                            if let Some(s) = &mut self.conns[idx].vanilla {
                                s.target = Some(Vec3::new(x as f32, y as f32, z as f32));
                            }
                        }
                    }
                    0x05 => {
                        if let (Ok(x), Ok(y), Ok(z), Ok(yaw), Ok(pitch)) =
                            (r.f64(), r.f64(), r.f64(), r.f32(), r.f32())
                        {
                            let _ = r.bool_();
                            if let Some(s) = &mut self.conns[idx].vanilla {
                                s.target = Some(Vec3::new(x as f32, y as f32, z as f32));
                                s.yaw = yaw.to_radians();
                                s.pitch = pitch.to_radians();
                            }
                        }
                    }
                    0x06 => {
                        if let (Ok(yaw), Ok(pitch)) = (r.f32(), r.f32()) {
                            let _ = r.bool_();
                            if let Some(s) = &mut self.conns[idx].vanilla {
                                s.yaw = yaw.to_radians();
                                s.pitch = pitch.to_radians();
                                if s.target.is_none() {
                                    if let Some(p) = self.players.get(&pid) {
                                        s.target = Some(p.body.pos);
                                    }
                                }
                            }
                        }
                    }
                    0x07 => {
                        let status = r.varint().unwrap_or(-1);
                        let pos = BlockPos::new(
                            r.i32().unwrap_or(0),
                            r.i32().unwrap_or(0),
                            r.i32().unwrap_or(0),
                        );
                        let face = r.u8().unwrap_or(0);
                        match status {
                            0 => self.handle_start_mining(pid, pos),
                            2 => self.handle_finish_mining(pid, pos, face),
                            _ => {}
                        }
                    }
                    0x08 => {
                        let pos = BlockPos::new(
                            r.i32().unwrap_or(0),
                            r.i32().unwrap_or(0),
                            r.i32().unwrap_or(0),
                        );
                        let face = r.u8().unwrap_or(255);
                        if face != 255 {
                            let mut held: Option<u16> = None;
                            if let Ok(item_id) = r.i16() {
                                if item_id != -1 {
                                    let _ = r.u8();
                                    let _ = r.i16();
                                    if vanilla::skip_nbt_compound(&mut r).is_err() {
                                        return;
                                    }
                                    held = vanilla::from_legacy_id(item_id as u16);
                                }
                            }
                            let dim = self.players[&pid].dimension;
                            let target_id = self.world_for(dim).get_block(pos);
                            if target_id == block::FURNACE {
                                self.handle_open_furnace(pid, pos);
                            } else if target_id == block::CHEST {
                                self.handle_open_chest(pid, pos);
                            } else if target_id == block::CRAFTING_TABLE {
                                self.handle_open_crafting(pid, pos);
                            } else if matches!(
                                target_id,
                                block::LEVER | block::LEVER_ON | block::BUTTON | block::BUTTON_PRESSED
                            ) {
                                self.handle_interact(pid, pos);
                            } else if let Some(our_id) = held.filter(|id| *id < 1000) {
                                // Packet pos is the clicked block; the
                                // shared placement path takes the
                                // target cell (clicked + face).
                                let (dx, dy, dz) = block::FACE_DIRS[(face as usize).min(5)];
                                let target = pos.offset(dx, dy, dz);
                                self.handle_place(pid, target, face, our_id);
                            } else if held.is_none() {
                                // Empty hand on the client: place from the
                                // server-side selected stack (blocks only).
                                let sel = self
                                    .players
                                    .get(&pid)
                                    .and_then(|p| p.inventory.selected_stack())
                                    .map(|s| s.block_id)
                                    .filter(|id| *id < 1000);
                                if let Some(our_id) = sel {
                                    let (dx, dy, dz) = block::FACE_DIRS[(face as usize).min(5)];
                                    let target = pos.offset(dx, dy, dz);
                                    self.handle_place(pid, target, face, our_id);
                                }
                            }
                        }
                    }
                    0x09 => {
                        if let Ok(slot) = r.i16() {
                            if let Some(p) = self.players.get_mut(&pid) {
                                p.inventory.select((slot.max(0) as usize).min(8));
                            }
                        }
                    }
                    0x02 => {
                        let target = r.varint().unwrap_or(0);
                        let action = r.varint().unwrap_or(0);
                        let _ = r.bool_();
                        if action == 1 && target > 0 {
                            self.handle_attack(pid, target as u32);
                        }
                    }
                    0x0b => {
                        let _entity = r.varint().unwrap_or(0);
                        let action = r.varint().unwrap_or(0);
                        let _aux = r.varint().unwrap_or(0);
                        if let Some(s) = &mut self.conns[idx].vanilla {
                            match action {
                                0 => s.sneak = true,
                                1 => s.sneak = false,
                                _ => {}
                            }
                        }
                    }
                    0x0d => {
                        let _ = r.varint();
                        self.return_table_grid(pid);
                        if let Some(p) = self.players.get_mut(&pid) {
                            p.open_furnace = None;
                            p.open_chest = None;
                            p.open_table = None;
                        }
                        if let Some(s) = &mut self.conns[idx].vanilla {
                            s.furnace_pos = None;
                            s.furnace_window = 0;
                            s.chest_pos = None;
                            s.chest_window = 0;
                            s.table_pos = None;
                            s.table_window = 0;
                        }
                    }
                    0x0e => {
                        // Click Window: window, slot, right-click,
                        // action number, mode, clicked item (ignored:
                        // the server state is authoritative).
                        let window = r.u8().unwrap_or(255);
                        let slot = r.i16().unwrap_or(-999);
                        let right = r.bool_().unwrap_or(false);
                        let action = r.i16().unwrap_or(0);
                        let mode = r.u8().unwrap_or(255);
                        let _claimed = Self::read_slot189(&mut r);
                        let (furnace_active, chest_active, table_active) = {
                            let pl = self.players.get(&pid);
                            (
                                pl.map(|p| p.open_furnace.is_some()).unwrap_or(false),
                                pl.map(|p| p.open_chest.is_some()).unwrap_or(false),
                                pl.map(|p| p.open_table.is_some()).unwrap_or(false),
                            )
                        };
                        let (session_furnace_window, session_chest_window, session_table_window) = {
                            let s = self.conns[idx].vanilla.as_ref().unwrap();
                            (s.furnace_window, s.chest_window, s.table_window)
                        };
                        let use_furnace = furnace_active
                            && session_furnace_window != 0
                            && window as i32 == session_furnace_window;
                        let use_chest = chest_active
                            && session_chest_window != 0
                            && window as i32 == session_chest_window;
                        let use_table = table_active
                            && session_table_window != 0
                            && window as i32 == session_table_window;
                        let valid = if furnace_active {
                            use_furnace
                        } else if chest_active {
                            use_chest
                        } else if table_active {
                            use_table
                        } else {
                            window == 0
                        };
                        if valid && slot >= 0 {
                            let loc = if use_furnace {
                                Self::loc_from_slot_189(true, slot)
                            } else if use_chest {
                                Self::loc_from_slot_chest(slot)
                            } else if use_table {
                                Self::loc_from_slot_table(slot)
                            } else {
                                Self::loc_from_slot_189(false, slot)
                            };
                            if let Some(loc) = loc {
                                match mode {
                                    0 => self.handle_container_click_loc(pid, loc, right),
                                    1 => self.handle_shift_click_loc(pid, loc),
                                    _ => {}
                                }
                            }
                        }
                        let confirm = vanilla::confirm_transaction_packet(window, action, valid);
                        self.append_packet(idx, &confirm);
                        if use_furnace {
                            let items = vanilla::window_items_packet(window, &self.furnace_slots189(pid));
                            self.append_packet(idx, &items);
                        } else if use_chest {
                            let items = vanilla::window_items_packet(window, &self.chest_slots189(pid));
                            self.append_packet(idx, &items);
                        } else if use_table {
                            let items = vanilla::window_items_packet(window, &self.table_slots189(pid));
                            self.append_packet(idx, &items);
                        } else if valid {
                            let items = vanilla::window_items_packet(0, &self.window0_slots189(pid));
                            self.append_packet(idx, &items);
                        }
                        let cursor = self.players.get(&pid).and_then(|p| p.cursor);
                        let carried = vanilla::set_slot_packet(255, 0, &Self::stack_tuple(&cursor));
                        self.append_packet(idx, &carried);
                    }
                    0x0f => {
                        let _window = r.u8().unwrap_or(0);
                        let _action = r.i16().unwrap_or(0);
                        let _accepted = r.bool_().unwrap_or(false);
                    }
                    0x10 => {
                        // Creative Inventory Action: slot + item.
                        let slot = r.i16().unwrap_or(-1);
                        let claimed = Self::read_slot189(&mut r).flatten();
                        if let Some(loc) = Self::loc_from_slot_189(false, slot) {
                            self.apply_creative_slot(pid, loc, claimed);
                        }
                    }
                    0x13 => {
                        if let Ok(flags) = r.u8() {
                            let fly = flags & 0x02 != 0;
                            if let Some(p) = self.players.get_mut(&pid) {
                                if fly && p.gamemode.can_fly() {
                                    p.flying = true;
                                } else if !fly {
                                    p.flying = false;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            VanillaState::Done => {}
        }
    }

    fn handle_client_message(&mut self, idx: usize, msg: ClientMessage) {
        match msg {
            ClientMessage::Hello { username, version, skin_png } => {
                self.handle_hello(idx, &username, version, skin_png);
            }
            ClientMessage::MoveInput {
                forward,
                strafe,
                jump,
                sneak,
                sprint,
                fly_up,
                fly_down,
                fly_toggle,
                yaw,
                pitch,
                client_pos,
                ..
            } => {
                let pid = self.conns[idx].player_id;
                if let Some(pid) = pid {
                    if let Some(p) = self.players.get_mut(&pid) {
                        p.intent = MoveIntent {
                            forward: anticheat::clamp_input(forward),
                            strafe: anticheat::clamp_input(strafe),
                            jump,
                            sneak,
                            sprint,
                            fly_up,
                            fly_down,
                            fly_toggle,
                            yaw: if yaw.is_finite() { yaw } else { 0.0 },
                            pitch: if pitch.is_finite() { pitch } else { 0.0 },
                        };
                        p.last_client_pos = client_pos;
                    }
                }
            }
            ClientMessage::StartMining { pos } => {
                let pid = self.conns[idx].player_id;
                if let Some(pid) = pid {
                    self.handle_start_mining(pid, pos);
                }
            }
            ClientMessage::FinishMining { pos, face } => {
                let pid = self.conns[idx].player_id;
                if let Some(pid) = pid {
                    self.handle_finish_mining(pid, pos, face);
                }
            }
            ClientMessage::PlaceBlock { pos, face, block_id } => {
                let pid = self.conns[idx].player_id;
                if let Some(pid) = pid {
                    self.handle_place(pid, pos, face, block_id);
                }
            }
            ClientMessage::SelectSlot { slot } => {
                if let Some(pid) = self.conns[idx].player_id {
                    if let Some(p) = self.players.get_mut(&pid) {
                        p.inventory.select((slot as usize).min(8));
                    }
                }
            }
            ClientMessage::Chat { text } => {
                if let Some(pid) = self.conns[idx].player_id {
                    self.handle_chat(pid, &text);
                }
            }
            ClientMessage::Respawn => {
                if let Some(pid) = self.conns[idx].player_id {
                    self.handle_respawn(pid);
                }
            }
            ClientMessage::SetGamemode { mode } => {
                if let Some(pid) = self.conns[idx].player_id {
                    let allowed = self.players.get(&pid).map(|p| p.op).unwrap_or(false);
                    if allowed {
                        if let Some(m) = GameMode::from_id(mode) {
                            self.apply_gamemode(pid, m);
                        }
                    } else {
                        self.send_to_player(pid, ServerMessage::System { text: "Only operators can change gamemode.".into() });
                    }
                }
            }
            ClientMessage::AttackEntity { entity_id } => {
                if let Some(pid) = self.conns[idx].player_id {
                    self.handle_attack(pid, entity_id);
                }
            }
            ClientMessage::Craft { recipe_id } => {
                if let Some(pid) = self.conns[idx].player_id {
                    self.handle_craft(pid, recipe_id);
                }
            }
            ClientMessage::OpenFurnace { pos } => {
                if let Some(pid) = self.conns[idx].player_id {
                    self.handle_open_furnace(pid, pos);
                }
            }
            ClientMessage::CloseFurnace => {
                if let Some(pid) = self.conns[idx].player_id {
                    if let Some(p) = self.players.get_mut(&pid) {
                        p.open_furnace = None;
                    }
                }
            }
            ClientMessage::SwapSlots { a, b } => {
                if let Some(pid) = self.conns[idx].player_id {
                    self.handle_swap_slots(pid, a, b);
                }
            }
            ClientMessage::InteractBlock { pos } => {
                if let Some(pid) = self.conns[idx].player_id {
                    self.handle_interact(pid, pos);
                }
            }
            ClientMessage::Ping { seq } => {
                if let Some(pid) = self.conns[idx].player_id {
                    self.send_to_player(pid, ServerMessage::Pong { seq });
                }
            }
        }
    }

    fn handle_hello(&mut self, idx: usize, username: &str, version: TargetVersion, skin_png: Vec<u8>) {
        let name: String = username
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_')
            .take(16)
            .collect();
        let name = if name.len() < 3 { format!("Player{}", self.next_id) } else { name };

        if self.players.len() >= self.config.max_players {
            // kick politely
            let msg = ServerMessage::Kick { reason: "Server full".into() };
            let payload = protocol::encode_server(&msg);
            let conn = &mut self.conns[idx];
            conn.outbound.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            conn.outbound.extend_from_slice(&payload);
            conn.closing_after_flush = true;
            return;
        }
        if self.players.values().any(|p| p.username.eq_ignore_ascii_case(&name)) {
            self.send_conn(idx, ServerMessage::Kick { reason: "Name already online".into() });
            self.conns[idx].closing_after_flush = true;
            return;
        }

        let player_id = self.next_id;
        self.next_id += 1;
        let spawn = self.world.spawn_point();
        let inventory = if self.config.gamemode == GameMode::Creative {
            Inventory::creative_default()
        } else {
            Inventory::empty()
        };
        let is_owner = self.config.owner.as_ref().map(|o| o.eq_ignore_ascii_case(&name)).unwrap_or(false);
        let is_op = is_owner || self.ops.contains(&name.to_lowercase());
        let mut body = Body::new(spawn);
        body.yaw = minecraft_common::worldgen::spawn_yaw(
            self.world.seed,
            spawn.x.floor() as i32,
            spawn.z.floor() as i32,
        );
        let spawn_yaw = body.yaw;

        let player = Player {
            id: player_id,
            username: name.clone(),
            body,
            gamemode: self.config.gamemode,
            health: 20.0,
            hunger: 20,
            inventory: inventory.clone(),
            flying: self.config.gamemode.can_fly(),
            intent: MoveIntent::idle(0.0, 0.0),
            last_client_pos: spawn,
            mining: None,
            skin_png: skin_png.clone(),
            op: is_op,
            dead: false,
            violations: Vec::new(),
            chat_limiter: anticheat::RateLimiter::new(6, Duration::from_secs(2)),
            action_limiter: anticheat::RateLimiter::new(40, Duration::from_secs(1)),
            sent_chunks: HashSet::new(),
            last_correction_tick: 0,
            hunger_acc: 0,
            xp_level: 0,
            xp_progress: 0.0,
            last_attack_tick: 0,
            armor: [None; 4],
            cursor: None,
            open_furnace: None,
            open_chest: None,
            open_table: None,
            craft_grid: [None; 4],
            table_grid: [None; 9],
            dimension: 0,
            portal_time: 0,
            portal_cooldown_until: 0,
        };
        self.players.insert(player_id, player);
        self.conns[idx].player_id = Some(player_id);

        println!("[server] {name} joined (edition {}, {})", version.label(), if is_op { "operator" } else { "player" });

        // Welcome + existing players to the newcomer.
        self.send_conn(
            idx,
            ServerMessage::Welcome {
                player_id,
                seed: self.world.seed,
                version: self.world.version,
                gamemode: self.config.gamemode,
                hardcore: self.config.hardcore,
                dimension: 0,
                spawn,
                inventory,
                motd: self.config.motd.clone(),
            },
        );
        let existing: Vec<ServerMessage> = self
            .players
            .values()
            .filter(|p| p.id != player_id)
            .map(|p| ServerMessage::PlayerJoined {
                player_id: p.id,
                username: p.username.clone(),
                skin_png: p.skin_png.clone(),
                pos: p.body.pos,
                yaw: p.body.yaw,
                dimension: p.dimension,
            })
            .collect();
        for m in existing {
            self.send_conn(idx, m);
        }
        self.send_conn(
            idx,
            ServerMessage::Correction {
                pos: spawn,
                vel: Vec3::ZERO,
                yaw: spawn_yaw,
                pitch: 0.0,
            },
        );
        let entity_spawns: Vec<ServerMessage> = self
            .entities
            .values()
            .filter(|e| e.dimension == 0)
            .map(|e| ServerMessage::EntitySpawn {
                entity_id: e.id,
                kind: e.kind.id(),
                pos: e.body.pos,
                yaw: e.body.yaw,
            })
            .collect();
        for m in entity_spawns {
            self.send_conn(idx, m);
        }
        self.broadcast_except(
            player_id,
            ServerMessage::PlayerJoined {
                player_id,
                username: name.clone(),
                skin_png,
                pos: spawn,
                yaw: spawn_yaw,
                dimension: 0,
            },
        );
        self.broadcast_system(&format!("{name} joined the game"));
        self.send_to_player(
            player_id,
            ServerMessage::System {
                text: format!("Welcome to {} [{}]", self.config.motd, self.world.version.display()),
            },
        );
    }

    fn send_conn(&mut self, idx: usize, msg: ServerMessage) {
        self.append_msg(idx, &msg);
    }

    fn handle_chat(&mut self, pid: u32, text: &str) {
        let (username, allowed) = {
            match self.players.get_mut(&pid) {
                Some(p) => (p.username.clone(), p.chat_limiter.allow()),
                None => return,
            }
        };
        if !allowed {
            self.send_to_player(pid, ServerMessage::System { text: "Slow down!".into() });
            return;
        }
        let text = text.trim().chars().take(protocol::MAX_CHAT_LEN).collect::<String>();
        if text.is_empty() {
            return;
        }
        if let Some(cmd) = text.strip_prefix('/') {
            self.handle_player_command(pid, cmd);
            return;
        }
        self.broadcast_chat(&username, &text);
    }

    fn handle_player_command(&mut self, pid: u32, cmd: &str) {
        let parts: Vec<&str> = cmd.split_whitespace().collect();
        let is_op = self.players.get(&pid).map(|p| p.op).unwrap_or(false);
        match parts.first().copied().unwrap_or("") {
            "spawn" => {
                let spawn = self.world.spawn_point();
                if let Some(p) = self.players.get_mut(&pid) {
                    p.body.pos = spawn;
                    p.body.vel = Vec3::ZERO;
                    p.last_client_pos = spawn;
                }
                self.send_to_player(pid, ServerMessage::Correction { pos: spawn, vel: Vec3::ZERO, yaw: 0.0, pitch: 0.0 });
            }
            "gamemode" => {
                if !is_op {
                    self.send_to_player(pid, ServerMessage::System { text: "Only operators can use /gamemode.".into() });
                    return;
                }
                if let Some(m) = parts.get(1).and_then(|s| GameMode::parse(s)) {
                    self.apply_gamemode(pid, m);
                }
            }
            "tp" => {
                if !is_op {
                    self.send_to_player(pid, ServerMessage::System { text: "Only operators can teleport.".into() });
                    return;
                }
                if parts.len() >= 4 {
                    if let (Ok(x), Ok(y), Ok(z)) = (
                        parts[1].parse::<f32>(),
                        parts[2].parse::<f32>(),
                        parts[3].parse::<f32>(),
                    ) {
                        let pos = Vec3::new(x, y, z);
                        if let Some(p) = self.players.get_mut(&pid) {
                            p.body.pos = pos;
                            p.body.vel = Vec3::ZERO;
                            p.last_client_pos = pos;
                            p.sent_chunks.clear();
                        }
                        self.send_to_player(pid, ServerMessage::Correction { pos, vel: Vec3::ZERO, yaw: 0.0, pitch: 0.0 });
                    }
                }
            }
            _ => self.send_to_player(pid, ServerMessage::System { text: format!("Unknown command /{}", parts.first().unwrap_or(&"")) }),
        }
    }

    fn handle_respawn(&mut self, pid: u32) {
        let (hardcore_dead, username, respawn_dim) = {
            match self.players.get(&pid) {
                Some(p) => (self.config.hardcore && p.dead, p.username.clone(), p.dimension),
                None => return,
            }
        };
        if hardcore_dead {
            self.send_to_player(pid, ServerMessage::System { text: "Hardcore: death is permanent. You spectate forever.".into() });
            return;
        }
        let spawn = self.dimension_world_mut(respawn_dim).spawn_point();
        if let Some(p) = self.players.get_mut(&pid) {
            p.body.pos = spawn;
            p.body.vel = Vec3::ZERO;
            p.body.fall_distance = 0.0;
            p.health = 20.0;
            p.hunger = 20;
            p.xp_level = 0;
            p.xp_progress = 0.0;
            p.dead = false;
            p.open_furnace = None;
            p.mining = None;
            p.last_client_pos = spawn;
            p.sent_chunks.clear();
        }
        self.send_to_player(pid, ServerMessage::Correction { pos: spawn, vel: Vec3::ZERO, yaw: 0.0, pitch: 0.0 });
        self.sync_vitals(pid);
        self.broadcast_system(&format!("{username} respawned"));
    }

    fn player_eye_and_mode(&self, pid: u32) -> Option<(Vec3, GameMode, i32)> {
        self.players.get(&pid).map(|p| (p.body.eye(), p.gamemode, p.dimension))
    }

    fn handle_start_mining(&mut self, pid: u32, pos: BlockPos) {
        let (eye, mode, dim) = match self.player_eye_and_mode(pid) {
            Some(v) => v,
            None => return,
        };
        if !mode.can_break() {
            return;
        }
        let id = self.world_for(dim).get_block(pos);
        if id == block::AIR || block::is_fluid(id) {
            return;
        }
        let centre = Vec3::new(pos.x as f32 + 0.5, pos.y as f32 + 0.5, pos.z as f32 + 0.5);
        if !anticheat::within_reach(eye, centre, mode) {
            if std::env::var("RS_DEBUG").is_ok() {
                eprintln!("[place-reject] reach pos={pos:?} eye={eye:?} mode={mode:?}");
            }
            self.register_violation(pid);
            return;
        }
        if let Some(p) = self.players.get_mut(&pid) {
            p.mining = Some((pos, self.tick));
        }
    }

    fn handle_finish_mining(&mut self, pid: u32, pos: BlockPos, _face: u8) {
        let (eye, mode, start_tick, allowed, dim) = {
            match self.players.get_mut(&pid) {
                Some(p) => (
                    p.body.eye(),
                    p.gamemode,
                    p.mining.filter(|(mp, _)| *mp == pos).map(|(_, t)| t),
                    p.action_limiter.allow(),
                    p.dimension,
                ),
                None => return,
            }
        };
        if !allowed {
            return;
        }
        if !mode.can_break() {
            return;
        }
        let id = self.world_for(dim).get_block(pos);
        if id == block::AIR || block::is_fluid(id) || id == block::NETHER_PORTAL || id == block::END_PORTAL {
            return;
        }
        if id == block::BEDROCK && mode == GameMode::Survival {
            return;
        }
        let centre = Vec3::new(pos.x as f32 + 0.5, pos.y as f32 + 0.5, pos.z as f32 + 0.5);
        if !anticheat::within_reach(eye, centre, mode) {
            self.register_violation(pid);
            return;
        }
        // Line of sight: the first block hit towards the target must
        // be the target itself.
        let dir = centre - eye;
        let hit = physics::raycast(eye, dir, dir.length() + 0.5, |x, y, z| {
            self.world_for(dim).get_block(BlockPos::new(x, y, z))
        });
        let los_ok = match hit {
            Some(h) => h.block == pos,
            None => false,
        };
        if !los_ok {
            return;
        }
        // Mining time (survival): the server measured how long the
        // client actually spent on this block.
        let required = anticheat::required_mine_ticks(id, mode);
        if required > 0 {
            let started = start_tick.unwrap_or_else(|| self.tick.saturating_sub(1));
            if self.tick.saturating_sub(started) < required as u64 {
                return; // too fast: reject silently (instabreak cheat)
            }
        }
        let drop_id = match (self.world.version, id) {
            (_, block::GRAVEL)
                if minecraft_common::worldgen::hash3(self.tick as i64, pos.x, pos.y, pos.z) % 4 == 0 =>
            {
                block::ITEM_FLINT
            }
            (_, when) if when == block::BEDROCK => id,
            (_, block::END_PORTAL_FRAME_EYE) => block::ITEM_EYE_OF_ENDER,
            (TargetVersion::Modern264, block::COAL_ORE) => block::ITEM_COAL,
            (TargetVersion::Modern264, block::IRON_ORE) => block::ITEM_RAW_IRON,
            (TargetVersion::Modern264, block::GOLD_ORE) => block::ITEM_RAW_GOLD,
            (TargetVersion::Modern264, block::DIAMOND_ORE) => block::ITEM_DIAMOND,
            _ => id,
        };
        if let Some(p) = self.players.get_mut(&pid) {
            p.mining = None;
            if mode == GameMode::Survival && id != block::BEDROCK {
                p.inventory.give(drop_id, 1);
            }
        }
        self.dimension_world_mut(dim).set_block(pos, block::AIR);
        self.broadcast_in_dimension(
            dim,
            ServerMessage::BlockUpdate { pos, block_id: block::AIR },
        );
        if id == block::CHEST {
            let contents = self.chests.remove(&(dim, pos));
            if mode == GameMode::Survival {
                if let Some(slots) = contents {
                    if let Some(p) = self.players.get_mut(&pid) {
                        for s in slots.into_iter().flatten() {
                            p.inventory.give(s.block_id, s.count);
                        }
                    }
                }
            }
            let affected: Vec<u32> = self
                .players
                .iter()
                .filter(|(_, p)| p.open_chest == Some((dim, pos)))
                .map(|(pid, _)| *pid)
                .collect();
            for pid in affected {
                if let Some(p) = self.players.get_mut(&pid) {
                    p.open_chest = None;
                }
                self.send_to_player(pid, ServerMessage::ChestClose { pos });
            }
        }
        if id == block::CRAFTING_TABLE {
            let affected: Vec<u32> = self
                .players
                .iter()
                .filter(|(_, p)| p.open_table == Some((dim, pos)))
                .map(|(pid, _)| *pid)
                .collect();
            for pid in affected {
                self.return_table_grid(pid);
                if let Some(p) = self.players.get_mut(&pid) {
                    p.open_table = None;
                }
                self.send_to_player(pid, ServerMessage::CraftingClose { pos });
            }
        }
        if id == block::FURNACE {
            self.furnaces.remove(&(dim, pos));
            let affected: Vec<u32> = self
                .players
                .iter()
                .filter(|(_, p)| p.open_furnace == Some((dim, pos)))
                .map(|(pid, _)| *pid)
                .collect();
            for pid in affected {
                if let Some(p) = self.players.get_mut(&pid) {
                    p.open_furnace = None;
                }
                self.send_to_player(pid, ServerMessage::FurnaceClose { pos });
            }
        }
        self.untrack_redstone(dim, pos);
        self.recompute_redstone();
        if id == block::OBSIDIAN {
            self.prune_portals_near(dim, pos);
        }
        if id == block::END_PORTAL_FRAME || id == block::END_PORTAL_FRAME_EYE {
            self.prune_end_portals_near(dim, pos);
        }
        if mode == GameMode::Survival {
            let xp = match id {
                block::COAL_ORE => 3.0,
                block::IRON_ORE => 2.0,
                block::GOLD_ORE => 4.0,
                block::DIAMOND_ORE => 8.0,
                _ => 0.0,
            };
            if xp > 0.0 {
                if let Some(p) = self.players.get_mut(&pid) {
                    add_xp(p, xp);
                }
            }
            let inv = self.players.get(&pid).map(|p| p.inventory.clone());
            if let Some(inv) = inv {
                self.send_to_player(pid, ServerMessage::InventorySync { inventory: inv, armor: self.players.get(&pid).map(|p| p.armor).unwrap_or([None; 4]) });
            }
            self.sync_vitals(pid);
        }
    }

    fn handle_place(&mut self, pid: u32, pos: BlockPos, face: u8, block_id: u16) {
        let (eye, mode, allowed, dim) = {
            match self.players.get_mut(&pid) {
                Some(p) => (p.body.eye(), p.gamemode, p.action_limiter.allow(), p.dimension),
                None => return,
            }
        };
        if !allowed || !mode.can_place() {
            return;
        }
        if !self.world.version.supports_block(block_id) || block_id == block::AIR {
            return;
        }
        // Wire/lever/button are floor-mounted in this build: only on
        // the top face of a support block.
        if matches!(block_id, block::REDSTONE_WIRE | block::LEVER | block::BUTTON)
            && face != 1
        {
            return;
        }
        if !(0..6).contains(&(face as usize)) {
            return;
        }
        let existing = self.world_for(dim).get_block(pos);
        if existing != block::AIR && !block::is_fluid(existing) {
            if std::env::var("RS_DEBUG").is_ok() {
                eprintln!("[place-reject] occupied pos={pos:?} existing={existing} want={block_id}");
            }
            return;
        }
        let (dx, dy, dz) = block::FACE_DIRS[face as usize];
        let support = pos.offset(-dx, -dy, -dz);
        let support_id = self.world_for(dim).get_block(support);
        if support_id == block::AIR || block::is_fluid(support_id) {
            if std::env::var("RS_DEBUG").is_ok() {
                eprintln!("[place-reject] no-support pos={pos:?} support={support:?} id={support_id} want={block_id}");
            }
            return;
        }
        let centre = Vec3::new(pos.x as f32 + 0.5, pos.y as f32 + 0.5, pos.z as f32 + 0.5);
        if !anticheat::within_reach(eye, centre, mode) {
            self.register_violation(pid);
            return;
        }
        // LOS to the support block's face.
        let face_point = Vec3::new(
            support.x as f32 + 0.5 + dx as f32 * 0.5,
            support.y as f32 + 0.5 + dy as f32 * 0.5,
            support.z as f32 + 0.5 + dz as f32 * 0.5,
        );
        let dir = face_point - eye;
        let hit = physics::raycast(eye, dir, dir.length() + 0.6, |x, y, z| {
            self.world_for(dim).get_block(BlockPos::new(x, y, z))
        });
        if !matches!(hit, Some(h) if h.block == support) {
            if std::env::var("RS_DEBUG").is_ok() {
                eprintln!("[place-reject] los pos={pos:?} support={support:?} hit={hit:?} eye={eye:?}");
            }
            return;
        }
        // Intersection with the player's own body?
        if let Some(p) = self.players.get(&pid) {
            let feet = p.body.pos;
            let overlaps = pos.x as f32 + 1.0 > feet.x - 0.3
                && (pos.x as f32) < feet.x + 0.3
                && pos.z as f32 + 1.0 > feet.z - 0.3
                && (pos.z as f32) < feet.z + 0.3
                && (pos.y as f32 + 1.0) > feet.y
                && (pos.y as f32) < feet.y + physics::PLAYER_HEIGHT;
            if overlaps && block::is_solid(block_id) {
                return;
            }
        }
        if mode == GameMode::Survival {
            let has = self.players.get(&pid).map(|p| p.inventory.count_of(block_id)).unwrap_or(0);
            if has == 0 {
                // Creative-style placement without the item: reject.
                let inv = self.players.get(&pid).map(|p| p.inventory.clone());
                if let Some(inv) = inv {
                    self.send_to_player(pid, ServerMessage::InventorySync { inventory: inv, armor: self.players.get(&pid).map(|p| p.armor).unwrap_or([None; 4]) });
                }
                return;
            }
            if let Some(p) = self.players.get_mut(&pid) {
                p.inventory.take_one(block_id);
            }
        }
        self.dimension_world_mut(dim).set_block(pos, block_id);
        self.broadcast_in_dimension(dim, ServerMessage::BlockUpdate { pos, block_id });
        self.track_redstone(dim, pos, block_id);
        self.recompute_redstone();
        if mode == GameMode::Survival {
            let inv = self.players.get(&pid).map(|p| p.inventory.clone());
            if let Some(inv) = inv {
                self.send_to_player(pid, ServerMessage::InventorySync { inventory: inv, armor: self.players.get(&pid).map(|p| p.armor).unwrap_or([None; 4]) });
            }
        }
    }

    fn handle_attack(&mut self, pid: u32, entity_id: u32) {
        let (eye, mode, selected, last_atk, dim) = {
            match self.players.get(&pid) {
                Some(p) => (
                    p.body.eye(),
                    p.gamemode,
                    p.inventory.selected_stack().map(|s| s.block_id),
                    p.last_attack_tick,
                    p.dimension,
                ),
                None => return,
            }
        };
        if mode == GameMode::Spectator {
            return;
        }
        // Modern editions have an attack cooldown; 1.8.9 does not.
        if self.world.version.has_attack_cooldown()
            && self.tick.saturating_sub(last_atk) < 5
        {
            return;
        }
        let (kind, centre, health) = match self.entities.get(&entity_id) {
            Some(e) if e.dimension == dim => (
                e.kind,
                e.body.pos + Vec3::new(0.0, e.kind.height() / 2.0, 0.0),
                e.health,
            ),
            _ => return,
        };
        let dist = eye.distance(centre);
        if dist > anticheat::max_reach(mode) + kind.half_width() + 0.5 {
            return;
        }
        // Line of sight: no wall closer than the target.
        let dir = centre - eye;
        let hit = physics::raycast(eye, dir, dist + 0.5, |x, y, z| {
            self.world_for(dim).get_block(BlockPos::new(x, y, z))
        });
        if let Some(h) = hit {
            if h.distance < dist - 0.75 {
                return;
            }
        }
        if let Some(p) = self.players.get_mut(&pid) {
            p.last_attack_tick = self.tick;
        }
        let damage = if selected == Some(block::ITEM_WOODEN_PICKAXE) { 2.0 } else { 1.0 };
        let kb = (centre - eye);
        let kb_flat = Vec3::new(kb.x, 0.0, kb.z).normalize_or_zero();
        if health - damage <= 0.0 {
            // Death: drops + XP to the attacker, despawn for everyone.
            let drops: Vec<(u16, u8)> = kind
                .drops()
                .iter()
                .map(|(item, min, max)| {
                    let roll = minecraft_common::worldgen::hash3(self.tick as i64, entity_id as i32, *item as i32, 0);
                    let span = (*max - *min + 1) as u32;
                    (*item, min + (roll % span) as u8)
                })
                .filter(|(_, n)| *n > 0)
                .collect();
            if let Some(p) = self.players.get_mut(&pid) {
                for (item, n) in drops {
                    p.inventory.give(item, n);
                }
                add_xp(p, kind.xp());
            }
            self.entities.remove(&entity_id);
            self.broadcast_in_dimension(dim, ServerMessage::EntityDespawn { entity_id });
            let inv = self.players.get(&pid).map(|p| p.inventory.clone());
            if let Some(inv) = inv {
                self.send_to_player(pid, ServerMessage::InventorySync { inventory: inv, armor: self.players.get(&pid).map(|p| p.armor).unwrap_or([None; 4]) });
            }
            self.sync_vitals(pid);
        } else {
            if let Some(e) = self.entities.get_mut(&entity_id) {
                e.health -= damage;
                e.body.vel += kb_flat * 6.0 + Vec3::new(0.0, 4.0, 0.0);
                let msg = ServerMessage::EntityMove {
                    entity_id,
                    pos: e.body.pos,
                    yaw: e.body.yaw,
                    pitch: e.body.pitch,
                    health: e.health,
                    on_ground: e.body.on_ground,
                };
                e.target = Some(
                    self.players.get(&pid).map(|p| p.body.pos).unwrap_or(e.body.pos),
                );
                self.broadcast_in_dimension(dim, msg);
            }
        }
    }

    fn handle_craft(&mut self, pid: u32, recipe_id: u16) {
        let recipe = match crafting::by_id(recipe_id) {
            Some(r) => *r,
            None => return,
        };
        let (mode, allowed) = {
            match self.players.get_mut(&pid) {
                Some(p) => (p.gamemode, p.action_limiter.allow()),
                None => return,
            }
        };
        if !allowed || mode == GameMode::Spectator {
            return;
        }
        let crafted = {
            let p = self.players.get_mut(&pid).unwrap();
            if mode == GameMode::Creative {
                p.inventory.give(recipe.output_id, recipe.output_count);
                true
            } else {
                crafting::craft(&mut p.inventory, &recipe)
            }
        };
        if !crafted {
            self.send_to_player(
                pid,
                ServerMessage::System {
                    text: "You don't have the ingredients for that recipe.".into(),
                },
            );
            return;
        }
        let inv = self.players.get(&pid).map(|p| p.inventory.clone());
        if let Some(inv) = inv {
            self.send_to_player(pid, ServerMessage::InventorySync { inventory: inv, armor: self.players.get(&pid).map(|p| p.armor).unwrap_or([None; 4]) });
        }
    }

    fn tick_entities(&mut self, dt: f32) {
        // --- spawning (every second, near a player, on dry land) ---
        if self.tick % 20 == 0 && self.entities.len() < 24 {
            if let Some((pid, ppos, pdim)) = self
                .players
                .keys()
                .min()
                .copied()
                .map(|id| (id, self.players[&id].body.pos, self.players[&id].dimension))
            {
                let h1 = minecraft_common::worldgen::hash3(self.tick as i64, pid as i32, 7, 0);
                let h2 = minecraft_common::worldgen::hash3(self.tick as i64, pid as i32, 8, 0);
                let angle = (h1 % 628) as f32 / 100.0;
                let dist = 18.0 + (h2 % 15) as f32;
                let tx = (ppos.x + angle.sin() * dist).floor() as i32;
                let tz = (ppos.z + angle.cos() * dist).floor() as i32;
                let (cx, cz) = (tx.div_euclid(16), tz.div_euclid(16));
                self.dimension_world_mut(pdim).ensure_chunk(cx, cz);
                let sy = self.world_for(pdim).surface_y(tx, tz);
                let top = self.world_for(pdim).get_block(BlockPos::new(tx, sy, tz));
                let dry_land = if pdim == 1 {
                    false
                } else if pdim == -1 {
                    matches!(top, block::NETHERRACK | block::SOUL_SAND)
                } else {
                    matches!(top, block::GRASS_BLOCK | block::SNOW_BLOCK | block::DIRT)
                };
                if dry_land {
                    let night = (13000..23000).contains(&self.time_of_day);
                    let roll = minecraft_common::worldgen::hash3(self.tick as i64, 99, 5, 0) % 100;
                    let kind = if pdim == -1 {
                        if roll < 80 { MobKind::PiglinZombie } else { MobKind::Zombie }
                    } else if night && roll < 35 {
                        MobKind::Zombie
                    } else {
                        [MobKind::Pig, MobKind::Cow, MobKind::Sheep, MobKind::Chicken]
                            [(h1 % 4) as usize]
                    };
                    let id = self.next_entity_id;
                    self.next_entity_id += 1;
                    let mut body = Body::new(Vec3::new(tx as f32 + 0.5, (sy + 1) as f32, tz as f32 + 0.5));
                    body.half_width = kind.half_width();
                    body.height = kind.height();
                    let spawn_pos = body.pos;
                    self.entities.insert(
                        id,
                        MobUnit {
                            id,
                            kind,
                            dimension: pdim,
                            body,
                            home: spawn_pos,
                            health: kind.health(),
                            target: None,
                            think: 0,
                            stall: 0,
                            last_pos: spawn_pos,
                            attack_tick: 0,
                        },
                    );
                    self.broadcast_in_dimension(
                        pdim,
                        ServerMessage::EntitySpawn {
                            entity_id: id,
                            kind: kind.id(),
                            pos: spawn_pos,
                            yaw: 0.0,
                        },
                    );
                }
            }
        }

        // --- per-entity AI + physics ---
        let player_snapshot: Vec<(u32, Vec3, GameMode, i32)> = self
            .players
            .iter()
            .map(|(id, p)| (*id, p.body.pos, p.gamemode, p.dimension))
            .collect();
        let mut damage_events: Vec<(u32, Vec3, Vec3)> = Vec::new(); // player, from, push
        let mut despawn: Vec<u32> = Vec::new();
        let mut move_msgs: Vec<(i32, ServerMessage)> = Vec::new();

        for e in self.entities.values_mut() {
            let mdim = e.dimension;
            let prev_pos = e.body.pos;
            let prev_yaw = e.body.yaw;
            e.think = e.think.saturating_sub(1);
            // The dragon flies a slow circle over the arena and
            // never despawns or lands (basics: no attacks yet).
            if e.kind == MobKind::EnderDragon {
                let ang = self.tick as f32 * 0.01;
                let target = Vec3::new(
                    ang.cos() * 36.0,
                    74.0 + (self.tick as f32 * 0.05).sin() * 4.0,
                    ang.sin() * 36.0,
                );
                let to = target - e.body.pos;
                let dist = to.length();
                let mv = if dist > 0.45 { to / dist * 0.45 } else { to };
                e.body.pos += mv;
                e.body.vel = if dt > 0.0 { mv / dt } else { Vec3::ZERO };
                if mv.length_squared() > 0.0001 {
                    e.body.yaw = (-mv.x).atan2(-mv.z);
                }
                e.body.pitch = 0.0;
                e.body.on_ground = false;
                e.last_pos = e.body.pos;
                move_msgs.push((mdim, ServerMessage::EntityMove {
                    entity_id: e.id,
                    pos: e.body.pos,
                    yaw: e.body.yaw,
                    pitch: e.body.pitch,
                    health: e.health,
                    on_ground: false,
                }));
                continue;
            }
            // Target selection.
            let mut desired: Option<Vec3> = e.target;
            if e.kind.hostile() {
                let nearest = player_snapshot
                    .iter()
                    .filter(|(_, pos, mode, d)| *mode != GameMode::Spectator && *d == mdim)
                    .min_by_key(|(_, pos, _, _)| {
                        (e.body.pos.distance_squared(*pos) * 100.0) as u32
                    })
                    .filter(|(_, pos, _, _)| e.body.pos.distance(*pos) < 18.0)
                    .map(|(_, pos, _, _)| *pos);
                desired = nearest.or(desired);
            } else if e.think == 0 {
                e.think = 20 + (e.id % 10) as u32;
                let h = minecraft_common::worldgen::hash3(self.tick as i64, e.id as i32, 11, 0);
                let angle = (h % 628) as f32 / 100.0;
                let dist = 2.0 + (h % 6) as f32;
                let tx = (e.home.x + angle.sin() * dist).floor() as i32;
                let tz = (e.home.z + angle.cos() * dist).floor() as i32;
                let (cx, cz) = (tx.div_euclid(16), tz.div_euclid(16));
                let mworld = if mdim == -1 { self.nether.as_ref().unwrap_or(&self.world) } else if mdim == 1 { self.end.as_ref().unwrap_or(&self.world) } else { &self.world };
                if mworld.chunk(cx, cz).is_some() {
                    let sy = mworld.surface_y(tx, tz);
                    let top = mworld.get_block(BlockPos::new(tx, sy, tz));
                    if top != block::WATER && top != block::AIR {
                        desired = Some(Vec3::new(tx as f32 + 0.5, (sy + 1) as f32, tz as f32 + 0.5));
                    } else {
                        desired = None;
                    }
                }
            }
            e.target = desired;

            // Movement toward the target (or decay to idle).
            let speed = e.kind.speed();
            match e.target {
                Some(t) => {
                    let to = t - e.body.pos;
                    let flat = Vec3::new(to.x, 0.0, to.z);
                    let dist = flat.length();
                    if dist < 0.6 && !e.kind.hostile() {
                        e.target = None;
                        e.body.vel.x = 0.0;
                        e.body.vel.z = 0.0;
                    } else if dist > 0.01 {
                        let dir = flat / dist;
                        let k = 1.0 - (-4.0 * dt).exp();
                        e.body.vel.x += (dir.x * speed - e.body.vel.x) * k;
                        e.body.vel.z += (dir.z * speed - e.body.vel.z) * k;
                        e.body.yaw = (-dir.x).atan2(-dir.z);
                    }
                }
                None => {
                    let decay = (1.0 - 4.0 * dt).max(0.0);
                    e.body.vel.x *= decay;
                    e.body.vel.z *= decay;
                }
            }

            // Hop when pushing against an obstacle for a while.
            let moved = (e.body.pos - prev_pos).length();
            if e.body.on_ground && moved < 0.02 && e.target.is_some() {
                e.stall += 1;
                if e.stall > 15 {
                    e.body.vel.y = 8.5;
                    e.stall = 0;
                }
            } else {
                e.stall = 0;
            }

            physics::step(if mdim == -1 { self.nether.as_ref().unwrap_or(&self.world) } else if mdim == 1 { self.end.as_ref().unwrap_or(&self.world) } else { &self.world }, &mut e.body, dt, true);
            e.last_pos = e.body.pos;

            // Hostile contact damage.
            if e.kind.hostile() {
                for (pid, ppos, mode, pdim2) in &player_snapshot {
                    if *pdim2 != mdim {
                        continue;
                    }
                    if *mode == GameMode::Spectator {
                        continue;
                    }
                    let d = e.body.pos.distance(*ppos);
                    if d < 1.5 && self.tick >= e.attack_tick + 20 {
                        e.attack_tick = self.tick;
                        damage_events.push((*pid, e.body.pos, (*ppos - e.body.pos).normalize_or_zero()));
                        break;
                    }
                }
            }

            // Despawn far from every player (never the dragon).
            if e.kind != MobKind::EnderDragon && player_snapshot
                .iter()
                .filter(|(_, _, _, d)| *d == mdim)
                .all(|(_, pos, _, _)| e.body.pos.distance(*pos) > 80.0)
            {
                despawn.push(e.id);
                continue;
            }

            // Only broadcast movement when something changed:
            // idle mobs would otherwise flood every client with
            // a teleport packet per tick.
            if (e.body.pos - prev_pos).length_squared() > 0.0 || e.body.yaw != prev_yaw {
                move_msgs.push((mdim, ServerMessage::EntityMove {
                    entity_id: e.id,
                    pos: e.body.pos,
                    yaw: e.body.yaw,
                    pitch: e.body.pitch,
                    health: e.health,
                    on_ground: e.body.on_ground,
                }));
            }
        }

        for id in despawn {
            if let Some(e) = self.entities.remove(&id) {
                self.broadcast_in_dimension(
                    e.dimension,
                    ServerMessage::EntityDespawn { entity_id: id },
                );
            }
        }
        for (pid, from, dir) in damage_events {
            if let Some(p) = self.players.get_mut(&pid) {
                if p.gamemode.takes_damage() && !p.dead {
                    let ap = armor_points(p) as f32;
                    p.health -= 2.0 * (1.0 - ap.min(20.0) * 0.04);
                    p.body.vel += dir * 7.0 + Vec3::new(0.0, 4.0, 0.0);
                }
            }
            self.sync_vitals(pid);
        }
        for (d, m) in move_msgs {
            self.broadcast_in_dimension(d, m);
        }
    }


    fn handle_open_chest(&mut self, pid: u32, pos: BlockPos) {
        let (eye, mode, dim) = match self.player_eye_and_mode(pid) {
            Some(v) => v,
            None => return,
        };
        if mode == GameMode::Spectator {
            return;
        }
        if self.world_for(dim).get_block(pos) != block::CHEST {
            return;
        }
        let centre = Vec3::new(pos.x as f32 + 0.5, pos.y as f32 + 0.5, pos.z as f32 + 0.5);
        if eye.distance(centre) > 6.5 {
            return;
        }
        self.chests.entry((dim, pos)).or_insert([None; 27]);
        self.return_table_grid(pid);
        if let Some(p) = self.players.get_mut(&pid) {
            p.open_chest = Some((dim, pos));
            p.open_furnace = None;
            p.open_table = None;
        }
        self.send_chest_state(pid, dim, pos);
    }

    fn send_chest_state(&mut self, pid: u32, dim: i32, pos: BlockPos) {
        let Some(slots) = self.chests.get(&(dim, pos)).copied() else { return };
        self.send_to_player(pid, ServerMessage::ChestState { pos, slots });
    }

    fn save_chests(&self) {
        let path = self.config.world_path.join("chests.dat");
        let mut buf = Vec::new();
        buf.extend_from_slice(b"MCC1");
        buf.extend_from_slice(&(self.chests.len() as u32).to_le_bytes());
        let mut entries: Vec<_> = self.chests.iter().collect();
        entries.sort_by_key(|((dim, p), _)| (*dim, p.x, p.y, p.z));
        for ((dim, pos), slots) in entries {
            buf.extend_from_slice(&dim.to_le_bytes());
            buf.extend_from_slice(&pos.x.to_le_bytes());
            buf.extend_from_slice(&pos.y.to_le_bytes());
            buf.extend_from_slice(&pos.z.to_le_bytes());
            for slot in slots.iter() {
                match slot {
                    Some(s) => {
                        buf.push(1);
                        buf.extend_from_slice(&s.block_id.to_le_bytes());
                        buf.push(s.count);
                    }
                    None => buf.push(0),
                }
            }
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(&path, buf) {
            eprintln!("[server] chest save failed: {e}");
        }
    }

    fn load_chests(&mut self) {
        let path = self.config.world_path.join("chests.dat");
        let Ok(buf) = std::fs::read(&path) else { return };
        if buf.len() < 8 || &buf[0..4] != b"MCC1" {
            return;
        }
        let n = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
        let mut off = 8usize;
        for _ in 0..n {
            if off + 16 > buf.len() {
                break;
            }
            let dim = i32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
            let x = i32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap());
            let y = i32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap());
            let z = i32::from_le_bytes(buf[off + 12..off + 16].try_into().unwrap());
            off += 16;
            let mut slots: [Option<ItemStack>; 27] = [None; 27];
            let mut ok = true;
            for slot in slots.iter_mut() {
                if off >= buf.len() {
                    ok = false;
                    break;
                }
                let present = buf[off] != 0;
                off += 1;
                if present {
                    if off + 3 > buf.len() {
                        ok = false;
                        break;
                    }
                    let block_id = u16::from_le_bytes(buf[off..off + 2].try_into().unwrap());
                    let count = buf[off + 2];
                    off += 3;
                    *slot = Some(ItemStack { block_id, count });
                }
            }
            if !ok {
                break;
            }
            self.chests.insert((dim, BlockPos::new(x, y, z)), slots);
        }
        println!("[server] loaded {} chest(s)", self.chests.len());
    }

    /// Match the 2x2 crafting grid against shaped recipes whose
    /// pattern fits in 2x2. Returns (recipe index, symbol cells
    /// as grid indices) when the arrangement matches exactly.
    /// Match a square crafting grid (dim 2 for the player grid,
    /// 3 for the crafting table) against shaped recipes whose
    /// pattern fits. Returns (recipe index, symbol cells as grid
    /// indices) when the arrangement matches exactly.
    fn grid_recipe_match(grid: &[Option<ItemStack>], dim: usize) -> Option<(usize, Vec<usize>)> {
        for (idx, recipe) in crafting::RECIPES.iter().enumerate() {
            let rows = recipe.pattern;
            if rows.is_empty() || rows.len() > dim {
                continue;
            }
            let width = rows.iter().map(|r| r.chars().count()).max().unwrap_or(0);
            if width == 0 || width > dim {
                continue;
            }
            let height = rows.len();
            for dy in 0..=(dim - height) {
                for dx in 0..=(dim - width) {
                    let mut cells: Vec<usize> = Vec::new();
                    let mut ok = true;
                    for gy in 0..dim {
                        for gx in 0..dim {
                            let gi = gy * dim + gx;
                            let in_pattern =
                                gy >= dy && gy < dy + height && gx >= dx && gx < dx + width;
                            let expected: Option<u16> = if in_pattern {
                                let ch = rows[gy - dy].chars().nth(gx - dx).unwrap_or(' ');
                                if ch == ' ' {
                                    None
                                } else {
                                    match recipe.symbols.iter().find(|(c, _)| *c == ch) {
                                        Some((_, id)) => Some(*id),
                                        None => {
                                            ok = false;
                                            None
                                        }
                                    }
                                }
                            } else {
                                None
                            };
                            match (grid[gi], expected) {
                                (Some(s), Some(id)) if s.block_id == id => cells.push(gi),
                                (None, None) => {}
                                _ => {
                                    ok = false;
                                }
                            }
                        }
                    }
                    if ok && !cells.is_empty() {
                        return Some((idx, cells));
                    }
                }
            }
        }
        None
    }

    fn grid_result_stack(&self, pid: u32) -> Option<ItemStack> {
        let p = self.players.get(&pid)?;
        let (idx, _) = Self::grid_recipe_match(&p.craft_grid, 2)?;
        let recipe = &crafting::RECIPES[idx];
        Some(ItemStack {
            block_id: recipe.output_id,
            count: recipe.output_count,
        })
    }

    fn table_result_stack(&self, pid: u32) -> Option<ItemStack> {
        let p = self.players.get(&pid)?;
        let (idx, _) = Self::grid_recipe_match(&p.table_grid, 3)?;
        let recipe = &crafting::RECIPES[idx];
        Some(ItemStack {
            block_id: recipe.output_id,
            count: recipe.output_count,
        })
    }

    /// Clicking a derived result slot: consume one item from
    /// each matched grid cell and put the output on the cursor.
    /// `table` selects the 3x3 table grid (true) or the 2x2
    /// player grid (false).
    fn handle_craft_result_click_for(&mut self, pid: u32, table: bool) {
        let Some(p) = self.players.get(&pid) else { return };
        let found = if table {
            Self::grid_recipe_match(&p.table_grid, 3)
        } else {
            Self::grid_recipe_match(&p.craft_grid, 2)
        };
        let Some((idx, cells)) = found else { return };
        let recipe = crafting::RECIPES[idx];
        let cursor = p.cursor;
        match cursor {
            None => {}
            Some(c)
                if c.block_id == recipe.output_id && c.count + recipe.output_count <= 64 => {}
            _ => return,
        }
        if let Some(p) = self.players.get_mut(&pid) {
            for gi in &cells {
                let cell = if table {
                    &mut p.table_grid[*gi]
                } else {
                    &mut p.craft_grid[*gi]
                };
                if let Some(s) = cell {
                    s.count -= 1;
                    if s.count == 0 {
                        *cell = None;
                    }
                }
            }
            match &mut p.cursor {
                Some(c) => c.count += recipe.output_count,
                None => {
                    p.cursor = Some(ItemStack {
                        block_id: recipe.output_id,
                        count: recipe.output_count,
                    })
                }
            }
        }
        self.send_inventory_sync(pid);
        if table {
            if let Some((dim, pos)) = self.players.get(&pid).and_then(|p| p.open_table) {
                self.send_crafting_state(pid, dim, pos);
            }
        }
    }

    fn handle_open_crafting(&mut self, pid: u32, pos: BlockPos) {
        let (eye, mode, dim) = match self.player_eye_and_mode(pid) {
            Some(v) => v,
            None => return,
        };
        if mode == GameMode::Spectator {
            return;
        }
        if self.world_for(dim).get_block(pos) != block::CRAFTING_TABLE {
            return;
        }
        let centre = Vec3::new(pos.x as f32 + 0.5, pos.y as f32 + 0.5, pos.z as f32 + 0.5);
        if eye.distance(centre) > 6.5 {
            return;
        }
        let already = self.players.get(&pid).map(|p| p.open_table) == Some(Some((dim, pos)));
        if !already {
            self.return_table_grid(pid);
        }
        if let Some(p) = self.players.get_mut(&pid) {
            p.open_table = Some((dim, pos));
            p.open_furnace = None;
            p.open_chest = None;
        }
        self.send_crafting_state(pid, dim, pos);
    }

    fn send_crafting_state(&mut self, pid: u32, dim: i32, pos: BlockPos) {
        let Some(p) = self.players.get(&pid) else { return };
        if p.open_table != Some((dim, pos)) {
            return;
        }
        let grid = p.table_grid;
        let result = self.table_result_stack(pid);
        self.send_to_player(pid, ServerMessage::CraftingState { pos, grid, result });
    }

    /// Grid ingredients go back to the player's inventory when
    /// the table GUI closes (this build has no dropped-item
    /// entities to drop them as).
    fn return_table_grid(&mut self, pid: u32) {
        let Some(p) = self.players.get_mut(&pid) else { return };
        let grid = std::mem::replace(&mut p.table_grid, [None; 9]);
        for s in grid.into_iter().flatten() {
            p.inventory.give(s.block_id, s.count);
        }
    }

    fn handle_open_furnace(&mut self, pid: u32, pos: BlockPos) {
        let (eye, mode, dim) = match self.player_eye_and_mode(pid) {
            Some(v) => v,
            None => return,
        };
        if mode == GameMode::Spectator {
            return;
        }
        if self.world_for(dim).get_block(pos) != block::FURNACE {
            return;
        }
        let centre = Vec3::new(pos.x as f32 + 0.5, pos.y as f32 + 0.5, pos.z as f32 + 0.5);
        if eye.distance(centre) > 6.5 {
            return;
        }
        self.furnaces.entry((dim, pos)).or_default();
        self.return_table_grid(pid);
        if let Some(p) = self.players.get_mut(&pid) {
            p.open_furnace = Some((dim, pos));
            p.open_chest = None;
            p.open_table = None;
        }
        self.send_furnace_state(pid, dim, pos);
    }

    fn send_furnace_state(&mut self, pid: u32, dim: i32, pos: BlockPos) {
        let Some(f) = self.furnaces.get(&(dim, pos)) else { return };
        let msg = ServerMessage::FurnaceState {
            pos,
            input: f.input,
            fuel: f.fuel,
            output: f.output,
            cook_progress: f.cook,
            burn_progress: if f.burn_max > 0.0 { (f.burn / f.burn_max).clamp(0.0, 1.0) } else { 0.0 },
        };
        self.send_to_player(pid, msg);
    }

    fn furnace_loc_stack(&self, dim: i32, pos: BlockPos, loc: u8) -> Option<Option<ItemStack>> {
        let f = self.furnaces.get(&(dim, pos))?;
        Some(match loc {
            40 => f.input,
            41 => f.fuel,
            42 => f.output,
            _ => None,
        })
    }

    fn get_stack(&self, pid: u32, loc: u8) -> Option<ItemStack> {
        if loc == 74 {
            return self.grid_result_stack(pid);
        }
        if loc == 119 {
            return self.table_result_stack(pid);
        }
        let p = self.players.get(&pid)?;
        match loc {
            0..=35 => p.inventory.slots[loc as usize],
            50 => p.cursor,
            60..=63 => p.armor[(loc - 60) as usize],
            70..=73 => p.craft_grid[(loc - 70) as usize],
            40..=42 => {
                let (dim, pos) = p.open_furnace?;
                self.furnace_loc_stack(dim, pos, loc)?
            }
            80..=106 => {
                let (dim, pos) = p.open_chest?;
                self.chests.get(&(dim, pos))?[(loc - 80) as usize]
            }
            110..=118 => p.table_grid[(loc - 110) as usize],
            _ => None,
        }
    }

    fn set_stack(&mut self, pid: u32, loc: u8, stack: Option<ItemStack>) -> bool {
        let open_pos = self.players.get(&pid).and_then(|p| p.open_furnace);
        let open_chest_pos = self.players.get(&pid).and_then(|p| p.open_chest);
        match loc {
            0..=35 => {
                if let Some(p) = self.players.get_mut(&pid) {
                    p.inventory.slots[loc as usize] = stack;
                    true
                } else {
                    false
                }
            }
            50 => {
                if let Some(p) = self.players.get_mut(&pid) {
                    p.cursor = stack;
                    true
                } else {
                    false
                }
            }
            60..=63 => {
                if let Some(p) = self.players.get_mut(&pid) {
                    p.armor[(loc - 60) as usize] = stack;
                    true
                } else {
                    false
                }
            }
            70..=73 => {
                if let Some(p) = self.players.get_mut(&pid) {
                    p.craft_grid[(loc - 70) as usize] = stack;
                    true
                } else {
                    false
                }
            }
            74 => false, // derived result slot is never stored directly
            110..=118 => {
                if let Some(p) = self.players.get_mut(&pid) {
                    p.table_grid[(loc - 110) as usize] = stack;
                    true
                } else {
                    false
                }
            }
            119 => false,
            80..=106 => {
                let Some(key) = open_chest_pos else { return false };
                match self.chests.get_mut(&key) {
                    Some(slots) => {
                        slots[(loc - 80) as usize] = stack;
                        true
                    }
                    None => false,
                }
            }
            40..=42 => {
                let Some(key) = open_pos else { return false };
                match self.furnaces.get_mut(&key) {
                    Some(f) => {
                        match loc {
                            40 => f.input = stack,
                            41 => f.fuel = stack,
                            _ => f.output = stack,
                        }
                        true
                    }
                    None => false,
                }
            }
            _ => false,
        }
    }

    fn handle_swap_slots(&mut self, pid: u32, a: u8, b: u8) {
        let valid = |loc: u8| {
            loc <= 35
                || (40..=42).contains(&loc)
                || loc == 50
                || (60..=63).contains(&loc)
                || (70..=74).contains(&loc)
                || (80..=106).contains(&loc)
                || (110..=119).contains(&loc)
        };
        if !valid(a) || !valid(b) || a == b || a == 74 || b == 74 || a == 119 || b == 119 {
            return;
        }
        let (mode, open_pos, open_chest_pos, open_table_pos, cursor_stack) =
            match self.players.get(&pid) {
                Some(p) => (
                    p.gamemode,
                    p.open_furnace,
                    p.open_chest,
                    p.open_table,
                    p.cursor,
                ),
                None => return,
            };
        if mode == GameMode::Spectator {
            return;
        }
        // Chest slots require an open, still-present, nearby chest.
        let chest_locs = [a, b].iter().any(|l| (80..=106).contains(l));
        if chest_locs {
            let Some((odim, opos)) = open_chest_pos else { return };
            if self.world_for(odim).get_block(opos) != block::CHEST {
                return;
            }
            let ppos = self.players[&pid].body.pos;
            let centre = Vec3::new(opos.x as f32 + 0.5, opos.y as f32 + 0.5, opos.z as f32 + 0.5);
            if ppos.distance(centre) > 8.0 {
                return;
            }
        }
        // Table grid slots require an open, nearby crafting table.
        let table_locs = [a, b].iter().any(|l| (110..=118).contains(l));
        if table_locs {
            let Some((odim, opos)) = open_table_pos else { return };
            if self.world_for(odim).get_block(opos) != block::CRAFTING_TABLE {
                return;
            }
            let ppos = self.players[&pid].body.pos;
            let centre = Vec3::new(opos.x as f32 + 0.5, opos.y as f32 + 0.5, opos.z as f32 + 0.5);
            if ppos.distance(centre) > 8.0 {
                return;
            }
        }
        // Furnace slots require an open, still-present, nearby furnace.
        let furnace_locs = [a, b].iter().any(|l| (40..=42).contains(l));
        if furnace_locs {
            let Some((odim, opos)) = open_pos else { return };
            if self.world_for(odim).get_block(opos) != block::FURNACE {
                return;
            }
            let ppos = self.players[&pid].body.pos;
            let centre = Vec3::new(opos.x as f32 + 0.5, opos.y as f32 + 0.5, opos.z as f32 + 0.5);
            if ppos.distance(centre) > 8.0 {
                return;
            }
        }
        let _ = cursor_stack;
        let mut stack_a = self.get_stack(pid, a);
        let mut stack_b = self.get_stack(pid, b);
        // Items may never be placed INTO the furnace output slot.
        if a == 42 || b == 42 {
            let incoming = if a == 42 { stack_b } else { stack_a };
            if incoming.is_some() {
                return;
            }
        }
        // Armor slots only accept their matching piece (or empty).
        for (loc, incoming) in [(a, stack_b), (b, stack_a)] {
            if (60..=63).contains(&loc) {
                if let Some(s) = incoming {
                    let expect = (loc - 60) as usize;
                    match crafting::armor_slot(s.block_id) {
                        Some((slot, _)) if slot == expect => {}
                        _ => return,
                    }
                }
            }
        }
        minecraft_common::player::swap_stacks(&mut stack_a, &mut stack_b);
        if !self.set_stack(pid, a, stack_a) || !self.set_stack(pid, b, stack_b) {
            return;
        }
        // Track who last used the furnace for smelting XP.
        if furnace_locs {
            if let Some(key) = open_pos {
                if let Some(f) = self.furnaces.get_mut(&key) {
                    f.last_player = pid;
                }
                self.send_furnace_state(pid, key.0, key.1);
            }
        }
        if chest_locs {
            if let Some((cdim, cpos)) = open_chest_pos {
                self.send_chest_state(pid, cdim, cpos);
            }
        }
        if table_locs {
            if let Some((tdim, tpos)) = open_table_pos {
                self.send_crafting_state(pid, tdim, tpos);
            }
        }
        self.send_inventory_sync(pid);
    }

    fn send_inventory_sync(&mut self, pid: u32) {
        if let Some(p) = self.players.get(&pid) {
            let msg = ServerMessage::InventorySync {
                inventory: p.inventory.clone(),
                armor: p.armor,
            };
            self.send_to_player(pid, msg);
        }
    }

    fn tick_furnaces(&mut self) {
        let mut xp_grants: Vec<(u32, f32)> = Vec::new();
        let mut open_updates: Vec<(u32, i32, BlockPos)> = Vec::new();
        for ((dim, pos), f) in self.furnaces.iter_mut() {
            let can_smelt = match (f.input, f.output) {
                (Some(inp), out) => {
                    crafting::smelt_output(inp.block_id).map(|o| match out {
                        None => true,
                        Some(o2) => o2.block_id == o && o2.count < 64,
                    }).unwrap_or(false)
                }
                _ => false,
            };
            if f.burn <= 0.0 && can_smelt {
                if let Some(fuel) = f.fuel {
                    let ticks = crafting::fuel_ticks(fuel.block_id);
                    if ticks > 0 {
                        f.burn_max = ticks as f32;
                        f.burn = ticks as f32;
                        let nf = if fuel.count <= 1 {
                            None
                        } else {
                            Some(ItemStack { count: fuel.count - 1, ..fuel })
                        };
                        f.fuel = nf;
                    }
                }
            }
            if f.burn > 0.0 {
                f.burn -= 1.0;
                if can_smelt {
                    f.cook += 1.0 / crafting::SMELT_TICKS as f32;
                    if f.cook >= 1.0 {
                        f.cook = 0.0;
                        if let Some(inp) = f.input {
                            let out_id = crafting::smelt_output(inp.block_id).unwrap();
                            f.input = if inp.count <= 1 {
                                None
                            } else {
                                Some(ItemStack { count: inp.count - 1, ..inp })
                            };
                            match &mut f.output {
                                Some(o) => o.count += 1,
                                None => f.output = Some(ItemStack { block_id: out_id, count: 1 }),
                            }
                            if f.last_player != 0 {
                                xp_grants.push((f.last_player, 0.35));
                            }
                        }
                    }
                } else {
                    f.cook = 0.0;
                }
            } else {
                f.cook = 0.0;
            }
            if f.burn_max > 0.0 && f.burn <= 0.0 {
                f.burn_max = 0.0;
            }
            let _ = (dim, pos);
        }
        for (pid, pts) in xp_grants {
            if let Some(p) = self.players.get_mut(&pid) {
                add_xp(p, pts);
            }
            self.sync_vitals(pid);
        }
        if self.tick % 10 == 0 {
            for p in self.players.values() {
                if let Some((dim, pos)) = p.open_furnace {
                    open_updates.push((p.id, dim, pos));
                }
            }
            for (pid, dim, pos) in open_updates {
                self.send_furnace_state(pid, dim, pos);
            }
        }
    }

    fn save_furnaces(&self) {
        let path = self.config.world_path.join("furnaces.dat");
        let mut buf = Vec::new();
        buf.extend_from_slice(b"MCF2");
        buf.extend_from_slice(&(self.furnaces.len() as u32).to_le_bytes());
        let mut entries: Vec<_> = self.furnaces.iter().collect();
        entries.sort_by_key(|((dim, p), _)| (*dim, p.x, p.y, p.z));
        for ((dim, pos), f) in entries {
            buf.extend_from_slice(&dim.to_le_bytes());
            buf.extend_from_slice(&pos.x.to_le_bytes());
            buf.extend_from_slice(&pos.y.to_le_bytes());
            buf.extend_from_slice(&pos.z.to_le_bytes());
            for slot in [f.input, f.fuel, f.output] {
                match slot {
                    Some(s) => {
                        buf.push(1);
                        buf.extend_from_slice(&s.block_id.to_le_bytes());
                        buf.push(s.count);
                    }
                    None => buf.push(0),
                }
            }
            buf.extend_from_slice(&f.cook.to_le_bytes());
            buf.extend_from_slice(&f.burn.to_le_bytes());
            buf.extend_from_slice(&f.burn_max.to_le_bytes());
            buf.extend_from_slice(&f.last_player.to_le_bytes());
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(&path, buf) {
            eprintln!("[server] furnace save failed: {e}");
        }
    }

    fn load_furnaces(&mut self) {
        let path = self.config.world_path.join("furnaces.dat");
        let Ok(buf) = std::fs::read(&path) else { return };
        let v2 = buf.len() >= 4 && &buf[0..4] == b"MCF2";
        if buf.len() < 8 || !(v2 || &buf[0..4] == b"MCF1") {
            return;
        }
        let n = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
        let mut off = 8usize;
        let mut read = |off: &mut usize| -> Option<&[u8]> {
            let s = buf.get(*off..*off + 1)?;
            *off += 1;
            Some(s)
        };
        let _ = &mut read;
        for _ in 0..n {
            let dim = if v2 {
                if off + 4 > buf.len() {
                    break;
                }
                let d = i32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
                off += 4;
                d
            } else {
                0
            };
            if off + 12 > buf.len() {
                break;
            }
            let x = i32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
            let y = i32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap());
            let z = i32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap());
            off += 12;
            let mut slots: [Option<ItemStack>; 3] = [None; 3];
            let mut ok = true;
            for slot in slots.iter_mut() {
                if off >= buf.len() {
                    ok = false;
                    break;
                }
                let present = buf[off] != 0;
                off += 1;
                if present {
                    if off + 3 > buf.len() {
                        ok = false;
                        break;
                    }
                    let block_id = u16::from_le_bytes(buf[off..off + 2].try_into().unwrap());
                    let count = buf[off + 2];
                    off += 3;
                    *slot = Some(ItemStack { block_id, count });
                }
            }
            if !ok || off + 16 > buf.len() {
                break;
            }
            let cook = f32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
            let burn = f32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap());
            let burn_max = f32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap());
            let last_player = u32::from_le_bytes(buf[off + 12..off + 16].try_into().unwrap());
            off += 16;
            self.furnaces.insert(
                (dim, BlockPos::new(x, y, z)),
                FurnaceUnit {
                    input: slots[0],
                    fuel: slots[1],
                    output: slots[2],
                    cook,
                    burn,
                    burn_max,
                    last_player,
                },
            );
        }
        println!("[server] loaded {} furnace(s)", self.furnaces.len());
    }


fn track_redstone(&mut self, dim: i32, pos: BlockPos, id: u16) {
        match id {
            block::REDSTONE_WIRE | block::REDSTONE_WIRE_ON => {
                self.wires.insert((dim, pos));
            }
            block::REDSTONE_LAMP | block::REDSTONE_LAMP_ON | block::DOOR | block::DOOR_OPEN => {
                self.components.insert((dim, pos));
            }
            block::LEVER | block::LEVER_ON | block::BUTTON | block::BUTTON_PRESSED => {
                self.sources.insert((dim, pos));
            }
            block::NETHER_PORTAL => {
                self.portals.insert((dim, pos));
            }
            _ => {}
        }
    }

    fn untrack_redstone(&mut self, dim: i32, pos: BlockPos) {
        self.wires.remove(&(dim, pos));
        self.components.remove(&(dim, pos));
        self.sources.remove(&(dim, pos));
        self.button_timers.remove(&(dim, pos));
        self.portals.remove(&(dim, pos));
    }

    fn scan_chunk_redstone(&mut self, dim: i32, cx: i32, cz: i32) {
        if !self.tracked_chunks.insert((dim, cx, cz)) {
            return;
        }
        let Some(chunk) = self.world_for(dim).chunk(cx, cz).cloned() else { return };
        for y in 0..minecraft_common::world::WORLD_HEIGHT {
            for z in 0..16 {
                for x in 0..16 {
                    let id = chunk.get_local(x, y, z);
                    if id != block::AIR {
                        self.track_redstone(dim, BlockPos::new(cx * 16 + x, y, cz * 16 + z), id);
                    }
                }
            }
        }
    }

    fn handle_interact(&mut self, pid: u32, pos: BlockPos) {
        let (eye, mode, dim, selected) = {
            match self.players.get(&pid) {
                Some(p) => (
                    p.body.eye(),
                    p.gamemode,
                    p.dimension,
                    p.inventory.selected_stack().map(|s| s.block_id),
                ),
                None => return,
            }
        };
        if mode == GameMode::Spectator {
            return;
        }
        let id = self.world_for(dim).get_block(pos);
        if !matches!(
            id,
            block::LEVER
                | block::LEVER_ON
                | block::BUTTON
                | block::BUTTON_PRESSED
                | block::OBSIDIAN
                | block::END_PORTAL_FRAME
                | block::END_PORTAL_FRAME_EYE
        ) {
            return;
        }
        if std::env::var("RS_DEBUG").is_ok() {
            eprintln!("[interact] pid={pid} pos={pos:?} block={id} eye={eye:?} mode={mode:?} selected={selected:?} dim={dim}");
        }
        let centre = Vec3::new(pos.x as f32 + 0.5, pos.y as f32 + 0.5, pos.z as f32 + 0.5);
        if eye.distance(centre) > 6.5 {
            return;
        }
        // Aim at the closest point of the block's AABB (the face a
        // real player would click), not its centre: from inside a
        // portal frame the centre ray clips the side column.
        let closest = Vec3::new(
            eye.x.clamp(pos.x as f32, pos.x as f32 + 1.0),
            eye.y.clamp(pos.y as f32, pos.y as f32 + 1.0),
            eye.z.clamp(pos.z as f32, pos.z as f32 + 1.0),
        );
        let dist = eye.distance(closest);
        let hit = physics::raycast(eye, closest - eye, dist + 0.5, |x, y, z| {
            self.world_for(dim).get_block(BlockPos::new(x, y, z))
        });
        if std::env::var("RS_DEBUG").is_ok() {
            eprintln!("[interact] dist={dist:.2} hit={hit:?}");
        }
        if let Some(h) = hit {
            if h.block != pos && h.distance < dist - 0.75 {
                return;
            }
        }
        // Eye of Ender on an end-portal frame (creative exception
        // documented: creative players need not hold the eye).
        if id == block::END_PORTAL_FRAME || id == block::END_PORTAL_FRAME_EYE {
            if id == block::END_PORTAL_FRAME {
                if selected != Some(block::ITEM_EYE_OF_ENDER) && mode != GameMode::Creative {
                    return;
                }
                if mode == GameMode::Survival {
                    if let Some(p) = self.players.get_mut(&pid) {
                        p.inventory.take_one(block::ITEM_EYE_OF_ENDER);
                    }
                }
                self.dimension_world_mut(dim)
                    .set_block(pos, block::END_PORTAL_FRAME_EYE);
                self.broadcast_in_dimension(
                    dim,
                    ServerMessage::BlockUpdate { pos, block_id: block::END_PORTAL_FRAME_EYE },
                );
            }
            self.try_activate_end_portal(dim, pos);
            return;
        }
        // Ignition: flint & steel on a valid obsidian frame.
        if id == block::OBSIDIAN {
            if selected == Some(block::ITEM_FLINT_AND_STEEL) || mode == GameMode::Creative {
                let frame = find_portal_frame(self.world_for(dim), pos);
                if std::env::var("RS_DEBUG").is_ok() {
                    eprintln!("[interact] ignite attempt frame={frame:?}");
                }
                if let Some((a, b)) = frame {
                    let mut updates = Vec::new();
                    {
                        let w = self.dimension_world_mut(dim);
                        for x in a.x..=b.x {
                            for y in a.y..=b.y {
                                for z in a.z..=b.z {
                                    let p = BlockPos::new(x, y, z);
                                    if w.get_block(p) == block::AIR {
                                        w.set_block(p, block::NETHER_PORTAL);
                                        updates.push(p);
                                    }
                                }
                            }
                        }
                    }
                    for p in updates {
                        self.portals.insert((dim, p));
                        self.broadcast_in_dimension(
                            dim,
                            ServerMessage::BlockUpdate { pos: p, block_id: block::NETHER_PORTAL },
                        );
                    }
                }
            }
            return;
        }
        match id {
            block::LEVER => {
                self.dimension_world_mut(dim).set_block(pos, block::LEVER_ON);
                self.broadcast_in_dimension(
                    dim,
                    ServerMessage::BlockUpdate { pos, block_id: block::LEVER_ON },
                );
                self.recompute_redstone();
            }
            block::LEVER_ON => {
                self.dimension_world_mut(dim).set_block(pos, block::LEVER);
                self.broadcast_in_dimension(
                    dim,
                    ServerMessage::BlockUpdate { pos, block_id: block::LEVER },
                );
                self.recompute_redstone();
            }
            block::BUTTON => {
                self.dimension_world_mut(dim).set_block(pos, block::BUTTON_PRESSED);
                self.broadcast_in_dimension(
                    dim,
                    ServerMessage::BlockUpdate { pos, block_id: block::BUTTON_PRESSED },
                );
                self.button_timers.insert((dim, pos), self.tick);
                self.recompute_redstone();
            }
            block::BUTTON_PRESSED => {
                // Re-pressing refreshes the timer (vanilla behaviour).
                self.button_timers.insert((dim, pos), self.tick);
            }
            _ => {}
        }
    }

    fn tick_redstone_buttons(&mut self) {
        if self.button_timers.is_empty() {
            return;
        }
        let expired: Vec<(i32, BlockPos)> = self
            .button_timers
            .iter()
            .filter(|(_, t)| self.tick >= **t + 20)
            .map(|(k, _)| *k)
            .collect();
        if expired.is_empty() {
            return;
        }
        for (dim, pos) in expired {
            self.button_timers.remove(&(dim, pos));
            if self.world_for(dim).get_block(pos) == block::BUTTON_PRESSED {
                self.dimension_world_mut(dim).set_block(pos, block::BUTTON);
                self.broadcast_in_dimension(
                    dim,
                    ServerMessage::BlockUpdate { pos, block_id: block::BUTTON },
                );
            }
        }
        self.recompute_redstone();
    }

    fn recompute_redstone(&mut self) {
        for dim in [0, -1, 1] {
            if dim == -1 && self.nether.is_none() {
                continue;
            }
            if dim == 1 && self.end.is_none() {
                continue;
            }
            let any = self.wires.iter().any(|(d, _)| *d == dim)
                || self.sources.iter().any(|(d, _)| *d == dim)
                || self.components.iter().any(|(d, _)| *d == dim);
            if any {
                self.recompute_dim(dim);
            }
        }
    }

    fn recompute_dim(&mut self, dim: i32) {
        let wires_d: Vec<BlockPos> = self
            .wires
            .iter()
            .filter(|(d, _)| *d == dim)
            .map(|(_, p)| *p)
            .collect();
        let sources_d: Vec<BlockPos> = self
            .sources
            .iter()
            .filter(|(d, _)| *d == dim)
            .map(|(_, p)| *p)
            .collect();
        let comps_d: Vec<BlockPos> = self
            .components
            .iter()
            .filter(|(d, _)| *d == dim)
            .map(|(_, p)| *p)
            .collect();
        if wires_d.is_empty() && sources_d.is_empty() && comps_d.is_empty() {
            return;
        }
        // Prune unsupported wires/sources.
        let mut to_break: Vec<BlockPos> = Vec::new();
        for pos in wires_d.iter().chain(sources_d.iter()) {
            if !block::is_solid(self.world_for(dim).get_block(pos.offset(0, -1, 0))) {
                to_break.push(*pos);
            }
        }
        for pos in to_break {
            self.untrack_redstone(dim, pos);
            self.dimension_world_mut(dim).set_block(pos, block::AIR);
            self.broadcast_in_dimension(
                dim,
                ServerMessage::BlockUpdate { pos, block_id: block::AIR },
            );
        }
        let wires_set: HashSet<BlockPos> = self
            .wires
            .iter()
            .filter(|(d, _)| *d == dim)
            .map(|(_, p)| *p)
            .collect();
        // Strongly powered blocks (support under an active floor source).
        let strong: HashSet<BlockPos> = self
            .sources
            .iter()
            .copied()
            .filter(|(d, p)| *d == dim)
            .map(|(_, p)| p)
            .filter(|p| {
                matches!(
                    self.world_for(dim).get_block(*p),
                    block::LEVER_ON | block::BUTTON_PRESSED
                )
            })
            .map(|p| p.offset(0, -1, 0))
            .collect();
        // Weakly powered: strong blocks weakly power their neighbours.
        let mut weak: HashSet<BlockPos> = strong.iter().copied().collect();
        for b in &strong {
            for (dx, dy, dz) in [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)] {
                weak.insert(b.offset(dx, dy, dz));
            }
        }
        // Wire power BFS.
        let mut power: HashMap<BlockPos, u8> = HashMap::new();
        let mut queue: VecDeque<BlockPos> = VecDeque::new();
        for wire in &wires_set {
            let mut p = 0u8;
            if weak.contains(&wire.offset(0, -1, 0)) {
                p = 15;
            }
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                if strong.contains(&wire.offset(dx, 0, dz)) {
                    p = p.max(14);
                }
            }
            if p > 0 {
                power.insert(*wire, p);
                queue.push_back(*wire);
            }
        }
        while let Some(pos) = queue.pop_front() {
            let cur = power[&pos];
            if cur <= 1 {
                continue;
            }
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let n = pos.offset(dx, 0, dz);
                if wires_set.contains(&n) {
                    let np = cur - 1;
                    if power.get(&n).copied().unwrap_or(0) < np {
                        power.insert(n, np);
                        queue.push_back(n);
                    }
                }
            }
        }
        // Apply wire states.
        for pos in &wires_set {
            let want = if power.get(pos).copied().unwrap_or(0) > 0 {
                block::REDSTONE_WIRE_ON
            } else {
                block::REDSTONE_WIRE
            };
            if self.world_for(dim).get_block(*pos) != want {
                self.dimension_world_mut(dim).set_block(*pos, want);
                self.broadcast_in_dimension(
                    dim,
                    ServerMessage::BlockUpdate { pos: *pos, block_id: want },
                );
            }
        }
        // Apply lamp/door states.
        for pos in &comps_d {
            let powered = [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)]
                .iter()
                .any(|(dx, dy, dz)| {
                    let n = pos.offset(*dx, *dy, *dz);
                    strong.contains(&n)
                        || weak.contains(&n)
                        || (wires_set.contains(&n) && power.get(&n).copied().unwrap_or(0) > 0)
                });
            let cur = self.world_for(dim).get_block(*pos);
            let want = match cur {
                block::REDSTONE_LAMP | block::REDSTONE_LAMP_ON => {
                    if powered { block::REDSTONE_LAMP_ON } else { block::REDSTONE_LAMP }
                }
                block::DOOR | block::DOOR_OPEN => {
                    if powered { block::DOOR_OPEN } else { block::DOOR }
                }
                _ => continue,
            };
            if want != cur {
                self.dimension_world_mut(dim).set_block(*pos, want);
                self.broadcast_in_dimension(
                    dim,
                    ServerMessage::BlockUpdate { pos: *pos, block_id: want },
                );
            }
        }
        for (pos, p) in power {
            self.wire_power.insert((dim, pos), p);
        }
    }

    /// Remove portal blocks whose frame was damaged (vanilla behaviour).
    fn prune_portals_near(&mut self, dim: i32, broken: BlockPos) {
        let seeds: Vec<BlockPos> = self
            .portals
            .iter()
            .filter(|(d, p)| {
                *d == dim
                    && (p.x - broken.x).abs() <= 6
                    && (p.y - broken.y).abs() <= 6
                    && (p.z - broken.z).abs() <= 6
            })
            .map(|(_, p)| *p)
            .collect();
        if seeds.is_empty() {
            return;
        }
        let mut visited: HashSet<BlockPos> = HashSet::new();
        for seed in seeds {
            if visited.contains(&seed) {
                continue;
            }
            // BFS one connected portal component.
            let mut component: Vec<BlockPos> = Vec::new();
            let mut stack = vec![seed];
            visited.insert(seed);
            while let Some(p) = stack.pop() {
                component.push(p);
                for (dx, dy, dz) in [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)] {
                    let n = p.offset(dx, dy, dz);
                    if self.portals.contains(&(dim, n)) && !visited.contains(&n) {
                        visited.insert(n);
                        stack.push(n);
                    }
                }
            }
            if !portal_frame_valid(self.world_for(dim), &component) {
                for p in component {
                    self.portals.remove(&(dim, p));
                    self.dimension_world_mut(dim).set_block(p, block::AIR);
                    self.broadcast_in_dimension(
                        dim,
                        ServerMessage::BlockUpdate { pos: p, block_id: block::AIR },
                    );
                }
            }
        }
    }

    fn ensure_end_dragon(&mut self) {
        if self.end.is_none() {
            return;
        }
        if self
            .entities
            .values()
            .any(|e| e.kind == MobKind::EnderDragon && e.dimension == 1)
        {
            return;
        }
        let id = self.next_entity_id;
        self.next_entity_id += 1;
        let kind = MobKind::EnderDragon;
        let mut body = Body::new(Vec3::new(24.5, 72.0, 0.5));
        body.half_width = kind.half_width();
        body.height = kind.height();
        let spawn_pos = body.pos;
        self.entities.insert(
            id,
            MobUnit {
                id,
                kind,
                dimension: 1,
                body,
                home: spawn_pos,
                health: kind.health(),
                target: None,
                think: 0,
                stall: 0,
                last_pos: spawn_pos,
                attack_tick: 0,
            },
        );
        self.broadcast_in_dimension(
            1,
            ServerMessage::EntitySpawn {
                entity_id: id,
                kind: kind.id(),
                pos: spawn_pos,
                yaw: 0.0,
            },
        );
    }

    /// Fill the 3x3 interior with portal blocks when every frame
    /// in the ring around `clicked` holds an eye.
    fn try_activate_end_portal(&mut self, dim: i32, clicked: BlockPos) {
        for (rx, rz) in END_PORTAL_RING {
            let centre = BlockPos::new(clicked.x - rx, clicked.y, clicked.z - rz);
            let (ring_filled, interior_air) = {
                let w = self.world_for(dim);
                let ring_filled = END_PORTAL_RING.iter().all(|(ox, oz)| {
                    w.get_block(BlockPos::new(centre.x + ox, centre.y, centre.z + oz))
                        == block::END_PORTAL_FRAME_EYE
                });
                let interior_air = (-1..=1).all(|dx| {
                    (-1..=1).all(|dz| {
                        w.get_block(BlockPos::new(centre.x + dx, centre.y, centre.z + dz))
                            == block::AIR
                    })
                });
                (ring_filled, interior_air)
            };
            if !ring_filled || !interior_air {
                continue;
            }
            let mut updates = Vec::new();
            {
                let w = self.dimension_world_mut(dim);
                for dx in -1..=1 {
                    for dz in -1..=1 {
                        let pos = BlockPos::new(centre.x + dx, centre.y, centre.z + dz);
                        w.set_block(pos, block::END_PORTAL);
                        updates.push(pos);
                    }
                }
            }
            for pos in updates {
                self.broadcast_in_dimension(
                    dim,
                    ServerMessage::BlockUpdate { pos, block_id: block::END_PORTAL },
                );
            }
            return;
        }
    }

    /// Remove portal blocks whose frame ring broke near `broken`.
    fn prune_end_portals_near(&mut self, dim: i32, broken: BlockPos) {
        for dx in -2..=2 {
            for dz in -2..=2 {
                let centre = BlockPos::new(broken.x + dx, broken.y, broken.z + dz);
                let ring_filled = {
                    let w = self.world_for(dim);
                    END_PORTAL_RING.iter().all(|(ox, oz)| {
                        matches!(
                            w.get_block(BlockPos::new(centre.x + ox, centre.y, centre.z + oz)),
                            block::END_PORTAL_FRAME | block::END_PORTAL_FRAME_EYE
                        )
                    })
                };
                if ring_filled {
                    continue;
                }
                let mut updates = Vec::new();
                {
                    let w = self.dimension_world_mut(dim);
                    for ix in -1..=1 {
                        for iz in -1..=1 {
                            let pos = BlockPos::new(centre.x + ix, centre.y, centre.z + iz);
                            if w.get_block(pos) == block::END_PORTAL {
                                w.set_block(pos, block::AIR);
                                updates.push(pos);
                            }
                        }
                    }
                }
                for pos in updates {
                    self.broadcast_in_dimension(
                        dim,
                        ServerMessage::BlockUpdate { pos, block_id: block::AIR },
                    );
                }
            }
        }
    }

    fn travel_player(&mut self, pid: u32, end_portal: bool) {
        let (old_dim, username, skin_png, pos, yaw, pitch) = {
            match self.players.get(&pid) {
                Some(p) => (
                    p.dimension,
                    p.username.clone(),
                    p.skin_png.clone(),
                    p.body.pos,
                    p.body.yaw,
                    p.body.pitch,
                ),
                None => return,
            }
        };
        let to_dim: i32;
        let dest_feet: Vec3;
        let arrival_yaw: f32;
        if end_portal {
            if old_dim == 0 {
                to_dim = 1;
                let _ = self.dimension_world_mut(to_dim);
                dest_feet = Vec3::new(100.5, 50.0, 0.5);
                arrival_yaw = std::f32::consts::FRAC_PI_2;
            } else {
                to_dim = 0;
                dest_feet = self.world.spawn_point();
                arrival_yaw = yaw;
            }
        } else {
            to_dim = if old_dim == 0 { -1 } else { 0 };
            let mapped_x = if to_dim == -1 { (pos.x / 8.0).floor() } else { pos.x * 8.0 };
            let mapped_z = if to_dim == -1 { (pos.z / 8.0).floor() } else { pos.z * 8.0 };
            let mapped_y = pos.y.clamp(4.0, if to_dim == -1 { 100.0 } else { 250.0 });
            let target = Vec3::new(mapped_x, mapped_y, mapped_z);
            // Ensure the destination world exists.
            {
                let _ = self.dimension_world_mut(to_dim);
            }
            let nearest: Option<BlockPos> = self
                .portals
                .iter()
                .filter(|(d, _)| *d == to_dim)
                .map(|(_, p)| *p)
                .min_by_key(|p| {
                    let c = Vec3::new(p.x as f32 + 0.5, p.y as f32 + 0.5, p.z as f32 + 0.5);
                    (c.distance_squared(target) * 100.0) as u64
                })
                .filter(|p| {
                    Vec3::new(p.x as f32 + 0.5, p.y as f32 + 0.5, p.z as f32 + 0.5).distance(target) < 128.0
                });
            dest_feet = if let Some(cell) = nearest {
                let mut bottom = cell;
                while self.world_for(to_dim).get_block(bottom.offset(0, -1, 0)) == block::NETHER_PORTAL {
                    bottom = bottom.offset(0, -1, 0);
                }
                Vec3::new(bottom.x as f32 + 0.5, bottom.y as f32, bottom.z as f32 + 0.5)
            } else {
                // Build a fresh portal frame at the mapped position.
                let mx = mapped_x.floor() as i32;
                let mz = mapped_z.floor() as i32;
                let bx = mx - 1;
                let mut updates: Vec<(BlockPos, u16)> = Vec::new();
                let platform_id = if to_dim == -1 { block::NETHERRACK } else { block::STONE };
                {
                    let w = self.dimension_world_mut(to_dim);
                    w.ensure_chunk(bx.div_euclid(16), mz.div_euclid(16));
                    let gy = w.surface_y(mx, mz).clamp(2, if to_dim == -1 { 110 } else { 240 });
                    let mut set = |w: &mut World, p: BlockPos, id: u16, ups: &mut Vec<(BlockPos, u16)>| {
                        w.set_block(p, id);
                        ups.push((p, id));
                    };
                    for x in bx..=bx + 3 {
                        set(w, BlockPos::new(x, gy, mz), platform_id, &mut updates);
                        set(w, BlockPos::new(x, gy + 1, mz), block::OBSIDIAN, &mut updates);
                        set(w, BlockPos::new(x, gy + 5, mz), block::OBSIDIAN, &mut updates);
                    }
                    for y in gy + 2..=gy + 4 {
                        set(w, BlockPos::new(bx, y, mz), block::OBSIDIAN, &mut updates);
                        set(w, BlockPos::new(bx + 3, y, mz), block::OBSIDIAN, &mut updates);
                        set(w, BlockPos::new(bx + 1, y, mz), block::NETHER_PORTAL, &mut updates);
                        set(w, BlockPos::new(bx + 2, y, mz), block::NETHER_PORTAL, &mut updates);
                    }
                    (bx, gy)
                };
                let (bx, gy) = {
                    // recompute from the updates: bottom frame row is gy+1
                    let bottom_y = updates
                        .iter()
                        .filter(|(_, id)| *id == block::NETHER_PORTAL)
                        .map(|(p, _)| p.y)
                        .min()
                        .unwrap_or(35);
                    let min_x = updates
                        .iter()
                        .filter(|(_, id)| *id == block::NETHER_PORTAL)
                        .map(|(p, _)| p.x)
                        .min()
                        .unwrap_or(mx);
                    (min_x, bottom_y)
                };
                let _ = (bx, gy);
                for (p, id) in &updates {
                    if *id == block::NETHER_PORTAL {
                        self.portals.insert((to_dim, *p));
                    }
                    self.broadcast_in_dimension(
                        to_dim,
                        ServerMessage::BlockUpdate { pos: *p, block_id: *id },
                    );
                }
                let first_portal = updates
                    .iter()
                    .find(|(_, id)| *id == block::NETHER_PORTAL)
                    .map(|(p, _)| *p)
                    .unwrap_or(BlockPos::new(mx, 35, mz));
                Vec3::new(first_portal.x as f32 + 0.5, first_portal.y as f32, first_portal.z as f32 + 0.5)
            };

            arrival_yaw = yaw;
        }
        let yaw = arrival_yaw;

        // Leave the old dimension (others), switch, arrive (others).
        self.broadcast_in_dimension(old_dim, ServerMessage::PlayerLeft { player_id: pid });
        if let Some(p) = self.players.get_mut(&pid) {
            p.dimension = to_dim;
            p.body.pos = dest_feet;
            p.body.vel = Vec3::ZERO;
            p.body.yaw = yaw;
            p.body.pitch = pitch;
            p.sent_chunks.clear();
            p.portal_time = 0;
            p.portal_cooldown_until = self.tick + 100;
            p.last_client_pos = dest_feet;
        }
        self.send_to_player(pid, ServerMessage::DimensionChange { dimension: to_dim });
        self.send_to_player(
            pid,
            ServerMessage::Correction {
                pos: dest_feet,
                vel: Vec3::ZERO,
                yaw,
                pitch,
            },
        );
        self.send_to_player(
            pid,
            ServerMessage::System {
                text: match to_dim {
                    -1 => "You arrived in the Nether.".into(),
                    1 => "You arrived in the End.".into(),
                    _ => "You returned to the Overworld.".into(),
                },
            },
        );
        self.broadcast_in_dimension(
            to_dim,
            ServerMessage::PlayerJoined {
                player_id: pid,
                username: username.clone(),
                skin_png: skin_png.clone(),
                pos: dest_feet,
                yaw,
                dimension: to_dim,
            },
        );
        // The traveler sees existing players/entities in the new dimension.
        let others: Vec<ServerMessage> = self
            .players
            .iter()
            .filter(|(id, p)| **id != pid && p.dimension == to_dim)
            .map(|(id, p)| ServerMessage::PlayerJoined {
                player_id: *id,
                username: p.username.clone(),
                skin_png: p.skin_png.clone(),
                pos: p.body.pos,
                yaw: p.body.yaw,
                dimension: to_dim,
            })
            .collect();
        for m in others {
            self.send_conn_by_player(pid, m);
        }
        let spawns: Vec<ServerMessage> = self
            .entities
            .values()
            .filter(|e| e.dimension == to_dim)
            .map(|e| ServerMessage::EntitySpawn {
                entity_id: e.id,
                kind: e.kind.id(),
                pos: e.body.pos,
                yaw: e.body.yaw,
            })
            .collect();
        for m in spawns {
            self.send_conn_by_player(pid, m);
        }
    }

    fn send_conn_by_player(&mut self, pid: u32, msg: ServerMessage) {
        self.send_to_player(pid, msg);
    }

    fn tick_simulation(&mut self) {
        let dt = 0.05f32;
        let ids: Vec<u32> = self.players.keys().copied().collect();
        let mut moves: Vec<(i32, ServerMessage)> = Vec::new();
        let mut travel_pids: Vec<(u32, bool)> = Vec::new();

        for pid in ids {
            // Clone what we need to avoid holding borrows.
            let (mut intent, gamemode, was_dead, dim) = {
                let p = &self.players[&pid];
                (p.intent, p.gamemode, p.dead, p.dimension)
            };
            // Vanilla 1.8.9 clients report positions, not intent:
            // derive intent from the reported delta each tick so the
            // shared simulation (and anti-cheat) still applies.
            {
                let vdata = self.conns.iter().find_map(|c| {
                    if c.player_id == Some(pid)
                        && matches!(c.proto, ProtoKind::Vanilla189 | ProtoKind::Vanilla264)
                    {
                        c.vanilla.as_ref().map(|s| (s.target, s.yaw, s.pitch, s.sneak))
                    } else {
                        None
                    }
                });
                if let Some((Some(tpos), tyaw, tpitch, sneak)) = vdata {
                    let ppos = self.players[&pid].body.pos;
                    let delta = tpos - ppos;
                    let fwd = physics::forward_flat(tyaw);
                    let right = physics::right_flat(tyaw);
                    let fwd_amt = delta.x * fwd.x + delta.z * fwd.z;
                    let right_amt = delta.x * right.x + delta.z * right.z;
                    let speed_h = (delta.x * delta.x + delta.z * delta.z).sqrt() / dt;
                    intent = MoveIntent {
                        forward: (fwd_amt / (5.61 * dt)).clamp(-1.0, 1.0),
                        strafe: (right_amt / (5.61 * dt)).clamp(-1.0, 1.0),
                        jump: delta.y > 0.03,
                        sneak,
                        sprint: speed_h > 4.6,
                        fly_up: delta.y > 0.03,
                        fly_down: delta.y < -0.03,
                        fly_toggle: false,
                        yaw: tyaw,
                        pitch: tpitch,
                    };
                }
            }
            let mut flying = self.players[&pid].flying;
            let mut body = self.players[&pid].body;
            physics::drive_body(self.world_for(dim), &mut body, intent, gamemode, &mut flying, dt);
            if let Some(p) = self.players.get_mut(&pid) {
                p.body = body;
                p.flying = flying;
            }
            if std::env::var("RS_DEBUG").is_ok() && self.tick % 100 == 0 {
                if let Some(p) = self.players.get(&pid) {
                    eprintln!("[dbg-pos] pid={pid} pos={:?} vel={:?} ground={}", p.body.pos, p.body.vel, p.body.on_ground);
                }
            }

            // Fall damage + hunger (survival rules only).
            let mut vitals_changed = false;
            if gamemode == GameMode::Survival && !was_dead {
                let fall = self.players[&pid].body.last_landing_fall;
                if fall > 3.5 {
                    let dmg = fall - 3.0;
                    if let Some(p) = self.players.get_mut(&pid) {
                        let ap = armor_points(p) as f32;
                        p.health -= dmg * (1.0 - ap.min(20.0) * 0.04);
                        p.body.last_landing_fall = 0.0;
                        vitals_changed = true;
                    }
                }
                // Hunger drains while sprinting, slowly otherwise.
                if let Some(p) = self.players.get_mut(&pid) {
                    p.hunger_acc += 1;
                    let interval = if intent.sprint && (intent.forward > 0.1) { 140 } else { 900 };
                    if p.hunger_acc >= interval {
                        p.hunger_acc = 0;
                        if p.hunger > 0 {
                            p.hunger -= 1;
                            vitals_changed = true;
                        }
                    }
                    if p.hunger == 0 && p.health > 1.0 && p.hunger_acc % 80 == 0 {
                        p.health -= 0.5;
                        vitals_changed = true;
                    }
                    if p.hunger >= 18 && p.health < 20.0 && p.hunger_acc % 80 == 0 {
                        p.health = (p.health + 0.5).min(20.0);
                        vitals_changed = true;
                    }
                }
            }

            // Death handling.
            let just_died = {
                let p = &self.players[&pid];
                !p.dead && p.health <= 0.0 && gamemode.takes_damage()
            };
            if just_died {
                let outcome = death_outcome(gamemode, self.config.hardcore);
                let username = self.players[&pid].username.clone();
                if let Some(p) = self.players.get_mut(&pid) {
                    p.health = 0.0;
                    p.dead = true;
                    if outcome == minecraft_common::player::DeathOutcome::PermaSpectate {
                        p.gamemode = GameMode::Spectator;
                        p.flying = true;
                    }
                }
                self.broadcast(ServerMessage::PlayerGamemode {
                    player_id: pid,
                    gamemode: self.players[&pid].gamemode.id(),
                });
                self.broadcast_system(&format!(
                    "{username} died{}",
                    if self.config.hardcore { " (hardcore: permanent spectator)" } else { "" }
                ));
                self.sync_vitals(pid);
                vitals_changed = false;
            } else if vitals_changed {
                let (h, hu) = {
                    let p = &self.players[&pid];
                    (p.health, p.hunger)
                };
                let _ = (h, hu);
                self.sync_vitals(pid);
            }

            // Movement mismatch detection (anti-cheat).
            {
                let (server_pos, client_pos, last_corr) = {
                    let p = &self.players[&pid];
                    (p.body.pos, p.last_client_pos, p.last_correction_tick)
                };
                let mismatch = anticheat::movement_mismatch(client_pos, server_pos);
                if mismatch > anticheat::MOVEMENT_TOLERANCE
                    && self.tick.saturating_sub(last_corr) > 4
                    && !just_died
                {
                    if let Some(p) = self.players.get_mut(&pid) {
                        p.last_correction_tick = self.tick;
                        p.last_client_pos = server_pos;
                    }
                    let body = self.players[&pid].body;
                    self.send_to_player(
                        pid,
                        ServerMessage::Correction {
                            pos: body.pos,
                            vel: body.vel,
                            yaw: body.yaw,
                            pitch: body.pitch,
                        },
                    );
                    self.register_violation(pid);
                }
            }

            // Portal travel: standing in a portal for 80 ticks (4s)
            // moves the player to the other dimension (with cooldown).
            {
                let in_portal = {
                    let w = self.world_for(dim);
                    let bp = body.pos;
                    let feet_block = BlockPos::new(
                        bp.x.floor() as i32,
                        bp.y.floor() as i32,
                        bp.z.floor() as i32,
                    );
                    let eye = body.eye();
                    let eye_block = BlockPos::new(
                        eye.x.floor() as i32,
                        eye.y.floor() as i32,
                        eye.z.floor() as i32,
                    );
                    (
                        w.get_block(feet_block) == block::NETHER_PORTAL
                            || w.get_block(eye_block) == block::NETHER_PORTAL,
                        w.get_block(feet_block) == block::END_PORTAL
                            || w.get_block(eye_block) == block::END_PORTAL,
                    )
                };
                let (in_nether_portal, in_end_portal) = in_portal;
                let threshold = if in_end_portal { 20 } else { 80 };
                let cooldown = self.players[&pid].portal_cooldown_until;
                if (in_nether_portal || in_end_portal)
                    && gamemode != GameMode::Spectator
                    && self.tick >= cooldown
                {
                    if let Some(p) = self.players.get_mut(&pid) {
                        p.portal_time += 1;
                        if p.portal_time >= threshold {
                            p.portal_time = 0;
                            travel_pids.push((pid, in_end_portal));
                        }
                    }
                } else if let Some(p) = self.players.get_mut(&pid) {
                    p.portal_time = 0;
                }
            }

            // Broadcast this player's authoritative state.
            {
                let p = &self.players[&pid];
                moves.push((dim, ServerMessage::PlayerMoved {
                    player_id: pid,
                    pos: p.body.pos,
                    yaw: p.body.yaw,
                    pitch: p.body.pitch,
                    gamemode: p.gamemode.id(),
                    sneaking: p.intent.sneak,
                    on_ground: p.body.on_ground,
                }));
            }
        }

        for (d, m) in moves {
            self.broadcast_in_dimension(d, m);
        }
        for (pid, is_end) in travel_pids {
            self.travel_player(pid, is_end);
        }
        self.tick_entities(dt);
        self.tick_redstone_buttons();
        self.tick_furnaces();

        self.time_of_day = (self.time_of_day + 1) % 24000;
        if self.tick % 20 == 0 {
            self.broadcast(ServerMessage::TimeSync { time: self.time_of_day });
        }

        // Chunk streaming per player.
        let radius = self.config.view_distance;
        let pids: Vec<u32> = self.players.keys().copied().collect();
        for pid in pids {
            let pdim = self.players[&pid].dimension;
            let body_pos = self.players[&pid].body.pos;
            let pcx = (body_pos.x.floor() as i32).div_euclid(16);
            let pcz = (body_pos.z.floor() as i32).div_euclid(16);
            let mut to_send: Vec<(i32, i32)> = Vec::new();
            let mut to_unload: Vec<(i32, i32)> = Vec::new();
            {
                let sent = &self.players[&pid].sent_chunks;
                for dx in -radius..=radius {
                    for dz in -radius..=radius {
                        let key = (pcx + dx, pcz + dz);
                        if !sent.contains(&key) {
                            to_send.push(key);
                        }
                    }
                }
                for key in self.players[&pid].sent_chunks.iter() {
                    if (key.0 - pcx).abs() > radius + 2 || (key.1 - pcz).abs() > radius + 2 {
                        to_unload.push(*key);
                    }
                }
            }
            // Nearest chunks first (the player's own chunk must
            // arrive immediately or their client falls through the
            // not-yet-loaded local world), bounded per tick to
            // keep 20 TPS on weak machines.
            to_send.sort_by_key(|c| (c.0 - pcx).abs() + (c.1 - pcz).abs());
            to_send.truncate(8);
            for (cx, cz) in to_send {
                let data = self.dimension_world_mut(pdim).serialize_chunk(cx, cz);
                self.send_to_player(pid, ServerMessage::ChunkData { cx, cz, data });
                self.players.get_mut(&pid).unwrap().sent_chunks.insert((cx, cz));
                self.scan_chunk_redstone(pdim, cx, cz);
            }
            for (cx, cz) in to_unload {
                self.send_to_player(pid, ServerMessage::ChunkUnload { cx, cz });
                self.players.get_mut(&pid).unwrap().sent_chunks.remove(&(cx, cz));
            }
        }
    }

    fn flush_all(&mut self) {
        // Vanilla keepalives every 10 seconds (200 ticks).
        if self.tick > 0 && self.tick % 200 == 0 {
            let targets: Vec<usize> = self
                .conns
                .iter()
                .enumerate()
                .filter(|(_, c)| {
                    matches!(c.proto, ProtoKind::Vanilla189 | ProtoKind::Vanilla264)
                        && c.vanilla.as_ref().map(|s| s.state) == Some(VanillaState::Play)
                })
                .map(|(i, _)| i)
                .collect();
            for idx in targets {
                let kid = {
                    let s = self.conns[idx].vanilla.as_mut().unwrap();
                    s.keepalive_id += 1;
                    s.keepalive_id
                };
                let is264 = self.conns[idx].proto == ProtoKind::Vanilla264;
                let mut payload = Vec::new();
                if is264 {
                    // Play keep_alive (45): Long id.
                    vanilla::write_varint(&mut payload, 0x2d);
                    payload.extend_from_slice(&kid.to_be_bytes());
                } else {
                    vanilla::write_varint(&mut payload, 0x00);
                    vanilla::write_varint(&mut payload, kid as i32);
                }
                self.append_packet(idx, &payload);
            }
        }
        for conn in self.conns.iter_mut() {
            if conn.outbound.is_empty() {
                continue;
            }
            match conn.stream.write(&conn.outbound) {
                Ok(0) => {}
                Ok(n) => {
                    conn.outbound.drain(..n);
                }
                Err(ref e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(_) => {
                    conn.dead = true;
                }
            }
        }
    }

    fn sweep_dead(&mut self) {
        // Disconnect players whose connection died or is closing.
        let mut dead_players: Vec<u32> = Vec::new();
        for conn in self.conns.iter_mut() {
            let finished_flush = conn.closing_after_flush && conn.outbound.is_empty();
            if conn.dead || finished_flush {
                if let Some(pid) = conn.player_id.take() {
                    dead_players.push(pid);
                }
            }
        }
        for pid in &dead_players {
            if let Some(p) = self.players.remove(pid) {
                println!("[server] {} disconnected", p.username);
                self.broadcast_except(
                    *pid,
                    ServerMessage::PlayerLeft { player_id: *pid },
                );
                self.broadcast_system(&format!("{} left the game", p.username));
            }
        }
        self.conns.retain(|c| {
            !(c.dead || (c.closing_after_flush && c.outbound.is_empty()))
        });
    }
}
