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
use minecraft_common::skin::{BodyPart, FaceKind, Skin};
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
    let preferred = std::fs::read_to_string("selected_pack.txt").ok().map(|s| s.trim().to_string());
    for dir in &dirs {
        let mut candidates = discover_packs(dir);
        if let Some(want) = &preferred {
            candidates.sort_by_key(|c| {
                c.file_name().map(|n| n.to_string_lossy() != *want).unwrap_or(true)
            });
        }
        for candidate in candidates {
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
        name: "Faithful 32x (built-in by default)".into(),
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

#[derive(Clone)]
struct FurnaceGuiState {
    pos: BlockPos,
    input: Option<ItemStack>,
    fuel: Option<ItemStack>,
    output: Option<ItemStack>,
    cook: f32,
    burn: f32,
}

struct RemoteMob {
    kind: minecraft_common::entity::MobKind,
    skin: Skin,
    pos: Vec3,
    yaw: f32,
    pitch: f32,
    health: f32,
    walk_phase: f32,
}

struct RemoteVisual {
    mesh: DynamicMesh,
    bind_group: wgpu::BindGroup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiScreen {
    Title,
    Worlds,
    CreateWorld,
    Multiplayer,
    DirectConnect,
    AddServer,
    Options,
    Video,
    Sounds,
    Language,
    Controls,
    Credits,
    Realms,
    Advancements,
    Statistics,
    SkinCustomization,
    ChatSettings,
    ResourcePacks,
    Accessibility,
    Telemetry,
    Friends,
    EditWorld,
    ReCreateWorld,
    Game,
}

#[derive(Debug, Clone)]
struct WorldEntry {
    name: String,
    path: PathBuf,
    seed: i64,
    version: TargetVersion,
    gamemode: GameMode,
    hardcore: bool,
}

#[derive(Debug, Clone)]
struct ServerEntry {
    name: String,
    address: String,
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
    screen: UiScreen,
    options_from_pause: bool,
    worlds: Vec<WorldEntry>,
    selected_world: Option<usize>,
    refresh_worlds: bool,
    confirm_delete_world: bool,
    pending_solo_world: Option<PathBuf>,
    servers: Vec<ServerEntry>,
    selected_server: Option<usize>,
    create_name: String,
    create_seed: String,
    allow_cheats: bool,
    add_name: String,
    add_address: String,
    direct_address: String,
    last_slot_change: Option<Instant>,
    shot_flags: u8,
    // Video/sound settings (vanilla options sub-screens)
    graphics_fancy: bool,
    smooth_lighting: bool,
    clouds_on: bool,
    particles: u8,
    gui_scale: u8,
    max_fps_idx: usize,
    fullscreen: bool,
    pending_fullscreen: bool,
    sound_volumes: [f32; 10],
    // Statistics
    stat_broken: u64,
    stat_placed: u64,
    stat_distance: f32,
    stat_play_time: f32,
    stat_deaths: u32,
    stat_opened_inventory: bool,
    is_singleplayer: bool,
    lan_opened: bool,
    lang_notice: bool,
    // Key bindings (rebindable in Controls)
    key_forward: KeyCode,
    key_back: KeyCode,
    key_left: KeyCode,
    key_right: KeyCode,
    key_jump: KeyCode,
    key_sneak: KeyCode,
    key_sprint: KeyCode,
    key_inventory: KeyCode,
    key_chat: KeyCode,
    key_debug: KeyCode,
    capturing_key: Option<u8>,
    world_search: String,
    chat_visibility: u8,
    fov_effects: bool,
    screen_shake: bool,
    narrator_on: bool,
    access_from_title: bool,
    selected_pack_name: Option<String>,
    xp_level: u8,
    xp_progress: f32,
    last_attack_at: Option<Instant>,
    sound_queue: Vec<(SoundKind, f32)>,
    own_skin: Skin,
    egui_atlas: Option<egui::TextureHandle>,
    atlas_uvs: std::collections::HashMap<String, [f32; 4]>,
    last_mine_hit_step: u8,

    // Session state.
    net: Option<NetConn>,
    dim_worlds: std::collections::HashMap<i32, World>,
    dimension: i32,
    join_seed: i64,
    join_version: TargetVersion,
    dimension_loading_until: Option<Instant>,
    demo_portal: bool,
    demo_end: bool,
    demo_ground_y: i32,
    demo_frame_y: i32,
    demo_queue: std::collections::VecDeque<(BlockPos, u16)>,
    demo_queued: bool,
    demo_last_send: Option<Instant>,
    body: Body,
    flying: bool,
    gamemode: GameMode,
    hardcore_world: bool,
    health: f32,
    hunger: u8,
    inventory: Inventory,
    player_id: u32,
    remote: HashMap<u32, RemotePlayer>,
    remote_mobs: HashMap<u32, RemoteMob>,
    armor: [Option<ItemStack>; 4],
    armor_points: u8,
    cursor_stack: Option<ItemStack>,
    furnace_open: Option<FurnaceGuiState>,
    demo_circuit: bool,
    demo_placed: bool,
    demo_corrected: bool,
    demo_toggled: bool,
    demo_lever: Option<BlockPos>,
    demo_at: Option<Instant>,
    edit_name: String,
    edit_hardcore: bool,
    prev_mouse_left: bool,
    target_mob: Option<u32>,
    craft_selected: Option<u16>,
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
    fn cur_world(&self) -> Option<&World> {
        self.dim_worlds.get(&self.dimension)
    }

    fn cur_world_mut(&mut self) -> Option<&mut World> {
        let d = self.dimension;
        self.dim_worlds.get_mut(&d)
    }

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
    own_arm_mesh_r: DynamicMesh,
    own_arm_mesh_l: DynamicMesh,
    own_skin_bind: Option<wgpu::BindGroup>,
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
    mob_visuals: HashMap<u32, RemoteVisual>,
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
            screen: UiScreen::Title,
            options_from_pause: false,
            worlds: Vec::new(),
            selected_world: None,
            refresh_worlds: true,
            confirm_delete_world: false,
            pending_solo_world: None,
            servers: load_servers(),
            selected_server: None,
            create_name: "New World".to_string(),
            create_seed: String::new(),
            allow_cheats: false,
            add_name: String::new(),
            add_address: String::new(),
            direct_address: String::new(),
            last_slot_change: None,
            shot_flags: 0,
            graphics_fancy: true,
            smooth_lighting: true,
            clouds_on: true,
            particles: 0,
            gui_scale: 0,
            max_fps_idx: 5,
            fullscreen: false,
            pending_fullscreen: false,
            sound_volumes: [1.0; 10],
            stat_broken: 0,
            stat_placed: 0,
            stat_distance: 0.0,
            stat_play_time: 0.0,
            stat_deaths: 0,
            stat_opened_inventory: false,
            is_singleplayer: false,
            lan_opened: false,
            lang_notice: false,
            key_forward: KeyCode::KeyW,
            key_back: KeyCode::KeyS,
            key_left: KeyCode::KeyA,
            key_right: KeyCode::KeyD,
            key_jump: KeyCode::Space,
            key_sneak: KeyCode::ShiftLeft,
            key_sprint: KeyCode::ControlLeft,
            key_inventory: KeyCode::KeyE,
            key_chat: KeyCode::KeyT,
            key_debug: KeyCode::F3,
            capturing_key: None,
            world_search: String::new(),
            chat_visibility: 0,
            fov_effects: true,
            screen_shake: true,
            narrator_on: false,
            access_from_title: false,
            selected_pack_name: std::fs::read_to_string("selected_pack.txt").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            xp_level: 0,
            xp_progress: 0.0,
            last_attack_at: None,
            sound_queue: Vec::new(),
            last_mine_hit_step: 0,
            own_skin: Skin::default_skin(),
            egui_atlas: None,
            atlas_uvs: std::collections::HashMap::new(),
            net: None,
            dim_worlds: std::collections::HashMap::new(),
            dimension: 0,
            join_seed: 0,
            join_version: TargetVersion::Modern264,
            dimension_loading_until: None,
            demo_portal: false,
            demo_end: false,
            demo_ground_y: 0,
            demo_frame_y: 0,
            demo_queue: std::collections::VecDeque::new(),
            demo_queued: false,
            demo_last_send: None,
            body: Body::new(Vec3::new(0.5, 80.0, 0.5)),
            flying: false,
            gamemode: GameMode::Survival,
            hardcore_world: false,
            health: 20.0,
            hunger: 20,
            inventory: Inventory::empty(),
            player_id: 0,
            remote: HashMap::new(),
            remote_mobs: HashMap::new(),
            armor: [None; 4],
            armor_points: 0,
            cursor_stack: None,
            furnace_open: None,
            demo_circuit: false,
            demo_placed: false,
            demo_corrected: false,
            demo_toggled: false,
            demo_lever: None,
            demo_at: None,
            edit_name: String::new(),
            edit_hardcore: false,
            prev_mouse_left: false,
            target_mob: None,
            craft_selected: Some(1),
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
        if std::env::var("MC_SCREENSHOT").is_ok() {
            match std::env::var("MC_SCREENSHOT_SCREEN").as_deref() {
                Ok("worlds") => game.screen = UiScreen::Worlds,
                Ok("create") => game.screen = UiScreen::CreateWorld,
                Ok("multiplayer") => game.screen = UiScreen::Multiplayer,
                Ok("direct") => game.screen = UiScreen::DirectConnect,
                Ok("addserver") => game.screen = UiScreen::AddServer,
                Ok("options") => game.screen = UiScreen::Options,
                Ok("realms") => game.screen = UiScreen::Realms,
                Ok("video") => game.screen = UiScreen::Video,
                Ok("sounds") => game.screen = UiScreen::Sounds,
                Ok("language") => game.screen = UiScreen::Language,
                Ok("controls") => game.screen = UiScreen::Controls,
                Ok("credits") => game.screen = UiScreen::Credits,
                Ok("advancements") => game.screen = UiScreen::Advancements,
                Ok("statistics") => game.screen = UiScreen::Statistics,
                Ok("skin") => game.screen = UiScreen::SkinCustomization,
                Ok("chatsettings") => game.screen = UiScreen::ChatSettings,
                Ok("resourcepacks") => game.screen = UiScreen::ResourcePacks,
                Ok("accessibility") => game.screen = UiScreen::Accessibility,
                Ok("telemetry") => game.screen = UiScreen::Telemetry,
                Ok("friends") => game.screen = UiScreen::Friends,
                Ok("furnace") => game.shot_flags |= 8,
                Ok("redstone") => game.demo_circuit = true,
                Ok("netherportal") => game.demo_portal = true,
                Ok("endportal") => game.demo_end = true,
                Ok("editworld") => {
                    game.worlds = scan_worlds();
                    game.selected_world = Some(0);
                    if let Some(w) = game.worlds.first() {
                        game.edit_name = w.name.clone();
                        game.mode = w.gamemode;
                        game.edit_hardcore = w.hardcore;
                    }
                    game.screen = UiScreen::EditWorld;
                }
                Ok("recreateworld") => {
                    game.worlds = scan_worlds();
                    game.selected_world = Some(0);
                    game.screen = UiScreen::ReCreateWorld;
                }
                Ok("pause") => game.shot_flags |= 1,
                Ok("inventory") => game.shot_flags |= 2,
                Ok("death") => game.shot_flags |= 4,
                _ => {}
            }
        }
        if std::env::var("MC_SOUND_TEST").is_ok() {
            for kind in [
                SoundKind::UiClick,
                SoundKind::BlockBreak,
                SoundKind::BlockPlace,
                SoundKind::MiningHit,
                SoundKind::MobHurt,
                SoundKind::MobDie,
                SoundKind::LevelUp,
            ] {
                game.sound_queue.push((kind, 1.0));
            }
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
            mob_visuals: HashMap::new(),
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
        self.game.is_singleplayer = false;
        let skin_png = match self.own_skin_bytes() {
            Ok(b) => b,
            Err(e) => {
                self.game.status = format!("Invalid skin: {e}");
                return;
            }
        };
        let addr = resolve_addr_text(address_text);
        if !self.game.pending_solo {
            // connect_to is also used for the embedded solo server;
            // start_solo sets pending_solo before calling us, while
            // a plain multiplayer connect leaves it false.
        }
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
        self.game.is_singleplayer = true;
        let seed: i64 = self.game.seed_text.trim().parse().unwrap_or(self.cli.seed);
        let mut cfg = minecraft_server::ServerConfig::default();
        cfg.bind = "127.0.0.1:0".into();
        cfg.seed = Some(seed);
        cfg.version = self.game.version;
        cfg.gamemode = self.game.mode;
        cfg.hardcore = self.game.hardcore;
        cfg.world_path = self
            .game
            .pending_solo_world
            .take()
            .unwrap_or_else(|| PathBuf::from("worlds/singleplayer"));
        cfg.owner = if self.game.allow_cheats || cfg.world_path.join("world.dat").exists() {
            Some(self.game.username.clone())
        } else {
            None
        };
        cfg.lan_announce = true;
        cfg.view_distance = 5;
        let (tx, rx) = channel::<std::net::SocketAddr>();
        std::thread::spawn(move || {
            let _ = minecraft_server::serve_with_ready(cfg, Some(tx));
        });
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(addr) => {
                self.game.address = addr.to_string();
                self.connect_to(&addr.to_string());
                self.game.is_singleplayer = true;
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
        self.game.dim_worlds.clear();
        self.game.dimension = 0;
        self.game.remote.clear();
        self.game.mouse_left = false;
        self.game.mouse_right = false;
        self.game.mining = None;
        self.game.keys.clear();
        self.game.menu_open = false;
        self.game.chat_open = false;
        self.game.inventory_open = false;
        self.game.is_singleplayer = false;
        self.game.lan_opened = false;
        if !self.game.connected {
            self.game.screen = UiScreen::Title;
        }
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
                dimension,
                gamemode,
                hardcore,
                spawn,
                inventory,
                motd,
            } => {
                self.game.dim_worlds.clear();
                self.game.dim_worlds.insert(dimension, World::new(seed, version));
                self.game.dimension = dimension;
                self.game.join_seed = seed;
                self.game.join_version = version;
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
                if self.game.cur_world().is_none() {
                    return;
                }
                match minecraft_common::world::Chunk::deserialize(&data) {
                    Ok(chunk) => {
                        let dim = self.game.dimension;
                        let w = self.game.dim_worlds.get_mut(&dim).unwrap();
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
                let dim = self.game.dimension;
                if let Some(w) = self.game.dim_worlds.get_mut(&dim) {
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
                let centre = Vec3::new(pos.x as f32 + 0.5, pos.y as f32 + 0.5, pos.z as f32 + 0.5);
                let dist = self.game.body.pos.distance(centre);
                if dist < 16.0 {
                    let kind = if block_id == block::AIR {
                        SoundKind::BlockBreak
                    } else {
                        SoundKind::BlockPlace
                    };
                    let vol = (1.0 - dist / 16.0).max(0.15);
                    play_sound(&mut self.game, kind, vol);
                }
            }
            ServerMessage::PlayerJoined { player_id, username, skin_png, pos, yaw, dimension: _ } => {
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
            ServerMessage::EntitySpawn {
                entity_id,
                kind,
                pos,
                yaw,
            } => {
                if let Some(k) = minecraft_common::entity::MobKind::from_id(kind) {
                    self.game.remote_mobs.insert(
                        entity_id,
                        RemoteMob {
                            kind: k,
                            skin: render::mob_skin(k),
                            pos,
                            yaw,
                            pitch: 0.0,
                            health: k.health(),
                            walk_phase: 0.0,
                        },
                    );
                }
            }
            ServerMessage::EntityMove {
                entity_id,
                pos,
                yaw,
                pitch,
                health,
                ..
            } => {
                if let Some(m) = self.game.remote_mobs.get_mut(&entity_id) {
                    let travelled = m.pos.distance(pos);
                    m.walk_phase += travelled * 3.0;
                    m.pos = pos;
                    m.yaw = yaw;
                    m.pitch = pitch;
                    m.health = health;
                }
            }
            ServerMessage::EntityDespawn { entity_id } => {
                if self.game.target_mob == Some(entity_id) {
                    play_sound(&mut self.game, SoundKind::MobDie, 1.0);
                }
                self.game.remote_mobs.remove(&entity_id);
                self.mob_visuals.remove(&entity_id);
                if self.game.target_mob == Some(entity_id) {
                    self.game.target_mob = None;
                }
            }
            ServerMessage::FurnaceState {
                pos,
                input,
                fuel,
                output,
                cook_progress,
                burn_progress,
            } => {
                self.game.furnace_open = Some(FurnaceGuiState {
                    pos,
                    input,
                    fuel,
                    output,
                    cook: cook_progress,
                    burn: burn_progress,
                });
            }
            ServerMessage::FurnaceClose { pos } => {
                if self.game.furnace_open.as_ref().map(|f| f.pos) == Some(pos) {
                    self.game.furnace_open = None;
                }
            }
            // Chest windows for the custom client are not built yet;
            // the server still tracks authoritative chest state.
            ServerMessage::ChestState { .. } | ServerMessage::ChestClose { .. } | ServerMessage::CraftingState { .. } | ServerMessage::CraftingClose { .. } => {}
            ServerMessage::DimensionChange { dimension } => {
                self.game.dimension = dimension;
                if !self.game.dim_worlds.contains_key(&dimension) {
                    let seed = if dimension == -1 {
                        minecraft_common::worldgen::nether_seed(self.game.join_seed)
                    } else if dimension == 1 {
                        minecraft_common::worldgen::end_seed(self.game.join_seed)
                    } else {
                        self.game.join_seed
                    };
                    let mut w = World::new(seed, self.game.join_version);
                    w.nether = dimension == -1;
                    w.end = dimension == 1;
                    self.game.dim_worlds.insert(dimension, w);
                }
                let keys: Vec<(i32, i32)> = self
                    .game
                    .dim_worlds
                    .get(&dimension)
                    .map(|w| w.chunks.keys().copied().collect())
                    .unwrap_or_default();
                for k in keys {
                    self.game.dirty_chunks.insert(k);
                }
                self.game.dimension_loading_until = Some(Instant::now());
                self.chunk_meshes.clear();
            }
            ServerMessage::Chat { sender, text } => self.game.push_chat(&sender, &text),
            ServerMessage::System { text } => self.game.push_chat("Server", &text),
            ServerMessage::Correction { pos, vel, yaw, pitch } => {
                self.game.body.pos = pos;
                self.game.body.vel = vel;
                self.game.body.yaw = yaw;
                self.game.body.pitch = pitch;
                self.game.demo_corrected = true;
            }
            ServerMessage::PlayerVitals {
                health,
                hunger,
                xp_level,
                xp_progress,
                armor: armor_pts,
            } => {
                if health <= 0.0 && self.game.health > 0.0 {
                    self.game.stat_deaths += 1;
                }
                self.game.health = health;
                self.game.hunger = hunger;
                let prev_level = self.game.xp_level;
                self.game.xp_level = xp_level;
                self.game.xp_progress = xp_progress;
                self.game.armor_points = armor_pts;
                if xp_level > prev_level {
                    play_sound(&mut self.game, SoundKind::LevelUp, 1.0);
                }
            }
            ServerMessage::InventorySync { inventory, armor } => {
                self.game.inventory = inventory;
                self.game.armor = armor;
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
        let Some(world) = g.cur_world_mut() else { return };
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
        intent.forward = (k.contains(&self.game.key_forward) as i32 - k.contains(&self.game.key_back) as i32) as f32;
        intent.strafe = (k.contains(&self.game.key_right) as i32 - k.contains(&self.game.key_left) as i32) as f32;
        intent.jump = k.contains(&self.game.key_jump);
        intent.sneak = k.contains(&self.game.key_sneak);
        intent.sprint = k.contains(&self.game.key_sprint) || k.contains(&KeyCode::KeyR);
        intent.fly_up = intent.jump;
        intent.fly_down = intent.sneak;
        intent.fly_toggle = self.game.pending_fly_toggle;
        intent
    }

    fn update(&mut self, dt: f32, egui_wants_keys: bool) {
        self.poll_network();
        if !self.game.connected || self.game.cur_world().is_none() {
            return;
        }

        self.game.stat_play_time += dt;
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
        let has_body_chunk = {
            let d = self.game.dimension;
            self.game
                .dim_worlds
                .get(&d)
                .map(|w| w.chunks.contains_key(&body_chunk))
                .unwrap_or(false)
        };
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
                intent.forward = (k.contains(&self.game.key_forward) as i32 - k.contains(&self.game.key_back) as i32) as f32;
                intent.strafe = (k.contains(&self.game.key_right) as i32 - k.contains(&self.game.key_left) as i32) as f32;
                intent.jump = k.contains(&self.game.key_jump);
                intent.sneak = k.contains(&self.game.key_sneak);
                intent.sprint = k.contains(&self.game.key_sprint) || self.game.sprint_lock;
                intent.fly_up = intent.jump;
                intent.fly_down = intent.sneak;
            }
            intent.fly_toggle = self.game.pending_fly_toggle;
            self.game.pending_fly_toggle = false;
            let (mut body, mut flying, mode) = (self.game.body, self.game.flying, self.game.gamemode);
            {
                let world = self.game.cur_world().unwrap();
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
            self.game.stat_distance += moved;
            if self.game.body.on_ground && moved > 0.0001 {
                self.game.bob_phase += moved * 3.1;
            }
        }

        // Block targeting + mining (attack uses the click edge).
        let just_pressed = self.game.mouse_left && !self.game.prev_mouse_left;
        self.game.prev_mouse_left = self.game.mouse_left;
        self.update_targeting(dt, just_pressed);

        // Held right-click repeats placement.
        self.game.place_cooldown -= dt;
        if self.game.mouse_right && self.game.place_cooldown <= 0.0 && !self.game.menu_open && !self.game.inventory_open {
            self.try_place();
        }

        self.game.swing = (self.game.swing - dt * 5.0).max(0.0);
    }

    fn update_targeting(&mut self, dt: f32, just_pressed: bool) {
        let g = &mut self.game;
        let dim_now = g.dimension;
        let Some(world) = g.dim_worlds.get(&dim_now) else { return };
        let eye = g.body.eye();
        let dir = physics::look_dir(g.body.yaw, g.body.pitch);
        let reach = anticheat::max_reach(g.gamemode);
        let hit = physics::raycast(eye, dir, reach, |x, y, z| {
            world.get_block(BlockPos::new(x, y, z))
        });
        g.target_hit = hit;

        // A mob under the crosshair (closer than the block hit)
        // takes the click as an attack instead of mining.
        let mob_hit = mob_in_crosshair(g);
        g.target_mob = mob_hit.map(|(id, _)| id);
        if just_pressed {
            if let Some((mid, mdist)) = mob_hit {
                let block_dist = hit.map(|h| h.distance).unwrap_or(f32::MAX);
                if mdist < block_dist {
                    if let Some(net) = &g.net {
                        net.send(&ClientMessage::AttackEntity { entity_id: mid });
                    }
                    play_sound(g, SoundKind::MobHurt, 1.0);
                    g.last_attack_at = Some(Instant::now());
                    g.swing = 1.0;
                    return;
                }
            }
        }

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
            g.last_mine_hit_step = 0;
            g.swing = 1.0;
            if g.gamemode == GameMode::Creative {
                if let Some(net) = &g.net {
                    net.send(&ClientMessage::FinishMining { pos: hit.block, face: hit.face as u8 });
                    g.stat_broken += 1;
                }
                g.mining = None;
                return;
            }
        }
        let mut hit_tick = false;
        if let Some((_, _, progress)) = &mut g.mining {
            let hardness = block::hardness(world.get_block(hit.block)).max(0.05).min(4.0);
            *progress += dt;
            let step = ((*progress / hardness) * 4.0) as u8;
            if step > g.last_mine_hit_step {
                g.last_mine_hit_step = step;
                hit_tick = true;
            }
            if *progress >= hardness {
                if let Some(net) = &g.net {
                    net.send(&ClientMessage::FinishMining { pos: hit.block, face: hit.face as u8 });
                    g.stat_broken += 1;
                }
                g.mining = None;
                g.swing = 1.0;
            }
        }
        if hit_tick {
            play_sound(g, SoundKind::MiningHit, 0.8);
        }
    }

    fn try_place(&mut self) {
        let g = &mut self.game;
        let Some(hit) = g.target_hit else { return };
        if matches!(
            g.cur_world().map(|w| w.get_block(hit.block)),
            Some(block::LEVER | block::LEVER_ON | block::BUTTON | block::BUTTON_PRESSED)
        ) {
            if g.gamemode != GameMode::Spectator {
                if let Some(net) = &g.net {
                    net.send(&ClientMessage::InteractBlock { pos: hit.block });
                }
                g.swing = 1.0;
            }
            return;
        }
        if g.cur_world().map(|w| w.get_block(hit.block)) == Some(block::FURNACE) {
            if g.gamemode != GameMode::Spectator {
                if let Some(net) = &g.net {
                    net.send(&ClientMessage::OpenFurnace { pos: hit.block });
                }
                g.swing = 1.0;
            }
            return;
        }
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
        g.stat_placed += 1;
        g.place_cooldown = 0.22;
        g.swing = 1.0;
    }

    fn close_furnace(&mut self) {
        // Bank a carried stack back into the inventory (vanilla drops it).
        if self.game.cursor_stack.is_some() {
            if let Some(slot) = self.game.inventory.slots.iter().position(|s| s.is_none()) {
                client_swap(&mut self.game, 50, slot as u8);
            }
        }
        if let Some(net) = &self.game.net {
            net.send(&ClientMessage::CloseFurnace);
        }
        self.game.furnace_open = None;
    }

    fn select_slot(&mut self, slot: usize) {
        self.game.last_slot_change = Some(Instant::now());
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
            let cur_dim = self.game.dimension;
            let cur_world_ref = self.game.dim_worlds.get(&cur_dim);
            rebuild_chunk_meshes_from(
                gpu,
                cur_world_ref,
                &mut self.game.dirty_chunks,
                &mut self.chunk_meshes,
                focus,
                self.game.graphics_fancy && self.game.smooth_lighting,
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
                true,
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
                if code == self.game.key_forward {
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
                if let Some(bind_id) = self.game.capturing_key {
                    if code != KeyCode::Escape {
                        match bind_id {
                            0 => self.game.key_forward = code,
                            1 => self.game.key_back = code,
                            2 => self.game.key_left = code,
                            3 => self.game.key_right = code,
                            4 => self.game.key_jump = code,
                            5 => self.game.key_sneak = code,
                            6 => self.game.key_sprint = code,
                            7 => self.game.key_inventory = code,
                            8 => self.game.key_chat = code,
                            _ => self.game.key_debug = code,
                        }
                    }
                    self.game.capturing_key = None;
                    return;
                }
                if self.game.furnace_open.is_some()
                    && (code == KeyCode::Escape || code == self.game.key_inventory)
                {
                    self.close_furnace();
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
                if code == self.game.key_inventory && !self.game.chat_open {
                    self.game.inventory_open = !self.game.inventory_open;
                    if self.game.inventory_open {
                        self.game.stat_opened_inventory = true;
                    }
                    self.game.keys.clear();
                    return;
                }
                if code == self.game.key_chat && !self.game.inventory_open {
                    self.game.chat_open = true;
                    self.game.chat_text.clear();
                    self.game.keys.clear();
                    return;
                }
                if self.game.chat_open || self.game.inventory_open && code != self.game.key_inventory {
                    return;
                }
                if code == self.game.key_forward {
                    if let Some(tw) = self.game.last_w_press {
                        if tw.elapsed() < Duration::from_millis(300) {
                            self.game.sprint_lock = true;
                        }
                    }
                    self.game.last_w_press = Some(Instant::now());
                }
                if code == self.game.key_debug {
                    self.game.debug = !self.game.debug;
                }
                if code == self.game.key_jump {
                    if let Some(t) = self.game.last_space_press {
                        if t.elapsed() < Duration::from_millis(300) {
                            self.game.pending_fly_toggle = true;
                        }
                    }
                    self.game.last_space_press = Some(Instant::now());
                }
                match code {
                    KeyCode::Digit1 => self.select_slot(0),
                    KeyCode::Digit2 => self.select_slot(1),
                    KeyCode::Digit3 => self.select_slot(2),
                    KeyCode::Digit4 => self.select_slot(3),
                    KeyCode::Digit5 => self.select_slot(4),
                    KeyCode::Digit6 => self.select_slot(5),
                    KeyCode::Digit7 => self.select_slot(6),
                    KeyCode::Digit8 => self.select_slot(7),
                    KeyCode::Digit9 => self.select_slot(8),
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
    smooth: bool,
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
        let data: Option<ChunkMeshData> = build_chunk(world, cx, cz, &gpu.atlas, smooth);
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

/// Nearest mob intersecting the view ray (returns id + distance).
fn mob_in_crosshair(game: &Game) -> Option<(u32, f32)> {
    let eye = game.body.eye();
    let dir = physics::look_dir(game.body.yaw, game.body.pitch);
    let reach = anticheat::max_reach(game.gamemode);
    let mut best: Option<(u32, f32)> = None;
    for (id, m) in &game.remote_mobs {
        let centre = m.pos + Vec3::new(0.0, m.kind.height() / 2.0, 0.0);
        let rel = centre - eye;
        let t = rel.dot(dir);
        if t < 0.0 || t > reach + 1.0 {
            continue;
        }
        let closest = eye + dir * t;
        if closest.distance(centre) <= 0.75 + m.kind.half_width() {
            if best.map(|(_, bt)| t < bt).unwrap_or(true) {
                best = Some((*id, t));
            }
        }
    }
    best
}

fn build_chunk(world: &World, cx: i32, cz: i32, atlas: &Atlas, smooth: bool) -> Option<ChunkMeshData> {
    render::build_chunk_mesh(world, cx, cz, atlas, smooth)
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
        // Fifo (vsync) like the vanilla client: caps the frame rate
        // at the display refresh instead of spinning at 1000 fps.
        present_mode: if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            wgpu::PresentMode::Mailbox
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
    let own_arm_mesh_r = DynamicMesh::new(&device, "arm-r");
    let own_arm_mesh_l = DynamicMesh::new(&device, "arm-l");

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
        own_arm_mesh_r,
        own_arm_mesh_l,
        own_skin_bind: None,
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

// ------------------------------------------------------------------ //
// Vanilla-style UI helpers (stock Java Edition look & feel)

// ------------------------------------------------------------------ //
// Synthesized vanilla-style sounds (no audio assets shipped).
// Sounds are rendered to cached WAV files and played through the
// system audio server (`pw-play` on Linux/PipeWire, `aplay`
// fallback). Volumes follow Options > Music & Sounds categories.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SoundKind {
    UiClick,
    BlockBreak,
    BlockPlace,
    MiningHit,
    MobHurt,
    MobDie,
    LevelUp,
}

struct Lcg(u32);
impl Lcg {
    fn next_f32(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

fn synth_samples(kind: SoundKind) -> Vec<f32> {
    const RATE: f32 = 44100.0;
    let mut rng = Lcg(0x9e37_79b9 ^ (kind as u32).wrapping_mul(0x85eb_ca6b));
    let dur = match kind {
        SoundKind::UiClick => 0.07,
        SoundKind::BlockBreak => 0.18,
        SoundKind::BlockPlace => 0.09,
        SoundKind::MiningHit => 0.05,
        SoundKind::MobHurt => 0.16,
        SoundKind::MobDie => 0.35,
        SoundKind::LevelUp => 0.5,
    };
    let n = (RATE * dur) as usize;
    let mut out = Vec::with_capacity(n);
    let mut phase = 0.0f32;
    let mut lp = 0.0f32;
    for i in 0..n {
        let t = i as f32 / RATE;
        let frac = t / dur;
        let env = (-4.0 * frac).exp();
        let s = match kind {
            SoundKind::UiClick => {
                (2.0 * std::f32::consts::PI * 650.0 * t).sin() * env + rng.next_f32() * 0.25 * env
            }
            SoundKind::BlockBreak => {
                let noise = rng.next_f32();
                lp += (noise - lp) * 0.35;
                lp * 1.6 * env
            }
            SoundKind::BlockPlace => {
                let f = 240.0 - 130.0 * frac;
                phase += 2.0 * std::f32::consts::PI * f / RATE;
                let click = if i < 200 { rng.next_f32() * 0.6 } else { 0.0 };
                phase.sin() * env * 0.7 + click * (1.0 - frac)
            }
            SoundKind::MiningHit => {
                let noise = rng.next_f32();
                lp += (noise - lp) * 0.5;
                lp * 1.4 * env
            }
            SoundKind::MobHurt => {
                let f = 300.0 - 160.0 * frac;
                phase += 2.0 * std::f32::consts::PI * f / RATE;
                (phase.sin() + 0.4 * (phase * 3.0).sin()) * env * 0.6
            }
            SoundKind::MobDie => {
                let f = 380.0 - 320.0 * frac;
                phase += 2.0 * std::f32::consts::PI * f / RATE;
                phase.sin() * env * 0.7
            }
            SoundKind::LevelUp => {
                let notes = [523.25f32, 659.25, 783.99, 1046.5];
                let idx = ((t / 0.09) as usize).min(3);
                let local = (t - idx as f32 * 0.09).max(0.0);
                (2.0 * std::f32::consts::PI * notes[idx] * local).sin()
                    * (-3.0 * local).exp()
                    * 0.6
            }
        };
        out.push(s.clamp(-1.0, 1.0));
    }
    out
}

fn wav_wrap(samples: &[f32], rate: u32) -> Vec<u8> {
    let mut buf = Vec::with_capacity(44 + samples.len() * 2);
    let data_len = (samples.len() * 2) as u32;
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_len).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&rate.to_le_bytes());
    buf.extend_from_slice(&(rate * 2).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        buf.extend_from_slice(&((s * 32767.0) as i16).to_le_bytes());
    }
    buf
}

fn sound_file(kind: SoundKind) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join("minecraft-rust-sounds");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{kind:?}.wav"));
    if !path.exists() {
        std::fs::write(&path, wav_wrap(&synth_samples(kind), 44100)).ok()?;
    }
    Some(path)
}

/// Queue a sound (category volume from Music & Sounds applied here;
/// distance scaling is folded into `vol_scale` by callers).
fn play_sound(game: &mut Game, kind: SoundKind, vol_scale: f32) {
    let cat = match kind {
        SoundKind::UiClick | SoundKind::LevelUp => 1.0,
        SoundKind::BlockBreak | SoundKind::BlockPlace | SoundKind::MiningHit => {
            game.sound_volumes[4]
        }
        SoundKind::MobHurt | SoundKind::MobDie => game.sound_volumes[6],
    };
    let v = (vol_scale * cat * game.sound_volumes[0]).clamp(0.0, 1.0);
    if v < 0.02 {
        return;
    }
    game.sound_queue.push((kind, v));
}

fn flush_sounds(game: &mut Game) {
    if game.sound_queue.is_empty() {
        return;
    }
    let queue: Vec<(SoundKind, f32)> = std::mem::take(&mut game.sound_queue);
    for (kind, vol) in queue {
        if std::env::var("MC_DEBUG_AUDIO").is_ok() {
            eprintln!("[sound] {kind:?} vol={vol:.2}");
        }
        let Some(path) = sound_file(kind) else { continue };
        let spawned = std::process::Command::new("pw-play")
            .arg(format!("--volume={vol:.2}"))
            .arg(&path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if spawned.is_err() {
            let _ = std::process::Command::new("aplay")
                .arg(&path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }
}

#[cfg(test)]
mod sound_tests {
    use super::*;

    #[test]
    fn synth_produces_audible_samples() {
        for kind in [
            SoundKind::UiClick,
            SoundKind::BlockBreak,
            SoundKind::BlockPlace,
            SoundKind::MiningHit,
            SoundKind::MobHurt,
            SoundKind::MobDie,
            SoundKind::LevelUp,
        ] {
            let s = synth_samples(kind);
            assert!(!s.is_empty(), "{kind:?} produced no samples");
            assert!(
                s.iter().any(|v| v.abs() > 0.1),
                "{kind:?} is silent"
            );
            let wav = wav_wrap(&s, 44100);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(wav.len(), 44 + s.len() * 2);
        }
    }
}

fn pixel_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name("pixel".into()))
}

/// Centered text with the classic black drop shadow.
fn text_shadow_center(painter: &egui::Painter, pos: egui::Pos2, text: &str, size: f32, color: egui::Color32) {
    let font = pixel_font(size);
    painter.text(pos + egui::vec2(2.0, 2.0), egui::Align2::CENTER_CENTER, text, font.clone(), egui::Color32::BLACK);
    painter.text(pos, egui::Align2::CENTER_CENTER, text, font, color);
}

/// Centered rotated text with drop shadow (title splash).
fn text_rotated_shadow_center(
    painter: &egui::Painter,
    centre: egui::Pos2,
    text: &str,
    size: f32,
    color: egui::Color32,
    angle_rad: f32,
) {
    let font = pixel_font(size);
    let angle = angle_rad;
    let rot = egui::emath::Rot2::from_angle(angle_rad);
    for (off, col) in [
        (egui::vec2(1.5, 1.5), egui::Color32::BLACK),
        (egui::vec2(0.0, 0.0), color),
    ] {
        let galley = painter.layout_no_wrap(text.to_string(), font.clone(), col);
        let half = egui::vec2(galley.size().x / 2.0, galley.size().y / 2.0);
        let rotated_half = rot * half;
        let pos = centre + off - rotated_half;
        painter.add(egui::Shape::Text(egui::epaint::TextShape {
            pos,
            galley,
            underline: egui::Stroke::NONE,
            fallback_color: col,
            override_text_color: Some(col),
            opacity_factor: 1.0,
            angle,
        }));
    }
}

/// Top-left anchored text with drop shadow (debug/chat lines).
fn text_shadow_tl(painter: &egui::Painter, pos: egui::Pos2, text: &str, size: f32, color: egui::Color32) {
    let font = pixel_font(size);
    painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::LEFT_TOP, text, font.clone(), egui::Color32::BLACK);
    painter.text(pos, egui::Align2::LEFT_TOP, text, font, color);
}

/// The stock Minecraft stone button: gray face, black border,
/// light top edge, dark bottom edge, white shadowed pixel text.
fn vanilla_button(ui: &mut egui::Ui, game: &mut Game, width: f32, text: &str, enabled: bool) -> bool {
    let height = 36.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    if std::env::var("MC_DEBUG_UI").is_ok() {
        eprintln!("[ui] button {text:?} rect={rect:?} clip={:?} visible={}", ui.clip_rect(), ui.is_rect_visible(rect));
    }
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let painter = ui.painter();
    let hovered = enabled && resp.hovered();
    let fill = if !enabled {
        egui::Color32::from_rgb(82, 82, 82)
    } else if hovered {
        egui::Color32::from_rgb(116, 134, 116)
    } else {
        egui::Color32::from_rgb(106, 106, 106)
    };
    painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(2.0, egui::Color32::BLACK),
        egui::StrokeKind::Inside,
    );
    // Inner bevel: light top/left, dark bottom/right.
    let inner = rect.shrink(2.0);
    painter.line_segment(
        [inner.left_top(), inner.right_top()],
        egui::Stroke::new(1.5, egui::Color32::from_rgb(170, 170, 170)),
    );
    painter.line_segment(
        [inner.left_bottom(), inner.right_bottom()],
        egui::Stroke::new(1.5, egui::Color32::from_rgb(48, 48, 48)),
    );
    let color = if enabled {
        egui::Color32::WHITE
    } else {
        egui::Color32::from_rgb(165, 165, 165)
    };
    text_shadow_center(&painter, rect.center(), text, 13.0, color);
    let clicked = enabled && resp.clicked();
    if clicked {
        play_sound(game, SoundKind::UiClick, 1.0);
    }
    clicked
}


/// Vanilla options slider: gray track, blocky knob, centered label.
fn vanilla_slider(ui: &mut egui::Ui, value: &mut f32, min: f32, max: f32, label: &str, width: f32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 24.0), egui::Sense::click_and_drag());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let mut changed = false;
    if resp.dragged() || resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let frac = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            let new_value = min + frac * (max - min);
            if (new_value - *value).abs() > f64::EPSILON as f32 {
                *value = new_value;
                changed = true;
            }
        }
    }
    let painter = ui.painter();
    let frac = ((*value - min) / (max - min)).clamp(0.0, 1.0);
    // Track.
    let track = egui::Rect::from_min_size(
        rect.left_top() + egui::vec2(2.0, (rect.height() - 8.0) / 2.0),
        egui::vec2(rect.width() - 4.0, 8.0),
    );
    painter.rect_filled(track, egui::CornerRadius::ZERO, egui::Color32::from_rgb(90, 90, 90));
    painter.rect_stroke(
        track,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui::Color32::BLACK),
        egui::StrokeKind::Inside,
    );
    // Knob.
    let knob_w = 16.0;
    let knob_x = rect.left() + 2.0 + frac * (rect.width() - 4.0 - knob_w);
    let knob = egui::Rect::from_min_size(
        egui::pos2(knob_x, rect.top() + 2.0),
        egui::vec2(knob_w, rect.height() - 4.0),
    );
    painter.rect_filled(knob, egui::CornerRadius::ZERO, egui::Color32::from_rgb(175, 175, 175));
    painter.rect_stroke(
        knob,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.5, egui::Color32::BLACK),
        egui::StrokeKind::Inside,
    );
    text_shadow_center(&painter, rect.center(), label, 11.0, egui::Color32::WHITE);
    changed
}

/// Small vanilla button (half-height row variants in menus).
fn vanilla_button_small(ui: &mut egui::Ui, game: &mut Game, width: f32, text: &str, enabled: bool) -> bool {
    let height = 30.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let painter = ui.painter();
    let hovered = enabled && resp.hovered();
    let fill = if !enabled {
        egui::Color32::from_rgb(82, 82, 82)
    } else if hovered {
        egui::Color32::from_rgb(116, 134, 116)
    } else {
        egui::Color32::from_rgb(106, 106, 106)
    };
    painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(2.0, egui::Color32::BLACK),
        egui::StrokeKind::Inside,
    );
    let color = if enabled {
        egui::Color32::WHITE
    } else {
        egui::Color32::from_rgb(165, 165, 165)
    };
    text_shadow_center(&painter, rect.center(), text, 10.0, color);
    let clicked = enabled && resp.clicked();
    if clicked {
        play_sound(game, SoundKind::UiClick, 1.0);
    }
    clicked
}

/// Small square stone icon button (title-screen icon row).
fn vanilla_icon_button(ui: &mut egui::Ui, game: &mut Game, rows: &[&str], palette: &[(char, egui::Color32)]) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let painter = ui.painter();
    let fill = if resp.hovered() {
        egui::Color32::from_rgb(116, 134, 116)
    } else {
        egui::Color32::from_rgb(106, 106, 106)
    };
    painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(2.0, egui::Color32::BLACK),
        egui::StrokeKind::Inside,
    );
    let row_w = rows.first().map(|r| r.chars().count()).unwrap_or(0) as f32;
    let px = 24.0 / row_w.max(1.0);
    let origin = rect.left_top()
        + egui::vec2(
            (rect.width() - row_w * px) / 2.0,
            (rect.height() - rows.len() as f32 * px) / 2.0,
        );
    draw_sprite(&painter, origin, px, rows, palette);
    let clicked = resp.clicked();
    if clicked {
        play_sound(game, SoundKind::UiClick, 1.0);
    }
    clicked
}

const ICON_FRIENDS: &[&str] = &[".XX.XX.", "XXXXXXX", "XXXXXXX", ".XXXXX.", "XX.X.XX", "XXXXXXX", "......."];
const ICON_GLOBE: &[&str] = &["..XXX..", ".X...X.", "X..X..X", "X.X.X.X", "X..X..X", ".X...X.", "..XXX.."];
const ICON_ACCESS: &[&str] = &["...X...", "...X...", "..XXX..", ".XXXXX.", "...X...", "..X.X..", ".X...X."];

fn loc_get(game: &Game, loc: u8) -> Option<ItemStack> {
    match loc {
        0..=35 => game.inventory.slots[loc as usize],
        50 => game.cursor_stack,
        60..=63 => game.armor[(loc - 60) as usize],
        40..=42 => {
            let f = game.furnace_open.as_ref()?;
            match loc {
                40 => f.input,
                41 => f.fuel,
                _ => f.output,
            }
        }
        _ => None,
    }
}

fn loc_set(game: &mut Game, loc: u8, stack: Option<ItemStack>) {
    match loc {
        0..=35 => game.inventory.slots[loc as usize] = stack,
        50 => game.cursor_stack = stack,
        60..=63 => game.armor[(loc - 60) as usize] = stack,
        40..=42 => {
            if let Some(f) = &mut game.furnace_open {
                match loc {
                    40 => f.input = stack,
                    41 => f.fuel = stack,
                    _ => f.output = stack,
                }
            }
        }
        _ => {}
    }
}

/// Predict a slot swap locally (same rules as the server), then
/// send it for authoritative validation. Locations match the
/// protocol: 0-35 inventory, 40 input, 41 fuel, 42 output,
/// 50 cursor, 60-63 armor.
fn client_swap(game: &mut Game, a: u8, b: u8) {
    if a == b {
        return;
    }
    if a == 42 || b == 42 {
        let incoming = if a == 42 { loc_get(game, b) } else { loc_get(game, a) };
        if incoming.is_some() {
            return;
        }
    }
    for (loc, other) in [(a, b), (b, a)] {
        if (60..=63).contains(&loc) {
            if let Some(s) = loc_get(game, other) {
                match minecraft_common::crafting::armor_slot(s.block_id) {
                    Some((slot, _)) if slot == (loc - 60) as usize => {}
                    _ => return,
                }
            }
        }
    }
    let mut va = loc_get(game, a);
    let mut vb = loc_get(game, b);
    minecraft_common::player::swap_stacks(&mut va, &mut vb);
    loc_set(game, a, va);
    loc_set(game, b, vb);
    if let Some(net) = &game.net {
        net.send(&ClientMessage::SwapSlots { a, b });
    }
    play_sound(game, SoundKind::UiClick, 0.7);
}

/// Item/block icon: textured tile from the atlas when available,
/// flat color fallback otherwise (items have no block texture).
fn draw_item_icon(painter: &egui::Painter, rect: egui::Rect, game: &Game, id: u16) {
    if id < 1000 {
        if let (Some(tex), Some(def)) = (&game.egui_atlas, block::def(id)) {
            if let Some(uv) = game.atlas_uvs.get(def.tile_side) {
                painter.image(
                    tex.id(),
                    rect,
                    egui::Rect::from_min_max(egui::pos2(uv[0], uv[1]), egui::pos2(uv[2], uv[3])),
                    egui::Color32::WHITE,
                );
                return;
            }
        }
    }
    let c = render::block_color(id);
    painter.rect_filled(
        rect,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgb(c[0], c[1], c[2]),
    );
}

/// Front-facing player preview drawn from the real skin pixels.
fn draw_skin_preview(painter: &egui::Painter, rect: egui::Rect, skin: &Skin) {
    painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::BLACK);
    let scale = (rect.width() / 16.0).min(rect.height() / 32.0);
    let origin = rect.left_top()
        + egui::vec2(
            (rect.width() - 16.0 * scale) / 2.0,
            (rect.height() - 32.0 * scale) / 2.0,
        );
    let parts: [(BodyPart, u32, u32); 6] = [
        (BodyPart::Head, 4, 0),
        (BodyPart::Torso, 4, 8),
        (BodyPart::RightArm, 0, 8),
        (BodyPart::LeftArm, 12, 8),
        (BodyPart::RightLeg, 4, 20),
        (BodyPart::LeftLeg, 8, 20),
    ];
    for (part, ox, oy) in parts {
        let (x, y, w, h) = Skin::face_rect(part, FaceKind::Front, skin.modern);
        for py in 0..h {
            for px in 0..w {
                let c = skin.pixel(x + px, y + py);
                if c[3] == 0 {
                    continue;
                }
                let r = egui::Rect::from_min_size(
                    origin + egui::vec2((ox + px) as f32 * scale, (oy + py) as f32 * scale),
                    egui::vec2(scale, scale),
                );
                painter.rect_filled(
                    r,
                    egui::CornerRadius::ZERO,
                    egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]),
                );
            }
        }
    }
}

