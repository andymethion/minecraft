//! Minecraft (Rust edition) client.
//!
//! The client is a *predictor*: it simulates movement locally with
//! the exact same code the server uses, sends movement intent at
//! 20 Hz, and accepts authoritative corrections. Rendering is wgpu;
//! HUD/menus are egui. Singleplayer runs the dedicated-server crate
//! embedded on a loopback port, so solo and multiplayer are the same
//! code path end to end.

mod render;

use glam::{Mat4, Vec3};
use minecraft_common::anticheat;
use minecraft_common::block;
use minecraft_common::physics::{self, Body, MoveIntent};
use minecraft_common::player::{GameMode, Inventory, ItemStack};
use minecraft_common::protocol::{self, ClientMessage, ServerMessage};
use minecraft_common::resource_pack::{discover_packs, load_pack, ResourcePackInfo};
use minecraft_common::skin::Skin;
use minecraft_common::textures::{build_atlas, Atlas};
use minecraft_common::version::TargetVersion;
use minecraft_common::world::{BlockPos, World};
use render::{ChunkMeshData, DynamicMesh, GpuMesh, Uniforms, Vertex};
use std::collections::{HashMap, HashSet};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Window, WindowId};

// ------------------------------------------------------------------ //
// CLI

#[derive(Clone)]
struct Cli {
    username: String,
    connect: Option<String>,
    solo: bool,
    seed: i64,
    mode: GameMode,
    hardcore: bool,
    version: TargetVersion,
    skin: Option<PathBuf>,
    pack: Option<PathBuf>,
    render_distance: i32,
}

fn print_help() {
    println!(
        "minecraft-client — Rust Minecraft client\n\
         \nOPTIONS:\n\
         \x20 --connect <host:port>   multiplayer server (default port 25565)\n\
         \x20 --solo                   singleplayer (embedded server)\n\
         \x20 --username <name>        (default: $USER or Player)\n\
         \x20 --seed <n>               solo world seed (default 1337)\n\
         \x20 --version <1.8.9|26.4>    target edition (default 26.4)\n\
         \x20 --mode <name>             survival|creative|adventure|spectator\n\
         \x20 --hardcore                hardcore solo/server world\n\
         \x20 --skin <path.png>         your skin (64x64 or 64x32)\n\
         \x20 --pack <path>             resource pack (.zip or directory)\n\
         \x20 --render-distance <n>     chunks (default 6)\n\
         \x20 --help"
    );
}

fn parse_cli() -> Option<Cli> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let default_user = std::env::var("USER").unwrap_or_else(|_| "Player".into());
    let mut cli = Cli {
        username: default_user,
        connect: None,
        solo: false,
        seed: 1337,
        mode: GameMode::Survival,
        hardcore: false,
        version: TargetVersion::Modern264,
        skin: None,
        pack: None,
        render_distance: 6,
    };
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let val = |o: usize| args.get(i + o).cloned().unwrap_or_default();
        match a.as_str() {
            "--help" | "-h" => {
                print_help();
                return None;
            }
            "--connect" => cli.connect = Some(val(1)),
            "--solo" => cli.solo = true,
            "--username" => cli.username = val(1),
            "--seed" => cli.seed = val(1).parse().unwrap_or(1337),
            "--version" => cli.version = TargetVersion::parse(&val(1)).unwrap_or(TargetVersion::Modern264),
            "--mode" => cli.mode = GameMode::parse(&val(1)).unwrap_or(GameMode::Survival),
            "--hardcore" => cli.hardcore = true,
            "--skin" => cli.skin = Some(PathBuf::from(val(1))),
            "--pack" => cli.pack = Some(PathBuf::from(val(1))),
            "--render-distance" => cli.render_distance = val(1).parse().unwrap_or(6),
            other => eprintln!("unknown option: {other} (try --help)"),
        }
        i += if matches!(
            a.as_str(),
            "--connect" | "--username" | "--seed" | "--version" | "--mode" | "--skin" | "--pack"
                | "--render-distance"
        ) {
            2
        } else {
            1
        };
    }
    Some(cli)
}

fn select_resource_pack(cli: &Cli) -> ResourcePackInfo {
    if let Some(p) = &cli.pack {
        match load_pack(p) {
            Ok(info) => {
                log_pack(&info, cli.version);
                return info;
            }
            Err(e) => eprintln!("[client] pack {} failed to load: {e}; using generated default", p.display()),
        }
    }
    // Search ./resourcepacks and <exe-dir>/resourcepacks.
    let mut dirs: Vec<PathBuf> = vec![PathBuf::from("resourcepacks")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.join("resourcepacks"));
        }
    }
    for dir in &dirs {
        for candidate in discover_packs(dir) {
            // The shipped Faithful subset is embedded in the binary
            // (see common::faithful); don't also treat it as a user pack.
            if candidate.file_name().map(|n| n == "default-faithful32").unwrap_or(false) {
                continue;
            }
            match load_pack(&candidate) {
                Ok(info) => {
                    log_pack(&info, cli.version);
                    return info;
                }
                Err(e) => eprintln!("[client] skipping {}: {e}", candidate.display()),
            }
        }
    }
    ResourcePackInfo {
        name: "Faithful 32× (intégré par défaut)".into(),
        ..Default::default()
    }
}

fn log_pack(info: &ResourcePackInfo, version: TargetVersion) {
    println!("[client] resource pack: {} ({} textures)", info.name, info.textures.len());
    match info.pack_format {
        Some(f) if version.pack_format_accepted(Some(f)) => {
            println!("[client] pack format {f} matches {}", version.display());
        }
        Some(f) => eprintln!(
            "[client] warning: pack format {f} targets a different edition than {} (expected {}); loading block textures anyway",
            version.display(),
            version.resource_pack_format()
        ),
        None => eprintln!("[client] warning: pack declares no pack_format"),
    }
    for w in &info.warnings {
        eprintln!("[client] pack warning: {w}");
    }
}

// ------------------------------------------------------------------ //
// Networking thread glue

enum NetEvent {
    Msg(ServerMessage),
    Closed,
}

struct NetConn {
    writer: Arc<Mutex<TcpStream>>,
    events: Receiver<NetEvent>,
}

impl NetConn {
    fn launch(stream: TcpStream) -> NetConn {
        let writer = Arc::new(Mutex::new(stream.try_clone().expect("clone stream")));
        let (tx, rx) = channel::<NetEvent>();
        let mut stream = stream;
        std::thread::spawn(move || loop {
            match protocol::read_frame(&mut stream) {
                Ok(Some(frame)) => match protocol::decode_server(&frame) {
                    Ok(msg) => {
                        if tx.send(NetEvent::Msg(msg)).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        eprintln!("[client] bad server packet: {e}");
                        let _ = tx.send(NetEvent::Closed);
                        break;
                    }
                },
                Ok(None) => {
                    let _ = tx.send(NetEvent::Closed);
                    break;
                }
                Err(e) => {
                    eprintln!("[client] connection error: {e}");
                    let _ = tx.send(NetEvent::Closed);
                    break;
                }
            }
        });
        NetConn { writer, events: rx }
    }

    fn send(&self, msg: &ClientMessage) {
        if let Ok(mut s) = self.writer.lock() {
            let payload = protocol::encode_client(msg);
            let _ = protocol::write_frame(&mut *s, &payload);
        }
    }

    fn shutdown(&self) {
        if let Ok(s) = self.writer.lock() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn resolve_addr_text(text: &str) -> String {
    if text.rsplit(':').next().map(|p| p.chars().all(|c| c.is_ascii_digit())).unwrap_or(false) && text.contains(':') {
        text.to_string()
    } else {
        format!("{text}:25565")
    }
}

// ------------------------------------------------------------------ //
// Game state

/// Internal framebuffer readback for visual verification
/// (`MC_SCREENSHOT=/path.png [MC_SCREENSHOT_FRAMES=150]`).
struct ScreenshotState {
    path: PathBuf,
    frames_left: u32,
    staging: Option<wgpu::Buffer>,
    result_rx: Option<Receiver<Result<(), wgpu::BufferAsyncError>>>,
    width: u32,
    height: u32,
    padded_row: u32,
    swap_rb: bool,
}

struct RemotePlayer {
    username: String,
    pos: Vec3,
    yaw: f32,
    pitch: f32,
    gamemode: u8,
    skin: Skin,
    walk_phase: f32,
    last_pos: Vec3,
    sneaking: bool,
}

struct RemoteVisual {
    mesh: DynamicMesh,
    bind_group: wgpu::BindGroup,
}

struct Game {
    // Menu / connection form state.
    username: String,
    address: String,
    seed_text: String,
    skin_text: String,
    version: TargetVersion,
    mode: GameMode,
    hardcore: bool,
    status: String,
    connecting: bool,
    connected: bool,
    pending_connect: bool,
    pending_solo: bool,
    pending_disconnect: bool,
    pending_lan_scan: bool,
    pending_chat: Option<String>,
    pending_quit: bool,
    lan_rx: Option<Receiver<Vec<String>>>,
    lan_results: Vec<String>,
    pack_name: String,

    // Session state.
    net: Option<NetConn>,
    world: Option<World>,
    body: Body,
    flying: bool,
    gamemode: GameMode,
    hardcore_world: bool,
    health: f32,
    hunger: u8,
    inventory: Inventory,
    player_id: u32,
    remote: HashMap<u32, RemotePlayer>,
    chat: Vec<(String, String)>,
    time_of_day: u32,
    seq: u32,
    sim_acc: f32,
    keys: HashSet<KeyCode>,
    pending_fly_toggle: bool,
    sprint_lock: bool,
    last_w_press: Option<Instant>,
    bob_phase: f32,
    fov_current: f32,
    last_space_press: Option<Instant>,
    mouse_left: bool,
    mouse_right: bool,
    mining: Option<(BlockPos, usize, f32)>, // pos, face, progress seconds
    target_hit: Option<physics::RayHit>,
    place_cooldown: f32,
    swing: f32,
    dirty_chunks: HashSet<(i32, i32)>,
    ping_ms: Option<u64>,
    ping_sent_at: Option<Instant>,
    last_ping_tick: u64,

    // UI state.
    menu_open: bool,
    chat_open: bool,
    chat_text: String,
    inventory_open: bool,
    cursor_captured: bool,
    debug: bool,
    fov_deg: f32,
    sensitivity: f32,
    render_distance: i32,
    fps: f32,
}

impl Game {
    fn push_chat(&mut self, sender: &str, text: &str) {
        self.chat.push((sender.to_string(), text.to_string()));
        if self.chat.len() > 100 {
            self.chat.remove(0);
        }
    }

    fn game_active(&self, ctx: &egui::Context) -> bool {
        self.connected
            && !self.menu_open
            && !self.chat_open
            && !self.inventory_open
            && !ctx.wants_keyboard_input()
    }
}

// ------------------------------------------------------------------ //
// GPU state

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    atlas_bind: wgpu::BindGroup,
    uniform_buffer: wgpu::Buffer,
    line_pipeline: wgpu::RenderPipeline,
    line_bind: wgpu::BindGroup,
    highlight_buffer: wgpu::Buffer,
    held_mesh: DynamicMesh,
    depth_view: Option<wgpu::TextureView>,
    egui_renderer: egui_wgpu::Renderer,
    atlas: Atlas,
    sampler: wgpu::Sampler,
    bind_layout: wgpu::BindGroupLayout,
}

impl Gpu {
    fn create_skin_bind(&self, skin: &Skin) -> wgpu::BindGroup {
        let size = wgpu::Extent3d {
            width: skin.width.max(1),
            height: skin.height.max(1),
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("player-skin"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            &skin.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(skin.width * 4),
                rows_per_image: Some(skin.height),
            },
            size,
        );
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("skin-texture"),
            layout: &self.bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture.create_view(&Default::default())),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.uniform_buffer.as_entire_binding(),
                },
            ],
        })
    }
}

