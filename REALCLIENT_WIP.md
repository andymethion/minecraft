# WIP — Real vanilla 1.8.9 client connection (paused 2026-12-23)

Branch `v1`, last commits: `8d4d2ae` v1.16 (End) then this WIP
commit. Goal of the slice: prove a **real Minecraft Java 1.8.9
client** (official Mojang jar) can connect to our server and
play, and fix every incompatibility it exposes. Raw-packet tests
alone had encoded several wrong assumptions (see "Fixed" below).

## Environment that works (all under /tmp/opencode/vanilla-real/)
- Temurin JRE 8: `jdk8u514-b01-jre/` (client needs Java 8;
  system Java 25 crashes old LWJGL2). JDK 8 also present
  (`jdk8u514-b01/`) for javac.
- Official 1.8.9 client jar + libraries + assets downloaded from
  Mojang piston manifests (`download.py` there; assets index 1.8,
  734 objects). Client jar is Mojang's, for testing only — do not
  commit any of it.
- Display: system XWayland (`:0`) crashes LWJGL2
  (`LinuxDisplay.getAvailableDisplayModes` AIOOBE). Working setup:
  extracted Fedora Xvfb 21 (`usr/bin/Xvfb` from the rpm in that
  dir) on **:99**, PLUS our extracted `xrandr` binary copied to
  `bin/xrandr` and prepended to PATH — LWJGL2 parses `xrandr`
  command output for screen names and crashes if it finds none.
  `LIBGL_ALWAYS_SOFTWARE=1` for llvmpipe GLX.