/// Draw a tiny pixel sprite from string rows; '.' is transparent.
fn draw_sprite(
    painter: &egui::Painter,
    origin: egui::Pos2,
    px: f32,
    rows: &[&str],
    palette: &[(char, egui::Color32)],
) {
    for (y, row) in rows.iter().enumerate() {
        for (x, ch) in row.chars().enumerate() {
            if ch == '.' {
                continue;
            }
            if let Some((_, c)) = palette.iter().find(|(k, _)| *k == ch) {
                let r = egui::Rect::from_min_size(
                    origin + egui::vec2(x as f32 * px, y as f32 * px),
                    egui::vec2(px, px),
                );
                painter.rect_filled(r, egui::CornerRadius::ZERO, *c);
            }
        }
    }
}

const HEART_FULL: &[&str] = &[
    ".LL.RR.",
    "LRRRRRR",
    "LRRRRRD",
    ".RRRRD.",
    "..RRD..",
    "...D...",
];
const HEART_EMPTY: &[&str] = &[
    ".ee.ee.",
    "eeeeeee",
    "eeeeeee",
    ".eeeee.",
    "..eee..",
    "...e...",
];
const DRUMSTICK: &[&str] = &[
    "...RRR..",
    "..RRRRR.",
    ".RLRRWW.",
    ".RRWW...",
    "RRW.....",
    "RW......",
    "WW......",
    "W.......",
];
const DRUMSTICK_EMPTY: &[&str] = &[
    "...eee..",
    "..eeeee.",
    ".ee.bb..",
    ".ee.bb..",
    "ee.b....",
    "eb......",
    "bb......",
    "b.......",
];

