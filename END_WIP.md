# WIP — End dimension slice (paused 2026-12-23, resume here)

Branch: `v1` (never touch `main`). Last pushed commit: `9ccfad4`
(v1.15 crafting table). Everything below is **uncommitted** in the
working tree (9 modified files, ~+638/−118). Do not start over;
finish the verification steps at the bottom, then commit in English
(suggested message at the end) and push `origin v1`.

Context rules that never change: game/README/commits in English
(the user speaks French), vanilla Java UI/UX parity, only intended
differences are performance optimizations and the authoritative
anti-cheat multiplayer.

## What is implemented (compiles: server + client + common)

### Common
- `common/src/block.rs`: new ids `END_STONE=54`,
  `END_PORTAL_FRAME=55`, `END_PORTAL_FRAME_EYE=56`, `END_PORTAL=57`,
  `ITEM_EYE_OF_ENDER=1030`. Legacy ids: frame 120, end stone 121,
  end portal 122, eye 381. Tiles: `end_stone`, `end_portal_frame`,
  `end_portal`.
- `common/src/entity.rs`: `MobKind::EnderDragon = 7` (label
  "Ender Dragon", health 200, half_width 2.5, height 3.0, speed 2.0,
  xp 0, no drops, `hostile()` stays false so circling logic is
  special-cased). Roundtrip test list updated.
- `common/src/world.rs`: `World.end: bool` next to `nether`;
  `ensure_chunk` dispatches end → nether → overworld.
- `common/src/worldgen.rs`: `end_seed(seed) = seed ^ 0x454e_4450_4f52`;
  `end_pillars()` (10 pillars: angle i*36°+0.35, radius
  44+(i*37)%29, top 76+(i*13)%4*10); `generate_end_chunk` (main island
  radius ≤108, dome height 46 meantop ~54-66, flattened arena r<30
  ~54, sparse caves, bedrock at y=0, pillar columns: BEDROCK foot
  y=44, STONE_BRICKS shaft to top).
- `common/src/textures.rs`: base colors + generated patterns for
  `end_stone`, `end_portal_frame`, `end_portal` (dark navy speckled).

### Server (`server/src/lib.rs`, `server/src/vanilla26.rs`)
- Dimension id for the End is **1** (overworld 0, nether -1).
  `Engine.end: Option<World>` loaded from `<world>/end/world.dat`
  (`MCC1`-style is furnaces/chests; worlds use World::save/load),
  saved in `save_world`, created lazily in `dimension_world_mut(1)`
  with `end_seed`, gamemode/hardcore copied like the Nether.
  `world_for(1)`, redstone recompute dims `[0,-1,1]`.
- `ensure_end_features` (free fn in lib.rs): idempotent — returns
  early if `(0,61,0)` is already `END_PORTAL` (so player edits on
  reload are respected). Builds arrival obsidian platform
  x 98..=102, z −2..=2 at y=49 (clears y=50,51) and the return-portal
  fountain: BEDROCK pillar x0/z0 y44..60, 5×5 BEDROCK rim at y=61 with
  3×3 `END_PORTAL` inside.
- `ensure_end_dragon`: spawns one `EnderDragon` MobUnit at
  (24.5, 72, 0.5) dim 1 the first time the End is materialized;
  broadcasts EntitySpawn in dim 1. Dragon never despawns.
- Dragon movement in `tick_entities`: special-cased before normal AI —
  circles center at radius 36, y = 74 + sin(tick*0.05)*4, angle =
  tick*0.01, step 0.45/tick, yaw from velocity, no physics/despawn/
  damage. **Basics only: no attacks, no crystals, no death portal.**
- Mob tick world refs generalized for dim 1 (two spots used inline
  `if mdim == -1 {...} else {...}` ternaries; spawning section treats
  dim 1 as never dry-land so no random End mobs).
