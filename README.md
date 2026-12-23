# Minecraft — Rust Edition (v1)

A clean-room reimplementation of Minecraft Java Edition in Rust.
The UI/UX follows stock vanilla Minecraft (title screen with
panorama, Select World / Create New World, Play Multiplayer,
Options, HUD, inventory, pause and death screens). The only
intentional differences are the ones that fix Java Edition's
existing defects:

* **Performance** — native Rust engine (wgpu), face-culled chunk
  meshing with per-vertex ambient occlusion, palette/RLE chunk
  compression, a world file that stores only player edits (KB, not
  hundreds of MB), vsync-capped rendering, and a server whose hot
  loop avoids per-player allocation storms.
* **Multiplayer integrity** — one authoritative server simulation:
  clients send movement *intent* and interaction *requests*; the
  server re-simulates physics with the shared code and validates
  reach, line of sight, mining time and item possession. Fly,
  speed, instabreak and duplication cheats are rejected by
  construction, and repeat offenders are kicked.

Target editions: **1.8.9** (protocol 47, resource-pack format 1)
and **26.4 "Deep Freeze"** (protocol 778, data version 5136,
resource-pack format 104). Edition constants and the gameplay
differences that follow from them (modern attack cooldown, gated
registries, legacy vs modern pack layouts, 26.4 ice-cave content)
live in `common/src/version.rs`. Networking between our client and
our server uses a custom binary protocol (`common/src/protocol.rs`).
Vanilla wire-protocol adapters live in the server on the same
listener (detected from the handshake packet, ahead of our custom
framing): **1.8.9** (`server/src/vanilla.rs`) and **26.4**
(`server/src/vanilla26.rs`). Offline login, status/ping, chunk
data, movement, digging/placement, chat and keepalive are
translated to/from the shared authoritative simulation, so stock
1.8.9 and 26.4 clients can join. The 26.4 adapter speaks the
modern state machine (Login -> Configuration with known-packs
negotiation and synchronized registries -> Play), vanilla global
block-state/item/entity palettes, paletted chunk sections with
light data, container-content inventory sync, and
Synchronize Player Position teleports. Both adapters translate
the furnace and chest GUIs (Open Window/Screen, Window Items /
Container Content and Slot, Window Property) and container
clicks (left/right/shift/number-key) onto the shared internal
slot model, so vanilla clients can smelt and store items
server-authoritatively; creative-menu slot packets are honored
for creative players only. Chest contents persist per position
(`chests.dat`) and go to the breaker in survival. The 2x2
crafting grid is authoritative too: the result slot is derived
by shaped-pattern matching and clicking it consumes the grid
ingredients. The 3x3 crafting table works the same way (result
derived by shaped matching over the full grid; closing the GUI
returns the ingredients to the player inventory in this build).
Known limits: drag and double-click are resync-only, and
oriented block states use the vanilla default-state palette
entry.

## Layout

```
common/   shared engine: editions, block registry, deterministic terrain,
          voxel physics, protocol, anti-cheat helpers, skins, the
          embedded Faithful 32x default textures, resource-pack loading,
          diff-only world persistence (gamemode/hardcore persist too)
client/   wgpu client + egui: vanilla-style screens & HUD, fixed-step
          movement prediction identical to the server's, chunk meshing,
          skin-textured player models, internal framebuffer screenshots
          for visual verification (MC_SCREENSHOT=path.png)
server/   headless authoritative server (also embedded in the client
          for singleplayer): 20 TPS tick, validated interactions,
          server-owned inventories, chat/commands, autosave, LAN
          announcement over UDP
```

Singleplayer *is* local multiplayer: the client runs the server
crate on a loopback port and connects to it, so both modes share
one code path and one anti-cheat surface.

## Run

```sh
# Singleplayer (embedded server) — or just launch and use the menus
cargo run -p minecraft-client -- --solo --mode creative --seed 42

# Dedicated server, then connect from another terminal/machine
cargo run -p minecraft-server -- --port 25565 --seed 42 --mode survival
cargo run -p minecraft-client -- --connect 127.0.0.1:25565 --username Andy

# Screenshot (visual verification): MC_SCREENSHOT=/tmp/shot.png \
#   MC_SCREENSHOT_FRAMES=180 MC_SCREENSHOT_SCREEN=title ./target/debug/minecraft-client
```