struct App {
    cli: Cli,
    window: Option<Arc<Window>>,
    gpu: Option<Gpu>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    game: Game,
    chunk_meshes: HashMap<(i32, i32), GpuMesh>,
    remote_visuals: HashMap<u32, RemoteVisual>,
    menu_world: Option<World>,
    menu_dirty: HashSet<(i32, i32)>,
    menu_gen_queue: Vec<(i32, i32)>,
    menu_time: f32,
    menu_center: (i32, i32, i32),
    screenshot: Option<ScreenshotState>,
    last_frame: Instant,
}

impl App {
    fn new(cli: Cli, pack_info: &ResourcePackInfo) -> App {
        let mut game = Game {
            username: cli.username.clone(),
            address: cli.connect.clone().unwrap_or_else(|| "127.0.0.1:25565".into()),
            seed_text: cli.seed.to_string(),
            skin_text: cli.skin.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            version: cli.version,
            mode: if cli.hardcore { GameMode::Survival } else { cli.mode },
            hardcore: cli.hardcore,
            status: String::new(),
            connecting: false,
            connected: false,
            pending_connect: cli.connect.is_some(),
            pending_solo: cli.solo,
            pending_disconnect: false,
            pending_lan_scan: false,
            pending_chat: None,
            pending_quit: false,
            lan_rx: None,
            lan_results: Vec::new(),
            pack_name: pack_info.name.clone(),
            net: None,
            world: None,
            body: Body::new(Vec3::new(0.5, 80.0, 0.5)),
            flying: false,
            gamemode: GameMode::Survival,
            hardcore_world: false,
            health: 20.0,
            hunger: 20,
            inventory: Inventory::empty(),
            player_id: 0,
            remote: HashMap::new(),
            chat: Vec::new(),
            time_of_day: 1000,
            seq: 0,
            sim_acc: 0.0,
            keys: HashSet::new(),
            pending_fly_toggle: false,
            sprint_lock: false,
            last_w_press: None,
            bob_phase: 0.0,
            fov_current: 75.0,
            last_space_press: None,
            mouse_left: false,
            mouse_right: false,
            mining: None,
            target_hit: None,
            place_cooldown: 0.0,
            swing: 0.0,
            dirty_chunks: HashSet::new(),
            ping_ms: None,
            ping_sent_at: None,
            last_ping_tick: 0,
            menu_open: false,
            chat_open: false,
            chat_text: String::new(),
            inventory_open: false,
            cursor_captured: false,
            debug: true,
            fov_deg: 75.0,
            sensitivity: 0.0022,
            render_distance: cli.render_distance,
            fps: 60.0,
        };
        if cli.hardcore {
            game.mode = GameMode::Survival;
        }
        App {
            cli,
            window: None,
            gpu: None,
            egui_ctx: egui::Context::default(),
            egui_state: None,
            game,
            chunk_meshes: HashMap::new(),
            remote_visuals: HashMap::new(),
            menu_world: None,
            menu_dirty: HashSet::new(),
            menu_gen_queue: Vec::new(),
            menu_time: 0.0,
            menu_center: (0, 0, 74),
            screenshot: std::env::var("MC_SCREENSHOT").ok().map(|path| ScreenshotState {
                path: PathBuf::from(path),
                frames_left: std::env::var("MC_SCREENSHOT_FRAMES")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(150),
                staging: None,
                result_rx: None,
                width: 0,
                height: 0,
                padded_row: 0,
                swap_rb: false,
            }),
            last_frame: Instant::now(),
        }
    }

    // -- session management ----------------------------------------

    fn own_skin_bytes(&self) -> Result<Vec<u8>, String> {
        let text = self.game.skin_text.trim();
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let bytes = std::fs::read(text).map_err(|e| format!("skin file: {e}"))?;
        Skin::parse_png(&bytes)?; // validate layout before sending
        Ok(bytes)
    }