- Portal standing in `tick_simulation`: feet/eye block `END_PORTAL`
  also counts; threshold 20 ticks for End (80 for Nether);
  `travel_pids: Vec<(u32, bool)>` (pid, is_end_portal);
  `travel_player(pid, end_portal)`:
  - End portal in overworld → dim 1, dest (100.5, 50.0, 0.5) on the
    platform, arrival yaw π/2.
  - End portal in the End → dim 0, dest = overworld `spawn_point()`.
  - Nether logic untouched (else branch reuses the old code).
  - System texts: "You arrived in the End." etc.
- Eye ignition in `handle_interact`: `END_PORTAL_FRAME` /
  `END_PORTAL_FRAME_EYE` added to the interactable matches. Clicking an
  empty frame with Eye of Ender selected (or Creative — same documented
  exception as flint & steel) consumes the eye in Survival
  (`inventory.take_one`), sets `END_PORTAL_FRAME_EYE`, broadcasts, then
  `try_activate_end_portal`: tries all 12 ring offsets
  (`END_PORTAL_RING` const near `ensure_end_features`); when all 12 are
  eye-filled and the 3×3 interior is AIR, fills it with `END_PORTAL`.
- `prune_end_portals_near`: when a frame/eye block is broken, any
  candidate center whose ring is incomplete loses its interior portal
  blocks. Wired in `handle_finish_mining` next to the obsidian prune.
  Filled frame drops `ITEM_EYE_OF_ENDER` in survival. Mining
  `END_PORTAL` directly is refused (like `NETHER_PORTAL`).
- Vanilla 26.4: state ids END_PORTAL=8180, FRAME_EYE=8181, FRAME=8185,
  END_STONE=8189; item ids frame=398, end stone=399, eye=1055; dragon
  entity type=41; login/respawn dim mapping 1 → type 2
  `minecraft:the_end`; chunk biome param changed bool→i32
  (0 plains / 1 nether_wastes / 2 the_end), caller updated.

### Client (`client/src/main.rs`, `client/src/render.rs`)
- `DimensionChange` handler: dim 1 → `end_seed(join_seed)`,
  `w.end = true` (mirror world per dimension already existed).
- Render: `END_PORTAL` meshed as a flat thin plane (BoxSpec y
  0.4375..0.5625, tile `end_portal`); dragon arms in the two exhaustive
  matches (dark base color, purple eyes); body model uses the generic
  quadruped-ish `_` arm scaled by kind dims (3.0 height — big dark
  blob, acceptable basics).
- Screenshot demo `MC_SCREENSHOT_SCREEN=endportal` (`demo_end` flag):
  builds a horizontal ring ahead of spawn. Current state of the demo
  code (just changed, **not yet verified** — a capture was running when
  paused, see below): ring centre at `col(4)`; platform level computed
  from the mirrored world (`cur_world()` tops scanned
  y ∈ [feet.y−6, feet.y+3] over the 5×5), stone-filled up to the max
  top, frames placed at `end_frame_y = platform_y + 1` far-to-near
  (dv descending) with reach gate 6.4; on toggle it pitches the camera
  (`body.pitch = -0.3`) and sends `InteractBlock` for all 12 frames
  around the stored centre (`demo_lever`).

## Verified so far
- `cargo build -p minecraft-server -p minecraft-client` OK.
- `cargo test -p minecraft-common` OK (32 tests).
- Existing integration tests still pass untouched:
  `cargo test -p minecraft-server --test smoke` OK (64 s), plus
  furnace/chest/crafting/vanilla189/vanilla264 were green before this
  slice (rerun in final verification).
- Screenshot iterations (seed 42, creative): earlier captures showed
  eyed frames placing near spawn but far frames failing on slope
  (occupied / LOS / no-support rejects under `RS_DEBUG=1`). The demo
  was then changed to the adaptive platform above. **Update after
  pausing:** that last capture finished on its own with exit 139
  (segfault at shutdown, second time on this scene; clean reruns
  without RS_DEBUG exited 0 earlier) and **0 interact logs** — with
  the adaptive platform most frame placements were LOS-rejected
  (see `/tmp/opencode/shots/rs-end.log`), so activation did not
  complete in that run. Resume step 1 must fix the demo placement
  order/LOS (e.g. send frames in an order whose support face points
  stay visible from the eye, or accept the earlier col(3) framing
  which did place eyed frames) and recapture. The command was:
  `RS_DEBUG=1 MC_SCREENSHOT=/tmp/opencode/shots/rs-end.png MC_SCREENSHOT_FRAMES=1200 MC_SCREENSHOT_SCREEN=endportal timeout 60s ./target/debug/minecraft-client --solo --mode creative --seed 42 --username DevTest`).
  One earlier run segfaulted once at shutdown after saving (flaky
  wgpu teardown; clean reruns exited 0 — rerun if it recurs).