fn heart_palette() -> Vec<(char, egui::Color32)> {
    vec![
        ('R', egui::Color32::from_rgb(216, 31, 31)),
        ('L', egui::Color32::from_rgb(255, 122, 112)),
        ('D', egui::Color32::from_rgb(143, 18, 18)),
        ('e', egui::Color32::from_rgb(58, 58, 58)),
    ]
}

fn drumstick_palette() -> Vec<(char, egui::Color32)> {
    vec![
        ('R', egui::Color32::from_rgb(168, 124, 63)),
        ('L', egui::Color32::from_rgb(196, 158, 96)),
        ('W', egui::Color32::from_rgb(232, 226, 214)),
        ('e', egui::Color32::from_rgb(58, 58, 58)),
        ('b', egui::Color32::from_rgb(96, 96, 96)),
    ]
}

/// Saved multiplayer servers (`servers.txt`: name|address per line).
fn load_servers() -> Vec<ServerEntry> {
    let text = std::fs::read_to_string("servers.txt").unwrap_or_default();
    let mut out = parse_servers(&text);
    if out.is_empty() {
        out.push(ServerEntry {
            name: "Local Server".to_string(),
            address: "127.0.0.1:25565".to_string(),
        });
    }
    out
}

fn parse_servers(text: &str) -> Vec<ServerEntry> {
    text.lines()
        .filter_map(|l| l.split_once('|'))
        .map(|(n, a)| ServerEntry {
            name: n.trim().to_string(),
            address: a.trim().to_string(),
        })
        .filter(|e| !e.address.is_empty())
        .collect()
}

fn save_servers(servers: &[ServerEntry]) {
    let mut text = String::new();
    for s in servers {
        text.push_str(&format!("{}|{}\n", s.name, s.address));
    }
    let _ = std::fs::write("servers.txt", text);
}

/// Format a world's folder mtime like vanilla: `12/22/25, 9:46 AM`.
fn format_mtime(path: &PathBuf) -> String {
    let Ok(meta) = std::fs::metadata(path) else { return String::new() };
    let Ok(modified) = meta.modified() else { return String::new() };
    let secs = modified
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let hour24 = rem / 3600;
    let minute = (rem % 3600) / 60;
    let (hour12, ampm) = match hour24 {
        0 => (12, "AM"),
        1..=11 => (hour24, "AM"),
        12 => (12, "PM"),
        h => (h - 12, "PM"),
    };
    format!("{m}/{d}/{:02}, {hour12}:{minute:02} {ampm}", year % 100)
}

/// Worlds found under ./worlds (directories containing world.dat,
/// plus any plain directory treated as an in-progress world).
fn scan_worlds() -> Vec<WorldEntry> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir("worlds") {
        let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        for dir in dirs {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "?".into());
            let (seed, version, gamemode, hardcore) = match World::load(&dir.join("world.dat")) {
                Ok(Some(w)) => (w.seed, w.version, w.gamemode, w.hardcore),
                _ => (0, TargetVersion::Modern264, GameMode::Survival, false),
            };
            out.push(WorldEntry {
                name,
                path: dir,
                seed,
                version,
                gamemode,
                hardcore,
            });
        }
    }
    out
}

fn sanitize_world_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    while s.contains("__") {
        s = s.replace("__", "_");
    }
    let s = s.trim_matches('_').to_string();
    if s.is_empty() { "world".to_string() } else { s }
}

fn unique_world_path(name: &str) -> PathBuf {
    let base = sanitize_world_name(name);
    let mut candidate = PathBuf::from("worlds").join(&base);
    let mut i = 2;
    while candidate.exists() {
        candidate = PathBuf::from("worlds").join(format!("{base}_{i}"));
        i += 1;
    }
    candidate
}

#[cfg(test)]
mod ui_helpers_tests {
    use super::*;

    #[test]
    fn servers_roundtrip() {
        let v = parse_servers("My Server|127.0.0.1:25565\nLAN|192.168.1.5:25565\nbadline\n");
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].name, "My Server");
        assert_eq!(v[1].address, "192.168.1.5:25565");
    }

    #[test]
    fn world_name_sanitized() {
        assert_eq!(sanitize_world_name("My Cool World!"), "My_Cool_World");
        assert_eq!(sanitize_world_name("  "), "world");
        assert_eq!(sanitize_world_name("a__b"), "a_b");
    }
}

// ------------------------------------------------------------------ //
// Menu screens (stock Minecraft Java layout & flow)

fn screen_heading(ctx: &egui::Context, text: &str) {
    // Darken the panorama behind non-title menus (vanilla obscures
    // the background on these screens).
    let bg = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("screen_dim"),
    ));
    bg.rect_filled(
        ctx.screen_rect(),
        egui::CornerRadius::ZERO,
        egui::Color32::from_black_alpha(120),
    );
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("screen_heading"),
    ));
    let c = ctx.screen_rect().center();
    text_shadow_center(&painter, egui::pos2(c.x, 74.0), text, 22.0, egui::Color32::WHITE);
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .font(pixel_font(12.0))
            .color(egui::Color32::WHITE),
    );
}

fn vanilla_field(ui: &mut egui::Ui, value: &mut String, width: f32, hint: &str) -> egui::Response {
    ui.visuals_mut().extreme_bg_color = egui::Color32::from_gray(40);
    ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(width)
            .hint_text(hint)
            .font(pixel_font(12.0)),
    )
}

fn ui_title(game: &mut Game, ctx: &egui::Context) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("title_logo"),
    ));
    let screen = ctx.screen_rect();
    let logo_y = screen.height() * 0.15;
    // Splash: yellow, gently bobbing, upper-right of the logo.
    let splash_phrases = [
        "100% Rust!",
        "Also in 1.8.9!",
        "Deep Freeze!",
        "No lag!",
        "Anti-cheat inside!",
        "Also LAN!",
        "Punch trees, get wood!",
        "Now with 32x Faithful!",
        "Runs everywhere!",
        "700% more Rust!",
    ];
    let t = ctx.input(|i| i.time);
    let splash = splash_phrases[((t / 3.5) as usize) % splash_phrases.len()];
    let bob = ((t * 5.0).sin() * 2.0) as f32;
    let splash_painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("title_splash"),
    ));
    text_rotated_shadow_center(
        &splash_painter,
        egui::pos2(screen.center().x + 255.0, logo_y + 52.0 + bob),
        splash,
        15.0,
        egui::Color32::YELLOW,
        -0.32,
    );
    {
        // Layered stone-effect logo: dark offsets, mid gray, white top.
        let logo_font = pixel_font(56.0);
        let c = egui::pos2(screen.center().x, logo_y);
        for (dx, dy, col) in [
            (5.0, 5.0, egui::Color32::from_rgb(35, 35, 35)),
            (4.0, 1.0, egui::Color32::from_rgb(77, 77, 77)),
            (1.0, 4.0, egui::Color32::from_rgb(102, 102, 102)),
            (2.0, 2.0, egui::Color32::from_rgb(143, 143, 143)),
        ] {
            painter.text(
                c + egui::vec2(dx, dy),
                egui::Align2::CENTER_CENTER,
                "MINECRAFT",
                logo_font.clone(),
                col,
            );
        }
        painter.text(
            c,
            egui::Align2::CENTER_CENTER,
            "MINECRAFT",
            logo_font.clone(),
            egui::Color32::from_rgb(214, 214, 214),
        );
        painter.text(
            c + egui::vec2(0.0, -1.5),
            egui::Align2::CENTER_CENTER,
            "MINECRAFT",
            logo_font,
            egui::Color32::from_rgb(245, 245, 245),
        );
    }
    text_shadow_center(
        &painter,
        egui::pos2(screen.center().x, logo_y + 40.0),
        "RUST EDITION",
        17.0,
        egui::Color32::from_gray(230),
    );

    egui::Area::new(egui::Id::new("title_buttons"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 56.0])
        .show(ctx, |ui| {
            ui.set_width(416.0);
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            if vanilla_button(ui, game, 400.0, "Singleplayer", true) {
                game.screen = UiScreen::Worlds;
                game.refresh_worlds = true;
            }
            if vanilla_button(ui, game, 400.0, "Multiplayer", true) {
                game.screen = UiScreen::Multiplayer;
            }
            if vanilla_button(ui, game, 400.0, "Minecraft Realms", true) {
                game.screen = UiScreen::Realms;
            }
            ui.horizontal(|ui| {
                // Center the 132px icon row in the 400px column manually:
                // horizontal_centered grows this Area without bound.
                ui.allocate_exact_size(egui::vec2(134.0, 40.0), egui::Sense::hover());
                let white = [( 'X', egui::Color32::WHITE)];
                if vanilla_icon_button(ui, game, ICON_FRIENDS, &white) {
                    game.screen = UiScreen::Friends;
                }
                if vanilla_icon_button(ui, game, ICON_GLOBE, &white) {
                    game.screen = UiScreen::Language;
                }
                if vanilla_icon_button(ui, game, ICON_ACCESS, &white) {
                    game.access_from_title = true;
                    game.screen = UiScreen::Accessibility;
                }
            });
            ui.horizontal(|ui| {
                if vanilla_button(ui, game, 197.0, "Options...", true) {
                    game.options_from_pause = false;
                    game.screen = UiScreen::Options;
                }
                if vanilla_button(ui, game, 197.0, "Quit Game", true) {
                    game.pending_quit = true;
                }
            });
        });

    egui::Area::new(egui::Id::new("title_corner_bl"))
        .anchor(egui::Align2::LEFT_BOTTOM, [10.0, -10.0])
        .show(ctx, |ui| {
            ui.label(
                egui::RichText::new(format!("Rust Edition {}", game.version.label()))
                    .font(pixel_font(10.0))
                    .color(egui::Color32::WHITE),
            );
        });
    egui::Area::new(egui::Id::new("title_corner_br"))
        .anchor(egui::Align2::RIGHT_BOTTOM, [-10.0, -10.0])
        .show(ctx, |ui| {
            ui.label(
                egui::RichText::new("Not affiliated with Mojang or Microsoft")
                    .font(pixel_font(10.0))
                    .color(egui::Color32::WHITE),
            );
            ui.label(
                egui::RichText::new("Textures: Faithful 32x (faithfulpack.net)")
                    .font(pixel_font(10.0))
                    .color(egui::Color32::from_gray(190)),
            );
        });
}