    fn connect_to(&mut self, address_text: &str) {
        let skin_png = match self.own_skin_bytes() {
            Ok(b) => b,
            Err(e) => {
                self.game.status = format!("Invalid skin: {e}");
                return;
            }
        };
        let addr = resolve_addr_text(address_text);
        match TcpStream::connect(&addr) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                let net = NetConn::launch(stream);
                let hello = ClientMessage::Hello {
                    username: self.game.username.clone(),
                    version: self.game.version,
                    skin_png,
                };
                net.send(&hello);
                self.game.net = Some(net);
                self.game.connecting = true;
                self.game.status = format!("Connecting to {addr}...");
            }
            Err(e) => {
                self.game.status = format!("Could not connect to {addr}: {e}");
                self.game.connecting = false;
            }
        }
    }

    fn start_solo(&mut self) {
        let seed: i64 = self.game.seed_text.trim().parse().unwrap_or(self.cli.seed);
        let mut cfg = minecraft_server::ServerConfig::default();
        cfg.bind = "127.0.0.1:0".into();
        cfg.seed = Some(seed);
        cfg.version = self.game.version;
        cfg.gamemode = self.game.mode;
        cfg.hardcore = self.game.hardcore;
        cfg.world_path = PathBuf::from("worlds/singleplayer");
        cfg.owner = Some(self.game.username.clone());
        cfg.lan_announce = false;
        cfg.view_distance = 5;
        let (tx, rx) = channel::<std::net::SocketAddr>();
        std::thread::spawn(move || {
            let _ = minecraft_server::serve_with_ready(cfg, Some(tx));
        });
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(addr) => {
                self.game.address = addr.to_string();
                self.connect_to(&addr.to_string());
            }
            Err(_) => {
                self.game.status = "Integrated server failed to start".into();
            }
        }
    }

    fn disconnect(&mut self, reason: &str) {
        if let Some(net) = self.game.net.take() {
            net.shutdown();
        }
        self.game.connected = false;
        self.game.connecting = false;
        self.game.world = None;
        self.game.remote.clear();
        self.game.mouse_left = false;
        self.game.mouse_right = false;
        self.game.mining = None;
        self.game.keys.clear();
        self.game.menu_open = false;
        self.game.chat_open = false;
        self.game.inventory_open = false;
        if !reason.is_empty() {
            self.game.status = reason.to_string();
        }
        self.chunk_meshes.clear();
        self.remote_visuals.clear();
    }

    fn process_actions(&mut self) {
        if self.game.pending_solo {
            self.game.pending_solo = false;
            self.start_solo();
        } else if self.game.pending_connect {
            self.game.pending_connect = false;
            let addr = self.game.address.clone();
            self.connect_to(&addr);
        }
        if self.game.pending_disconnect {
            self.game.pending_disconnect = false;
            self.disconnect("Disconnected");
        }
        if self.game.pending_lan_scan {
            self.game.pending_lan_scan = false;
            self.start_lan_scan();
        }
        if let Some(text) = self.game.pending_chat.take() {
            if let Some(net) = &self.game.net {
                net.send(&ClientMessage::Chat { text });
            }
        }
    }

    fn start_lan_scan(&mut self) {
        let (tx, rx) = channel::<Vec<String>>();
        self.game.lan_rx = Some(rx);
        self.game.status = "Scanning LAN for servers (2s)...".into();
        std::thread::spawn(move || {
            let mut found = Vec::new();
            if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:25585") {
                let _ = sock.set_read_timeout(Some(Duration::from_millis(400)));
                let deadline = Instant::now() + Duration::from_secs(2);
                let mut buf = [0u8; 512];
                while Instant::now() < deadline {
                    match sock.recv_from(&mut buf) {
                        Ok((n, from)) => {
                            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                            if let Some(rest) = text.strip_prefix("MCRUSTLAN1|") {
                                let port = rest.split('|').next().unwrap_or("25565");
                                found.push(format!("{}:{}", from.ip(), port));
                            }
                        }
                        Err(_) => {}
                    }
                }
            }
            let _ = tx.send(found);
        });
    }

    // -- per-frame update ------------------------------------------

    fn poll_network(&mut self) {
        // Collect first to satisfy the borrow checker.
        let mut events: Vec<NetEvent> = Vec::new();
        if let Some(net) = &self.game.net {
            while let Ok(ev) = net.events.try_recv() {
                events.push(ev);
            }
        }
        for ev in events {
            match ev {
                NetEvent::Msg(msg) => self.handle_server(msg),
                NetEvent::Closed => {
                    if self.game.connected || self.game.connecting {
                        self.disconnect("Connection closed by server");
                    }
                }
            }
        }
        if let Some(rx) = &self.game.lan_rx {
            if let Ok(results) = rx.try_recv() {
                self.game.lan_results = results.clone();
                self.game.status = if results.is_empty() {
                    "No LAN servers found".into()
                } else {
                    format!("Found {} LAN server(s)", results.len())
                };
                self.game.lan_rx = None;
            }
        }
    }

    fn handle_server(&mut self, msg: ServerMessage) {
        match msg {
            ServerMessage::Welcome {
                player_id,
                seed,
                version,
                gamemode,
                hardcore,
                spawn,
                inventory,
                motd,
            } => {
                self.game.world = Some(World::new(seed, version));
                self.game.player_id = player_id;
                self.game.gamemode = gamemode;
                self.game.hardcore_world = hardcore;
                self.game.body = Body::new(spawn);
                self.game.flying = gamemode.can_fly();
                self.game.inventory = inventory;
                self.game.health = 20.0;
                self.game.hunger = 20;
                self.game.connected = true;
                self.game.connecting = false;
                self.game.menu_open = false;
                self.game.chat_open = false;
                self.game.inventory_open = false;
                self.game.status = String::new();
                self.game.push_chat("Server", &motd);
                self.chunk_meshes.clear();
                self.game.dirty_chunks.clear();
            }
            ServerMessage::ChunkData { cx, cz, data } => {
                if self.game.world.is_none() {
                    return;
                }
                match minecraft_common::world::Chunk::deserialize(&data) {
                    Ok(chunk) => {
                        let w = self.game.world.as_mut().unwrap();
                        w.chunks.insert((cx, cz), chunk);
                        self.game.dirty_chunks.insert((cx, cz));
                        for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                            self.game.dirty_chunks.insert((cx + dx, cz + dz));
                        }
                    }
                    Err(e) => eprintln!("[client] bad chunk {cx},{cz}: {e}"),
                }
            }
            ServerMessage::ChunkUnload { cx, cz } => {
                if let Some(w) = &mut self.game.world {
                    w.chunks.remove(&(cx, cz));
                }
                self.chunk_meshes.remove(&(cx, cz));
                for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    self.game.dirty_chunks.insert((cx + dx, cz + dz));
                }
            }
            ServerMessage::BlockUpdate { pos, block_id } => {
                self.set_block_local(pos, block_id);
                self.game.swing = 1.0;
            }
            ServerMessage::PlayerJoined { player_id, username, skin_png, pos, yaw } => {
                if player_id != self.game.player_id {
                    let skin = if skin_png.is_empty() {
                        Skin::default_skin()
                    } else {
                        Skin::parse_png(&skin_png).unwrap_or_else(|_| Skin::default_skin())
                    };
                    self.game.remote.insert(
                        player_id,
                        RemotePlayer {
                            username,
                            pos,
                            yaw,
                            pitch: 0.0,
                            gamemode: 0,
                            skin,
                            walk_phase: 0.0,
                            last_pos: pos,
                            sneaking: false,
                        },
                    );
                }
            }
            ServerMessage::PlayerLeft { player_id } => {
                self.game.remote.remove(&player_id);
                self.remote_visuals.remove(&player_id);
            }
            ServerMessage::PlayerMoved { player_id, pos, yaw, pitch, gamemode, sneaking, .. } => {
                if let Some(r) = self.game.remote.get_mut(&player_id) {
                    let travelled = r.pos.distance(pos);
                    r.walk_phase += travelled * 2.4;
                    r.last_pos = r.pos;
                    r.pos = pos;
                    r.yaw = yaw;
                    r.pitch = pitch;
                    r.gamemode = gamemode;
                    r.sneaking = sneaking;
                }
            }
            ServerMessage::PlayerGamemode { player_id, gamemode } => {
                if player_id == self.game.player_id {
                    self.game.gamemode = GameMode::from_id(gamemode).unwrap_or(self.game.gamemode);
                    self.game.flying = self.game.gamemode.can_fly();
                } else if let Some(r) = self.game.remote.get_mut(&player_id) {
                    r.gamemode = gamemode;
                }
            }
            ServerMessage::Chat { sender, text } => self.game.push_chat(&sender, &text),
            ServerMessage::System { text } => self.game.push_chat("Server", &text),
            ServerMessage::Correction { pos, vel, yaw, pitch } => {
                self.game.body.pos = pos;
                self.game.body.vel = vel;
                self.game.body.yaw = yaw;
                self.game.body.pitch = pitch;
            }
            ServerMessage::PlayerVitals { health, hunger } => {
                self.game.health = health;
                self.game.hunger = hunger;
            }
            ServerMessage::InventorySync { inventory } => {
                self.game.inventory = inventory;
            }
            ServerMessage::TimeSync { time } => {
                self.game.time_of_day = time;
            }
            ServerMessage::Pong { .. } => {
                if let Some(sent) = self.game.ping_sent_at {
                    self.game.ping_ms = Some(sent.elapsed().as_millis() as u64);
                }
            }
            ServerMessage::Kick { reason } => {
                let r = format!("Kicked: {reason}");
                self.disconnect(&r);
            }
        }
    }

    fn set_block_local(&mut self, pos: BlockPos, id: u16) {
        let g = &mut self.game;
        let Some(world) = &mut g.world else { return };
        let (cx, cz) = pos.chunk();
        if let Some(chunk) = world.chunks.get_mut(&(cx, cz)) {
            chunk.set_local(pos.x.rem_euclid(16), pos.y, pos.z.rem_euclid(16), id);
        }
        g.dirty_chunks.insert((cx, cz));
        let (lx, lz) = (pos.x.rem_euclid(16), pos.z.rem_euclid(16));
        if lx == 0 { g.dirty_chunks.insert((cx - 1, cz)); }
        if lx == 15 { g.dirty_chunks.insert((cx + 1, cz)); }
        if lz == 0 { g.dirty_chunks.insert((cx, cz - 1)); }
        if lz == 15 { g.dirty_chunks.insert((cx, cz + 1)); }
    }

    fn current_intent(&self, ctx_active: bool) -> MoveIntent {
        let mut intent = MoveIntent::idle(self.game.body.yaw, self.game.body.pitch);
        if !ctx_active {
            return intent;
        }
        let k = &self.game.keys;
        intent.forward = (k.contains(&KeyCode::KeyW) as i32 - k.contains(&KeyCode::KeyS) as i32) as f32;
        intent.strafe = (k.contains(&KeyCode::KeyD) as i32 - k.contains(&KeyCode::KeyA) as i32) as f32;
        intent.jump = k.contains(&KeyCode::Space);
        intent.sneak = k.contains(&KeyCode::ShiftLeft);
        intent.sprint = k.contains(&KeyCode::ControlLeft) || k.contains(&KeyCode::KeyR);
        intent.fly_up = intent.jump;
        intent.fly_down = intent.sneak;
        intent.fly_toggle = self.game.pending_fly_toggle;
        intent
    }

    fn update(&mut self, dt: f32, egui_wants_keys: bool) {
        self.poll_network();
        if !self.game.connected || self.game.world.is_none() {
            return;
        }

        let pos_before_sim = self.game.body.pos;
        // Fixed-step simulation + input reporting at 20 Hz. Until
        // the chunk we stand in has arrived, the local world is all
        // air and simulating would drop the player through the
        // world (then get snapped back by corrections in a loop).
        // Hold position (the server's authoritative body is parked
        // on solid ground) and discard the accumulated time.
        let body_chunk = (
            (self.game.body.pos.x.floor() as i32).div_euclid(16),
            (self.game.body.pos.z.floor() as i32).div_euclid(16),
        );
        let has_body_chunk = self
            .game
            .world
            .as_ref()
            .map(|w| w.chunks.contains_key(&body_chunk))
            .unwrap_or(false);
        if !has_body_chunk {
            self.game.sim_acc = 0.0;
            return;
        }
        self.game.sim_acc += dt;
        let mut steps = 0;
        while self.game.sim_acc >= 0.05 && steps < 5 {
            self.game.sim_acc -= 0.05;
            steps += 1;
            let active = !self.game.menu_open && !self.game.chat_open && !self.game.inventory_open && !egui_wants_keys && self.game.health > 0.0;
            let mut intent = MoveIntent::idle(self.game.body.yaw, self.game.body.pitch);
            if active {
                let k = &self.game.keys;
                intent.forward = (k.contains(&KeyCode::KeyW) as i32 - k.contains(&KeyCode::KeyS) as i32) as f32;
                intent.strafe = (k.contains(&KeyCode::KeyD) as i32 - k.contains(&KeyCode::KeyA) as i32) as f32;
                intent.jump = k.contains(&KeyCode::Space);
                intent.sneak = k.contains(&KeyCode::ShiftLeft);
                intent.sprint = k.contains(&KeyCode::ControlLeft) || self.game.sprint_lock;
                intent.fly_up = intent.jump;
                intent.fly_down = intent.sneak;
            }
            intent.fly_toggle = self.game.pending_fly_toggle;
            self.game.pending_fly_toggle = false;
            let (mut body, mut flying, mode) = (self.game.body, self.game.flying, self.game.gamemode);
            {
                let world = self.game.world.as_ref().unwrap();
                physics::drive_body(world, &mut body, intent, mode, &mut flying, 0.05);
            }
            self.game.body = body;
            self.game.flying = flying;
            self.game.seq += 1;
            if let Some(net) = &self.game.net {
                net.send(&ClientMessage::MoveInput {
                    seq: self.game.seq,
                    forward: intent.forward,
                    strafe: intent.strafe,
                    jump: intent.jump,
                    sneak: intent.sneak,
                    sprint: intent.sprint,
                    fly_up: intent.fly_up,
                    fly_down: intent.fly_down,
                    fly_toggle: intent.fly_toggle,
                    yaw: intent.yaw,
                    pitch: intent.pitch,
                    client_pos: self.game.body.pos,
                });
            }
            // Ping every few seconds.
            if self.game.seq % 100 == 0 && self.game.ping_sent_at.is_none() {
                self.game.ping_sent_at = Some(Instant::now());
                if let Some(net) = &self.game.net {
                    net.send(&ClientMessage::Ping { seq: self.game.seq as u64 });
                }
            }
        }

        // View bobbing phase (camera-only effect, applied at render).
        {
            let moved = (self.game.body.pos - pos_before_sim).length();
            if self.game.body.on_ground && moved > 0.0001 {
                self.game.bob_phase += moved * 3.1;
            }
        }

        // Block targeting + mining.
        self.update_targeting(dt);

        // Held right-click repeats placement.
        self.game.place_cooldown -= dt;
        if self.game.mouse_right && self.game.place_cooldown <= 0.0 && !self.game.menu_open && !self.game.inventory_open {
            self.try_place();
        }

        self.game.swing = (self.game.swing - dt * 5.0).max(0.0);
    }

    fn update_targeting(&mut self, dt: f32) {
        let g = &mut self.game;
        let Some(world) = &g.world else { return };
        let eye = g.body.eye();
        let dir = physics::look_dir(g.body.yaw, g.body.pitch);
        let reach = anticheat::max_reach(g.gamemode);
        let hit = physics::raycast(eye, dir, reach, |x, y, z| {
            world.get_block(BlockPos::new(x, y, z))
        });
        g.target_hit = hit;

        if !g.mouse_left || g.gamemode == GameMode::Spectator {
            g.mining = None;
            return;
        }
        let Some(hit) = hit else {
            g.mining = None;
            return;
        };
        let need_new = match &g.mining {
            Some((p, _, _)) => *p != hit.block,
            None => true,
        };
        if need_new {
            if let Some(net) = &g.net {
                net.send(&ClientMessage::StartMining { pos: hit.block });
            }
            g.mining = Some((hit.block, hit.face, 0.0));
            g.swing = 1.0;
            if g.gamemode == GameMode::Creative {
                if let Some(net) = &g.net {
                    net.send(&ClientMessage::FinishMining { pos: hit.block, face: hit.face as u8 });
                }
                g.mining = None;
                return;
            }
        }
        if let Some((_, _, progress)) = &mut g.mining {
            let hardness = block::hardness(world.get_block(hit.block)).max(0.05).min(4.0);
            *progress += dt;
            if *progress >= hardness {
                if let Some(net) = &g.net {
                    net.send(&ClientMessage::FinishMining { pos: hit.block, face: hit.face as u8 });
                }
                g.mining = None;
                g.swing = 1.0;
            }
        }
    }

    fn try_place(&mut self) {
        let g = &mut self.game;
        let Some(hit) = g.target_hit else { return };
        if !g.gamemode.can_place() {
            return;
        }
        let Some(stack) = g.inventory.selected_stack() else { return };
        if g.gamemode == GameMode::Survival && stack.count == 0 {
            return;
        }
        let (dx, dy, dz) = block::FACE_DIRS[hit.face];
        let pos = hit.block.offset(dx, dy, dz);
        if let Some(net) = &g.net {
            net.send(&ClientMessage::PlaceBlock {
                pos,
                face: hit.face as u8,
                block_id: stack.block_id,
            });
        }
        g.place_cooldown = 0.22;
        g.swing = 1.0;
    }

    fn select_slot(&mut self, slot: usize) {
        self.game.inventory.select(slot);
        if let Some(net) = &self.game.net {
            net.send(&ClientMessage::SelectSlot { slot: slot as u8 });
        }
    }

    fn ensure_menu_world(&mut self) {
        if self.menu_world.is_some() {
            return;
        }
        let (sx, sz, sh) = minecraft_common::worldgen::find_nice_spawn(1337);
        self.menu_center = (sx, sz, sh);
        self.menu_world = Some(World::new(1337, TargetVersion::Modern264));
        let (ccx, ccz) = (sx.div_euclid(16), sz.div_euclid(16));
        let mut coords: Vec<(i32, i32)> = Vec::new();
        for dx in -3..=3 {
            for dz in -3..=3 {
                coords.push((ccx + dx, ccz + dz));
            }
        }
        coords.sort_by_key(|c| {
            let (dx, dz) = (c.0 - ccx, c.1 - ccz);
            (dx * dx + dz * dz) * 10 + dx.abs().max(dz.abs())
        });
        self.menu_gen_queue = coords;
    }

    fn step_menu_world(&mut self) {
        if self.game.connected {
            return;
        }
        self.ensure_menu_world();
        for _ in 0..2 {
            let Some((cx, cz)) = self.menu_gen_queue.first().copied() else { break };
            self.menu_gen_queue.remove(0);
            if let Some(w) = &mut self.menu_world {
                w.ensure_chunk(cx, cz);
            }
            self.menu_dirty.insert((cx, cz));
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                self.menu_dirty.insert((cx + dx, cz + dz));
            }
        }
    }

    fn rebuild_some_chunk_meshes(&mut self) {
        let Some(gpu) = &self.gpu else { return };
        if self.game.connected {
            let focus = self.game.body.pos;
            rebuild_chunk_meshes_from(
                gpu,
                self.game.world.as_ref(),
                &mut self.game.dirty_chunks,
                &mut self.chunk_meshes,
                focus,
            );
        } else if self.menu_world.is_some() {
            rebuild_chunk_meshes_from(
                gpu,
                self.menu_world.as_ref(),
                &mut self.menu_dirty,
                &mut self.chunk_meshes,
                Vec3::new(
                    self.menu_center.0 as f32 + 0.5,
                    self.menu_center.2 as f32,
                    self.menu_center.1 as f32 + 0.5,
                ),
            );
        }
    }

    // -- input ------------------------------------------------------

    fn handle_key(&mut self, event: KeyEvent, egui_wants_keys: bool) {
        let code = match event.physical_key {
            PhysicalKey::Code(c) => c,
            _ => return,
        };
        match event.state {
            ElementState::Released => {
                self.game.keys.remove(&code);
                if code == KeyCode::KeyW {
                    self.game.sprint_lock = false;
                }
                if code == KeyCode::Space {
                    // keep last_space_press for double-tap detection
                }
            }
            ElementState::Pressed => {
                if event.repeat {
                    return;
                }
                // UI-level keys first.
                if code == KeyCode::Escape {
                    if self.game.inventory_open {
                        self.game.inventory_open = false;
                    } else if self.game.chat_open {
                        self.game.chat_open = false;
                    } else if self.game.connected {
                        self.game.menu_open = !self.game.menu_open;
                        self.game.keys.clear();
                        self.game.sprint_lock = false;
                    }
                    return;
                }
                if !self.game.connected || self.game.menu_open || egui_wants_keys {
                    return;
                }
                if code == KeyCode::KeyE && !self.game.chat_open {
                    self.game.inventory_open = !self.game.inventory_open;
                    self.game.keys.clear();
                    return;
                }
                if code == KeyCode::KeyT && !self.game.inventory_open {
                    self.game.chat_open = true;
                    self.game.chat_text.clear();
                    self.game.keys.clear();
                    return;
                }
                if self.game.chat_open || self.game.inventory_open && code != KeyCode::KeyE {
                    return;
                }
                match code {
                    KeyCode::KeyW => {
                        if let Some(tw) = self.game.last_w_press {
                            if tw.elapsed() < Duration::from_millis(300) {
                                self.game.sprint_lock = true;
                            }
                        }
                        self.game.last_w_press = Some(Instant::now());
                    }
                    KeyCode::Space => {
                        if let Some(t) = self.game.last_space_press {
                            if t.elapsed() < Duration::from_millis(300) {
                                self.game.pending_fly_toggle = true;
                            }
                        }
                        self.game.last_space_press = Some(Instant::now());
                    }
                    KeyCode::Digit1 => self.select_slot(0),
                    KeyCode::Digit2 => self.select_slot(1),
                    KeyCode::Digit3 => self.select_slot(2),
                    KeyCode::Digit4 => self.select_slot(3),
                    KeyCode::Digit5 => self.select_slot(4),
                    KeyCode::Digit6 => self.select_slot(5),
                    KeyCode::Digit7 => self.select_slot(6),
                    KeyCode::Digit8 => self.select_slot(7),
                    KeyCode::Digit9 => self.select_slot(8),
                    KeyCode::F3 => self.game.debug = !self.game.debug,
                    _ => {}
                }
                self.game.keys.insert(code);
            }
        }
    }
}