## Remaining steps (in order)
1. **Verify the demo screenshot**: rerun the command above if the
   paused capture is missing/stale. Success = framebuffer PNG shows
   the eyed ring and dark portal plane (debug HUD line
   "End Portal Frame (with Eye)" helps). Check
   `grep -c '\[interact\] pid' /tmp/opencode/shots/rs-end.log` ≈ 12 and
   few place-rejects. If far frames still fail, print the demo's
   computed tops/platform_y (temporary eprintln) and adjust.
2. **Smoke test End segment** (append inside
   `server/tests/smoke.rs` after the Nether return segment, before the
   second-player part; helpers `try_place_f`, `break_block`,
   `send_idle`, `feet`, `/tp` chat already exist there):
   - Track `my_pos` from Correction in the nether-return read loop
     (currently not tracked — patch that loop), recompute `feet`.
   - Flatten a 5×5 platform like the nether segment does for its row
     (break blocks above platform level, fill stone to `feet.y−1`,
     candidate centres via `terrain_height(4242, ...)` equality scan,
     teleport above the candidate first).
   - Place the 12 `END_PORTAL_FRAME` ring cells at `feet.y` (above the
     platform), `InteractBlock` each (creative eye exception) →
     expect `END_PORTAL_FRAME_EYE` updates and finally `END_PORTAL` at
     the centre.
   - `/tp` into the centre, expect `DimensionChange { dimension: 1 }`,
     a Correction near (100.5, 50, 0.5), and ChunkData; deserialize
     chunks (`Chunk::deserialize`) and assert END_STONE + OBSIDIAN seen.
   - `/tp 0 66 0`, expect chunk (0,0) data containing BEDROCK and
     END_PORTAL (return fountain), and ideally an `EntitySpawn` with
     kind 7 (dragon) once chunk (0,0) streams.
   - Fall into the return portal (tp to (0,62,0) then idle) → expect
     `DimensionChange { dimension: 0 }`.
3. **Full verification**: `cargo test --workspace` (expect 47+ tests;
   smoke will grow), `cargo build --release -p minecraft-client
   -p minecraft-server`, accent grep audit (only pre-existing language
   endonyms / middle dots in client/src/main.rs are expected).
4. **README**: update the adapter paragraph (End dimension now exists:
   eye ignition, island/pillars/return portal, dragon circling basics,
   no dragon fight yet) and the "Planned next" line (End dragon fight,
   custom-client chest/crafting GUIs, projectiles...). Remove/adjust
   any "no End" wording.
5. **Commit** on `v1` only, message file via `-F` (avoid literal `\n`
   issues), push `origin v1`, never touch `main`. Suggested subject:
   `v1.16: the End dimension (eye portal, island arena, dragon basics)`
   with body describing: dimension 1 worlds + persistence
   (`end/world.dat`), frame/eye ignition + pruning, fixed-coordinate
   travel (platform in, spawn out), island gen + pillars + fountain,
   circling dragon entity (no fight yet), vanilla 26.4 dim/biome/state
   mappings, client mirror + endportal demo, and the integration-test +
   screenshot verification.

## Known limitations to state honestly in the final answer/commit
- No dragon fight (no crystals, no dragon attacks/death, no exit
  portal activation on kill), no End cities/outer islands, no chorus.
- End portal travel threshold 20 ticks (documented simplification).
- Demo screenshot only proves the overworld portal; dragon rendering
  is a scaled generic model.
- Still no demonstrated connection from a real vanilla client
  (raw-packet tests only), same as previous slices.