- LWJGL natives extracted to `natives/`; pass
  `-Djava.library.path=.../natives`. Classpath: client jar +
  libs/*.jar **excluding lwjgl 2.9.2** jars (2.9.4 only).
- `--gameDirectory` is ignored by 1.8.9 Main: run the client with
  cwd = `gamedir/` (options.txt there already has
  `pauseOnLostFocus:false` so Xvfb focus loss doesn't open the
  pause menu).
- `run_demo2.sh` there: starts our server on 25599, launches the
  client with quick-connect (`--server 127.0.0.1 --port 25599`,
  `--username VanillaReal --uuid 1234... --accessToken 0
  --userType legacy`), focuses the window with xdotool (extracted
  rpm in `usr/bin/xdotool`), sends F3/F2, screenshots the Xvfb
  root with ImageMagick `import`. `run_demo.sh` is the simpler
  variant (root shot only). `probe189.py` is a raw-python client
  that dumps server packets/chunks for offline decoding.

## Bugs found by the real client and FIXED in this commit
1. **Login Success (1.8.9)**: UUID is a dashed 36-char **string**,
   not 16 raw bytes. Raw test updated accordingly.
2. **JoinGame (S01)**: real layout is eid, dimension-type byte
   with hardcore bit 0x08, dimension id byte, gamemode byte,
   maxPlayers byte, difficulty **string** ("NORMAL"),
   reducedDebug bool. Our old layout made the client read
   dimension type = End from the gamemode byte.
3. **Respawn (S07)**: dimension id int, gamemode byte,
   dimension-type byte, difficulty string. Fixed likewise.
4. **ChunkData (S21)**: 1.8.9 wire format is NOT paletted. It is
   per section in mask: 4096 little-endian u16 global block-state
   ids (`blockId<<4|meta`), then all block-light arrays (2048 ea),
   then sky-light arrays (2048 ea, absent when the dimension has
   no skylight, i.e. Nether), then the 256-byte biome array —
   all inside the varint-sized byte array. Encoder rewritten in
   `server/src/vanilla.rs` (`chunk_data_packet(cx,cz,chunk,dim)`);
   26.4 chunk path unchanged (its biome param was already i32).
   Verified against the decompiled client (`go.java` S21 +
   `amy.java` Chunk.a) and a python probe decoding live packets.
5. **SpawnMob/SpawnPlayer metadata**: a bare 0x7F terminator makes
   the client's metadata reader return null and its handler NPE
   (`fn.a()` dereferences the watcher). Real servers always send
   at least the shared-flags entry (index 0, type 0, value 0);
   we now send `[0x00, 0x00, 0x7F]`. This was the repeated
   "Error executing task" spam (24x) in the client log.
6. **EntityMove flood**: server broadcast an EntityMove for every
   mob every tick even when idle (~2000/s with debug logging
   making the tick loop spiral). Now gated on actual
   position/yaw change in `tick_entities`. (RS_DEBUG-gated
   `[vanilla189-out]`/`[dbg-pos]` logs were added to the server
   and are kept, gated.)

## Current status (where it stopped)
- Real client **connects and joins**: server log
  `VanillaReal joined (edition 1.8.9, player)`, client log
  `[CHAT] VanillaReal joined the game`, zero "Error executing
  task" after fix 5.
- **Remaining bug**: in the live client the player falls through
  the world (F3 screenshot via xdotool: XYZ ~764/49/78 after
  drifting east while falling, Light 0, Biome: Deep Ocean,
  MultiplayerChunkCache 132 — chunks arrive but sections behave
  as air/no collision). Client also drifts east for unknown
  reasons (stuck-key or intent-derivation artifact — server
  dbg-pos showed pos jump (64.5,74,64.5) → (94.7,74,74.7) then
  constant hover at y=74.0001 vel=0 ground=false).
- Ruled out: wire layout (python probe decodes grouped format,
  sizes exact, sections contain stone/grass/bedrock ids);
  state-id space (Java harness `Probe.java` with the real jar:
  after invoking `afh.S()` = registerBlocks, ids 0/16/32/48/80/
  112/144/176/208/272/288/384/1280/736/1024 all resolve —
  `id<<4|meta` confirmed from decompiled `afh`/`ct`).
- Suspects to check next:
  a) Control experiment (not yet done): run the **official
     1.8.9 server jar** (URL in the version manifest:
     `downloads.server`, ~8 MB) on the same Xvfb/display setup
     and screenshot the real client in it. If terrain renders
     there, diff its chunk bytes (python probe) against ours
     field-by-field. If it also falls, it's our Xvfb/LWJGL
     environment, not the encoder.
  b) Re-read decompiled `amy.a(byte[],int,boolean)` once more
     for a subtlety (e.g. sections iterated from a different
     base, or `g()` returning a converted copy in some path).
  c) Check whether the client receives a *second* ChunkData for
     the spawn chunk with groundUp=false/empty mask that clears
     sections (server only streams each chunk once via
     sent_chunks, but verify with the python probe by logging
     every 0x21 for 30 s).
  d) The eastward drift: check LWJGL keyboard state on Xvfb
     (maybe a stuck key from xdotool F3), and the server's
     vanilla intent derivation from client deltas
     (`tick_simulation`): a falling client produces
     fly_down intent, server creative flying hovers — the
     drift may be the correction/intent feedback loop, not
     client input.

## Exact commands to resume
```sh
# server + client + F3/F2 screenshots (from repo root):
bash /tmp/opencode/vanilla-real/run_demo2.sh
# raw packet probe against a fresh server on 25600:
python3 /tmp/opencode/vanilla-real/probe189.py
# registry harness:
cd /tmp/opencode/vanilla-real && ./jdk8u514-b01/bin/javac Probe.java \
  && ./jdk8u514-b01-jre/bin/java Probe
```
Decompiled client sources (CFR) are in
`/tmp/opencode/vanilla-real/decomp189/` (`go.java` = S21 chunk,
`amy.java` = Chunk, `amz.java` = ChunkSection, `gt.java` =
JoinGame, `he.java` = Respawn, `jg.java` = LoginSuccess,
`fn.java` = SpawnMob, `pz.java` = DataWatcher, `afh.java` =
Block, `ct.java` = state registry, `bcy.java` = play handler).
CFR jar: `cfr.jar` in the same dir. Line numbers in CFR output
drift from runtime lines — trust method signatures over lines.

## After the client renders terrain
1. Re-screenshot via run_demo2 (F3 overlay should show surface
   XYZ ~74, Light 15 sky, Plains biome).
2. Extend `server/tests/vanilla189.rs` chunk assertions to the
   grouped layout (sizes per section type) so regressions are
   caught without a real client.
3. Full workspace tests + release build, README note (real
   1.8.9 client verified), commit `v1.17` on `v1` and push.
   Never commit anything from /tmp/opencode/vanilla-real/
   (Mojang jars/assets are not ours to redistribute).