fn rebuild_chunk_meshes_from(
    gpu: &Gpu,
    world: Option<&World>,
    dirty: &mut HashSet<(i32, i32)>,
    meshes: &mut HashMap<(i32, i32), GpuMesh>,
    focus: Vec3,
) {
    let Some(world) = world else { return };
    let player_chunk = (
        (focus.x.floor() as i32).div_euclid(16),
        (focus.z.floor() as i32).div_euclid(16),
    );
    let mut sorted: Vec<(i32, i32)> = dirty.iter().copied().collect();
    sorted.sort_by_key(|c| (c.0 - player_chunk.0).abs() + (c.1 - player_chunk.1).abs());
    let take: Vec<(i32, i32)> = sorted.into_iter().take(3).collect();
    for key in &take {
        dirty.remove(key);
    }
    for (cx, cz) in take {
        let data: Option<ChunkMeshData> = build_chunk(world, cx, cz, &gpu.atlas);
        match data {
            Some(data) => {
                meshes.insert((cx, cz), render::create_mesh(&gpu.device, &data));
            }
            None => {
                meshes.remove(&(cx, cz));
            }
        }
    }
}

fn build_chunk(world: &World, cx: i32, cz: i32, atlas: &Atlas) -> Option<ChunkMeshData> {
    render::build_chunk_mesh(world, cx, cz, atlas)
}