fn ui_worlds(game: &mut Game, ctx: &egui::Context) {
    if game.refresh_worlds {
        game.worlds = scan_worlds();
        if game.selected_world.map(|i| i >= game.worlds.len()).unwrap_or(false) {
            game.selected_world = None;
        }
        if game.selected_world.is_none() && !game.worlds.is_empty() {
            game.selected_world = Some(0);
        }
        game.refresh_worlds = false;
    }
    screen_heading(ctx, "Select World");
    let worlds = game.worlds.clone();
    let mut play_clicked = false;
    let mut create_clicked = false;
    let mut delete_clicked = false;
    let mut cancel_clicked = false;
    let mut edit_clicked = false;
    let mut recreate_clicked = false;
    let mut double_play: Option<PathBuf> = None;

    egui::Area::new(egui::Id::new("world_list"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -44.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(600.0);
                ui.set_max_height(330.0);
                vanilla_field(ui, &mut game.world_search, 580.0, "Search worlds...");
                egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                    ui.set_width(580.0);
                    if worlds.is_empty() {
                        ui.vertical_centered(|ui| {
                            ui.label(egui::RichText::new("No worlds yet").font(pixel_font(13.0)));
                            ui.label(
                                egui::RichText::new("Create a new world to get started.")
                                    .font(pixel_font(11.0))
                                    .color(egui::Color32::from_gray(180)),
                            );
                        });
                    }
                    let query = game.world_search.to_lowercase();
                    let filtered: Vec<(usize, WorldEntry)> = worlds
                        .iter()
                        .enumerate()
                        .filter(|(_, w)| query.is_empty() || w.name.to_lowercase().contains(&query))
                        .map(|(i, w)| (i, w.clone()))
                        .collect();
                    for (i, w) in filtered.iter() {
                        let i = *i;
                        let selected = game.selected_world == Some(i);
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(580.0, 44.0),
                            egui::Sense::click(),
                        );
                        let painter = ui.painter();
                        if selected {
                            painter.rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.5, egui::Color32::WHITE),
                                egui::StrokeKind::Inside,
                            );
                        }
                        painter.line_segment(
                            [rect.left_bottom(), rect.right_bottom()],
                            egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
                        );
                        // Miniature terrain thumbnail (sky / grass / dirt bands).
                        let thumb = egui::Rect::from_min_size(
                            rect.left_top() + egui::vec2(6.0, 4.0),
                            egui::vec2(36.0, 36.0),
                        );
                        painter.rect_filled(
                            egui::Rect::from_min_size(thumb.min, egui::vec2(36.0, 14.0)),
                            egui::CornerRadius::ZERO,
                            egui::Color32::from_rgb(120, 167, 255),
                        );
                        painter.rect_filled(
                            egui::Rect::from_min_size(thumb.min + egui::vec2(0.0, 14.0), egui::vec2(36.0, 8.0)),
                            egui::CornerRadius::ZERO,
                            egui::Color32::from_rgb(95, 168, 67),
                        );
                        painter.rect_filled(
                            egui::Rect::from_min_size(thumb.min + egui::vec2(0.0, 22.0), egui::vec2(36.0, 14.0)),
                            egui::CornerRadius::ZERO,
                            egui::Color32::from_rgb(121, 85, 54),
                        );
                        for dot in 0..10u32 {
                            let dx = ((w.seed as u32).wrapping_mul(31 + dot * 17) % 30) as f32 + 3.0;
                            let dy = ((w.seed as u32).wrapping_mul(13 + dot * 7) % 28) as f32 + 3.0;
                            painter.rect_filled(
                                egui::Rect::from_min_size(
                                    thumb.min + egui::vec2(dx, dy),
                                    egui::vec2(3.0, 3.0),
                                ),
                                egui::CornerRadius::ZERO,
                                egui::Color32::from_black_alpha(70),
                            );
                        }
                        painter.rect_stroke(
                            thumb,
                            egui::CornerRadius::ZERO,
                            egui::Stroke::new(1.0, egui::Color32::BLACK),
                            egui::StrokeKind::Inside,
                        );
                        let text_x = rect.left() + 50.0;
                        text_shadow_tl(
                            &painter,
                            egui::pos2(text_x, rect.top() + 2.0),
                            &w.name,
                            12.0,
                            egui::Color32::WHITE,
                        );
                        let date_line = format!("{} ({})", w.name, format_mtime(&w.path));
                        text_shadow_tl(
                            &painter,
                            egui::pos2(text_x, rect.top() + 17.0),
                            &date_line,
                            10.0,
                            egui::Color32::from_gray(175),
                        );
                        let (mode_text, mode_color) = if w.hardcore {
                            ("Hardcore Mode".to_string(), egui::Color32::from_rgb(255, 85, 85))
                        } else {
                            (format!("{} Mode", w.gamemode.label()), egui::Color32::from_gray(175))
                        };
                        let mode_font = pixel_font(10.0);
                        let mode_w = painter
                            .layout_no_wrap(mode_text.clone(), mode_font.clone(), mode_color)
                            .size()
                            .x;
                        text_shadow_tl(
                            &painter,
                            egui::pos2(text_x, rect.top() + 30.0),
                            &mode_text,
                            10.0,
                            mode_color,
                        );
                        text_shadow_tl(
                            &painter,
                            egui::pos2(text_x + mode_w, rect.top() + 30.0),
                            &format!(", Seed: {}, Version: {}", w.seed, w.version.label()),
                            10.0,
                            egui::Color32::from_gray(175),
                        );
                        if resp.clicked() {
                            game.selected_world = Some(i);
                            game.confirm_delete_world = false;
                        }
                        if resp.double_clicked() {
                            double_play = Some(w.path.clone());
                        }
                    }
                });
            });
        });

    egui::Area::new(egui::Id::new("world_buttons"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -84.0])
        .show(ctx, |ui| {
            ui.set_width(616.0);
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            ui.horizontal(|ui| {
                if vanilla_button_small(ui, game, 300.0, "Play Selected World", game.selected_world.is_some()) {
                    play_clicked = true;
                }
                if vanilla_button_small(ui, game, 300.0, "Create New World", true) {
                    create_clicked = true;
                }
            });
            ui.horizontal(|ui| {
                if vanilla_button_small(ui, game, 145.0, "Edit", game.selected_world.is_some()) { edit_clicked = true; }
                let delete_label = if game.confirm_delete_world { "Confirm?" } else { "Delete" };
                if vanilla_button_small(ui, game, 150.0, delete_label, game.selected_world.is_some()) {
                    delete_clicked = true;
                }
                if vanilla_button_small(ui, game, 145.0, "Re-Create", game.selected_world.is_some()) { recreate_clicked = true; }
                if vanilla_button_small(ui, game, 145.0, "Back", true) {
                    cancel_clicked = true;
                }
            });
        });

    if create_clicked {
        game.create_name = "New World".to_string();
        game.create_seed = String::new();
        game.screen = UiScreen::CreateWorld;
    }
    if cancel_clicked {
        game.screen = UiScreen::Title;
    }
    if edit_clicked {
        if let Some(entry) = game.selected_world.and_then(|i| game.worlds.get(i).cloned()) {
            game.edit_name = entry.name.clone();
            game.mode = entry.gamemode;
            game.edit_hardcore = entry.hardcore;
            game.screen = UiScreen::EditWorld;
        }
    }
    if recreate_clicked && game.selected_world.is_some() {
        game.screen = UiScreen::ReCreateWorld;
    }
    if delete_clicked {
        if game.confirm_delete_world {
            if let Some(i) = game.selected_world {
                if let Some(w) = game.worlds.get(i) {
                    let _ = std::fs::remove_dir_all(&w.path);
                }
            }
            game.confirm_delete_world = false;
            game.selected_world = None;
            game.refresh_worlds = true;
        } else {
            game.confirm_delete_world = true;
        }
    }
    let play_entry = if play_clicked {
        game.selected_world.and_then(|i| game.worlds.get(i).cloned())
    } else if let Some(path) = double_play {
        game.worlds.iter().find(|w| w.path == path).cloned()
    } else {
        None
    };
    if let Some(entry) = play_entry {
        game.version = entry.version;
        game.mode = entry.gamemode;
        game.hardcore = entry.hardcore;
        game.allow_cheats = true;
        game.pending_solo_world = Some(entry.path.clone());
        game.pending_solo = true;
    }
}

fn ui_create_world(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Create New World");
    let mut create_clicked = false;
    let mut cancel_clicked = false;

    egui::Area::new(egui::Id::new("create_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -30.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(540.0);
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 5.0);
                field_label(ui, "World Name");
                vanilla_field(ui, &mut game.create_name, 500.0, "New World");
                field_label(ui, "Seed for the World Generator");
                vanilla_field(ui, &mut game.create_seed, 500.0, "Leave blank for a random seed");
                field_label(ui, "Game Mode");
                ui.horizontal(|ui| {
                    for m in GameMode::ALL {
                        let label = match m {
                            GameMode::Survival => "Survival",
                            GameMode::Creative => "Creative",
                            GameMode::Adventure => "Adventure",
                            GameMode::Spectator => "Spectator",
                        };
                        let shown = if game.mode == m {
                            format!("> {label}")
                        } else {
                            label.to_string()
                        };
                        if vanilla_button_small(ui, game, 126.0, &shown, true) {
                            game.mode = m;
                            if m != GameMode::Survival {
                                game.hardcore = false;
                            }
                        }
                    }
                });
                ui.horizontal(|ui| {
                    let hc = if game.hardcore { "Hardcore: ON" } else { "Hardcore: OFF" };
                    if vanilla_button_small(ui, game, 200.0, hc, game.mode == GameMode::Survival) {
                        game.hardcore = !game.hardcore;
                    }
                    let ac = if game.allow_cheats { "Allow Cheats: ON" } else { "Allow Cheats: OFF" };
                    if vanilla_button_small(ui, game, 200.0, ac, true) {
                        game.allow_cheats = !game.allow_cheats;
                    }
                });
                field_label(ui, "Target Edition");
                ui.horizontal(|ui| {
                    for v in TargetVersion::ALL {
                        let shown = if game.version == v {
                            format!("> {}", v.label())
                        } else {
                            v.label().to_string()
                        };
                        if vanilla_button_small(ui, game, 200.0, &shown, true) {
                            game.version = v;
                        }
                    }
                });
            });
        });

    egui::Area::new(egui::Id::new("create_buttons"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if vanilla_button(ui, game, 260.0, "Create New World", true) {
                    create_clicked = true;
                }
                if vanilla_button(ui, game, 260.0, "Cancel", true) {
                    cancel_clicked = true;
                }
            });
        });

    if cancel_clicked {
        game.screen = UiScreen::Worlds;
        game.refresh_worlds = true;
    }
    if create_clicked {
        let seed: i64 = game.create_seed.trim().parse().unwrap_or_else(|_| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| (d.as_nanos() % 1_000_000_000) as i64)
                .unwrap_or(1337)
        });
        game.seed_text = seed.to_string();
        game.pending_solo_world = Some(unique_world_path(&game.create_name));
        game.pending_solo = true;
    }
}

fn ui_multiplayer(game: &mut Game, ctx: &egui::Context) {
    // Fold LAN scan results into the list.
    if !game.lan_results.is_empty() {
        let found: Vec<String> = std::mem::take(&mut game.lan_results);
        for addr in found {
            if !game.servers.iter().any(|s| s.address == addr) {
                game.servers.push(ServerEntry {
                    name: "LAN Server".to_string(),
                    address: addr,
                });
            }
        }
    }
    screen_heading(ctx, "Play Multiplayer");
    let servers = game.servers.clone();
    let mut join_clicked = false;
    let mut direct_clicked = false;
    let mut add_clicked = false;
    let mut scan_clicked = false;
    let mut delete_clicked = false;
    let mut cancel_clicked = false;
    let mut double_join: Option<String> = None;

    egui::Area::new(egui::Id::new("server_list"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -44.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(600.0);
                egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                    ui.set_width(580.0);
                    for (i, s) in servers.iter().enumerate() {
                        let selected = game.selected_server == Some(i);
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(580.0, 44.0),
                            egui::Sense::click(),
                        );
                        let painter = ui.painter();
                        if selected {
                            painter.rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.5, egui::Color32::WHITE),
                                egui::StrokeKind::Inside,
                            );
                        }
                        painter.line_segment(
                            [rect.left_bottom(), rect.right_bottom()],
                            egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
                        );
                        text_shadow_tl(
                            &painter,
                            rect.left_top() + egui::vec2(8.0, 4.0),
                            &s.name,
                            13.0,
                            egui::Color32::WHITE,
                        );
                        text_shadow_tl(
                            &painter,
                            rect.left_top() + egui::vec2(8.0, 24.0),
                            &s.address,
                            10.0,
                            egui::Color32::from_gray(175),
                        );
                        if resp.clicked() {
                            game.selected_server = Some(i);
                        }
                        if resp.double_clicked() {
                            double_join = Some(s.address.clone());
                        }
                    }
                });
            });
        });

    egui::Area::new(egui::Id::new("multi_buttons"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -100.0])
        .show(ctx, |ui| {
            ui.set_width(616.0);
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            ui.horizontal(|ui| {
                if vanilla_button_small(ui, game, 196.0, "Join Server", game.selected_server.is_some()) {
                    join_clicked = true;
                }
                if vanilla_button_small(ui, game, 196.0, "Direct Connection", true) {
                    direct_clicked = true;
                }
                if vanilla_button_small(ui, game, 196.0, "Add Server", true) {
                    add_clicked = true;
                }
            });
            ui.horizontal(|ui| {
                if vanilla_button_small(ui, game, 196.0, "Scan LAN", true) {
                    scan_clicked = true;
                }
                if vanilla_button_small(ui, game, 196.0, "Delete", game.selected_server.is_some()) {
                    delete_clicked = true;
                }
                if vanilla_button_small(ui, game, 196.0, "Cancel", true) {
                    cancel_clicked = true;
                }
            });
            if !game.status.is_empty() {
                ui.label(
                    egui::RichText::new(&game.status)
                        .font(pixel_font(11.0))
                        .color(egui::Color32::YELLOW),
                );
            }
        });

    if scan_clicked {
        game.pending_lan_scan = true;
    }
    if direct_clicked {
        game.direct_address = game.address.clone();
        game.screen = UiScreen::DirectConnect;
    }
    if add_clicked {
        game.add_name.clear();
        game.add_address.clear();
        game.screen = UiScreen::AddServer;
    }
    if cancel_clicked {
        game.screen = UiScreen::Title;
    }
    if delete_clicked {
        if let Some(i) = game.selected_server {
            if i < game.servers.len() {
                game.servers.remove(i);
                save_servers(&game.servers);
                game.selected_server = None;
            }
        }
    }
    let join_addr = if join_clicked {
        game.selected_server
            .and_then(|i| game.servers.get(i).map(|s| s.address.clone()))
    } else {
        double_join
    };
    if let Some(addr) = join_addr {
        game.address = addr;
        game.pending_connect = true;
    }
}

fn ui_direct_connect(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Direct Connection");
    let mut join_clicked = false;
    let mut cancel_clicked = false;
    egui::Area::new(egui::Id::new("direct_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(430.0);
                field_label(ui, "Server Address");
                vanilla_field(ui, &mut game.direct_address, 400.0, "127.0.0.1:25565");
            });
        });
    egui::Area::new(egui::Id::new("direct_buttons"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if vanilla_button(ui, game, 260.0, "Join Server", true) {
                    join_clicked = true;
                }
                if vanilla_button(ui, game, 260.0, "Cancel", true) {
                    cancel_clicked = true;
                }
            });
        });
    if cancel_clicked {
        game.screen = UiScreen::Multiplayer;
    }
    if join_clicked && !game.direct_address.trim().is_empty() {
        game.address = game.direct_address.trim().to_string();
        game.pending_connect = true;
    }
}

fn ui_add_server(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Add Server");
    let mut save_clicked = false;
    let mut cancel_clicked = false;
    egui::Area::new(egui::Id::new("add_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(430.0);
                field_label(ui, "Server Name");
                vanilla_field(ui, &mut game.add_name, 400.0, "My Server");
                field_label(ui, "Server Address");
                vanilla_field(ui, &mut game.add_address, 400.0, "127.0.0.1:25565");
            });
        });
    egui::Area::new(egui::Id::new("add_buttons"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if vanilla_button(ui, game, 260.0, "Save", true) {
                    save_clicked = true;
                }
                if vanilla_button(ui, game, 260.0, "Cancel", true) {
                    cancel_clicked = true;
                }
            });
        });
    if cancel_clicked {
        game.screen = UiScreen::Multiplayer;
    }
    if save_clicked && !game.add_address.trim().is_empty() {
        let name = if game.add_name.trim().is_empty() {
            "Minecraft Server".to_string()
        } else {
            game.add_name.trim().to_string()
        };
        game.servers.push(ServerEntry {
            name,
            address: game.add_address.trim().to_string(),
        });
        save_servers(&game.servers);
        game.selected_server = Some(game.servers.len() - 1);
        game.screen = UiScreen::Multiplayer;
    }
}

