use minecraft_common::player::GameMode;
use minecraft_common::protocol::{decode_server, encode_client, read_frame, write_frame, ClientMessage, ServerMessage};
use minecraft_common::version::TargetVersion;
use minecraft_server::{serve_with_ready, ServerConfig};
use std::io::Write;
use std::net::TcpStream;
use std::sync::mpsc::channel;
use std::time::Duration;

#[test]
fn server_handshake_and_chunks() {
    let dir = std::env::temp_dir().join(format!("mc-rust-smoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = ServerConfig::default();
    cfg.bind = "127.0.0.1:0".into();
    cfg.seed = Some(4242);
    cfg.version = TargetVersion::Modern264;
    cfg.gamemode = GameMode::Creative;
    cfg.world_path = dir;
    cfg.view_distance = 1;
    cfg.lan_announce = false;
    cfg.owner = Some("Tester".into());

    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = serve_with_ready(cfg, Some(tx));
    });
    let addr = rx.recv_timeout(Duration::from_secs(10)).expect("server ready");

    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let hello = encode_client(&ClientMessage::Hello {
        username: "Tester".into(),
        version: TargetVersion::Modern264,
        skin_png: vec![],
    });
    write_frame(&mut stream, &hello).unwrap();
    stream.flush().unwrap();

    let mut saw_welcome = false;
    let mut my_id = 0u32;
    let mut my_pos = minecraft_common::Vec3::ZERO;
    let mut spawn_saved = minecraft_common::Vec3::ZERO;
    let mut chunks = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline && (!saw_welcome || chunks < 3) {
        let frame = read_frame(&mut stream).expect("frame").expect("server closed");
        match decode_server(&frame).unwrap() {
            ServerMessage::Welcome { player_id, seed, gamemode, spawn, .. } => {
                my_id = player_id;
                my_pos = spawn;
                spawn_saved = spawn;
                assert_eq!(seed, 4242);
                assert_eq!(gamemode, GameMode::Creative);
                saw_welcome = true;
            }
            ServerMessage::ChunkData { .. } => chunks += 1,
            ServerMessage::Kick { reason } => panic!("kicked: {reason}"),
            _ => {}
        }
    }
    assert!(saw_welcome, "never received Welcome");
    assert!(chunks >= 3, "received only {chunks} chunks");

    // Movement intent must be accepted without disconnecting us.
    let mv = encode_client(&ClientMessage::MoveInput {
        seq: 1,
        forward: 1.0,
        strafe: 0.0,
        jump: false,
        sneak: false,
        sprint: false,
        fly_up: false,
        fly_down: false,
        fly_toggle: false,
        yaw: 0.0,
        pitch: 0.0,
        client_pos: minecraft_common::Vec3::new(0.5, 80.0, 0.5),
    });
    write_frame(&mut stream, &mv).unwrap();
    stream.flush().unwrap();

    // Mobs: wait for a spawn near the player, fly to it with
    // movement intent (creative flight), then attack it to death.
    let mut mob_id: Option<u32> = None;
    let mut mob_pos = minecraft_common::Vec3::ZERO;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while mob_id.is_none() && std::time::Instant::now() < deadline {
        let frame = read_frame(&mut stream).expect("frame").expect("server closed");
        if let ServerMessage::EntitySpawn { entity_id, pos, .. } = decode_server(&frame).unwrap() {
            mob_id = Some(entity_id);
            mob_pos = pos;
        }
    }
    let mob_id = mob_id.expect("a mob should spawn near the player");
    let mut mob_dead = false;
    for _ in 0..400 {
        if mob_dead {
            break;
        }
        let to_mob = mob_pos - my_pos;
        let dist = to_mob.length();
        let yaw = (-to_mob.x).atan2(-to_mob.z);
        if dist > 4.0 {
            let mv = encode_client(&ClientMessage::MoveInput {
                seq: 100,
                forward: 1.0,
                strafe: 0.0,
                jump: false,
                sneak: false,
                sprint: true,
                fly_up: dist > 6.0 && to_mob.y > 1.0,
                fly_down: to_mob.y < -1.0,
                fly_toggle: false,
                yaw,
                pitch: 0.0,
                client_pos: my_pos,
            });
            write_frame(&mut stream, &mv).unwrap();
        } else {
            let atk = encode_client(&ClientMessage::AttackEntity { entity_id: mob_id });
            write_frame(&mut stream, &atk).unwrap();
        }
        stream.flush().unwrap();
        let frame = read_frame(&mut stream).expect("frame").expect("server closed");
        match decode_server(&frame).unwrap() {
            ServerMessage::EntityMove { entity_id, pos, .. } if entity_id == mob_id => {
                mob_pos = pos;
            }
            ServerMessage::EntityDespawn { entity_id } if entity_id == mob_id => {
                mob_dead = true;
            }
            ServerMessage::PlayerMoved { player_id, pos, .. } if player_id == my_id => {
                my_pos = pos;
            }
            _ => {}
        }
    }
    assert!(mob_dead, "mob survived the approach+attack loop");

    // Crafting (creative: no ingredient consumption, output is granted).
    let craft = encode_client(&ClientMessage::Craft { recipe_id: 3 }); // sticks
    write_frame(&mut stream, &craft).unwrap();
    stream.flush().unwrap();
    let mut got_sticks = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !got_sticks && std::time::Instant::now() < deadline {
        let frame = read_frame(&mut stream).expect("frame").expect("server closed");
        if let ServerMessage::InventorySync { inventory, .. } = decode_server(&frame).unwrap() {
            if inventory.count_of(minecraft_common::block::ITEM_STICK) > 0 {
                got_sticks = true;
            }
        }
    }
    assert!(got_sticks, "crafting sticks did not reach the client inventory");

    // Furnace: place one in creative, open it, load cobble + plank
    // fuel via slot swaps, and wait for smelted stone in the output.
    {
        use minecraft_common::block as b;
        use minecraft_common::world::BlockPos;
        // Teleport back to spawn (Correction confirms arrival), then
        // try candidate cells around the player until one converts.
        let tp = encode_client(&ClientMessage::Chat {
            text: format!(
                "/tp {} {} {}",
                spawn_saved.x,
                spawn_saved.y + 1.0,
                spawn_saved.z
            ),
        });
        write_frame(&mut stream, &tp).unwrap();
        stream.flush().unwrap();
        let tp_target = minecraft_common::Vec3::new(spawn_saved.x, spawn_saved.y + 1.0, spawn_saved.z);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let frame = read_frame(&mut stream).expect("frame").expect("server closed");
            if let ServerMessage::Correction { pos, .. } = decode_server(&frame).unwrap() {
                my_pos = pos;
                if pos.distance(tp_target) < 0.01 {
                    break;
                }
            }
        }
        // Park the server-side intent at idle so the player doesn't
        // keep flying (and doesn't trip mismatch violations).
        let idle = encode_client(&ClientMessage::MoveInput {
            seq: 900,
            forward: 0.0,
            strafe: 0.0,
            jump: false,
            sneak: false,
            sprint: false,
            fly_up: false,
            fly_down: false,
            fly_toggle: false,
            yaw: 0.0,
            pitch: 0.0,
            client_pos: my_pos,
        });
        write_frame(&mut stream, &idle).unwrap();
        stream.flush().unwrap();
        let feet = BlockPos::new(
            my_pos.x.floor() as i32,
            my_pos.y.floor() as i32,
            my_pos.z.floor() as i32,
        );
        stream.set_read_timeout(Some(Duration::from_millis(700))).unwrap();
        let mut placed = false;
        let mut fpos = BlockPos::new(feet.x + 2, feet.y, feet.z);
        'outer: for (dx, dz) in [(2, 0), (-2, 0), (0, 2), (0, -2), (3, 0), (-3, 0), (0, 3), (0, -3), (2, 2), (-2, -2)] {
            for dy in [0, -1, 1, -2, 2] {
                fpos = BlockPos::new(feet.x + dx, feet.y + dy, feet.z + dz);
                let place = encode_client(&ClientMessage::PlaceBlock {
                    pos: fpos,
                    face: 1,
                    block_id: b::FURNACE,
                });
                let idle = encode_client(&ClientMessage::MoveInput {
                    seq: 901,
                    forward: 0.0,
                    strafe: 0.0,
                    jump: false,
                    sneak: false,
                    sprint: false,
                    fly_up: false,
                    fly_down: false,
                    fly_toggle: false,
                    yaw: 0.0,
                    pitch: 0.0,
                    client_pos: my_pos,
                });
                write_frame(&mut stream, &idle).unwrap();
                write_frame(&mut stream, &place).unwrap();
                stream.flush().unwrap();
                let att_deadline = std::time::Instant::now() + Duration::from_millis(700);
                while std::time::Instant::now() < att_deadline {
                    match read_frame(&mut stream) {
                        Ok(Some(frame)) => {
                            match decode_server(&frame).unwrap() {
                                ServerMessage::BlockUpdate { pos, block_id } if pos == fpos && block_id == b::FURNACE => {
                                    placed = true;
                                    break 'outer;
                                }
                                ServerMessage::Correction { pos, .. } => {
                                    my_pos = pos;
                                }
                                _ => {}
                            }
                        }
                        Ok(None) => panic!("server closed during furnace placement"),
                        Err(_) => break, // read timeout: placement was rejected, try next cell
                    }
                }
            }
        }
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        assert!(placed, "furnace placement was rejected");

        let open = encode_client(&ClientMessage::OpenFurnace { pos: fpos });
        write_frame(&mut stream, &open).unwrap();
        stream.flush().unwrap();
        let mut opened = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !opened && std::time::Instant::now() < deadline {
            let frame = read_frame(&mut stream).expect("frame").expect("server closed");
            if let ServerMessage::FurnaceState { pos, .. } = decode_server(&frame).unwrap() {
                if pos == fpos {
                    opened = true;
                }
            }
        }
        assert!(opened, "furnace did not open");

        // Creative palette slots: 3 = cobblestone, 4 = oak planks.
        for (from, to) in [(3u8, 40u8), (4u8, 41u8)] {
            let swap = encode_client(&ClientMessage::SwapSlots { a: from, b: to });
            write_frame(&mut stream, &swap).unwrap();
            stream.flush().unwrap();
        }
        let mut smelted = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !smelted && std::time::Instant::now() < deadline {
            let frame = read_frame(&mut stream).expect("frame").expect("server closed");
            if let ServerMessage::FurnaceState { output: Some(o), .. } = decode_server(&frame).unwrap() {
                if o.block_id == b::STONE && o.count >= 1 {
                    smelted = true;
                }
            }
        }
        assert!(smelted, "cobblestone never smelted into stone");
        let close = encode_client(&ClientMessage::CloseFurnace);
        write_frame(&mut stream, &close).unwrap();
        stream.flush().unwrap();
    }

    // Redstone (creative): build lever -> wire -> lamp on flat-ish
    // ground near spawn, flip the lever, expect wire+ lamp lit.
    {
        use minecraft_common::block as b;
        use minecraft_common::world::BlockPos;
        let send_idle = |stream: &mut TcpStream, pos: minecraft_common::Vec3| {
            let idle = encode_client(&ClientMessage::MoveInput {
                seq: 950,
                forward: 0.0,
                strafe: 0.0,
                jump: false,
                sneak: false,
                sprint: false,
                fly_up: false,
                fly_down: false,
                fly_toggle: false,
                yaw: 0.0,
                pitch: 0.0,
                client_pos: pos,
            });
            write_frame(stream, &idle).unwrap();
            stream.flush().unwrap();
        };
        // Try to place `want` at `pos` (face up); returns the last
        // block id seen for that cell within the attempt window.
        let try_place = |stream: &mut TcpStream,
                         pos: BlockPos,
                         want: u16,
                         id: u16|
         -> Option<u16> {
            send_idle(stream, my_pos);
            let place = encode_client(&ClientMessage::PlaceBlock {
                pos,
                face: 1,
                block_id: want,
            });
            write_frame(stream, &place).unwrap();
            stream.flush().unwrap();
            let mut last: Option<u16> = None;
            let deadline = std::time::Instant::now() + Duration::from_millis(500);
            while std::time::Instant::now() < deadline {
                match read_frame(stream) {
                    Ok(Some(frame)) => {
                        if let ServerMessage::BlockUpdate { pos: p, block_id } =
                            decode_server(&frame).unwrap()
                        {
                            if p == pos {
                                last = Some(block_id);
                                if block_id == id {
                                    // Give a possible prune (AIR) a moment to arrive.
                                    let extra = std::time::Instant::now()
                                        + Duration::from_millis(150);
                                    while std::time::Instant::now() < extra {
                                        if let Ok(Some(f2)) = read_frame(stream) {
                                            if let ServerMessage::BlockUpdate { pos: p2, block_id: b2 } =
                                                decode_server(&f2).unwrap()
                                            {
                                                if p2 == pos {
                                                    last = Some(b2);
                                                }
                                            }
                                        }
                                    }
                                    break;
                                }
                            }
                        }
                    }
                    Ok(None) => panic!("server closed during redstone setup"),
                    Err(_) => break,
                }
            }
            if std::env::var("RS_DEBUG").is_ok() { eprintln!("[rs-test] place want={want} at {pos:?} -> last={last:?} my_pos={my_pos:?}"); }
            last
        };

        let feet = BlockPos::new(
            my_pos.x.floor() as i32,
            my_pos.y.floor() as i32,
            my_pos.z.floor() as i32,
        );
        stream.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        // Build a flat stone platform row by stacking stone from
        // the terrain upward in each column, then place
        // lever/wire/lamp on top. Try several base offsets: trees
        // or bumps in one spot shouldn't defeat the whole test.
        let mut built: Option<(BlockPos, BlockPos, BlockPos)> = None;
        for (ox, oz) in [
            (2, 0), (-2, 0), (0, 2), (0, -2), (4, 0), (0, 4), (-4, 0), (0, -4), (3, 3), (-3, -3),
        ] {
            let base = BlockPos::new(feet.x + ox, feet.y, feet.z + oz);
            for i in 0..3 {
                for dy in [-3, -2, -1] {
                    let _ = try_place(
                        &mut stream,
                        BlockPos::new(base.x + i, feet.y + dy, base.z),
                        b::STONE,
                        b::STONE,
                    );
                }
            }
            let lever_pos = BlockPos::new(base.x, feet.y, base.z);
            let wire_pos = BlockPos::new(base.x + 1, feet.y, base.z);
            let lamp_pos = BlockPos::new(base.x + 2, feet.y, base.z);
            if try_place(&mut stream, lever_pos, b::LEVER, b::LEVER) != Some(b::LEVER) {
                continue;
            }
            if try_place(&mut stream, wire_pos, b::REDSTONE_WIRE, b::REDSTONE_WIRE)
                != Some(b::REDSTONE_WIRE)
            {
                continue;
            }
            if try_place(&mut stream, lamp_pos, b::REDSTONE_LAMP, b::REDSTONE_LAMP)
                != Some(b::REDSTONE_LAMP)
            {
                continue;
            }
            built = Some((lever_pos, wire_pos, lamp_pos));
            break;
        }
        let (lever_pos, wire_pos, lamp_pos) =
            built.expect("could not build a lever/wire/lamp row near spawn");


        // Flip the lever: expect wire powered + lamp lit updates.
        send_idle(&mut stream, my_pos);
        let interact = encode_client(&ClientMessage::InteractBlock { pos: lever_pos });
        write_frame(&mut stream, &interact).unwrap();
        stream.flush().unwrap();
        let mut wire_on = false;
        let mut lamp_on = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !(wire_on && lamp_on) && std::time::Instant::now() < deadline {
            let frame = read_frame(&mut stream).expect("frame").expect("server closed");
            if let ServerMessage::BlockUpdate { pos, block_id } = decode_server(&frame).unwrap() {
                if pos == wire_pos && block_id == b::REDSTONE_WIRE_ON {
                    wire_on = true;
                }
                if pos == lamp_pos && block_id == b::REDSTONE_LAMP_ON {
                    lamp_on = true;
                }
            }
        }
        assert!(wire_on, "wire did not power up after lever flip");
        assert!(lamp_on, "lamp did not light after lever flip");
    }

    // Nether portal (creative): build an obsidian frame on the
    // platform row, ignite it, step in, expect dimension travel
    // to the Nether and back.
    {
        use minecraft_common::block as b;
        use minecraft_common::world::BlockPos;
        fn send_idle(stream: &mut TcpStream, pos: minecraft_common::Vec3) {
            let idle = encode_client(&ClientMessage::MoveInput {
                seq: 970,
                forward: 0.0,
                strafe: 0.0,
                jump: false,
                sneak: false,
                sprint: false,
                fly_up: false,
                fly_down: false,
                fly_toggle: false,
                yaw: 0.0,
                pitch: 0.0,
                client_pos: pos,
            });
            write_frame(stream, &idle).unwrap();
            stream.flush().unwrap();
        }
        fn try_place_f(
            stream: &mut TcpStream,
            my_pos: minecraft_common::Vec3,
            pos: BlockPos,
            face: u8,
            want: u16,
            id: u16,
        ) -> Option<u16> {
            send_idle(stream, my_pos);
            let place = encode_client(&ClientMessage::PlaceBlock {
                pos,
                face,
                block_id: want,
            });
            write_frame(stream, &place).unwrap();
            stream.flush().unwrap();
            let mut last: Option<u16> = None;
            let deadline = std::time::Instant::now() + Duration::from_millis(500);
            while std::time::Instant::now() < deadline {
                match read_frame(stream) {
                    Ok(Some(frame)) => {
                        if let ServerMessage::BlockUpdate { pos: p, block_id } =
                            decode_server(&frame).unwrap()
                        {
                            if p == pos {
                                last = Some(block_id);
                                if block_id == id {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(None) => panic!("server closed during portal build"),
                    Err(_) => break,
                }
            }
            if std::env::var("RS_DEBUG").is_ok() { eprintln!("[rs-test] place_f want={want} face={face} at {pos:?} -> last={last:?}"); }
            last
        };

        let feet = BlockPos::new(
            my_pos.x.floor() as i32,
            my_pos.y.floor() as i32,
            my_pos.z.floor() as i32,
        );
        stream.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        // Flatten a candidate row deterministically using the
        // generator's own heights: break protrusions above the
        // platform level, then fill stone up to it, then frame.
        fn break_block(
            stream: &mut TcpStream,
            my_pos: minecraft_common::Vec3,
            pos: BlockPos,
        ) -> Option<u16> {
            send_idle(stream, my_pos);
            let start = encode_client(&ClientMessage::StartMining { pos });
            write_frame(stream, &start).unwrap();
            let finish = encode_client(&ClientMessage::FinishMining { pos, face: 1 });
            write_frame(stream, &finish).unwrap();
            stream.flush().unwrap();
            let mut last: Option<u16> = None;
            let deadline = std::time::Instant::now() + Duration::from_millis(300);
            while std::time::Instant::now() < deadline {
                match read_frame(stream) {
                    Ok(Some(frame)) => {
                        if let ServerMessage::BlockUpdate { pos: p, block_id } =
                            decode_server(&frame).unwrap()
                        {
                            if p == pos {
                                last = Some(block_id);
                                if block_id == 0 {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(None) => panic!("server closed during flatten"),
                    Err(_) => break,
                }
            }
            last
        };
        let mut built: Option<(i32, i32)> = None; // (bx, pz)
        'rows: for (ox, oz) in [(1, 0), (2, 0), (0, 1), (0, -1), (1, 1), (-1, 1), (2, 1), (1, -1)] {
            let bx = feet.x + ox;
            let pz = feet.z + oz;
            // Stand right above the candidate row so placement LOS
            // rays are short and clear of the intervening ridge.
            {
                let target = minecraft_common::Vec3::new(bx as f32 + 1.5, (feet.y + 1) as f32, pz as f32 + 0.5);
                let tp = encode_client(&ClientMessage::Chat {
                    text: format!("/tp {} {} {}", target.x, target.y, target.z),
                });
                write_frame(&mut stream, &tp).unwrap();
                stream.flush().unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while std::time::Instant::now() < deadline {
                    match read_frame(&mut stream) {
                        Ok(Some(frame)) => {
                            if let ServerMessage::Correction { pos, .. } =
                                decode_server(&frame).unwrap()
                            {
                                my_pos = pos;
                                if pos.distance(target) < 0.01 {
                                    break;
                                }
                            }
                        }
                        Ok(None) => panic!("server closed during portal tp"),
                        Err(_) => {}
                    }
                }
                send_idle(&mut stream, my_pos);
            }
            let hs: Vec<i32> = (0..4)
                .map(|i| minecraft_common::worldgen::terrain_height(4242, bx + i, pz))
                .collect();
            if hs.iter().any(|h| *h < feet.y - 3 || *h > feet.y - 1) {
                continue;
            }
            for cx in bx..=bx + 3 {
                for lvl in (0..=4).rev() {
                    let _ = break_block(&mut stream, my_pos, BlockPos::new(cx, feet.y + lvl, pz));
                }
            }
            for (i, h) in hs.iter().enumerate() {
                for y in (*h + 1)..feet.y {
                    let _ = try_place_f(
                        &mut stream,
                        my_pos,
                        BlockPos::new(bx + i as i32, y, pz),
                        1,
                        b::STONE,
                        b::STONE,
                    );
                }
            }
            let by = feet.y;
            // Far-to-near: earlier obsidian would block the LOS ray
            // to later supports when placing west-to-east.
            for x in (bx..=bx + 3).rev() {
                if try_place_f(&mut stream, my_pos, BlockPos::new(x, by, pz), 1, b::OBSIDIAN, b::OBSIDIAN)
                    != Some(b::OBSIDIAN)
                {
                    continue 'rows;
                }
            }
            for lvl in 1..=4 {
                for x in [bx + 3, bx] {
                    if try_place_f(&mut stream, my_pos, BlockPos::new(x, by + lvl, pz), 1, b::OBSIDIAN, b::OBSIDIAN)
                        != Some(b::OBSIDIAN)
                    {
                        continue 'rows;
                    }
                }
            }
            for x in [bx + 2, bx + 1] {
                if try_place_f(&mut stream, my_pos, BlockPos::new(x, by + 4, pz), 4, b::OBSIDIAN, b::OBSIDIAN)
                    != Some(b::OBSIDIAN)
                {
                    continue 'rows;
                }
            }
            built = Some((bx, pz));
            break;
        }
        let (bx, pz) = built.expect("could not build a portal frame near spawn");
        let by = feet.y;
        // Ignite (creative exception in this build).
        send_idle(&mut stream, my_pos);
        let ignite = encode_client(&ClientMessage::InteractBlock {
            pos: BlockPos::new(bx, by, pz),
        });
        write_frame(&mut stream, &ignite).unwrap();
        stream.flush().unwrap();
        let interior = BlockPos::new(bx + 1, by + 1, pz);
        let mut lit = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !lit && std::time::Instant::now() < deadline {
            let frame = read_frame(&mut stream).expect("frame").expect("server closed");
            if let ServerMessage::BlockUpdate { pos, block_id } = decode_server(&frame).unwrap() {
                if pos == interior && block_id == b::NETHER_PORTAL {
                    lit = true;
                }
            }
        }
        assert!(lit, "portal did not ignite");

        // Step in via /tp, then wait for the dimension change.
        let tp = encode_client(&ClientMessage::Chat {
            text: format!("/tp {} {} {}", bx + 1, by + 1, pz),
        });
        write_frame(&mut stream, &tp).unwrap();
        stream.flush().unwrap();
        let mut to_nether = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !to_nether && std::time::Instant::now() < deadline {
            match read_frame(&mut stream) {
                Ok(Some(frame)) => {
                    if let ServerMessage::DimensionChange { dimension } =
                        decode_server(&frame).unwrap()
                    {
                        to_nether = dimension == -1;
                    }
                }
                Ok(None) => panic!("server closed before nether travel"),
                Err(_) => {}
            }
        }
        assert!(to_nether, "player did not travel to the Nether");

        // Nether chunks should stream in now.
        let mut got_chunk = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !got_chunk && std::time::Instant::now() < deadline {
            match read_frame(&mut stream) {
                Ok(Some(frame)) => {
                    if matches!(decode_server(&frame).unwrap(), ServerMessage::ChunkData { .. }) {
                        got_chunk = true;
                    }
                }
                Ok(None) => panic!("server closed in nether"),
                Err(_) => {}
            }
        }
        assert!(got_chunk, "no nether chunks streamed after travel");

        // Standing in the nether portal brings us back after cooldown.
        let mut back = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !back && std::time::Instant::now() < deadline {
            match read_frame(&mut stream) {
                Ok(Some(frame)) => match decode_server(&frame).unwrap() {
                    ServerMessage::DimensionChange { dimension } => {
                        back = dimension == 0;
                    }
                    ServerMessage::Correction { pos, .. } => {
                        my_pos = pos;
                    }
                    _ => {}
                },
                Ok(None) => panic!("server closed awaiting return"),
                Err(_) => {}
            }
        }
        assert!(back, "player did not return to the Overworld");

        // ---- End portal: flatten 5x5, eyed ring, travel to the
        // End, arena checks, return. ----
        const END_RING: [(i32, i32); 12] = [
            (-1, -2), (0, -2), (1, -2),
            (-2, -1), (-2, 0), (-2, 1),
            (-1, 2), (0, 2), (1, 2),
            (2, -1), (2, 0), (2, 1),
        ];
        let feet = BlockPos::new(
            my_pos.x.floor() as i32,
            my_pos.y.floor() as i32,
            my_pos.z.floor() as i32,
        );
        let mut end_built: Option<(i32, i32, i32)> = None;
        'end_rows: for (ox, oz) in [(3, 0), (0, 3), (-3, 0), (0, -3), (4, 0), (0, 4), (3, 3), (-3, -3)] {
            let cx0 = feet.x + ox;
            let cz0 = feet.z + oz;
            {
                let target = minecraft_common::Vec3::new(
                    cx0 as f32 + 2.5,
                    (feet.y + 1) as f32,
                    cz0 as f32 + 2.5,
                );
                let tp = encode_client(&ClientMessage::Chat {
                    text: format!("/tp {} {} {}", target.x, target.y, target.z),
                });
                write_frame(&mut stream, &tp).unwrap();
                stream.flush().unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while std::time::Instant::now() < deadline {
                    match read_frame(&mut stream) {
                        Ok(Some(frame)) => {
                            if let ServerMessage::Correction { pos, .. } =
                                decode_server(&frame).unwrap()
                            {
                                my_pos = pos;
                                if pos.distance(target) < 0.01 {
                                    break;
                                }
                            }
                        }
                        Ok(None) => panic!("server closed during end tp"),
                        Err(_) => {}
                    }
                }
                send_idle(&mut stream, my_pos);
            }
            let mut heights_ok = true;
            // Far columns first: rays to far depressions must not
            // cross already-filled near platform tops.
            let mut cols: Vec<(i32, i32)> = (0..5)
                .flat_map(|dx| (0..5).map(move |dz| (dx, dz)))
                .collect();
            cols.sort_by_key(|(dx, dz)| {
                std::cmp::Reverse((dx - 2) * (dx - 2) + (dz - 2) * (dz - 2))
            });
            for (dx, dz) in cols {
                let h = minecraft_common::worldgen::terrain_height(4242, cx0 + dx, cz0 + dz);
                for y in (h + 1).max(feet.y)..=(feet.y + 2) {
                    let _ = break_block(
                        &mut stream,
                        my_pos,
                        BlockPos::new(cx0 + dx, y, cz0 + dz),
                    );
                }
                for y in (h + 1)..feet.y {
                    let _ = try_place_f(
                        &mut stream,
                        my_pos,
                        BlockPos::new(cx0 + dx, y, cz0 + dz),
                        1,
                        b::STONE,
                        b::STONE,
                    );
                }
            }
            let ecx = cx0 + 2;
            let ecz = cz0 + 2;
            // Far side first so near frames cannot block the
            // line of sight to far supports.
            let mut ring_order: Vec<(i32, i32)> = END_RING.to_vec();
            ring_order.sort_by_key(|(ox, oz)| std::cmp::Reverse((*oz, ox.abs())));
            for (rx, rz) in ring_order {
                if try_place_f(
                    &mut stream,
                    my_pos,
                    BlockPos::new(ecx + rx, feet.y, ecz + rz),
                    1,
                    b::END_PORTAL_FRAME,
                    b::END_PORTAL_FRAME,
                ) != Some(b::END_PORTAL_FRAME)
                {
                    continue 'end_rows;
                }
            }
            end_built = Some((ecx, feet.y, ecz));
            break;
        }
        let (ecx, ecy, ecz) = end_built.expect("could not build an end portal frame near spawn");

        // Eyes on all twelve frames (creative exception), then the
        // interior should fill with portal blocks.
        send_idle(&mut stream, my_pos);
        for (rx, rz) in END_RING {
            let msg = encode_client(&ClientMessage::InteractBlock {
                pos: BlockPos::new(ecx + rx, ecy, ecz + rz),
            });
            write_frame(&mut stream, &msg).unwrap();
        }
        stream.flush().unwrap();
        let mut saw_eye_frame = false;
        let mut end_lit = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !end_lit && std::time::Instant::now() < deadline {
            let frame = read_frame(&mut stream).expect("frame").expect("server closed");
            if let ServerMessage::BlockUpdate { pos, block_id } = decode_server(&frame).unwrap() {
                if block_id == b::END_PORTAL_FRAME_EYE {
                    saw_eye_frame = true;
                }
                if pos == BlockPos::new(ecx, ecy, ecz) && block_id == b::END_PORTAL {
                    end_lit = true;
                }
            }
        }
        assert!(saw_eye_frame, "no frame gained an eye");
        assert!(end_lit, "end portal did not ignite");

        // Step in: travel to the End platform.
        let tp = encode_client(&ClientMessage::Chat {
            text: format!("/tp {} {} {}", ecx, ecy, ecz),
        });
        write_frame(&mut stream, &tp).unwrap();
        stream.flush().unwrap();
        let mut to_end = false;
        let mut arrival = minecraft_common::Vec3::ZERO;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !to_end && std::time::Instant::now() < deadline {
            match read_frame(&mut stream) {
                Ok(Some(frame)) => match decode_server(&frame).unwrap() {
                    ServerMessage::DimensionChange { dimension } => {
                        to_end = dimension == 1;
                    }
                    ServerMessage::Correction { pos, .. } => {
                        arrival = pos;
                    }
                    _ => {}
                },
                Ok(None) => panic!("server closed before end travel"),
                Err(_) => {}
            }
        }
        assert!(to_end, "player did not travel to the End");
        // The destination Correction follows DimensionChange in
        // the same flush; drain briefly to capture it.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while arrival.x <= 90.0 && std::time::Instant::now() < deadline {
            match read_frame(&mut stream) {
                Ok(Some(frame)) => {
                    if let ServerMessage::Correction { pos, .. } = decode_server(&frame).unwrap() {
                        arrival = pos;
                    }
                }
                Ok(None) => panic!("server closed awaiting arrival correction"),
                Err(_) => {}
            }
        }
        assert!(
            arrival.x > 90.0 && arrival.z.abs() < 5.0,
            "arrival should be on the end platform, got {arrival:?}"
        );

        // End chunks stream in; scan for end stone + obsidian.
        fn chunk_has(data: &[u8], want: u16) -> bool {
            match minecraft_common::world::Chunk::deserialize(data) {
                Ok(chunk) => chunk
                    .sections
                    .iter()
                    .flatten()
                    .any(|s| s.data.contains(&want)),
                Err(_) => false,
            }
        }
        let mut saw_end_stone = false;
        let mut saw_obsidian = false;
        let mut saw_dragon = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !(saw_end_stone && saw_obsidian) && std::time::Instant::now() < deadline {
            match read_frame(&mut stream) {
                Ok(Some(frame)) => match decode_server(&frame).unwrap() {
                    ServerMessage::ChunkData { data, .. } => {
                        saw_end_stone |= chunk_has(&data, b::END_STONE);
                        saw_obsidian |= chunk_has(&data, b::OBSIDIAN);
                    }
                    ServerMessage::EntitySpawn { kind, .. } => {
                        if kind == 7 {
                            saw_dragon = true;
                        }
                    }
                    _ => {}
                },
                Ok(None) => panic!("server closed in the End"),
                Err(_) => {}
            }
        }
        assert!(saw_end_stone, "no end stone in streamed End chunks");
        assert!(saw_obsidian, "no obsidian platform in streamed End chunks");

        // Arena centre: return fountain + dragon spawn.
        let tp = encode_client(&ClientMessage::Chat {
            text: "/tp 0 61 0".to_string(),
        });
        write_frame(&mut stream, &tp).unwrap();
        stream.flush().unwrap();
        let mut saw_fountain = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !(saw_fountain && saw_dragon) && std::time::Instant::now() < deadline {
            match read_frame(&mut stream) {
                Ok(Some(frame)) => match decode_server(&frame).unwrap() {
                    ServerMessage::ChunkData { data, .. } => {
                        if chunk_has(&data, b::END_PORTAL) && chunk_has(&data, b::BEDROCK) {
                            saw_fountain = true;
                        }
                    }
                    ServerMessage::EntitySpawn { kind, .. } => {
                        if kind == 7 {
                            saw_dragon = true;
                        }
                    }
                    _ => {}
                },
                Ok(None) => panic!("server closed in arena"),
                Err(_) => {}
            }
        }
        assert!(saw_fountain, "return fountain chunk never streamed");
        assert!(saw_dragon, "dragon entity never spawned for the player");

        // Standing in the return portal brings us back.
        let mut back_overworld = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !back_overworld && std::time::Instant::now() < deadline {
            match read_frame(&mut stream) {
                Ok(Some(frame)) => {
                    if let ServerMessage::DimensionChange { dimension } =
                        decode_server(&frame).unwrap()
                    {
                        back_overworld = dimension == 0;
                    }
                }
                Ok(None) => panic!("server closed awaiting end return"),
                Err(_) => {}
            }
        }
        assert!(back_overworld, "player did not return from the End");

    }

    // A second player joins: the first must be told about them (and
    // about their skin placeholder), proving broadcast multiplayer.
    let mut stream2 = TcpStream::connect(addr).unwrap();
    stream2.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let hello2 = encode_client(&ClientMessage::Hello {
        username: "Second".into(),
        version: TargetVersion::Legacy189,
        skin_png: vec![],
    });
    write_frame(&mut stream2, &hello2).unwrap();
    stream2.flush().unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut saw_second_on_first = false;
    while std::time::Instant::now() < deadline && !saw_second_on_first {
        let frame = read_frame(&mut stream).expect("frame").expect("server closed first client");
        if let ServerMessage::PlayerJoined { username, .. } = decode_server(&frame).unwrap() {
            if username == "Second" {
                saw_second_on_first = true;
            }
        }
    }
    assert!(saw_second_on_first, "first player never saw the second join");
}