// ------------------------------------------------------------------ //
// GPU initialisation + framing

fn init_gpu(window: Arc<Window>, atlas: Atlas) -> Gpu {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let surface = instance.create_surface(window.clone()).expect("surface");
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: Some(&surface),
        force_fallback_adapter: false,
    }))
    .expect("no GPU adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("minecraft-rust"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: Default::default(),
        },
        None,
    ))
    .expect("device");
    let caps = surface.get_capabilities(&adapter);
    let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
    let size = window.inner_size();
    let config = wgpu::SurfaceConfiguration {
        // COPY_SRC enables the offscreen readback used by MC_SCREENSHOT.
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        format,
        width: size.width.max(1),
        height: size.height.max(1),
        present_mode: if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        },
        alpha_mode: caps.alpha_modes[0],
        view_formats: vec![],
        desired_maximum_frame_latency: 2,
    };
    surface.configure(&device, &config);

    let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("textured"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });

    let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("uniforms"),
        size: std::mem::size_of::<Uniforms>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let atlas_size = wgpu::Extent3d {
        width: atlas.image.width(),
        height: atlas.image.height(),
        depth_or_array_layers: 1,
    };
    let atlas_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("block-atlas"),
        size: atlas_size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        atlas_texture.as_image_copy(),
        &atlas.image.as_raw(),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(atlas.image.width() * 4),
            rows_per_image: Some(atlas.image.height()),
        },
        atlas_size,
    );
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        mipmap_filter: wgpu::FilterMode::Nearest,
        ..Default::default()
    });
    let atlas_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("atlas"),
        layout: &bind_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(
                    &atlas_texture.create_view(&Default::default()),
                ),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: uniform_buffer.as_entire_binding(),
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("textured-layout"),
        bind_group_layouts: &[&bind_layout],
        push_constant_ranges: &[],
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("block-shader"),
        source: wgpu::ShaderSource::Wgsl(render::SHADER.into()),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("textured"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            buffers: &[Vertex::buffer_layout()],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: Some(wgpu::Face::Back),
            polygon_mode: wgpu::PolygonMode::Fill,
            unclipped_depth: false,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth24Plus,
            depth_write_enabled: true,
            depth_compare: wgpu::CompareFunction::Less,
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    });

    // Line pipeline for the block highlight.
    let line_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("line-uniform"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let line_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("line-uniform"),
        layout: &line_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform_buffer.as_entire_binding(),
        }],
    });
    let line_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("line-layout"),
        bind_group_layouts: &[&line_layout],
        push_constant_ranges: &[],
    });
    let line_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("line-shader"),
        source: wgpu::ShaderSource::Wgsl(render::LINE_SHADER.into()),
    });
    let line_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("highlight-lines"),
        layout: Some(&line_pipeline_layout),
        vertex: wgpu::VertexState {
            module: &line_shader,
            entry_point: Some("vs"),
            buffers: &[wgpu::VertexBufferLayout {
                array_stride: 12,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &[wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x3,
                }],
            }],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &line_shader,
            entry_point: Some("fs"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::LineList,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            polygon_mode: wgpu::PolygonMode::Fill,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth24Plus,
            depth_write_enabled: true,
            depth_compare: wgpu::CompareFunction::LessEqual,
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: Default::default(),
        multiview: None,
        cache: None,
    });

    let highlight_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("highlight"),
        size: 24 * 12,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    // No depth attachment on the UI pass: the renderer must be
    // created without a depth format to match its render pass.
    let egui_renderer = egui_wgpu::Renderer::new(&device, format, None, 1, false);
    let held_mesh = DynamicMesh::new(&device, "held-block");

    Gpu {
        device,
        queue,
        surface,
        config,
        pipeline,
        atlas_bind,
        uniform_buffer,
        line_pipeline,
        line_bind,
        highlight_buffer,
        held_mesh,
        depth_view: None,
        egui_renderer,
        atlas,
        sampler,
        bind_layout,
    }
}

impl Gpu {
    fn resize(&mut self, size: winit::dpi::PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            return;
        }
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.device, &self.config);
        self.depth_view = None;
    }

    fn depth_view(&mut self) -> &wgpu::TextureView {
        if self.depth_view.is_none() {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("depth"),
                size: wgpu::Extent3d {
                    width: self.config.width,
                    height: self.config.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth24Plus,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            self.depth_view = Some(tex.create_view(&Default::default()));
        }
        self.depth_view.as_ref().unwrap()
    }
}

fn highlight_positions(block: BlockPos) -> [[f32; 3]; 24] {
    let e = 0.002f32;
    let (x, y, z) = (block.x as f32 - e, block.y as f32 - e, block.z as f32 - e);
    let s = 1.0 + e * 2.0;
    let c = |dx: f32, dy: f32, dz: f32| [x + dx * s, y + dy * s, z + dz * s];
    let corners = [
        c(0.0, 0.0, 0.0), c(1.0, 0.0, 0.0), c(1.0, 0.0, 1.0), c(0.0, 0.0, 1.0),
        c(0.0, 1.0, 0.0), c(1.0, 1.0, 0.0), c(1.0, 1.0, 1.0), c(0.0, 1.0, 1.0),
    ];
    let edges = [
        (0, 1), (1, 2), (2, 3), (3, 0),
        (4, 5), (5, 6), (6, 7), (7, 4),
        (0, 4), (1, 5), (2, 6), (3, 7),
    ];
    let mut out = [[0.0f32; 3]; 24];
    for (i, (a, b)) in edges.iter().enumerate() {
        out[i * 2] = corners[*a];
        out[i * 2 + 1] = corners[*b];
    }
    out
}

fn sun_state(time_of_day: u32) -> (f32, [f32; 3]) {
    // 0 = dawn, 6000 = noon, 12000 = dusk, 18000 = midnight.
    let angle = (time_of_day as f32 / 24000.0) * std::f32::consts::TAU;
    let sun = angle.sin(); // 0 at dawn, 1 at noon, -1 at midnight
    let day = (sun * 0.5 + 0.5).clamp(0.0, 1.0);
    let brightness = 0.22 + 0.78 * day.max(0.0f32).powf(0.65);
    let sky_day = [0.47f32, 0.65, 0.95];
    let sky_night = [0.008f32, 0.012, 0.05];
    let sky = [
        sky_night[0] + (sky_day[0] - sky_night[0]) * day,
        sky_night[1] + (sky_day[1] - sky_night[1]) * day,
        sky_night[2] + (sky_day[2] - sky_night[2]) * day,
    ];
    (brightness, sky)
}

// ------------------------------------------------------------------ //
// Egui UI