fn ui_options(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Options");
    let mut done_clicked = false;
    egui::Area::new(egui::Id::new("options_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -24.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(540.0);
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                ui.horizontal(|ui| {
                    let mut fov = game.fov_deg;
                    let fov_label = format!("FOV: {fov:.0}");
                    if vanilla_slider(ui, &mut fov, 60.0, 110.0, &fov_label, 300.0) {
                        game.fov_deg = fov;
                    }
                    vanilla_button_small(ui, game, 252.0, "Online...", false);
                });
                ui.horizontal(|ui| {
                    if vanilla_button_small(ui, game, 252.0, "Skin Customization...", true) {
                        game.screen = UiScreen::SkinCustomization;
                    }
                    if vanilla_button_small(ui, game, 252.0, "Music & Sounds...", true) {
                        game.screen = UiScreen::Sounds;
                    }
                });
                ui.horizontal(|ui| {
                    if vanilla_button_small(ui, game, 252.0, "Video Settings...", true) {
                        game.screen = UiScreen::Video;
                    }
                    if vanilla_button_small(ui, game, 252.0, "Controls...", true) {
                        game.screen = UiScreen::Controls;
                    }
                });
                ui.horizontal(|ui| {
                    if vanilla_button_small(ui, game, 252.0, "Language...", true) {
                        game.screen = UiScreen::Language;
                    }
                    if vanilla_button_small(ui, game, 252.0, "Chat Settings...", true) {
                        game.screen = UiScreen::ChatSettings;
                    }
                });
                ui.horizontal(|ui| {
                    if vanilla_button_small(ui, game, 252.0, "Resource Packs...", true) {
                        game.screen = UiScreen::ResourcePacks;
                    }
                    if vanilla_button_small(ui, game, 252.0, "Accessibility Settings...", true) {
                        game.access_from_title = false;
                        game.screen = UiScreen::Accessibility;
                    }
                });
                ui.horizontal(|ui| {
                    if vanilla_button_small(ui, game, 252.0, "Telemetry Data...", true) {
                        game.screen = UiScreen::Telemetry;
                    }
                    if vanilla_button_small(ui, game, 252.0, "Credits & Attribution...", true) {
                        game.screen = UiScreen::Credits;
                    }
                });
            });
        });
    egui::Area::new(egui::Id::new("options_done"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .show(ctx, |ui| {
            if vanilla_button(ui, game, 260.0, "Done", true) {
                done_clicked = true;
            }
        });
    if done_clicked {
        if game.options_from_pause {
            game.options_from_pause = false;
            game.screen = UiScreen::Game;
        } else {
            game.screen = UiScreen::Title;
        }
    }
}


fn settings_back_button(game: &mut Game, ctx: &egui::Context) -> bool {
    let mut clicked = false;
    egui::Area::new(egui::Id::new("settings_done"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .show(ctx, |ui| {
            if vanilla_button(ui, game, 260.0, "Done", true) {
                clicked = true;
            }
        });
    let _ = game;
    clicked
}

fn ui_realms(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Minecraft Realms");
    let mut ok_clicked = false;
    egui::Area::new(egui::Id::new("realms_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new("Realms are not available in this build.").font(pixel_font(14.0)).color(egui::Color32::WHITE));
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new("Realms are private servers hosted by Mojang.\nUse Multiplayer (LAN or internet) instead.")
                            .font(pixel_font(11.0))
                            .color(egui::Color32::from_gray(190)),
                    );
                });
            });
        });
    egui::Area::new(egui::Id::new("realms_ok"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .show(ctx, |ui| {
            if vanilla_button(ui, game, 260.0, "OK", true) {
                ok_clicked = true;
            }
        });
    if ok_clicked {
        game.screen = UiScreen::Title;
    }
}

fn ui_video(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Video Settings");
    egui::Area::new(egui::Id::new("video_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -24.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                let mut rd = game.render_distance as f32;
                let rd_label = format!("Render Distance: {} chunks", rd.round() as i32);
                if vanilla_slider(ui, &mut rd, 2.0, 10.0, &rd_label, 460.0) {
                    game.render_distance = rd.round() as i32;
                }
                ui.horizontal(|ui| {
                    let g = if game.graphics_fancy { "Graphics: Fancy" } else { "Graphics: Fast" };
                    if vanilla_button_small(ui, game, 252.0, g, true) {
                        game.graphics_fancy = !game.graphics_fancy;
                        // Dirty all chunk meshes so AO/fog changes apply now.
                        for k in game.cur_world().map(|w| w.chunks.keys().copied().collect::<Vec<_>>()).unwrap_or_default() {
                            game.dirty_chunks.insert(k);
                        }
                    }
                    let s = if game.smooth_lighting { "Smooth Lighting: ON" } else { "Smooth Lighting: OFF" };
                    if vanilla_button_small(ui, game, 252.0, s, true) {
                        game.smooth_lighting = !game.smooth_lighting;
                        for k in game.cur_world().map(|w| w.chunks.keys().copied().collect::<Vec<_>>()).unwrap_or_default() {
                            game.dirty_chunks.insert(k);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    let c = if game.clouds_on { "Clouds: ON" } else { "Clouds: OFF" };
                    if vanilla_button_small(ui, game, 252.0, c, true) {
                        game.clouds_on = !game.clouds_on;
                    }
                    let p = ["Particles: All", "Particles: Decreased", "Particles: Minimal"][game.particles as usize % 3];
                    if vanilla_button_small(ui, game, 252.0, p, true) {
                        game.particles = (game.particles + 1) % 3;
                    }
                });
                ui.horizontal(|ui| {
                    let gs = ["GUI Scale: Auto", "GUI Scale: 1", "GUI Scale: 2", "GUI Scale: 3"][game.gui_scale as usize % 4];
                    if vanilla_button_small(ui, game, 252.0, gs, true) {
                        game.gui_scale = (game.gui_scale + 1) % 4;
                        let zoom = match game.gui_scale {
                            0 => 1.0,
                            1 => 0.8,
                            2 => 1.05,
                            _ => 1.3,
                        };
                        ctx.set_zoom_factor(zoom);
                    }
                    let fps_list = [10usize, 30, 60, 120, 180, 260];
                    let cur = fps_list[game.max_fps_idx.min(5)];
                    let fps_label = if cur >= 260 {
                        "Max Framerate: Unlimited".to_string()
                    } else {
                        format!("Max Framerate: {cur}")
                    };
                    if vanilla_button_small(ui, game, 252.0, &fps_label, true) {
                        game.max_fps_idx = (game.max_fps_idx + 1) % fps_list.len();
                    }
                });
                let fs = if game.fullscreen { "Fullscreen: ON" } else { "Fullscreen: OFF" };
                if vanilla_button_small(ui, game, 252.0, fs, true) {
                    game.fullscreen = !game.fullscreen;
                    game.pending_fullscreen = true;
                }
            });
        });
    if settings_back_button(game, ctx) {
        game.screen = UiScreen::Options;
    }
}

fn ui_sounds(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Music & Sound Options");
    egui::Area::new(egui::Id::new("sounds_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -24.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 5.0);
                let categories = [
                    "Master Volume",
                    "Music",
                    "Records",
                    "Weather",
                    "Blocks",
                    "Hostile Creatures",
                    "Neutral Creatures",
                    "Players",
                    "Ambient",
                    "Voice",
                ];
                egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                    for (i, cat) in categories.iter().enumerate() {
                        let v = game.sound_volumes[i];
                        let label = format!("{cat}: {:.0}%", v * 100.0);
                        vanilla_slider(ui, &mut game.sound_volumes[i], 0.0, 1.0, &label, 460.0);
                    }
                });
            });
        });
    if settings_back_button(game, ctx) {
        game.screen = UiScreen::Options;
    }
}

fn ui_language(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Language");
    let mut notice = game.lang_notice;
    egui::Area::new(egui::Id::new("language_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -24.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    ui.set_width(500.0);
                    let languages = [
                        "English (US)",
                        "English (UK)",
                        "Deutsch",
                        "Español",
                        "Français",
                        "Italiano",
                        "Português",
                        "Nederlands",
                        "Polski",
                    ];
                    for (i, lang) in languages.iter().enumerate() {
                        let selected = i == 0;
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(500.0, 28.0),
                            egui::Sense::click(),
                        );
                        let painter = ui.painter();
                        if selected {
                            painter.rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.5, egui::Color32::WHITE),
                                egui::StrokeKind::Inside,
                            );
                        }
                        let shown = if selected {
                            format!("> {lang}")
                        } else {
                            lang.to_string()
                        };
                        text_shadow_tl(
                            &painter,
                            rect.left_top() + egui::vec2(8.0, 6.0),
                            &shown,
                            12.0,
                            egui::Color32::WHITE,
                        );
                        if resp.clicked() && i != 0 {
                            notice = true;
                        }
                    }
                });
                if notice {
                    ui.label(
                        egui::RichText::new("Only English is available in this build.")
                            .font(pixel_font(11.0))
                            .color(egui::Color32::YELLOW),
                    );
                }
            });
        });
    game.lang_notice = notice;
    if settings_back_button(game, ctx) {
        game.screen = UiScreen::Options;
    }
}

fn key_name(code: KeyCode) -> String {
    match code {
        KeyCode::Space => "Space".to_string(),
        KeyCode::ShiftLeft => "L Shift".to_string(),
        KeyCode::ShiftRight => "R Shift".to_string(),
        KeyCode::ControlLeft => "L Ctrl".to_string(),
        KeyCode::ControlRight => "R Ctrl".to_string(),
        KeyCode::AltLeft | KeyCode::AltRight => "Alt".to_string(),
        KeyCode::Escape => "Esc".to_string(),
        KeyCode::Enter => "Enter".to_string(),
        _ => {
            let s = format!("{code:?}");
            s.strip_prefix("Key")
                .or_else(|| s.strip_prefix("Digit"))
                .unwrap_or(&s)
                .to_string()
        }
    }
}

fn ui_controls(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Controls");
    let rows: Vec<(u8, &str, KeyCode)> = vec![
        (0, "Forward", game.key_forward),
        (1, "Back", game.key_back),
        (2, "Left", game.key_left),
        (3, "Right", game.key_right),
        (4, "Jump", game.key_jump),
        (5, "Sneak", game.key_sneak),
        (6, "Sprint", game.key_sprint),
        (7, "Inventory", game.key_inventory),
        (8, "Chat", game.key_chat),
        (9, "Debug Overlay", game.key_debug),
    ];
    let mut capture: Option<u8> = game.capturing_key;
    egui::Area::new(egui::Id::new("controls_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -24.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                let mut pct = (game.sensitivity / 0.00004) as f32;
                let pct_label = format!("Mouse Sensitivity: {pct:.0}%");
                if vanilla_slider(ui, &mut pct, 20.0, 250.0, &pct_label, 460.0) {
                    game.sensitivity = pct * 0.00004;
                }
                egui::ScrollArea::vertical().max_height(290.0).show(ui, |ui| {
                    ui.set_width(500.0);
                    for (id, label, code) in &rows {
                        ui.horizontal(|ui| {
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(300.0, 30.0),
                                egui::Sense::hover(),
                            );
                            let painter = ui.painter();
                            text_shadow_tl(
                                &painter,
                                rect.left_top() + egui::vec2(4.0, 7.0),
                                label,
                                12.0,
                                egui::Color32::WHITE,
                            );
                            let btn_text = if capture == Some(*id) {
                                "...".to_string()
                            } else {
                                key_name(*code)
                            };
                            if vanilla_button_small(ui, game, 180.0, &btn_text, true) {
                                capture = Some(*id);
                            }
                        });
                    }
                });
                if capture.is_some() {
                    ui.label(
                        egui::RichText::new("Press a key to bind (Esc cancels).")
                            .font(pixel_font(11.0))
                            .color(egui::Color32::YELLOW),
                    );
                }
            });
        });
    game.capturing_key = capture;
    if settings_back_button(game, ctx) {
        game.capturing_key = None;
        game.screen = UiScreen::Options;
    }
}

fn ui_credits(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Credits");
    egui::Area::new(egui::Id::new("credits_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -24.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(560.0);
                egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                    ui.set_width(540.0);
                    let lines = [
                        "Minecraft Rust Edition",
                        "",
                        "A clean-room Rust reimplementation of",
                        "Minecraft Java Edition, in English,",
                        "with vanilla UI/UX.",
                        "",
                        "Lead Developer",
                        "Andy Methion",
                        "",
                        "Original Game",
                        "Minecraft by Mojang AB",
                        "",
                        "Default Textures",
                        "Faithful 32x by the Faithful Resource Pack team",
                        "https://faithfulpack.net (Faithful License v4)",
                        "",
                        "Pixel Font",
                        "Press Start 2P by CodeMan38 (SIL OFL 1.1)",
                        "",
                        "Libraries",
                        "wgpu, winit, egui, glam, serde_json, zip, image",
                        "",
                        "Not affiliated with Mojang or Microsoft.",
                        "Minecraft is a trademark of Mojang AB.",
                    ];
                    for line in lines {
                        ui.label(
                            egui::RichText::new(line)
                                .font(pixel_font(12.0))
                                .color(egui::Color32::WHITE),
                        );
                    }
                });
            });
        });
    if settings_back_button(game, ctx) {
        game.screen = UiScreen::Options;
    }
}

fn ui_advancements(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Advancements");
    let has_log = game.inventory.slots.iter().flatten().any(|s| s.block_id == block::LOG);
    let has_diamond = game.inventory.slots.iter().flatten().any(|s| s.block_id == block::DIAMOND_ORE);
    let has_ice = game.inventory.slots.iter().flatten().any(|s| s.block_id == block::BRITTLE_ICE || s.block_id == block::CALCITE);
    let entries: Vec<(&str, &str, bool)> = vec![
        ("Getting Wood", "Punch a tree", game.stat_broken > 0 || has_log),
        ("Benchmarking", "Place a block", game.stat_placed > 0),
        ("Taking Inventory", "Open your inventory", game.stat_opened_inventory),
        ("Diamonds!", "Obtain diamonds", has_diamond),
        ("Deep Freeze", "Find ice-cave blocks (26.4)", has_ice),
    ];
    egui::Area::new(egui::Id::new("advancements_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -24.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(560.0);
                for (name, desc, done) in &entries {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(32.0, 32.0), egui::Sense::hover());
                        let painter = ui.painter();
                        let fill = if *done {
                            egui::Color32::from_rgb(160, 120, 30)
                        } else {
                            egui::Color32::from_rgb(90, 90, 90)
                        };
                        painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
                        painter.rect_stroke(
                            rect,
                            egui::CornerRadius::ZERO,
                            egui::Stroke::new(1.5, egui::Color32::BLACK),
                            egui::StrokeKind::Inside,
                        );
                        text_shadow_center(
                            &painter,
                            rect.center(),
                            &name[..1],
                            14.0,
                            egui::Color32::WHITE,
                        );
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(*name).font(pixel_font(12.0)).color(egui::Color32::WHITE));
                            ui.label(
                                egui::RichText::new(*desc)
                                    .font(pixel_font(11.0))
                                    .color(egui::Color32::from_gray(180)),
                            );
                        });
                    });
                }
            });
        });
    if settings_back_button(game, ctx) {
        game.screen = UiScreen::Game;
    }
}

fn ui_statistics(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Statistics");
    let secs = game.stat_play_time as u64;
    let play = if secs >= 3600 {
        format!("{}h {}m {}s", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else if secs >= 60 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    };
    let rows: Vec<(String, String)> = vec![
        ("Play Time".into(), play),
        ("Distance Walked".into(), format!("{:.0} m", game.stat_distance)),
        ("Blocks Broken".into(), game.stat_broken.to_string()),
        ("Blocks Placed".into(), game.stat_placed.to_string()),
        ("Deaths".into(), game.stat_deaths.to_string()),
        ("Players Online".into(), (game.remote.len() + 1).to_string()),
    ];
    egui::Area::new(egui::Id::new("statistics_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -24.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                for (label, value) in &rows {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(270.0, 24.0), egui::Sense::hover());
                        let painter = ui.painter();
                        text_shadow_tl(&painter, rect.left_top() + egui::vec2(4.0, 4.0), label, 12.0, egui::Color32::WHITE);
                        ui.label(egui::RichText::new(value).font(pixel_font(12.0)).color(egui::Color32::YELLOW));
                    });
                }
            });
        });
    if settings_back_button(game, ctx) {
        game.screen = UiScreen::Game;
    }
}

// ------------------------------------------------------------------ //
// More vanilla option screens: Skin Customization, Chat Settings,
// Resource Packs, Accessibility, Telemetry, Friends.

fn ui_skin_customization(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Skin Customization");
    egui::Area::new(egui::Id::new("skin_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 5.0);
                field_label(ui, "Skin File (PNG)");
                vanilla_field(ui, &mut game.skin_text, 470.0, "Leave empty for the default skin");
                ui.label(
                    egui::RichText::new("Classic 64x32 and modern 64x64 skins both work.")
                        .font(pixel_font(11.0))
                        .color(egui::Color32::from_gray(175)),
                );
                field_label(ui, "Username");
                vanilla_field(ui, &mut game.username, 470.0, "Player");
                ui.label(
                    egui::RichText::new("Your skin is sent to the server and shown to other players.\nIn offline mode it is cosmetic only.")
                        .font(pixel_font(11.0))
                        .color(egui::Color32::from_gray(160)),
                );
            });
        });
    if settings_back_button(game, ctx) {
        game.screen = UiScreen::Options;
    }
}

fn ui_chat_settings(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Chat Settings");
    egui::Area::new(egui::Id::new("chat_settings_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                let label = ["Chat: Shown", "Chat: Commands Only", "Chat: Hidden"][game.chat_visibility as usize % 3];
                if vanilla_button_small(ui, game, 320.0, label, true) {
                    game.chat_visibility = (game.chat_visibility + 1) % 3;
                }
                ui.label(
                    egui::RichText::new("\"Commands Only\" shows only server messages, \"Hidden\" hides chat entirely.")
                        .font(pixel_font(11.0))
                        .color(egui::Color32::from_gray(175)),
                );
            });
        });
    if settings_back_button(game, ctx) {
        game.screen = UiScreen::Options;
    }
}

fn ui_resource_packs(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Resource Packs");
    let mut chosen: Option<String> = None;
    egui::Area::new(egui::Id::new("packs_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -24.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(560.0);
                egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                    ui.set_width(540.0);
                    // Built-in default entry.
                    let builtin = "Faithful 32x (built-in)";
                    let selected = game.selected_pack_name.is_none();
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(540.0, 36.0), egui::Sense::click());
                    let painter = ui.painter();
                    if selected {
                        painter.rect_stroke(rect, egui::CornerRadius::ZERO, egui::Stroke::new(1.5, egui::Color32::WHITE), egui::StrokeKind::Inside);
                    }
                    text_shadow_tl(&painter, rect.left_top() + egui::vec2(8.0, 10.0), &format!("{}  {}", builtin, if selected { "<- selected" } else { "" }), 12.0, egui::Color32::WHITE);
                    if resp.clicked() {
                        chosen = Some(String::new());
                    }
                    for dir in [PathBuf::from("resourcepacks")] {
                        for cand in discover_packs(&dir) {
                            if cand.file_name().map(|n| n == "default-faithful32").unwrap_or(false) {
                                continue;
                            }
                            let name = cand.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "?".into());
                            let is_sel = game.selected_pack_name.as_deref() == Some(name.as_str());
                            let (rect, resp) = ui.allocate_exact_size(egui::vec2(540.0, 36.0), egui::Sense::click());
                            let painter = ui.painter();
                            if is_sel {
                                painter.rect_stroke(rect, egui::CornerRadius::ZERO, egui::Stroke::new(1.5, egui::Color32::WHITE), egui::StrokeKind::Inside);
                            }
                            painter.line_segment([rect.left_bottom(), rect.right_bottom()], egui::Stroke::new(1.0, egui::Color32::from_gray(90)));
                            text_shadow_tl(&painter, rect.left_top() + egui::vec2(8.0, 10.0), &format!("{}  {}", name, if is_sel { "<- selected" } else { "" }), 12.0, egui::Color32::WHITE);
                            if resp.clicked() {
                                chosen = Some(name.clone());
                            }
                        }
                    }
                });
                ui.label(
                    egui::RichText::new("Selection applies on restart. Drop packs into ./resourcepacks/.")
                        .font(pixel_font(11.0))
                        .color(egui::Color32::from_gray(175)),
                );
            });
        });
    if let Some(name) = chosen {
        if name.is_empty() {
            game.selected_pack_name = None;
            let _ = std::fs::remove_file("selected_pack.txt");
        } else {
            game.selected_pack_name = Some(name.clone());
            let _ = std::fs::write("selected_pack.txt", &name);
        }
    }
    if settings_back_button(game, ctx) {
        game.screen = UiScreen::Options;
    }
}

fn ui_accessibility(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Accessibility Settings");
    let mut done_clicked = false;
    egui::Area::new(egui::Id::new("accessibility_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                let n = if game.narrator_on { "Narrator: ON" } else { "Narrator: OFF" };
                if vanilla_button_small(ui, game, 320.0, n, true) {
                    game.narrator_on = !game.narrator_on;
                }
                let f = if game.fov_effects { "FOV Effects: ON" } else { "FOV Effects: OFF" };
                if vanilla_button_small(ui, game, 320.0, f, true) {
                    game.fov_effects = !game.fov_effects;
                }
                let s = if game.screen_shake { "Screen Shake: ON" } else { "Screen Shake: OFF" };
                if vanilla_button_small(ui, game, 320.0, s, true) {
                    game.screen_shake = !game.screen_shake;
                }
                ui.label(
                    egui::RichText::new("Narrator is not available in this build.")
                        .font(pixel_font(11.0))
                        .color(egui::Color32::from_gray(175)),
                );
            });
        });
    egui::Area::new(egui::Id::new("accessibility_done"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .show(ctx, |ui| {
            if vanilla_button(ui, game, 260.0, "Done", true) {
                done_clicked = true;
            }
        });
    if done_clicked {
        if game.access_from_title {
            game.access_from_title = false;
            game.screen = UiScreen::Title;
        } else {
            game.screen = UiScreen::Options;
        }
    }
}

fn ui_telemetry(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Telemetry Data");
    egui::Area::new(egui::Id::new("telemetry_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new("No telemetry is collected.").font(pixel_font(13.0)).color(egui::Color32::WHITE));
                    ui.label(
                        egui::RichText::new("This build sends no data anywhere.")
                            .font(pixel_font(11.0))
                            .color(egui::Color32::from_gray(180)),
                    );
                });
            });
        });
    if settings_back_button(game, ctx) {
        game.screen = UiScreen::Options;
    }
}