Client options: `--connect host:port`, `--solo`, `--username NAME`,
`--seed N`, `--version 1.8.9|26.4`, `--mode survival|creative|adventure|spectator`,
`--hardcore`, `--skin skin.png`, `--pack pack.zip`, `--render-distance N`.

Server options: `--port`, `--seed`, `--version`, `--mode`, `--hardcore`,
`--world DIR`, `--view-distance N`, `--max-players N`, `--motd TEXT`, `--no-lan`.

Controls: WASD + mouse, Space jump (double-tap to fly in Creative),
Shift sneak/fly down, Ctrl (or double-tap W) sprint, wheel/1-9 hotbar,
left click mine, right click place, **E** inventory, **T** chat,
**Esc** game menu, **F3** debug overlay. Chat commands: `/spawn`,
and for operators `/gamemode <mode>`, `/tp x y z`.

## Game modes

Survival (health, hunger, fall damage, timed mining), Creative
(flight, instant break, infinite blocks), Adventure (no breaking),
Spectator (noclip flight, no interaction). **Hardcore** is a flag on
survival, not a mode: first death is permanent spectator.

## Skins & resource packs

* **Skins**: PNG files in the classic 64x32 layout or the modern
  64x64 layout (HD skins are downscaled). Pass `--skin face.png` or
  set it in Options. The client sends the PNG in its hello packet
  and the server relays it to everyone else; skins are cosmetic
  data only, never proof of identity in offline mode.
* **Resource packs**: `.zip` files or folders with `pack.mcmeta`,
  legacy 1.8.9 (`textures/blocks/`) and modern (`textures/block/`)
  layouts. Drop a pack (e.g. Faithful 32x) into `./resourcepacks/`
  and it overrides the default per tile.
* **Default pack**: the embedded subset of the official
  **Faithful 32x** pack covering this engine's block registry
  (see `common/src/faithful.rs`). Grass and leaves are composited
  and tinted in-engine the way the game does (Faithful ships them
  grayscale). Tiles absent from Faithful (26.4 additions) fall
  back to procedurally generated textures.

Default textures: **Faithful 32x** by the Faithful Resource Pack
team — https://faithfulpack.net (Faithful License v4; copy in
`resourcepacks/default-faithful32/LICENSE.txt`).

## Anti-cheat & performance notes (v1)

* Physics is shared bit-for-bit between client prediction and
  server simulation. Clients report a claimed position; mismatches
  beyond tolerance (2.5 blocks) draw an authoritative correction
  and count as violations (kick after repeated offenses).
* Mining is timed server-side; placing checks support block,
  reach, line of sight and actual item possession in survival.
  Chat and block actions are rate-limited; analog inputs are
  clamped to [-1, 1] so tampered clients cannot exceed legal speeds.
* Terrain regenerates deterministically from the seed; saved
  worlds store only player edits plus seed/mode/hardcore.

## Status & roadmap

V1 is playable: deterministic terrain (temperate/hot/frozen
biomes, caves, trees, ores — including 26.4 Deep Freeze ice-cave
blocks in the modern edition), day/night cycle, swimming, fall
damage, health/hunger, LAN + internet multiplayer with UDP
discovery, skin/resource-pack compatibility, and the vanilla
menu/HUD flow. Three dimensions are playable: the Overworld,
the Nether (obsidian portals, /8 coordinate mapping), and the
End (Eye-of-Ender frame portals to a fixed obsidian platform,
end-stone island with obsidian pillars, a return-portal
fountain, and the dragon circling the arena — basics only, no
dragon fight yet).

Planned next: the dragon fight (crystals, attacks, exit
portal), chest/crafting GUIs in the custom client, projectiles,
full model JSON interpretation for packs, Microsoft account
authentication for online mode, greedy meshing.

## Tests

```sh
cargo test   # engine unit tests + a real TCP handshake/chunk/second-player integration test
```

Legal note: independent clean-room reimplementation; no Mojang
assets are bundled (the default Faithful subset is included under
the Faithful License above). "Minecraft" is a trademark of Mojang AB/Microsoft.
Not affiliated with Mojang or Microsoft.