fn ui(game: &mut Game, ctx: &egui::Context) {
    if !game.connected {
        // ---- Launcher screen (3D panorama renders behind it) ----
        let splash_phrases = [
            "100% Rust !", "Aussi en 1.8.9 !", "Deep Freeze inclus !",
            "Aucun lag, promis !", "Anti-triche intégré !", "Creuse, pose, explore !",
            "Faithful 32× compatible !", "LAN & Internet !", "Natif, rapide, libre !",
        ];
        let splash_idx = ((ctx.input(|i| i.time) / 3.0) as usize) % splash_phrases.len();
        egui::Window::new("launcher")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(egui::Color32::from_black_alpha(168)),
            )
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(560.0);
                egui::ScrollArea::vertical()
                    .max_height(ctx.screen_rect().height() * 0.84)
                    .show(ui, |ui| {
                        ui.set_width(540.0);
                        ui.visuals_mut().widgets.inactive.bg_fill = egui::Color32::from_gray(54);
                        ui.visuals_mut().extreme_bg_color = egui::Color32::from_gray(42);
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                        ui.vertical_centered(|ui| {
                            ui.label(egui::RichText::new("MINECRAFT").size(30.0).strong());
                            ui.label(
                                egui::RichText::new("— RUST EDITION —")
                                    .size(15.0)
                                    .color(egui::Color32::from_rgb(255, 196, 64)),
                            );
                            ui.label(
                                egui::RichText::new(splash_phrases[splash_idx])
                                    .size(14.0)
                                    .color(egui::Color32::YELLOW),
                            );
                        });
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.label("Pseudo");
                            ui.add(egui::TextEdit::singleline(&mut game.username).desired_width(440.0));
                        });
                        ui.horizontal(|ui| {
                            ui.label("Skin (joueur)");
                            ui.add(
                                egui::TextEdit::singleline(&mut game.skin_text)
                                    .desired_width(420.0)
                                    .hint_text("fichier PNG — vide = Steve par défaut"),
                            );
                        });
                        ui.label("Édition ciblée");
                        ui.horizontal(|ui| {
                            for v in TargetVersion::ALL {
                                let selected = game.version == v;
                                let fill = if selected {
                                    egui::Color32::from_rgb(52, 140, 60)
                                } else {
                                    egui::Color32::from_gray(72)
                                };
                                let btn = egui::Button::new(v.display())
                                    .fill(fill)
                                    .min_size(egui::vec2(255.0, 28.0));
                                if ui.add(btn).clicked() {
                                    game.version = v;
                                }
                            }
                        });
                        ui.small(format!(
                            "{} · protocole {} · packs format {}",
                            game.version.display(),
                            game.version.protocol_version(),
                            game.version.resource_pack_format()
                        ));
                        ui.label("Mode de jeu");
                        ui.horizontal(|ui| {
                            for m in GameMode::ALL {
                                let selected = game.mode == m;
                                let fill = if selected {
                                    egui::Color32::from_rgb(52, 140, 60)
                                } else {
                                    egui::Color32::from_gray(72)
                                };
                                let mlabel = match m {
                                    GameMode::Survival => "Survie",
                                    GameMode::Creative => "Créatif",
                                    GameMode::Adventure => "Aventure",
                                    GameMode::Spectator => "Spectateur",
                                };
                                let btn = egui::Button::new(mlabel)
                                    .fill(fill)
                                    .min_size(egui::vec2(126.0, 28.0));
                                if ui.add(btn).clicked() {
                                    game.mode = m;
                                    if m != GameMode::Survival {
                                        game.hardcore = false;
                                    }
                                }
                            }
                        });
                        ui.add_enabled(
                            game.mode == GameMode::Survival,
                            egui::Checkbox::new(&mut game.hardcore, "Hardcore (mort définitive)"),
                        );
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label("Serveur multijoueur");
                                ui.add(egui::TextEdit::singleline(&mut game.address).desired_width(258.0));
                            });
                            ui.vertical(|ui| {
                                ui.label("Seed du monde solo");
                                ui.add(egui::TextEdit::singleline(&mut game.seed_text).desired_width(258.0));
                            });
                        });
                        ui.add_space(6.0);
                        ui.add_enabled_ui(!game.connecting, |ui| {
                            let play = egui::Button::new(
                                egui::RichText::new("▶  JOUER (SOLO)").size(17.0).strong(),
                            )
                            .fill(egui::Color32::from_rgb(58, 160, 70))
                            .min_size(egui::vec2(500.0, 38.0));
                            if ui.add(play).clicked() {
                                game.pending_solo = true;
                            }
                            let conn = egui::Button::new(
                                egui::RichText::new("MULTIJOUEUR").size(15.0).strong(),
                            )
                            .fill(egui::Color32::from_rgb(62, 70, 84))
                            .min_size(egui::vec2(500.0, 32.0));
                            if ui.add(conn).clicked() {
                                game.pending_connect = true;
                            }
                        });
                        if ui.button("Scanner les serveurs LAN").clicked() {
                            game.pending_lan_scan = true;
                        }
                        for addr in game.lan_results.clone() {
                            if ui.button(format!("Serveur LAN : {addr}")).clicked() {
                                game.address = addr;
                            }
                        }
                        if !game.status.is_empty() {
                            ui.colored_label(egui::Color32::YELLOW, &game.status);
                        }
                        ui.collapsing("Paramètres", |ui| {
                            ui.add(egui::Slider::new(&mut game.fov_deg, 60.0..=110.0).text("FOV"));
                            let mut pct = (game.sensitivity / 0.00004) as i32;
                            if ui
                                .add(egui::Slider::new(&mut pct, 20..=250).text("Sensibilité souris %"))
                                .changed()
                            {
                                game.sensitivity = (pct as f32) * 0.00004;
                            }
                            ui.add(
                                egui::Slider::new(&mut game.render_distance, 2..=10)
                                    .text("Distance de rendu (chunks)"),
                            );
                            ui.checkbox(&mut game.debug, "Overlay debug en jeu (F3)");
                        });
                        ui.separator();
                        ui.small(format!("Resource pack : {}", game.pack_name));
                        ui.small("Pack par défaut : Faithful 32× intégré. Dépose un autre pack (.zip) dans ./resourcepacks/ pour le remplacer au prochain lancement.");
                        ui.small("Contrôles : ZQSD + souris · Espace sauter (double-tap = voler) · E inventaire · T chat · Échap menu · F3 debug");
                    });
            });
        return;
    }

    // Crosshair.
    if !game.menu_open && !game.inventory_open && !game.chat_open && game.health > 0.0 {
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("crosshair")));
        let centre = ctx.screen_rect().center();
        let len = 7.0;
        painter.line_segment(
            [centre - egui::vec2(len, 0.0), centre + egui::vec2(len, 0.0)],
            egui::Stroke::new(1.5_f32, egui::Color32::WHITE),
        );
        painter.line_segment(
            [centre - egui::vec2(0.0, len), centre + egui::vec2(0.0, len)],
            egui::Stroke::new(1.5_f32, egui::Color32::WHITE),
        );
    }

    // Debug readout (dark panel: readable over bright sky).
    if game.debug {
        let pos = game.body.pos;
        egui::Area::new(egui::Id::new("debug"))
            .anchor(egui::Align2::LEFT_TOP, [10.0, 10.0])
            .show(ctx, |ui| {
                ui.group(|ui| {
                    ui.label(format!(
                        "Minecraft Rust v1 · {:.0} fps · ping {} ms",
                        game.fps,
                        game.ping_ms.map(|p| p.to_string()).unwrap_or_else(|| "—".into())
                    ));
                    ui.label(format!("XYZ: {:.2} / {:.2} / {:.2}", pos.x, pos.y, pos.z));
                    ui.label(format!(
                        "Mode: {} · {} · {}",
                        game.gamemode.label(),
                        game.version.display(),
                        if game.hardcore_world { "HARDCORE" } else { "normal" }
                    ));
                    if let Some(hit) = game.target_hit {
                        let id = minecraft_block_at(game, hit.block);
                        let name = block::def(id).map(|d| d.display).unwrap_or("?");
                        ui.label(format!("Target: {name} @ ({}, {}, {})", hit.block.x, hit.block.y, hit.block.z));
                    }
                    if let Some((_, _, progress)) = game.mining {
                        ui.label(format!("Mining: {:.0}%", progress * 100.0));
                    }
                });
            });
    }

    // Chat log.
    egui::Area::new(egui::Id::new("chat"))
        .anchor(egui::Align2::LEFT_BOTTOM, [10.0, -86.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
            for (sender, text) in game.chat.iter().rev().take(8).rev() {
                ui.label(egui::RichText::new(format!("<{sender}> {text}")).color(egui::Color32::WHITE));
            }
            });
            if game.chat_open {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut game.chat_text)
                        .hint_text("Message… (Enter to send)")
                        . desired_width(380.0),
                );
                resp.request_focus();
                let entered = ctx.input(|i| i.key_pressed(egui::Key::Enter));
                if entered && !game.chat_text.trim().is_empty() {
                    let text = game.chat_text.trim().to_string();
                    game.pending_chat = Some(text);
                    game.chat_text.clear();
                    game.chat_open = false;
                }
            }
        });

    // Vitals + hotbar.
    egui::Area::new(egui::Id::new("hotbar"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -12.0])
        .show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                if game.gamemode.takes_damage() {
                    let hearts = (game.health / 2.0).ceil() as i32;
                    let mut htxt = String::new();
                    for i in 0..10 {
                        htxt.push(if i < hearts { '♥' } else { '♡' });
                    }
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(htxt).color(egui::Color32::RED).size(21.0));
                        ui.label(egui::RichText::new(format!("Hunger {}", game.hunger)).strong().color(egui::Color32::WHITE));
                    });
                }
                ui.horizontal(|ui| {
                    for i in 0..9 {
                        let stack = game.inventory.slots[i];
                        let selected = game.inventory.selected == i;
                        let (label, col) = match stack {
                            Some(s) => {
                                let name = block::def(s.block_id).map(|d| d.display).unwrap_or("?");
                                let c = render::block_color(s.block_id);
                                (format!("{name}\n×{}", s.count), egui::Color32::from_rgb(c[0], c[1], c[2]))
                            }
                            None => ("·".to_string(), egui::Color32::from_gray(38)),
                        };
                        let stroke = if selected {
                            egui::Stroke::new(2.5_f32, egui::Color32::YELLOW)
                        } else {
                            egui::Stroke::new(1.0_f32, egui::Color32::GRAY)
                        };
                        let btn = egui::Button::new(egui::RichText::new(label).size(10.0))
                            .fill(col)
                            .stroke(stroke);
                        if ui.add_sized([52.0, 40.0], btn).clicked() {
                            game.inventory.selected = i;
                            if let Some(net) = &game.net {
                                net.send(&ClientMessage::SelectSlot { slot: i as u8 });
                            }
                        }
                    }
                });
            });
        });

    // Death screen.
    if game.health <= 0.0 {
        egui::Window::new("You died!")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.heading("You died!");
                if game.hardcore_world {
                    ui.label("Hardcore: death is permanent. You now spectate the world forever.");
                } else if ui.button("Respawn").clicked() {
                    if let Some(net) = &game.net {
                        net.send(&ClientMessage::Respawn);
                    }
                }
            });
    }

    // Creative inventory / inventory view.
    if game.inventory_open {
        egui::Window::new("Inventory")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                if game.gamemode == GameMode::Creative {
                    ui.label("Creative block palette — click to load into the selected hotbar slot:");
                    ui.horizontal_wrapped(|ui| {
                        for id in block::CREATIVE_PALETTE.iter().copied() {
                            let name = block::def(id).map(|d| d.display).unwrap_or("?");
                            let c = render::block_color(id);
                            let btn = egui::Button::new(name)
                                .fill(egui::Color32::from_rgb(c[0], c[1], c[2]))
                                .min_size(egui::vec2(74.0, 28.0));
                            if ui.add(btn).clicked() {
                                let sel = game.inventory.selected;
                                game.inventory.slots[sel] = Some(ItemStack { block_id: id, count: 64 });
                            }
                        }
                    });
                } else {
                    ui.label("Inventory (mined blocks are added here on the server):");
                    ui.horizontal_wrapped(|ui| {
                        for slot in game.inventory.slots.iter().flatten() {
                            let name = block::def(slot.block_id).map(|d| d.display).unwrap_or("?");
                            ui.label(format!("{name} ×{}", slot.count));
                        }
                    });
                    ui.label("Tip: mined blocks fill your hotbar; eat/food and crafting arrive in later milestones.");
                }
                ui.label("E or Esc to close");
            });
    }

    // Pause menu.
    if game.menu_open {
        egui::Window::new("Game menu")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.heading("Minecraft Rust");
                ui.label(format!("{} · {}", game.gamemode.label(), game.version.display()));
                if ui.button("Back to game").clicked() {
                    game.menu_open = false;
                }
                ui.separator();
                ui.label("Settings");
                ui.add(egui::Slider::new(&mut game.fov_deg, 60.0..=110.0).text("FOV"));
                ui.add(egui::Slider::new(&mut game.sensitivity, 0.0005..=0.006).text("Mouse sensitivity"));
                ui.add(egui::Slider::new(&mut game.render_distance, 2..=10).text("Render distance (chunks)"));
                ui.checkbox(&mut game.debug, "Debug overlay (F3)");
                ui.separator();
                ui.label(format!("Pack: {}", game.pack_name));
                ui.label("Commands: /spawn · /gamemode <mode> (operators) · /tp x y z (operators)");
                if ui.button("Disconnect").clicked() {
                    game.pending_disconnect = true;
                }
                if ui.button("Quit").clicked() {
                    game.pending_quit = true;
                }
            });
    }
}