fn ui_friends(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Friends");
    let mut done_clicked = false;
    egui::Area::new(egui::Id::new("friends_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(520.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new("Friends are not available in offline mode.").font(pixel_font(13.0)).color(egui::Color32::WHITE));
                    ui.label(
                        egui::RichText::new("Your friends list needs a Microsoft account sign-in.")
                            .font(pixel_font(11.0))
                            .color(egui::Color32::from_gray(180)),
                    );
                });
            });
        });
    egui::Area::new(egui::Id::new("friends_done"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .show(ctx, |ui| {
            if vanilla_button(ui, game, 260.0, "Done", true) {
                done_clicked = true;
            }
        });
    if done_clicked {
        game.screen = UiScreen::Title;
    }
}

// ------------------------------------------------------------------ //
// Edit World / Re-Create World (vanilla Select World sub-screens).

fn ui_edit_world(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Edit World");
    let mut done_clicked = false;
    let mut cancel_clicked = false;
    egui::Area::new(egui::Id::new("edit_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -24.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(540.0);
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 5.0);
                field_label(ui, "World Name");
                vanilla_field(ui, &mut game.edit_name, 500.0, "New World");
                field_label(ui, "Game Mode");
                ui.horizontal(|ui| {
                    for m in GameMode::ALL {
                        let label = match m {
                            GameMode::Survival => "Survival",
                            GameMode::Creative => "Creative",
                            GameMode::Adventure => "Adventure",
                            GameMode::Spectator => "Spectator",
                        };
                        let shown = if game.mode == m {
                            format!("> {label}")
                        } else {
                            label.to_string()
                        };
                        if vanilla_button_small(ui, game, 126.0, &shown, true) {
                            game.mode = m;
                            if m != GameMode::Survival {
                                game.edit_hardcore = false;
                            }
                        }
                    }
                });
                let hc = if game.edit_hardcore { "Hardcore: ON" } else { "Hardcore: OFF" };
                if vanilla_button_small(ui, game, 200.0, hc, game.mode == GameMode::Survival) {
                    game.edit_hardcore = !game.edit_hardcore;
                }
            });
        });
    egui::Area::new(egui::Id::new("edit_buttons"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if vanilla_button(ui, game, 260.0, "Done", true) {
                    done_clicked = true;
                }
                if vanilla_button(ui, game, 260.0, "Cancel", true) {
                    cancel_clicked = true;
                }
            });
        });
    if cancel_clicked {
        game.screen = UiScreen::Worlds;
    }
    if done_clicked {
        if let Some(entry) = game.selected_world.and_then(|i| game.worlds.get(i).cloned()) {
            let mut path = entry.path.clone();
            // Persist gamemode/hardcore in the world file (v2 header).
            if let Ok(Some(mut w)) = World::load(&path.join("world.dat")) {
                w.gamemode = game.mode;
                w.hardcore = game.edit_hardcore;
                let _ = w.save(&path.join("world.dat"));
            } else {
                let mut w = World::new(entry.seed, entry.version);
                w.gamemode = game.mode;
                w.hardcore = game.edit_hardcore;
                let _ = w.save(&path.join("world.dat"));
            }
            // Rename the folder when the name (slug) changed.
            let slug = sanitize_world_name(&game.edit_name);
            let current = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if slug != current {
                let new_path = PathBuf::from("worlds").join(&slug);
                if !new_path.exists() {
                    let _ = std::fs::rename(&path, &new_path);
                    path = new_path;
                }
            }
            let _ = path;
            game.refresh_worlds = true;
            game.selected_world = None;
        }
        game.screen = UiScreen::Worlds;
    }
}

fn ui_recreate_world(game: &mut Game, ctx: &egui::Context) {
    screen_heading(ctx, "Re-Create World");
    let entry = game.selected_world.and_then(|i| game.worlds.get(i).cloned());
    let mut delete_clicked = false;
    let mut cancel_clicked = false;
    egui::Area::new(egui::Id::new("recreate_panel"))
        .anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                ui.set_width(540.0);
                ui.vertical_centered(|ui| {
                    if let Some(e) = &entry {
                        ui.label(
                            egui::RichText::new(format!("Do you want to delete and re-create '{}'?", e.name))
                                .font(pixel_font(13.0))
                                .color(egui::Color32::WHITE),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "The world will be regenerated from seed {}.\nAll builds in it will be lost.",
                                e.seed
                            ))
                            .font(pixel_font(11.0))
                            .color(egui::Color32::from_gray(180)),
                        );
                    } else {
                        ui.label(egui::RichText::new("No world selected.").font(pixel_font(12.0)).color(egui::Color32::WHITE));
                    }
                });
            });
        });
    egui::Area::new(egui::Id::new("recreate_buttons"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -64.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if vanilla_button(ui, game, 260.0, "Delete", entry.is_some()) {
                    delete_clicked = true;
                }
                if vanilla_button(ui, game, 260.0, "Cancel", true) {
                    cancel_clicked = true;
                }
            });
        });
    if cancel_clicked {
        game.screen = UiScreen::Worlds;
    }
    if delete_clicked {
        if let Some(e) = entry {
            let mut w = World::new(e.seed, e.version);
            w.gamemode = e.gamemode;
            w.hardcore = e.hardcore;
            let _ = w.save(&e.path.join("world.dat"));
            let _ = std::fs::remove_file(e.path.join("furnaces.dat"));
            game.refresh_worlds = true;
            game.selected_world = None;
        }
        game.screen = UiScreen::Worlds;
    }
}

