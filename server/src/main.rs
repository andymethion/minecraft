//! Dedicated server binary: `minecraft-server [options]`
//!
//! Options:
//!   --port <n>            listen port (default 25565)
//!   --seed <n>            world seed (default: random / saved world)
//!   --version <1.8.9|26.4> target edition (default 26.4)
//!   --mode <survival|creative|adventure|spectator>
//!   --hardcore            hardcore world (death = permanent spectator)
//!   --world <path>        world directory (default ./world)
//!   --view-distance <n>   chunk radius sent to players (default 5)
//!   --max-players <n>
//!   --motd <text>
//!   --no-lan              disable UDP LAN announcement
//!   --help

use minecraft_common::player::GameMode;
use minecraft_common::version::TargetVersion;
use minecraft_server::{serve, ServerConfig};
use std::path::PathBuf;

fn print_help() {
    println!(
        "minecraft-server — Rust Minecraft dedicated server\n\
         \nOPTIONS:\n\
         \x20 --port <n>             listen port (default 25565)\n\
         \x20 --seed <n>             world seed\n\
         \x20 --version <1.8.9|26.4>  target edition (default 26.4)\n\
         \x20 --mode <name>          survival|creative|adventure|spectator\n\
         \x20 --hardcore              hardcore world\n\
         \x20 --world <path>          world directory (default ./world)\n\
         \x20 --view-distance <n>     chunk radius (default 5)\n\
         \x20 --max-players <n>\n\
         \x20 --motd <text>\n\
         \x20 --no-lan                disable LAN announcement\n\
         \x20 --help"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cfg = ServerConfig::default();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let val = |offset: usize| -> String {
            args.get(i + offset).cloned().unwrap_or_default()
        };
        match a.as_str() {
            "--help" | "-h" => {
                print_help();
                return;
            }
            "--port" => {
                let p: u16 = val(1).parse().unwrap_or(25565);
                cfg.bind = format!("0.0.0.0:{p}");
                i += 2;
            }
            "--seed" => {
                cfg.seed = val(1).parse().ok();
                i += 2;
            }
            "--version" => {
                cfg.version = TargetVersion::parse(&val(1)).unwrap_or(TargetVersion::Modern264);
                i += 2;
            }
            "--mode" => {
                cfg.gamemode = GameMode::parse(&val(1)).unwrap_or(GameMode::Survival);
                i += 2;
            }
            "--hardcore" => {
                cfg.hardcore = true;
                // Hardcore is survival-based by definition.
                if cfg.gamemode != GameMode::Spectator {
                    cfg.gamemode = GameMode::Survival;
                }
                i += 1;
            }
            "--world" => {
                cfg.world_path = PathBuf::from(val(1));
                i += 2;
            }
            "--view-distance" => {
                cfg.view_distance = val(1).parse().unwrap_or(5);
                i += 2;
            }
            "--max-players" => {
                cfg.max_players = val(1).parse().unwrap_or(20);
                i += 2;
            }
            "--motd" => {
                cfg.motd = val(1);
                i += 2;
            }
            "--no-lan" => {
                cfg.lan_announce = false;
                i += 1;
            }
            other => {
                eprintln!("unknown option: {other} (try --help)");
                i += 1;
            }
        }
    }

    match serve(cfg) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("[server] fatal: {e}");
            std::process::exit(1);
        }
    }
}