fn minecraft_block_at(game: &Game, pos: BlockPos) -> u16 {
    game.world.as_ref().map(|w| w.get_block(pos)).unwrap_or(0)
}

// ------------------------------------------------------------------ //
// ApplicationHandler

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("Minecraft — Rust Edition")
            .with_inner_size(winit::dpi::PhysicalSize::new(1280, 800));
        let window = Arc::new(event_loop.create_window(attrs).expect("window"));
        // Resource packs load before the atlas texture is created.
        let pack_info = {
            // Stored pack name came from selection in main(); reload is
            // unnecessary: atlas overrides are consumed in init_gpu via
            // the atlas built and stashed on the App by new() caller.
            // We rebuild a lightweight view here from the prebuilt atlas
            // passed through a thread-local-free path: App.atlas_prebuilt.
            crate::prebuilt_pack_info()
        };
        let mut atlas_overrides = minecraft_common::faithful::embedded_textures();
        for (k, v) in &pack_info.textures {
            atlas_overrides.insert(k.clone(), v.clone());
        }
        let atlas = build_atlas(&atlas_overrides);
        let _ = pack_info;
        let gpu = init_gpu(window.clone(), atlas);
        let egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &*window,
            None,
            None,
            None,
        );
        self.gpu = Some(gpu);
        self.egui_state = Some(egui_state);
        self.window = Some(window);
        self.process_actions();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(window) = self.window.clone() else { return };
        let wants_keys = self.egui_ctx.wants_keyboard_input();
        if let Some(state) = &mut self.egui_state {
            let _ = state.on_window_event(&window, &event);
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Focused(false) => {
                self.game.keys.clear();
                self.game.sprint_lock = false;
                self.game.mouse_left = false;
                self.game.mouse_right = false;
            }
            WindowEvent::RedrawRequested => self.frame(),
            WindowEvent::Resized(size) => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.resize(size);
                }
            }
            WindowEvent::KeyboardInput { event: key, .. } => {
                self.handle_key(key, wants_keys);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let active = self.game.connected
                    && !self.game.menu_open
                    && !self.game.chat_open
                    && !self.game.inventory_open
                    && self.game.cursor_captured;
                match (button, state) {
                    (MouseButton::Left, ElementState::Pressed) if active => {
                        self.game.mouse_left = true;
                    }
                    (MouseButton::Left, ElementState::Released) => {
                        self.game.mouse_left = false;
                    }
                    (MouseButton::Right, ElementState::Pressed) if active => {
                        self.game.mouse_right = true;
                        self.game.place_cooldown = 0.0;
                    }
                    (MouseButton::Right, ElementState::Released) => {
                        self.game.mouse_right = false;
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.game.connected && !self.game.menu_open && !self.game.inventory_open {
                    let dir = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y,
                        MouseScrollDelta::PixelDelta(p) => p.y as f32,
                    };
                    if dir != 0.0 {
                        let cur = self.game.inventory.selected as i32;
                        let next = if dir > 0.0 {
                            (cur + 8) % 9
                        } else {
                            (cur + 1) % 9
                        };
                        self.select_slot(next as usize);
                    }
                }
            }
            _ => {}
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: winit::event::DeviceId,
        event: DeviceEvent,
    ) {
        if let DeviceEvent::MouseMotion { delta } = event {
            let g = &mut self.game;
            if g.connected && g.cursor_captured && !g.menu_open && !g.chat_open && !g.inventory_open {
                g.body.yaw -= (delta.0 as f32) * g.sensitivity;
                g.body.pitch -= (delta.1 as f32) * g.sensitivity;
                g.body.pitch = g.body.pitch.clamp(-1.55, 1.55);
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.game.pending_quit {
            event_loop.exit();
            return;
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

}

// Thread-local hand-off of the prebuilt pack (loaded in main()).
thread_local! {
    static PACK_INFO: std::cell::RefCell<Option<ResourcePackInfo>> = const { std::cell::RefCell::new(None) };
}
fn prebuilt_pack_info() -> ResourcePackInfo {
    PACK_INFO.with(|p| p.borrow_mut().take().unwrap_or_default())
}

impl App {
    fn poll_screenshot(&mut self) {
        let Some(shot) = &mut self.screenshot else { return };
        let Some(rx) = &shot.result_rx else { return };
        match rx.try_recv() {
            Ok(Ok(())) => {
                let (path, width, height, padded, swap, staging) = (
                    shot.path.clone(),
                    shot.width,
                    shot.height,
                    shot.padded_row,
                    shot.swap_rb,
                    shot.staging.take().unwrap(),
                );
                let slice = staging.slice(..);
                let mapped = slice.get_mapped_range();
                let mut rgba: Vec<u8> = Vec::with_capacity((width * height * 4) as usize);
                for row in 0..height as usize {
                    let start = row * padded as usize;
                    let row_bytes = &mapped[start..start + width as usize * 4];
                    if swap {
                        for px in row_bytes.chunks_exact(4) {
                            rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                        }
                    } else {
                        rgba.extend_from_slice(row_bytes);
                    }
                }
                drop(mapped);
                staging.unmap();
                match image::RgbaImage::from_raw(width, height, rgba) {
                    Some(img) => {
                        img.save(&path).expect("write screenshot PNG");
                        eprintln!("[client] screenshot saved to {}", path.display());
                    }
                    None => eprintln!("[client] screenshot buffer size mismatch"),
                }
                std::process::exit(0);
            }
            Ok(Err(e)) => {
                eprintln!("[client] screenshot map failed: {e}");
                self.screenshot = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.screenshot = None;
            }
        }
    }

    fn frame(&mut self) {
        let Some(window) = self.window.clone() else { return };
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().clamp(0.001, 0.1);
        self.last_frame = now;
        self.menu_time += dt;
        if let Some(shot) = &mut self.screenshot {
            shot.frames_left = shot.frames_left.saturating_sub(1);
        }
        self.game.fps = self.game.fps * 0.9 + (1.0 / dt.max(1e-4)) * 0.1;
        if self.screenshot.is_some() {
            if let Some(gpu) = &self.gpu {
                gpu.device.poll(wgpu::Maintain::Poll);
            }
            self.poll_screenshot();
        }

        self.process_actions();
        if !self.game.connected {
            self.step_menu_world();
        }
        let wants_keys = self.egui_ctx.wants_keyboard_input();
        self.update(dt, wants_keys);
        self.rebuild_some_chunk_meshes();
        self.sync_cursor(&window);

        // -- egui pass (state must not alias the GPU fields) --
        let raw_input = match &mut self.egui_state {
            Some(state) => state.take_egui_input(&window),
            None => return,
        };
        let game = &mut self.game;
        let egui_ctx = self.egui_ctx.clone();
        let output = egui_ctx.run(raw_input, |ctx| {
            ui(game, ctx);
        });
        if let Some(state) = &mut self.egui_state {
            state.handle_platform_output(&window, output.platform_output);
        }
        let paint_jobs = self.egui_ctx.tessellate(output.shapes, window.scale_factor() as f32);

        let Some(gpu) = &mut self.gpu else { return };
        // Texture deltas.
        for (id, delta) in &output.textures_delta.set {
            gpu.egui_renderer.update_texture(&gpu.device, &gpu.queue, *id, delta);
        }

        // Acquire the swapchain image.
        let frame = match gpu.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost) => {
                gpu.surface.configure(&gpu.device, &gpu.config);
                return;
            }
            Err(_) => return,
        };
        let view = frame.texture.create_view(&Default::default());
        let depth = gpu.depth_view().clone();

        // Camera + uniforms.
        let menu_target = {
            let (mx, mz, mh) = self.menu_center;
            let surf = self
                .menu_world
                .as_ref()
                .map(|w| w.surface_y(mx, mz))
                .unwrap_or(mh);
            Vec3::new(mx as f32 + 0.5, surf as f32 + 1.6, mz as f32 + 0.5)
        };
        let mut eye = if self.game.connected {
            self.game.body.eye()
        } else {
            let a = self.menu_time * 0.035;
            menu_target + Vec3::new(a.sin() * 28.0, 11.0, a.cos() * 28.0)
        };
        if self.game.connected && self.game.body.on_ground {
            let bob = self.game.bob_phase;
            let right_bob = physics::right_flat(self.game.body.yaw);
            eye += right_bob * (bob * 0.5).cos() * 0.028;
            eye.y += (bob).sin().abs() * 0.052;
        }
        let sneaking_view = self.game.connected
            && !self.game.flying
            && self.game.gamemode != GameMode::Spectator
            && self.game.keys.contains(&KeyCode::ShiftLeft);
        if sneaking_view {
            eye.y -= 0.09;
        }
        // Sprint FOV kick (modern-style: +8% while sprinting forward).
        {
            let sprinting = self.game.connected
                && (self.game.keys.contains(&KeyCode::ControlLeft) || self.game.sprint_lock)
                && self.game.keys.contains(&KeyCode::KeyW);
            let target_fov = if sprinting { self.game.fov_deg * 1.08 } else { self.game.fov_deg };
            self.game.fov_current += (target_fov - self.game.fov_current) * (dt * 9.0).min(1.0);
        }
        let dir = if self.game.connected {
            physics::look_dir(self.game.body.yaw, self.game.body.pitch)
        } else {
            (menu_target - eye).normalize_or_zero()
        };
        let aspect = gpu.config.width as f32 / gpu.config.height.max(1) as f32;
        let proj = render::perspective_webgpu(
            if self.game.connected { self.game.fov_current } else { 68.0 }.to_radians(),
            aspect,
            0.1,
            1000.0,
        );
        let view_mat = Mat4::look_at_rh(eye, eye + dir, Vec3::Y);
        let view_proj = proj * view_mat;
        let effective_time = if self.game.connected {
            self.game.time_of_day
        } else {
            ((1000.0 + self.menu_time * 25.0) % 24000.0) as u32
        };
        let (brightness, sky) = sun_state(effective_time);
        let mut fog_far = (self.game.render_distance as f32 * 16.0).min(160.0);
        let mut fog_near = ((self.game.render_distance - 2).max(1) as f32 * 16.0).min(fog_far * 0.7);
        if !self.game.connected {
            fog_near = 26.0;
            fog_far = 62.0;
        }
        let uniforms = Uniforms {
            view_proj: view_proj.to_cols_array_2d(),
            fog_color: [sky[0], sky[1], sky[2], 1.0],
            fog_params: [fog_near, fog_far.max(fog_near + 1.0), brightness, 0.0],
            camera_pos: [eye.x, eye.y, eye.z, 1.0],
        };
        gpu.queue.write_buffer(
            &gpu.uniform_buffer,
            0,
            bytemuck::bytes_of(&uniforms),
        );

        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("frame"),
        });

        if self.game.connected || self.menu_world.is_some() {
            // Chunks (in-game world or launcher panorama).
            let planes = render::frustum_planes(&view_proj);
            let pc = (
                (self.game.body.pos.x.floor() as i32).div_euclid(16),
                (self.game.body.pos.z.floor() as i32).div_euclid(16),
            );
            let rd = self.game.render_distance;
            let keys: Vec<(i32, i32)> = self.chunk_meshes.keys().copied().collect();
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("world"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: sky[0] as f64,
                                g: sky[1] as f64,
                                b: sky[2] as f64,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &depth,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    occlusion_query_set: None,
                    timestamp_writes: None,
                });
                pass.set_pipeline(&gpu.pipeline);
                pass.set_bind_group(0, &gpu.atlas_bind, &[]);
                for key in keys {
                    if (key.0 - pc.0).abs() > rd || (key.1 - pc.1).abs() > rd {
                        continue;
                    }
                    let Some(mesh) = self.chunk_meshes.get(&key) else { continue };
                    if !render::aabb_visible(&planes, mesh.bounds_min, mesh.bounds_max) {
                        continue;
                    }
                    pass.set_vertex_buffer(0, mesh.vertex_buffer.slice(..));
                    pass.set_index_buffer(mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..mesh.index_count, 0, 0..1);
                }
                // Remote players.
                Self::ensure_remote_visuals_for(gpu, &self.game.remote, &mut self.remote_visuals);
                // (drawn below in a fresh pass segment using same pass)
                drop(pass);
            }
        } else {
            // Menu background: clear colour only.
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("menu"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: sky[0] as f64 * 0.6,
                            g: sky[1] as f64 * 0.6,
                            b: sky[2] as f64 * 0.6,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
            });
        }

        // Remote players + held block + highlight (own pass, depth load).
        if self.game.connected {
            // Rebuild dynamic meshes (small CPU work, few players).
            let eye_v = eye;
            let yaw = self.game.body.yaw;
            let pitch = self.game.body.pitch;
            let forward = physics::look_dir(yaw, pitch);
            let right_v = physics::right_flat(yaw);
            let up_v = right_v.cross(forward).normalize_or_zero();
            let mut held_to_draw: Option<(Vec<Vertex>, Vec<u32>)> = None;
            if self.game.gamemode != GameMode::Spectator {
                if let Some(stack) = self.game.inventory.selected_stack() {
                    held_to_draw = Some(render::build_held_block(
                        &gpu.atlas,
                        stack.block_id,
                        eye_v,
                        right_v,
                        up_v,
                        forward,
                        self.game.swing * 1.2,
                    ));
                }
            }
            let remote_ids: Vec<u32> = self.game.remote.keys().copied().collect();
            let mut remote_meshes: Vec<(u32, Vec<Vertex>, Vec<u32>)> = Vec::new();
            for id in remote_ids {
                if let Some(r) = self.game.remote.get(&id) {
                    if r.pos.distance(eye_v) > 160.0 {
                        continue;
                    }
                    let (v, i) = render::build_player_mesh(&r.skin, r.pos, r.yaw, r.pitch, r.walk_phase, r.sneaking);
                    remote_meshes.push((id, v, i));
                }
            }
            // Upload.
            for (id, v, i) in &remote_meshes {
                if let Some(vis) = self.remote_visuals.get_mut(id) {
                    vis.mesh.upload(&gpu.device, &gpu.queue, v, i);
                }
            }
            if let Some((v, i)) = &held_to_draw {
                gpu.held_mesh.upload(&gpu.device, &gpu.queue, v, i);
            }
            // Highlight positions.
            if let Some(hit) = self.game.target_hit {
                let positions = highlight_positions(hit.block);
                gpu.queue.write_buffer(&gpu.highlight_buffer, 0, bytemuck::cast_slice(&positions));
            }

            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("entities"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &depth,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    occlusion_query_set: None,
                    timestamp_writes: None,
                });
                pass.set_pipeline(&gpu.pipeline);
                for (id, _, _) in &remote_meshes {
                    if let Some(vis) = self.remote_visuals.get(id) {
                        if vis.mesh.index_count > 0 {
                            pass.set_bind_group(0, &vis.bind_group, &[]);
                            pass.set_vertex_buffer(0, vis.mesh.vertex_buffer.slice(..));
                            pass.set_index_buffer(vis.mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                            pass.draw_indexed(0..vis.mesh.index_count, 0, 0..1);
                        }
                    }
                }
                if held_to_draw.is_some() && gpu.held_mesh.index_count > 0 {
                    pass.set_bind_group(0, &gpu.atlas_bind, &[]);
                    pass.set_vertex_buffer(0, gpu.held_mesh.vertex_buffer.slice(..));
                    pass.set_index_buffer(gpu.held_mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..gpu.held_mesh.index_count, 0, 0..1);
                }
            }
            if self.game.target_hit.is_some() && self.game.gamemode.can_break() {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("highlight"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &depth,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    occlusion_query_set: None,
                    timestamp_writes: None,
                });
                pass.set_pipeline(&gpu.line_pipeline);
                pass.set_bind_group(0, &gpu.line_bind, &[]);
                pass.set_vertex_buffer(0, gpu.highlight_buffer.slice(..));
                pass.draw(0..24, 0..1);
            }
        }

        // Egui pass.
        let screen_desc = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [gpu.config.width, gpu.config.height],
            pixels_per_point: window.scale_factor() as f32,
        };
        let _callbacks = gpu.egui_renderer.update_buffers(
            &gpu.device,
            &gpu.queue,
            &mut encoder,
            &paint_jobs,
            &screen_desc,
        );
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
            });
            let mut egui_pass = pass.forget_lifetime();
            gpu.egui_renderer.render(&mut egui_pass, &paint_jobs, &screen_desc);
        }
        for id in &output.textures_delta.free {
            gpu.egui_renderer.free_texture(id);
        }

        // Screenshot readback: copy the finished frame before submit.
        let mut shot_just_copied = false;
        if let Some(shot) = &mut self.screenshot {
            if shot.frames_left == 0 && shot.staging.is_none() && shot.result_rx.is_none() {
                let (w, h) = (gpu.config.width, gpu.config.height);
                let padded = ((w * 4 + 255) / 256) * 256;
                let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("screenshot-staging"),
                    size: (padded * h) as u64,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                encoder.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo {
                        texture: &frame.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyBufferInfo {
                        buffer: &staging,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(padded),
                            rows_per_image: Some(h),
                        },
                    },
                    wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                );
                shot.width = w;
                shot.height = h;
                shot.padded_row = padded;
                shot.swap_rb = format!("{:?}", gpu.config.format).contains("Bgra");
                shot.staging = Some(staging);
                shot_just_copied = true;
            }
        }

        gpu.queue.submit(std::iter::once(encoder.finish()));
        frame.present();

        if shot_just_copied {
            let shot = self.screenshot.as_mut().unwrap();
            let staging = shot.staging.as_ref().unwrap();
            let (tx, rx) = channel();
            staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send(r);
            });
            shot.result_rx = Some(rx);
        }
    }

    fn ensure_remote_visuals_for(
        gpu: &Gpu,
        remote: &HashMap<u32, RemotePlayer>,
        visuals: &mut HashMap<u32, RemoteVisual>,
    ) {
        let ids: Vec<u32> = remote
            .keys()
            .copied()
            .filter(|id| !visuals.contains_key(id))
            .collect();
        for id in ids {
            if let Some(r) = remote.get(&id) {
                let bind = gpu.create_skin_bind(&r.skin);
                let mesh = DynamicMesh::new(&gpu.device, "remote-player");
                visuals.insert(id, RemoteVisual { mesh, bind_group: bind });
            }
        }
    }

    fn sync_cursor(&mut self, window: &Arc<Window>) {
        let want = self.game.connected
            && !self.game.menu_open
            && !self.game.chat_open
            && !self.game.inventory_open
            && self.game.health > 0.0;
        if want != self.game.cursor_captured {
            self.game.cursor_captured = want;
            if want {
                let _ = window.set_cursor_grab(CursorGrabMode::Locked);
                window.set_cursor_visible(false);
            } else {
                let _ = window.set_cursor_grab(CursorGrabMode::None);
                window.set_cursor_visible(true);
            }
        }
    }
}

fn main() {
    let Some(cli) = parse_cli() else {
        return;
    };
    let pack_info = select_resource_pack(&cli);
    let app_game = App::new(cli.clone(), &pack_info);
    PACK_INFO.with(|p| {
        *p.borrow_mut() = Some(pack_info);
    });
    let mut app = app_game;
    let event_loop = EventLoop::new().expect("event loop");
    event_loop.set_control_flow(ControlFlow::Poll);
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("[client] fatal: {e}");
        std::process::exit(1);
    }
}