fn ui(game: &mut Game, ctx: &egui::Context) {
    if !game.connected {
        if game.connecting {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Background,
                egui::Id::new("connecting"),
            ));
            let c = ctx.screen_rect().center();
            text_shadow_center(&painter, c - egui::vec2(0.0, 20.0), "Connecting...", 20.0, egui::Color32::WHITE);
            egui::Area::new(egui::Id::new("connecting_cancel"))
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 30.0])
                .show(ctx, |ui| {
                    if vanilla_button(ui, game, 260.0, "Cancel", true) {
                        game.pending_disconnect = true;
                    }
                });
            return;
        }
        match game.screen {
            UiScreen::Title => ui_title(game, ctx),
            UiScreen::Worlds => ui_worlds(game, ctx),
            UiScreen::CreateWorld => ui_create_world(game, ctx),
            UiScreen::Multiplayer => ui_multiplayer(game, ctx),
            UiScreen::DirectConnect => ui_direct_connect(game, ctx),
            UiScreen::AddServer => ui_add_server(game, ctx),
            UiScreen::Options => ui_options(game, ctx),
            UiScreen::Video => ui_video(game, ctx),
            UiScreen::Sounds => ui_sounds(game, ctx),
            UiScreen::Language => ui_language(game, ctx),
            UiScreen::Controls => ui_controls(game, ctx),
            UiScreen::Credits => ui_credits(game, ctx),
            UiScreen::Realms => ui_realms(game, ctx),
            UiScreen::Advancements => ui_advancements(game, ctx),
            UiScreen::Statistics => ui_statistics(game, ctx),
            UiScreen::SkinCustomization => ui_skin_customization(game, ctx),
            UiScreen::ChatSettings => ui_chat_settings(game, ctx),
            UiScreen::ResourcePacks => ui_resource_packs(game, ctx),
            UiScreen::Accessibility => ui_accessibility(game, ctx),
            UiScreen::Telemetry => ui_telemetry(game, ctx),
            UiScreen::Friends => ui_friends(game, ctx),
            UiScreen::EditWorld => ui_edit_world(game, ctx),
            UiScreen::ReCreateWorld => ui_recreate_world(game, ctx),
            UiScreen::Game => {}
        }
        return;
    }

    match game.screen {
        UiScreen::Options => {
            ui_options(game, ctx);
            return;
        }
        UiScreen::Advancements => {
            ui_advancements(game, ctx);
            return;
        }
        UiScreen::Statistics => {
            ui_statistics(game, ctx);
            return;
        }
        _ => {}
    }

    // Dimension loading screen (vanilla shows "Loading terrain...").
    if let Some(until) = game.dimension_loading_until {
        if Instant::now() < until {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("dimension_loading"),
            ));
            painter.rect_filled(
                ctx.screen_rect(),
                egui::CornerRadius::ZERO,
                egui::Color32::from_black_alpha(190),
            );
            text_shadow_center(
                &painter,
                ctx.screen_rect().center(),
                "Loading terrain...",
                20.0,
                egui::Color32::WHITE,
            );
        } else {
            game.dimension_loading_until = None;
        }
    }

    // Crosshair (white with a black shadow pass, like the invert crosshair).
    if !game.menu_open && !game.inventory_open && !game.chat_open && game.health > 0.0 && game.screen == UiScreen::Game {
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("crosshair"),
        ));
        let centre = ctx.screen_rect().center();
        let len = 7.0;
        for (off, col) in [
            (egui::vec2(1.0, 1.0), egui::Color32::BLACK),
            (egui::vec2(0.0, 0.0), egui::Color32::WHITE),
        ] {
            let c = centre + off;
            painter.line_segment(
                [c - egui::vec2(len, 0.0), c + egui::vec2(len, 0.0)],
                egui::Stroke::new(1.5, col),
            );
            painter.line_segment(
                [c - egui::vec2(0.0, len), c + egui::vec2(0.0, len)],
                egui::Stroke::new(1.5, col),
            );
        }
        // Attack indicator: sword appears when the cooldown is ready.
        let attack_ready = game
            .last_attack_at
            .map(|t| t.elapsed() >= Duration::from_millis(250))
            .unwrap_or(true);
        if game.version.has_attack_cooldown() && attack_ready {
            draw_sprite(
                &painter,
                centre + egui::vec2(-7.0, 14.0),
                1.8,
                &["......BB", ".....BB.", "....B...", "...B....", "..B.....", ".G......", "GG......"],
                &[
                    ('B', egui::Color32::from_rgb(125, 232, 232)),
                    ('G', egui::Color32::from_rgb(176, 141, 47)),
                ],
            );
        }
    }

    // F3 debug overlay (vanilla: bare shadowed text, no panel).
    if game.debug && game.health > 0.0 {
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("debug_overlay"),
        ));
        let pos = game.body.pos;
        let ppp = ctx.pixels_per_point();
        let rect = ctx.screen_rect();
        let facing_names = ["north", "northwest", "west", "southwest", "south", "southeast", "east", "northeast"];
        let yaw_deg = ((game.body.yaw.to_degrees() % 360.0) + 360.0) % 360.0;
        let facing = facing_names[((yaw_deg / 45.0) as usize) % 8];
        let lines: Vec<String> = vec![
            format!(
                "Minecraft Rust Edition ({}) {:.0} fps",
                game.version.label(),
                game.fps
            ),
            format!(
                "Display: {}x{} (custom)",
                (rect.width() * ppp) as u32,
                (rect.height() * ppp) as u32
            ),
            String::new(),
            format!("XYZ: {:.3} / {:.3} / {:.3}", pos.x, pos.y, pos.z),
            format!(
                "Block: {} {} {}",
                pos.x.floor() as i32,
                pos.y.floor() as i32,
                pos.z.floor() as i32
            ),
            format!(
                "Chunk: {} {}",
                (pos.x.floor() as i32).div_euclid(16),
                (pos.z.floor() as i32).div_euclid(16)
            ),
            format!("Facing: {facing} ({yaw_deg:.1})"),
            format!(
                "Ping: {} ms · Gamemode: {}",
                game.ping_ms.map(|p| p.to_string()).unwrap_or_else(|| "--".into()),
                game.gamemode.label()
            ),
        ];
        let mut y = 8.0;
        for (i, line) in lines.iter().enumerate() {
            if !line.is_empty() {
                let color = if i == 0 {
                    egui::Color32::YELLOW
                } else {
                    egui::Color32::WHITE
                };
                text_shadow_tl(&painter, egui::pos2(8.0, y), line, 11.0, color);
            }
            y += 14.0;
        }
        if let Some(hit) = game.target_hit {
            let id = minecraft_block_at(game, hit.block);
            let name = block::def(id).map(|d| d.display).unwrap_or("?");
            text_shadow_tl(
                &painter,
                egui::pos2(8.0, y + 4.0),
                &format!("Targeted Block: {name} ({}, {}, {})", hit.block.x, hit.block.y, hit.block.z),
                11.0,
                egui::Color32::WHITE,
            );
        }
    }

    // Chat log (vanilla translucent black backing per open chat).
    egui::Area::new(egui::Id::new("chat"))
        .anchor(egui::Align2::LEFT_BOTTOM, [10.0, -78.0])
        .show(ctx, |ui| {
            ui.group(|ui| {
                for (sender, text) in game.chat.iter().rev().take(8).rev() {
                    if game.chat_visibility == 2 {
                        continue;
                    }
                    if game.chat_visibility == 1 && sender != "Server" {
                        continue;
                    }
                    ui.label(
                        egui::RichText::new(format!("<{sender}> {text}"))
                            .font(pixel_font(11.0))
                            .color(egui::Color32::WHITE),
                    );
                }
            });
            if game.chat_open {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut game.chat_text)
                        .hint_text("Message... (Enter to send)")
                        .font(pixel_font(11.0))
                        .desired_width(380.0),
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

    // Vitals + hotbar (vanilla layout: hearts left, hunger right,
    // item-name flash centered above when switching slots).
    egui::Area::new(egui::Id::new("hotbar"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -10.0])
        .show(ctx, |ui| {
                        let eye_in_water = game
                .cur_world()
                .map(|w| {
                    let e = game.body.eye();
                    w.get_block(BlockPos::new(e.x.floor() as i32, e.y.floor() as i32, e.z.floor() as i32))
                        == block::WATER
                })
                .unwrap_or(false);
ui.vertical_centered(|ui| {
                // Selected-item name flash (vanilla shows it ~2s).
                let (name_rect, _) = ui.allocate_exact_size(egui::vec2(448.0, 16.0), egui::Sense::hover());
                let show_name = game
                    .last_slot_change
                    .map(|t| t.elapsed() < Duration::from_millis(2000))
                    .unwrap_or(false);
                if show_name {
                    if let Some(stack) = game.inventory.selected_stack() {
                        if let Some(def) = block::def(stack.block_id) {
                            let painter = ui.painter();
                            text_shadow_center(
                                &painter,
                                name_rect.center(),
                                def.display,
                                12.0,
                                egui::Color32::WHITE,
                            );
                        }
                    }
                }

                if game.gamemode.takes_damage() {
                    let (vitals, _) = ui.allocate_exact_size(egui::vec2(448.0, 20.0), egui::Sense::hover());
                    let painter = ui.painter();
                    let px = 2.6f32;
                    // Armor bar (above hearts when equipped).
                    if game.armor_points > 0 {
                        let armor_palette = [
                            ('R', egui::Color32::from_rgb(198, 198, 198)),
                            ('L', egui::Color32::from_rgb(236, 236, 236)),
                            ('D', egui::Color32::from_rgb(111, 111, 111)),
                            ('e', egui::Color32::from_rgb(58, 58, 58)),
                        ];
                        for i in 0..10 {
                            let origin = vitals.left_top() + egui::vec2(i as f32 * 20.0, -15.0);
                            draw_sprite(&painter, origin, px, HEART_EMPTY, &armor_palette);
                            let level = game.armor_points as i32 - i as i32 * 2;
                            if level >= 2 {
                                draw_sprite(&painter, origin, px, HEART_FULL, &armor_palette);
                            } else if level == 1 {
                                let clip = egui::Rect::from_min_size(origin, egui::vec2(7.0 * px * 0.5, 6.0 * px));
                                let clipped = painter.with_clip_rect(clip);
                                draw_sprite(&clipped, origin, px, HEART_FULL, &armor_palette);
                            }
                        }
                    }
                    // Hearts (left).
                    for i in 0..10 {
                        let origin = vitals.left_top() + egui::vec2(i as f32 * 20.0, 2.0);
                        draw_sprite(&painter, origin, px, HEART_EMPTY, &heart_palette());
                        let level = game.health - (i as f32) * 2.0;
                        if level >= 2.0 {
                            draw_sprite(&painter, origin, px, HEART_FULL, &heart_palette());
                        } else if level >= 1.0 {
                            let clip = egui::Rect::from_min_size(
                                origin,
                                egui::vec2(7.0 * px * 0.5, 6.0 * px),
                            );
                            let clipped = painter.with_clip_rect(clip);
                            draw_sprite(&clipped, origin, px, HEART_FULL, &heart_palette());
                        }
                    }
                    // Hunger (right-aligned drumsticks).
                    let icon_w = 8.0 * 2.2;
                    let hunger_total = 10.0 * (icon_w + 2.0);
                    for i in 0..10 {
                        let origin = vitals.right_top()
                            + egui::vec2(-hunger_total + i as f32 * (icon_w + 2.0), 1.0);
                        let level = game.hunger as i32 - (i as i32) * 2;
                        if level >= 1 {
                            draw_sprite(&painter, origin, 2.2, DRUMSTICK, &drumstick_palette());
                        } else {
                            draw_sprite(&painter, origin, 2.2, DRUMSTICK_EMPTY, &drumstick_palette());
                        }
                    }
                    if eye_in_water {
                        for i in 0..10 {
                            let c = vitals.right_top()
                                + egui::vec2(-hunger_total + i as f32 * (icon_w + 2.0) + icon_w / 2.0, -6.0);
                            painter.add(egui::Shape::circle_stroke(
                                c,
                                4.5,
                                egui::Stroke::new(1.5, egui::Color32::from_rgb(63, 118, 228)),
                            ));
                        }
                    }
                }

                if game.gamemode.takes_damage() {
                    let (xp_rect, _) = ui.allocate_exact_size(egui::vec2(448.0, 14.0), egui::Sense::hover());
                    let painter = ui.painter();
                    if game.xp_level > 0 {
                        text_shadow_center(
                            &painter,
                            egui::pos2(xp_rect.center().x, xp_rect.top() + 4.0),
                            &game.xp_level.to_string(),
                            11.0,
                            egui::Color32::from_rgb(127, 211, 33));
                    }
                    let bar = egui::Rect::from_min_size(
                        egui::pos2(xp_rect.left(), xp_rect.bottom() - 4.0),
                        egui::vec2(448.0, 4.0),
                    );
                    painter.rect_filled(bar, egui::CornerRadius::ZERO, egui::Color32::from_black_alpha(140));
                    let filled = egui::Rect::from_min_size(
                        bar.min,
                        egui::vec2(448.0 * game.xp_progress.clamp(0.0, 1.0), 4.0),
                    );
                    painter.rect_filled(filled, egui::CornerRadius::ZERO, egui::Color32::from_rgb(127, 211, 33));
                }

                // Hotbar slots.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(2.0, 0.0);
                    for i in 0..9 {
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::click());
                        let painter = ui.painter();
                        // Slot body: translucent dark, black border, bevel.
                        painter.rect_filled(
                            rect,
                            egui::CornerRadius::ZERO,
                            egui::Color32::from_black_alpha(120),
                        );
                        painter.rect_stroke(
                            rect,
                            egui::CornerRadius::ZERO,
                            egui::Stroke::new(1.5, egui::Color32::BLACK),
                            egui::StrokeKind::Inside,
                        );
                        let inner = rect.shrink(2.0);
                        painter.line_segment(
                            [inner.left_top(), inner.right_top()],
                            egui::Stroke::new(1.0, egui::Color32::from_gray(120)),
                        );
                        painter.line_segment(
                            [inner.left_bottom(), inner.right_bottom()],
                            egui::Stroke::new(1.0, egui::Color32::from_gray(60)),
                        );
                        if game.inventory.selected == i {
                            painter.rect_stroke(
                                rect.expand(1.5),
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(3.0, egui::Color32::WHITE),
                                egui::StrokeKind::Inside,
                            );
                        }
                        if let Some(stack) = game.inventory.slots[i] {
                            draw_item_icon(&painter, rect.shrink(6.0), game, stack.block_id);
                            if stack.count > 1 {
                                let font = pixel_font(11.0);
                                let pos = rect.right_bottom() - egui::vec2(4.0, 3.0);
                                painter.text(
                                    pos + egui::vec2(1.0, 1.0),
                                    egui::Align2::RIGHT_BOTTOM,
                                    stack.count.to_string(),
                                    font.clone(),
                                    egui::Color32::BLACK,
                                );
                                painter.text(
                                    pos,
                                    egui::Align2::RIGHT_BOTTOM,
                                    stack.count.to_string(),
                                    font,
                                    egui::Color32::WHITE,
                                );
                            }
                        }
                        if resp.clicked() {
                            game.inventory.selected = i;
                            game.last_slot_change = Some(Instant::now());
                            if let Some(net) = &game.net {
                                net.send(&ClientMessage::SelectSlot { slot: i as u8 });
                            }
                        }
                    }
                });
            });
        });
        // Death screen (vanilla red tint).
    if game.health <= 0.0 {
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("death_tint"),
        ));
        painter.rect_filled(
            ctx.screen_rect(),
            egui::CornerRadius::ZERO,
            egui::Color32::from_rgba_unmultiplied(160, 20, 20, 120),
        );
        let c = ctx.screen_rect().center();
        text_shadow_center(&painter, c - egui::vec2(0.0, 70.0), "You died!", 28.0, egui::Color32::WHITE);
        text_shadow_center(
            &painter,
            c - egui::vec2(0.0, 42.0),
            "Score: 0",
            13.0,
            egui::Color32::from_gray(190),
        );
        egui::Area::new(egui::Id::new("death_buttons"))
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 20.0])
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    if game.hardcore_world {
                        ui.label(
                            egui::RichText::new("Hardcore! Death is permanent — you now spectate forever.")
                                .font(pixel_font(12.0))
                                .color(egui::Color32::WHITE),
                        );
                    } else if vanilla_button(ui, game, 260.0, "Respawn", true) {
                        if let Some(net) = &game.net {
                            net.send(&ClientMessage::Respawn);
                        }
                    }
                    if vanilla_button(ui, game, 260.0, "Title Screen", true) {
                        game.pending_disconnect = true;
                    }
                });
            });
    }

    // Inventory (vanilla gray GUI panel + slots).
    if game.inventory_open {
        egui::Window::new("")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .frame(egui::Frame::window(&ctx.style()).fill(egui::Color32::from_gray(198)))
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(if game.gamemode == GameMode::Creative { "Block Selection" } else { "Inventory" })
                        .font(pixel_font(13.0))
                        .color(egui::Color32::BLACK),
                );
                if game.gamemode == GameMode::Creative {
                    ui.label(
                        egui::RichText::new("Click a block to put it in the selected hotbar slot.")
                            .font(pixel_font(11.0))
                            .color(egui::Color32::from_gray(70)),
                    );
                    let palette: Vec<u16> = block::CREATIVE_PALETTE.iter().copied().collect();
                    for chunk in palette.chunks(9) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                            for id in chunk {
                                let (rect, resp) = ui.allocate_exact_size(
                                    egui::vec2(40.0, 40.0),
                                    egui::Sense::click(),
                                );
                                let painter = ui.painter();
                                painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                                painter.rect_stroke(
                                    rect,
                                    egui::CornerRadius::ZERO,
                                    egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
                                    egui::StrokeKind::Inside,
                                );
                                draw_item_icon(&painter, rect.shrink(6.0), game, *id);
                                if let Some(def) = block::def(*id) {
                                    resp.clone().on_hover_text(def.display);
                                }
                                if resp.clicked() {
                                    let sel = game.inventory.selected;
                                    game.inventory.slots[sel] = Some(ItemStack { block_id: *id, count: 64 });
                                    game.last_slot_change = Some(Instant::now());
                                }
                            }
                        });
                    }
                } else {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                        // Armor column (cosmetic until armor items exist).
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(0.0, 2.0);
                            for i in 0..4usize {
                                let (rect, resp) = ui.allocate_exact_size(
                                    egui::vec2(36.0, 36.0),
                                    egui::Sense::click(),
                                );
                                let painter = ui.painter();
                                painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                                painter.rect_stroke(
                                    rect,
                                    egui::CornerRadius::ZERO,
                                    egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
                                    egui::StrokeKind::Inside,
                                );
                                if let Some(stack) = game.armor[i] {
                                    draw_item_icon(&painter, rect.shrink(5.0), game, stack.block_id);
                                    if let Some(def) = block::def(stack.block_id) {
                                        resp.clone().on_hover_text(def.display);
                                    }
                                } else {
                                    resp.clone().on_hover_text("Armor");
                                }
                                if resp.clicked() {
                                    client_swap(game, 60 + i as u8, 50);
                                }
                            }
                        });
                        // Player preview from the real skin.
                        let (prev_rect, _) = ui.allocate_exact_size(
                            egui::vec2(96.0, 120.0),
                            egui::Sense::hover(),
                        );
                        {
                            let painter = ui.painter();
                            draw_skin_preview(&painter, prev_rect, &game.own_skin);
                        }
                        // 2x2 player crafting.
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("Crafting")
                                    .font(pixel_font(12.0))
                                    .color(egui::Color32::BLACK),
                            );
                            let recipe = minecraft_common::crafting::by_id(game.craft_selected.unwrap_or(1))
                                .copied()
                                .unwrap_or(minecraft_common::crafting::RECIPES[0]);
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                                    for row in 0..2 {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                                            for col in 0..2 {
                                                let ch = recipe
                                                    .pattern
                                                    .get(row)
                                                    .and_then(|r| r.chars().nth(col))
                                                    .unwrap_or(' ');
                                                let item = recipe.symbols.iter().find(|(c, _)| *c == ch).map(|(_, id)| *id);
                                                let (rect, resp) = ui.allocate_exact_size(
                                                    egui::vec2(36.0, 36.0),
                                                    egui::Sense::hover(),
                                                );
                                                let painter = ui.painter();
                                                painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                                                painter.rect_stroke(
                                                    rect,
                                                    egui::CornerRadius::ZERO,
                                                    egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
                                                    egui::StrokeKind::Inside,
                                                );
                                                if let Some(id) = item {
                                                    draw_item_icon(&painter, rect.shrink(5.0), game, id);
                                                    if let Some(def) = block::def(id) {
                                                        resp.on_hover_text(def.display);
                                                    }
                                                }
                                            }
                                        });
                                    }
                                });
                                ui.label(egui::RichText::new("->").font(pixel_font(16.0)).color(egui::Color32::BLACK));
                                let (rect, resp) = ui.allocate_exact_size(
                                    egui::vec2(44.0, 44.0),
                                    egui::Sense::hover(),
                                );
                                let painter = ui.painter();
                                painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                                painter.rect_stroke(
                                    rect,
                                    egui::CornerRadius::ZERO,
                                    egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
                                    egui::StrokeKind::Inside,
                                );
                                draw_item_icon(&painter, rect.shrink(6.0), game, recipe.output_id);
                                if recipe.output_count > 1 {
                                    let font = pixel_font(11.0);
                                    let pos = rect.right_bottom() - egui::vec2(3.0, 2.0);
                                    painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::RIGHT_BOTTOM, recipe.output_count.to_string(), font.clone(), egui::Color32::BLACK);
                                    painter.text(pos, egui::Align2::RIGHT_BOTTOM, recipe.output_count.to_string(), font, egui::Color32::WHITE);
                                }
                                if let Some(def) = block::def(recipe.output_id) {
                                    resp.on_hover_text(def.display);
                                }
                            });
                            if let Some(def) = block::def(recipe.output_id) {
                                ui.label(
                                    egui::RichText::new(def.display)
                                        .font(pixel_font(11.0))
                                        .color(egui::Color32::BLACK),
                                );
                            }
                        });
                    });
                    // Main inventory rows (slots 9..36), then the hotbar row.
                    for row in 0..3 {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                            for col in 0..9 {
                                let idx = 9 + row * 9 + col;
                                let (rect, resp) = ui.allocate_exact_size(
                                    egui::vec2(40.0, 40.0),
                                    egui::Sense::click(),
                                );
                                let painter = ui.painter();
                                painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                                painter.rect_stroke(
                                    rect,
                                    egui::CornerRadius::ZERO,
                                    egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
                                    egui::StrokeKind::Inside,
                                );
                                if let Some(stack) = game.inventory.slots[idx] {
                                    draw_item_icon(&painter, rect.shrink(6.0), game, stack.block_id);
                                    if stack.count > 1 {
                                        let font = pixel_font(11.0);
                                        let pos = rect.right_bottom() - egui::vec2(3.0, 2.0);
                                        painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font.clone(), egui::Color32::BLACK);
                                        painter.text(pos, egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font, egui::Color32::WHITE);
                                    }
                                    if resp.clicked() {
                                        client_swap(game, idx as u8, 50);
                                    }
                                    if let Some(def) = block::def(stack.block_id) {
                                        resp.on_hover_text(format!("{} x{}", def.display, stack.count));
                                    }
                                }
                            }
                        });
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                        for idx in 0..9 {
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(40.0, 40.0),
                                egui::Sense::click(),
                            );
                            let painter = ui.painter();
                            painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                            if game.inventory.selected == idx {
                                painter.rect_stroke(
                                    rect,
                                    egui::CornerRadius::ZERO,
                                    egui::Stroke::new(2.0, egui::Color32::WHITE),
                                    egui::StrokeKind::Inside,
                                );
                            } else {
                                painter.rect_stroke(
                                    rect,
                                    egui::CornerRadius::ZERO,
                                    egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            if let Some(stack) = game.inventory.slots[idx] {
                                draw_item_icon(&painter, rect.shrink(6.0), game, stack.block_id);
                                if stack.count > 1 {
                                    let font = pixel_font(11.0);
                                    let pos = rect.right_bottom() - egui::vec2(3.0, 2.0);
                                    painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font.clone(), egui::Color32::BLACK);
                                    painter.text(pos, egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font, egui::Color32::WHITE);
                                }
                                if let Some(def) = block::def(stack.block_id) {
                                    resp.clone().on_hover_text(format!("{} x{}", def.display, stack.count));
                                }
                            }
                            if resp.clicked() {
                                client_swap(game, idx as u8, 50);
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new("Recipe book — click to craft (server-validated):")
                            .font(pixel_font(11.0))
                            .color(egui::Color32::from_gray(70)),
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                        for recipe in minecraft_common::crafting::RECIPES {
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(40.0, 40.0),
                                egui::Sense::click(),
                            );
                            let painter = ui.painter();
                            painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                            painter.rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
                                egui::StrokeKind::Inside,
                            );
                            draw_item_icon(&painter, rect.shrink(6.0), game, recipe.output_id);
                            if recipe.output_count > 1 {
                                let font = pixel_font(10.0);
                                let pos = rect.right_bottom() - egui::vec2(3.0, 2.0);
                                painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::RIGHT_BOTTOM, recipe.output_count.to_string(), font.clone(), egui::Color32::BLACK);
                                painter.text(pos, egui::Align2::RIGHT_BOTTOM, recipe.output_count.to_string(), font, egui::Color32::WHITE);
                            }
                            if let Some(def) = block::def(recipe.output_id) {
                                let needs: Vec<String> = recipe
                                    .inputs
                                    .iter()
                                    .map(|(id, n)| {
                                        let nm = block::def(*id).map(|d| d.display).unwrap_or("?");
                                        format!("{n} x {nm}")
                                    })
                                    .collect();
                                resp.clone().on_hover_text(format!("{} x{}\nNeeds: {}", def.display, recipe.output_count, needs.join(", ")));
                            }
                            if resp.clicked() {
                                game.craft_selected = Some(recipe.id);
                                game.last_slot_change = Some(Instant::now());
                                if let Some(net) = &game.net {
                                    net.send(&ClientMessage::Craft { recipe_id: recipe.id });
                                }
                                play_sound(game, SoundKind::UiClick, 1.0);
                            }
                        }
                    });

                }
            });
    }

    // Furnace GUI (vanilla layout: input top-left, fuel below,
    // arrow/output right, player inventory underneath).
    if let Some(fstate) = game.furnace_open.clone() {
        egui::Window::new("")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .frame(egui::Frame::window(&ctx.style()).fill(egui::Color32::from_gray(198)))
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new("Furnace")
                        .font(pixel_font(13.0))
                        .color(egui::Color32::BLACK),
                );
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                    ui.vertical(|ui| {
                        // Input slot.
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::click());
                        let painter = ui.painter();
                        painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                        painter.rect_stroke(rect, egui::CornerRadius::ZERO, egui::Stroke::new(1.0, egui::Color32::from_gray(90)), egui::StrokeKind::Inside);
                        if let Some(stack) = fstate.input {
                            draw_item_icon(&painter, rect.shrink(7.0), game, stack.block_id);
                            if stack.count > 1 {
                                let font = pixel_font(11.0);
                                let pos = rect.right_bottom() - egui::vec2(3.0, 2.0);
                                painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font.clone(), egui::Color32::BLACK);
                                painter.text(pos, egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font, egui::Color32::WHITE);
                            }
                            if let Some(def) = block::def(stack.block_id) {
                                resp.clone().on_hover_text(def.display);
                            }
                        }
                        if resp.clicked() {
                            client_swap(game, 40, 50);
                        }
                        // Fuel slot (flame icon when empty).
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::click());
                        let painter = ui.painter();
                        painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                        painter.rect_stroke(rect, egui::CornerRadius::ZERO, egui::Stroke::new(1.0, egui::Color32::from_gray(90)), egui::StrokeKind::Inside);
                        if let Some(stack) = fstate.fuel {
                            draw_item_icon(&painter, rect.shrink(7.0), game, stack.block_id);
                            if stack.count > 1 {
                                let font = pixel_font(11.0);
                                let pos = rect.right_bottom() - egui::vec2(3.0, 2.0);
                                painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font.clone(), egui::Color32::BLACK);
                                painter.text(pos, egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font, egui::Color32::WHITE);
                            }
                            if let Some(def) = block::def(stack.block_id) {
                                resp.clone().on_hover_text(def.display);
                            }
                        } else {
                            draw_sprite(
                                &painter,
                                rect.center() - egui::vec2(10.0, 13.0),
                                4.0,
                                &["..Y..", ".YOY.", "YYOOY", "YOOOO", ".OOO.", "..O.."],
                                &[
                                    ('Y', egui::Color32::from_rgb(255, 210, 62)),
                                    ('O', egui::Color32::from_rgb(240, 125, 26)),
                                ],
                            );
                        }
                        if resp.clicked() {
                            client_swap(game, 41, 50);
                        }
                    });
                    // Arrow + flame progress + cook bar.
                    let (mid_rect, _) = ui.allocate_exact_size(egui::vec2(70.0, 100.0), egui::Sense::hover());
                    {
                        let painter = ui.painter();
                        let gray = egui::Color32::from_rgb(139, 139, 139);
                        let dark = egui::Color32::from_gray(90);
                        // Arrow shaft + head (stepped rects).
                        let ay = mid_rect.top() + 34.0;
                        painter.rect_filled(
                            egui::Rect::from_min_size(egui::pos2(mid_rect.left() + 6.0, ay), egui::vec2(34.0, 8.0)),
                            egui::CornerRadius::ZERO,
                            gray,
                        );
                        painter.add(egui::Shape::convex_polygon(
                            vec![
                                egui::pos2(mid_rect.left() + 40.0, ay - 6.0),
                                egui::pos2(mid_rect.left() + 58.0, ay + 4.0),
                                egui::pos2(mid_rect.left() + 40.0, ay + 14.0),
                            ],
                            gray,
                            egui::Stroke::new(1.0, dark),
                        ));
                        // Flame shows the remaining burn fraction.
                        let flame_rows: [&str; 6] = ["..Y..", ".YOY.", "YYOOY", "YOOOO", ".OOO.", "..O.."];
                        let visible_rows = ((6.0 * fstate.burn.clamp(0.0, 1.0)).ceil() as usize).clamp(1, 6);
                        if fstate.burn > 0.01 {
                            let base = egui::pos2(mid_rect.left() + 22.0, mid_rect.top() + 86.0);
                            draw_sprite(
                                &painter,
                                base - egui::vec2(14.0, visible_rows as f32 * 4.6),
                                4.6,
                                &flame_rows[6 - visible_rows..],
                                &[
                                    ('Y', egui::Color32::from_rgb(255, 210, 62)),
                                    ('O', egui::Color32::from_rgb(240, 125, 26)),
                                ],
                            );
                        }
                        // Cook progress bar under the arrow.
                        let bar = egui::Rect::from_min_size(
                            egui::pos2(mid_rect.left() + 4.0, mid_rect.top() + 58.0),
                            egui::vec2(62.0, 6.0),
                        );
                        painter.rect_filled(bar, egui::CornerRadius::ZERO, dark);
                        let filled = egui::Rect::from_min_size(
                            bar.min,
                            egui::vec2(62.0 * fstate.cook.clamp(0.0, 1.0), 6.0),
                        );
                        painter.rect_filled(filled, egui::CornerRadius::ZERO, egui::Color32::from_rgb(240, 170, 60));
                    }
                    // Output slot.
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::click());
                    let painter = ui.painter();
                    painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                    painter.rect_stroke(rect, egui::CornerRadius::ZERO, egui::Stroke::new(1.0, egui::Color32::from_gray(90)), egui::StrokeKind::Inside);
                    if let Some(stack) = fstate.output {
                        draw_item_icon(&painter, rect.shrink(7.0), game, stack.block_id);
                        if stack.count > 1 {
                            let font = pixel_font(11.0);
                            let pos = rect.right_bottom() - egui::vec2(3.0, 2.0);
                            painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font.clone(), egui::Color32::BLACK);
                            painter.text(pos, egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font, egui::Color32::WHITE);
                        }
                        if let Some(def) = block::def(stack.block_id) {
                            resp.clone().on_hover_text(def.display);
                        }
                    }
                    if resp.clicked() {
                        client_swap(game, 42, 50);
                    }
                });
                // Player inventory (main rows + hotbar) with cursor swaps.
                for row in 0..3 {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                        for col in 0..9 {
                            let idx = 9 + row * 9 + col;
                            let (rect, resp) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
                            let painter = ui.painter();
                            painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                            painter.rect_stroke(rect, egui::CornerRadius::ZERO, egui::Stroke::new(1.0, egui::Color32::from_gray(90)), egui::StrokeKind::Inside);
                            if let Some(stack) = game.inventory.slots[idx] {
                                draw_item_icon(&painter, rect.shrink(6.0), game, stack.block_id);
                                if stack.count > 1 {
                                    let font = pixel_font(11.0);
                                    let pos = rect.right_bottom() - egui::vec2(3.0, 2.0);
                                    painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font.clone(), egui::Color32::BLACK);
                                    painter.text(pos, egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font, egui::Color32::WHITE);
                                }
                                if let Some(def) = block::def(stack.block_id) {
                                    resp.clone().on_hover_text(format!("{} x{}", def.display, stack.count));
                                }
                            }
                            if resp.clicked() {
                                client_swap(game, idx as u8, 50);
                            }
                        }
                    });
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                    for idx in 0..9 {
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
                        let painter = ui.painter();
                        painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_rgb(139, 139, 139));
                        painter.rect_stroke(rect, egui::CornerRadius::ZERO, egui::Stroke::new(1.0, egui::Color32::from_gray(90)), egui::StrokeKind::Inside);
                        if let Some(stack) = game.inventory.slots[idx] {
                            draw_item_icon(&painter, rect.shrink(6.0), game, stack.block_id);
                            if stack.count > 1 {
                                let font = pixel_font(11.0);
                                let pos = rect.right_bottom() - egui::vec2(3.0, 2.0);
                                painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font.clone(), egui::Color32::BLACK);
                                painter.text(pos, egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font, egui::Color32::WHITE);
                            }
                            if let Some(def) = block::def(stack.block_id) {
                                resp.clone().on_hover_text(format!("{} x{}", def.display, stack.count));
                            }
                        }
                        if resp.clicked() {
                            client_swap(game, idx as u8, 50);
                        }
                    }
                });
                ui.label(
                    egui::RichText::new("E or Esc to close")
                        .font(pixel_font(11.0))
                        .color(egui::Color32::from_gray(70)),
                );
            });
    }

    // Carried stack follows the mouse (vanilla cursor item).
    if let Some(stack) = game.cursor_stack {
        if let Some(mp) = ctx.pointer_latest_pos() {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("cursor_stack"),
            ));
            let rect = egui::Rect::from_center_size(mp, egui::vec2(36.0, 36.0));
            draw_item_icon(&painter, rect, game, stack.block_id);
            if stack.count > 1 {
                let font = pixel_font(11.0);
                let pos = rect.right_bottom() - egui::vec2(3.0, 2.0);
                painter.text(pos + egui::vec2(1.0, 1.0), egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font.clone(), egui::Color32::BLACK);
                painter.text(pos, egui::Align2::RIGHT_BOTTOM, stack.count.to_string(), font, egui::Color32::WHITE);
            }
        }
    }

    // Pause menu (vanilla dark overlay + centered stone buttons).
    if game.menu_open && game.screen != UiScreen::Options {
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("pause_tint"),
        ));
        painter.rect_filled(
            ctx.screen_rect(),
            egui::CornerRadius::ZERO,
            egui::Color32::from_black_alpha(150),
        );
        let c = ctx.screen_rect().center();
        text_shadow_center(&painter, egui::pos2(c.x, c.y - 178.0), "Game Menu", 22.0, egui::Color32::WHITE);
        egui::Area::new(egui::Id::new("pause_buttons"))
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    if vanilla_button(ui, game, 400.0, "Back to Game", true) {
                        game.menu_open = false;
                    }
                    if vanilla_button(ui, game, 400.0, "Advancements", true) {
                        game.screen = UiScreen::Advancements;
                    }
                    if vanilla_button(ui, game, 400.0, "Statistics", true) {
                        game.screen = UiScreen::Statistics;
                    }
                    if vanilla_button(ui, game, 400.0, "Options...", true) {
                        game.options_from_pause = true;
                        game.screen = UiScreen::Options;
                    }
                    if game.is_singleplayer {
                        let lan_label = if game.lan_opened { "LAN World: Open" } else { "Open to LAN" };
                        if vanilla_button(ui, game, 400.0, lan_label, !game.lan_opened) {
                            game.lan_opened = true;
                            let port = game.address.rsplit(':').next().unwrap_or("25565").to_string();
                            game.push_chat("Server", &format!("Local game hosted on port {port} (LAN discovery on)"));
                        }
                    }
                    if vanilla_button(ui, game, 400.0, "Save and Quit to Title", true) {
                        game.pending_disconnect = true;
                    }
                    ui.label(
                        egui::RichText::new(format!("{} · {}", game.gamemode.label(), game.version.display()))
                            .font(pixel_font(11.0))
                            .color(egui::Color32::from_gray(200)),
                    );
                });
            });
    }

}

fn minecraft_block_at(game: &Game, pos: BlockPos) -> u16 {
    game.cur_world().map(|w| w.get_block(pos)).unwrap_or(0)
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
        {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "pixel".to_string(),
                std::sync::Arc::new(egui::FontData::from_static(include_bytes!(
                    "../assets/PressStart2P.ttf"
                ))),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "pixel".to_string());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .insert(0, "pixel".to_string());
            fonts.families.insert(
                egui::FontFamily::Name("pixel".into()),
                vec!["pixel".to_string()],
            );
            self.egui_ctx.set_fonts(fonts);
        }
        // Own skin for the first-person arm + inventory preview.
        if !self.game.skin_text.trim().is_empty() {
            if let Ok(bytes) = std::fs::read(self.game.skin_text.trim()) {
                if let Ok(skin) = Skin::parse_png(&bytes) {
                    self.game.own_skin = skin;
                }
            }
        }
        let mut gpu = init_gpu(window.clone(), atlas);
        let own_bind = gpu.create_skin_bind(&self.game.own_skin.clone());
        gpu.own_skin_bind = Some(own_bind);
        // Egui-side copy of the block atlas for textured GUI icons.
        {
            let (w, h, raw, tiles) = {
                let a = &gpu.atlas;
                (
                    a.image.width() as usize,
                    a.image.height() as usize,
                    a.image.as_raw().clone(),
                    a.tiles.clone(),
                )
            };
            let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &raw);
            self.game.egui_atlas = Some(self.egui_ctx.load_texture(
                "block-atlas",
                img,
                egui::TextureOptions::NEAREST,
            ));
            let tw = minecraft_common::textures::TILE_SIZE as f32 / w as f32;
            let th = minecraft_common::textures::TILE_SIZE as f32 / h as f32;
            let mut uvs = std::collections::HashMap::new();
            for (name, (col, row)) in &tiles {
                uvs.insert(
                    name.clone(),
                    [
                        *col as f32 * tw,
                        *row as f32 * th,
                        (*col as f32 + 1.0) * tw,
                        (*row as f32 + 1.0) * th,
                    ],
                );
            }
            self.game.atlas_uvs = uvs;
        }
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
        // Optional framerate cap (Video Settings): skip rendering
        // until the frame budget is due again.
        {
            let limits = [10.0f32, 30.0, 60.0, 120.0, 180.0, 260.0];
            let limit = limits[self.game.max_fps_idx.min(5)];
            if limit < 260.0 && self.last_frame.elapsed().as_secs_f32() < 1.0 / limit {
                return;
            }
        }
        let Some(window) = self.window.clone() else { return };
        if self.game.pending_fullscreen {
            self.game.pending_fullscreen = false;
            if self.game.fullscreen {
                window.set_fullscreen(Some(winit::window::Fullscreen::Borderless(None)));
            } else {
                window.set_fullscreen(None);
            }
        }
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().clamp(0.0001, 0.1);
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
        // Screenshot-forced overlays (Welcome resets these flags).
        if self.game.shot_flags & 1 != 0 && self.game.connected {
            self.game.menu_open = true;
        }
        if self.game.shot_flags & 2 != 0 && self.game.connected {
            self.game.inventory_open = true;
        }
        if self.game.shot_flags & 4 != 0 && self.game.connected {
            self.game.health = 0.0;
        }
        if self.game.shot_flags & 8 != 0 && self.game.connected && self.game.furnace_open.is_none() {
            self.game.furnace_open = Some(FurnaceGuiState {
                pos: BlockPos::new(0, 0, 0),
                input: Some(ItemStack { block_id: block::ITEM_RAW_IRON, count: 3 }),
                fuel: Some(ItemStack { block_id: block::ITEM_COAL, count: 2 }),
                output: Some(ItemStack { block_id: block::ITEM_IRON_INGOT, count: 1 }),
                cook: 0.6,
                burn: 0.4,
            });
        }
        self.rebuild_some_chunk_meshes();
        // Demo redstone circuit (MC_SCREENSHOT_SCENE=redstone):
        // place lever+wire+lamp on flat ground ahead, then flip it.
        if self.game.demo_circuit && self.game.connected && self.game.demo_corrected && !self.game.demo_placed {
            // Build a flat stone platform ahead (stacking from the
            // terrain up), then lever -> wire -> lamp on top of it.
            let feet = BlockPos::new(
                self.game.body.pos.x.floor() as i32,
                self.game.body.pos.y.floor() as i32,
                self.game.body.pos.z.floor() as i32,
            );
            let fwd = physics::forward_flat(self.game.body.yaw);
            let col = |step: i32| {
                (
                    (feet.x as f32 + fwd.x * step as f32).floor() as i32,
                    (feet.z as f32 + fwd.z * step as f32).floor() as i32,
                )
            };
            let (c0, c1, c2) = (col(1), col(2), col(3));
            let lever_pos = BlockPos::new(c0.0, feet.y, c0.1);
            if let Some(net) = &self.game.net {
                let eye = self.game.body.eye();
                let in_reach = |pos: BlockPos| {
                    let c = Vec3::new(pos.x as f32 + 0.5, pos.y as f32 + 0.5, pos.z as f32 + 0.5);
                    eye.distance(c) <= 5.5
                };
                for (cx, cz) in [c0, c1, c2] {
                    for dy in [-3, -2, -1] {
                        let pos = BlockPos::new(cx, feet.y + dy, cz);
                        if in_reach(pos) {
                            net.send(&ClientMessage::PlaceBlock {
                                pos,
                                face: 1,
                                block_id: block::STONE,
                            });
                        }
                    }
                }
                for (pos, id) in [
                    (lever_pos, block::LEVER),
                    (BlockPos::new(c1.0, feet.y, c1.1), block::REDSTONE_WIRE),
                    (BlockPos::new(c2.0, feet.y, c2.1), block::REDSTONE_LAMP),
                ] {
                    if in_reach(pos) {
                        net.send(&ClientMessage::PlaceBlock {
                            pos,
                            face: 1,
                            block_id: id,
                        });
                    }
                }
            }
            self.game.demo_lever = Some(lever_pos);
            self.game.demo_placed = true;
            self.game.demo_at = Some(Instant::now());
        }
        if (self.game.demo_portal || self.game.demo_end)
            && self.game.connected
            && self.game.demo_corrected
            && !self.game.demo_placed
        {
            let feet = BlockPos::new(
                self.game.body.pos.x.floor() as i32,
                self.game.body.pos.y.floor() as i32,
                self.game.body.pos.z.floor() as i32,
            );
            let fwd = physics::forward_flat(self.game.body.yaw);
            let axis: (i32, i32) = if fwd.x.abs() >= fwd.z.abs() {
                (if fwd.x >= 0.0 { 1 } else { -1 }, 0)
            } else {
                (0, if fwd.z >= 0.0 { 1 } else { -1 })
            };
            let col = |step: i32| (feet.x + axis.0 * step, feet.z + axis.1 * step);
            let mut end_frame_y = feet.y + 1;
            let (c0, c1, c2, c3) = (col(2), col(3), col(4), col(5));
            let eye = self.game.body.eye();
            let mut end_built = false;
            if let Some(net) = &self.game.net {
                let reach = if self.game.demo_end { 6.4 } else { 5.9 };
                let mut send_place = |pos: BlockPos, face: u8, id: u16| {
                    let centre = Vec3::new(pos.x as f32 + 0.5, pos.y as f32 + 0.5, pos.z as f32 + 0.5);
                    if eye.distance(centre) <= reach {
                        net.send(&ClientMessage::PlaceBlock { pos, face, block_id: id });
                    }
                };
                if self.game.demo_end {
                    if self.game.demo_ground_y == 0 {
                        self.game.demo_ground_y = feet.y;
                    }
                    if !self.game.flying {
                        self.game.pending_fly_toggle = true;
                        self.game.keys.insert(self.game.key_jump);
                    } else if self.game.body.pos.y < self.game.demo_ground_y as f32 + 1.8 {
                        self.game.keys.insert(self.game.key_jump);
                    } else {
                    self.game.keys.remove(&self.game.key_jump);
                    end_built = true;
                    // Horizontal ring: stone platform under the
                    // ring+interior, then the 12 portal frames.
                    let perp: (i32, i32) = (-axis.1, axis.0);
                    let centre = col(3);
                    let cell_at = |du: i32, dv: i32| {
                        (
                            centre.0 + perp.0 * du + axis.0 * dv,
                            centre.1 + perp.1 * du + axis.1 * dv,
                        )
                    };
                    // Queue fills+frames far-to-near (so near
                    // blocks cannot block sightlines to far
                    // supports), bottom-up within each column.
                    // Sent a few at a time below to stay under
                    // the server action limiter.
                    if !self.game.demo_queued {
                        self.game.demo_queued = true;
                        let tops: Vec<(i32, i32, i32)> = {
                            let mut v = Vec::new();
                            if let Some(w) = self.game.cur_world() {
                                for du in -2i32..=2 {
                                    for dv in -2..=2 {
                                        let (x, z) = cell_at(du, dv);
                                        let mut top = feet.y - 16;
                                        for y in (feet.y - 16)..=(feet.y + 3) {
                                            if block::is_solid(w.get_block(BlockPos::new(x, y, z))) {
                                                top = y;
                                            }
                                        }
                                        v.push((x, top, z));
                                    }
                                }
                            }
                            v
                        };
                        let platform_y = tops.iter().map(|(_, top, _)| *top).max().unwrap_or(feet.y);
                        end_frame_y = platform_y + 1;
                        self.game.demo_frame_y = end_frame_y;
                        let mut placements: Vec<(i32, i32, BlockPos, u16)> = Vec::new();
                        let dist2 = |x: i32, z: i32| -> i32 {
                            let dx = x as f32 + 0.5 - eye.x;
                            let dz = z as f32 + 0.5 - eye.z;
                            (dx * dx + dz * dz) as i32
                        };
                        for (x, top, z) in &tops {
                            for y in (top + 1)..=platform_y {
                                placements.push((dist2(*x, *z), y, BlockPos::new(*x, y, *z), block::STONE));
                            }
                        }
                        for du in -2i32..=2 {
                            for dv in -2i32..=2 {
                                if du.abs().max(dv.abs()) != 2 || (du.abs() == 2 && dv.abs() == 2) {
                                    continue;
                                }
                                let (x, z) = cell_at(du, dv);
                                placements.push((dist2(x, z), end_frame_y, BlockPos::new(x, end_frame_y, z), block::END_PORTAL_FRAME));
                            }
                        }
                        placements.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                        for (_, _, pos, id) in placements {
                            self.game.demo_queue.push_back((pos, id));
                        }
                    }
                    }
                } else {
                for c in [c0, c1, c2, c3] {
                    for dy in [-2, -1] {
                        send_place(BlockPos::new(c.0, feet.y + dy, c.1), 1, block::STONE);
                    }
                }
                // Bottom frame row.
                for c in [c0, c1, c2, c3] {
                    send_place(BlockPos::new(c.0, feet.y, c.1), 1, block::OBSIDIAN);
                }
                // Side columns.
                for lvl in 1..=4 {
                    send_place(BlockPos::new(c0.0, feet.y + lvl, c0.1), 1, block::OBSIDIAN);
                    send_place(BlockPos::new(c3.0, feet.y + lvl, c3.1), 1, block::OBSIDIAN);
                }
                // Top row middle cells, chained from the far corner.
                let face_toward_far: u8 = match axis {
                    (1, 0) => 4,
                    (-1, 0) => 5,
                    (0, 1) => 2,
                    _ => 3,
                };
                send_place(BlockPos::new(c2.0, feet.y + 4, c2.1), face_toward_far, block::OBSIDIAN);
                send_place(BlockPos::new(c1.0, feet.y + 4, c1.1), face_toward_far, block::OBSIDIAN);
                }
                // Drain queued end-demo placements slowly enough
                // to stay under the server action limiter.
                if self.game.demo_end {
                    let due = self
                        .game
                        .demo_last_send
                        .map(|t| t.elapsed() >= Duration::from_millis(200))
                        .unwrap_or(true);
                    if due && !self.game.demo_queue.is_empty() {
                        self.game.demo_last_send = Some(Instant::now());
                        for _ in 0..4 {
                            match self.game.demo_queue.pop_front() {
                                Some((pos, id)) => {
                                    net.send(&ClientMessage::PlaceBlock { pos, face: 1, block_id: id });
                                }
                                None => break,
                            }
                        }
                    }
                }
            }
            if !self.game.demo_end || (end_built && self.game.demo_queue.is_empty()) {
                self.game.demo_lever = Some(if self.game.demo_end {
                    let (cx, cz) = col(3);
                    BlockPos::new(cx, self.game.demo_frame_y, cz)
                } else {
                    BlockPos::new(c0.0, feet.y, c0.1)
                });
                self.game.demo_placed = true;
                self.game.demo_at = Some(Instant::now());
            }
        }
        if (self.game.demo_circuit || self.game.demo_portal || self.game.demo_end)
            && self.game.demo_placed
            && !self.game.demo_toggled
            && self
                .game
                .demo_at
                .map(|t| t.elapsed() > Duration::from_millis(700))
                .unwrap_or(false)
        {
            if let (Some(net), Some(pos)) = (&self.game.net, self.game.demo_lever) {
                if self.game.demo_end {
                    // Look down at the flat portal for the shot.
                    self.game.body.pitch = -0.3;
                    // pos is the ring centre: click every frame.
                    for (ox, oz) in [
                        (-1, -2), (0, -2), (1, -2),
                        (-2, -1), (-2, 0), (-2, 1),
                        (-1, 2), (0, 2), (1, 2),
                        (2, -1), (2, 0), (2, 1),
                    ] {
                        net.send(&ClientMessage::InteractBlock {
                            pos: BlockPos::new(pos.x + ox, pos.y, pos.z + oz),
                        });
                    }
                } else {
                    net.send(&ClientMessage::InteractBlock { pos });
                }
            }
            self.game.demo_toggled = true;
        }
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
        flush_sounds(&mut self.game);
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
        if self.game.connected && self.game.body.on_ground && self.game.screen_shake {
            let bob = self.game.bob_phase;
            let right_bob = physics::right_flat(self.game.body.yaw);
            eye += right_bob * (bob * 0.5).cos() * 0.028;
            eye.y += (bob).sin().abs() * 0.052;
        }
        let sneaking_view = self.game.connected
            && !self.game.flying
            && self.game.gamemode != GameMode::Spectator
            && self.game.keys.contains(&self.game.key_sneak);
        if sneaking_view {
            eye.y -= 0.09;
        }
        // Sprint FOV kick (modern-style: +8% while sprinting forward).
        {
            let sprinting = self.game.connected
                && (self.game.keys.contains(&self.game.key_sprint) || self.game.sprint_lock)
                && self.game.keys.contains(&self.game.key_forward);
            let target_fov = if sprinting && self.game.fov_effects { self.game.fov_deg * 1.08 } else { self.game.fov_deg };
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
        if !self.game.graphics_fancy {
            fog_far *= 0.6;
            fog_near = fog_near.min(fog_far * 0.7);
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
                    let (v, i) = render::build_player_mesh(&r.skin, r.pos, r.yaw, r.pitch, r.walk_phase, r.sneaking, false);
                    remote_meshes.push((id, v, i));
                }
            }
            // Mobs.
            Self::ensure_mob_visuals_for(gpu, &self.game.remote_mobs, &mut self.mob_visuals);
            let mut mob_meshes: Vec<(u32, Vec<Vertex>, Vec<u32>)> = Vec::new();
            for (id, m) in self.game.remote_mobs.iter() {
                if m.pos.distance(eye_v) > 160.0 {
                    continue;
                }
                let (v, i) = render::build_mob_mesh(m.kind, &m.skin, m.pos, m.yaw, m.walk_phase);
                mob_meshes.push((*id, v, i));
            }
            for (id, v, i) in &mob_meshes {
                if let Some(vis) = self.mob_visuals.get_mut(id) {
                    vis.mesh.upload(&gpu.device, &gpu.queue, v, i);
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
            // First-person arms (own skin; left only on modern editions).
            let mut arm_r_to_draw = false;
            let mut arm_l_to_draw = false;
            if self.game.gamemode != GameMode::Spectator && gpu.own_skin_bind.is_some() {
                let (v, i) = render::build_arm_mesh(
                    &self.game.own_skin,
                    eye_v,
                    right_v,
                    up_v,
                    forward,
                    self.game.swing,
                    false,
                );
                gpu.own_arm_mesh_r.upload(&gpu.device, &gpu.queue, &v, &i);
                arm_r_to_draw = true;
                if false && self.game.version.has_off_hand() {
                    let (v, i) = render::build_arm_mesh(
                        &self.game.own_skin,
                        eye_v,
                        right_v,
                        up_v,
                        forward,
                        self.game.swing,
                        true,
                    );
                    gpu.own_arm_mesh_l.upload(&gpu.device, &gpu.queue, &v, &i);
                    arm_l_to_draw = true;
                }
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
                for (id, _, _) in &mob_meshes {
                    if let Some(vis) = self.mob_visuals.get(id) {
                        if vis.mesh.index_count > 0 {
                            pass.set_bind_group(0, &vis.bind_group, &[]);
                            pass.set_vertex_buffer(0, vis.mesh.vertex_buffer.slice(..));
                            pass.set_index_buffer(vis.mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                            pass.draw_indexed(0..vis.mesh.index_count, 0, 0..1);
                        }
                    }
                }
                if arm_r_to_draw {
                    if let Some(bind) = &gpu.own_skin_bind {
                        pass.set_bind_group(0, bind, &[]);
                        pass.set_vertex_buffer(0, gpu.own_arm_mesh_r.vertex_buffer.slice(..));
                        pass.set_index_buffer(
                            gpu.own_arm_mesh_r.index_buffer.slice(..),
                            wgpu::IndexFormat::Uint32,
                        );
                        pass.draw_indexed(0..gpu.own_arm_mesh_r.index_count, 0, 0..1);
                    }
                }
                if arm_l_to_draw {
                    if let Some(bind) = &gpu.own_skin_bind {
                        pass.set_bind_group(0, bind, &[]);
                        pass.set_vertex_buffer(0, gpu.own_arm_mesh_l.vertex_buffer.slice(..));
                        pass.set_index_buffer(
                            gpu.own_arm_mesh_l.index_buffer.slice(..),
                            wgpu::IndexFormat::Uint32,
                        );
                        pass.draw_indexed(0..gpu.own_arm_mesh_l.index_count, 0, 0..1);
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

    fn ensure_mob_visuals_for(
        gpu: &Gpu,
        mobs: &HashMap<u32, RemoteMob>,
        visuals: &mut HashMap<u32, RemoteVisual>,
    ) {
        let ids: Vec<u32> = mobs
            .keys()
            .copied()
            .filter(|id| !visuals.contains_key(id))
            .collect();
        for id in ids {
            if let Some(m) = mobs.get(&id) {
                let bind = gpu.create_skin_bind(&m.skin);
                let mesh = DynamicMesh::new(&gpu.device, "mob");
                visuals.insert(id, RemoteVisual { mesh, bind_group: bind });
            }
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
