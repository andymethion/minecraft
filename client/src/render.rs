//! GPU rendering: textured voxel chunks (face-culled meshing), the
//! textured player model driven by real skin layouts, a block
//! highlight outline, and the camera/fog uniforms.

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use minecraft_common::block::{self, BlockDef};
use minecraft_common::skin::{BodyPart, FaceKind, Skin};
use minecraft_common::textures::Atlas;
use minecraft_common::world::{World, CHUNK_SIZE, WORLD_HEIGHT};
use wgpu::util::DeviceExt;

pub const SHADER: &str = r#"
struct Uniforms {
    view_proj: mat4x4<f32>,
    fog_color: vec4<f32>,
    fog_params: vec4<f32>, // near, far, brightness, unused
    camera_pos: vec4<f32>,
};
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var sampler_: sampler;
@group(0) @binding(2) var<uniform> u: Uniforms;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) shade: f32,
};
struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) shade: f32,
    @location(2) world_pos: vec3<f32>,
};

@vertex
fn vs(v: VsIn) -> VsOut {
    var o: VsOut;
    o.clip = u.view_proj * vec4<f32>(v.pos, 1.0);
    o.uv = v.uv;
    o.shade = v.shade;
    o.world_pos = v.pos;
    return o;
}

@fragment
fn fs(v: VsOut) -> @location(0) vec4<f32> {
    let c = textureSample(tex, sampler_, v.uv);
    if (c.a < 0.45) { discard; }
    let dist = distance(v.world_pos, u.camera_pos.xyz);
    let fog = smoothstep(u.fog_params.x, u.fog_params.y, dist);
    let lit = c.rgb * v.shade * u.fog_params.z;
    let col = mix(lit, u.fog_color.rgb, fog);
    return vec4<f32>(col, c.a);
}
"#;

pub const LINE_SHADER: &str = r#"
struct Uniforms {
    view_proj: mat4x4<f32>,
    fog_color: vec4<f32>,
    fog_params: vec4<f32>,
    camera_pos: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: Uniforms;
@vertex
fn vs(@location(0) pos: vec3<f32>) -> @builtin(position) vec4<f32> {
    return u.view_proj * vec4<f32>(pos, 1.0);
}
@fragment
fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub uv: [f32; 2],
    pub shade: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Uniforms {
    pub view_proj: [[f32; 4]; 4],
    pub fog_color: [f32; 4],
    pub fog_params: [f32; 4],
    pub camera_pos: [f32; 4],
}

impl Vertex {
    pub fn buffer_layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x3,
                },
                wgpu::VertexAttribute {
                    offset: 12,
                    shader_location: 1,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: 20,
                    shader_location: 2,
                    format: wgpu::VertexFormat::Float32,
                },
            ],
        }
    }
}

/// Perspective matrix with WebGPU clip-space depth (z in 0..1).
pub fn perspective_webgpu(fov_y_rad: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    let f = 1.0 / (fov_y_rad / 2.0).tan();
    Mat4::from_cols(
        glam::Vec4::new(f / aspect, 0.0, 0.0, 0.0),
        glam::Vec4::new(0.0, f, 0.0, 0.0),
        glam::Vec4::new(0.0, 0.0, far / (near - far), -1.0),
        glam::Vec4::new(0.0, 0.0, near * far / (near - far), 0.0),
    )
}

// Face table shared by chunk meshing and box models.
// Order matches block::FACE_* (down, up, north, south, west, east).
struct FaceInfo {
    dir: (i32, i32, i32),
    corners: [[f32; 3]; 4],
    shade: f32,
    kind: FaceKind,
}

const FACES: [FaceInfo; 6] = [
    FaceInfo { dir: (0, -1, 0), corners: [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 0.0, 1.0], [0.0, 0.0, 1.0]], shade: 0.5, kind: FaceKind::Bottom },
    FaceInfo { dir: (0, 1, 0), corners: [[0.0, 1.0, 1.0], [1.0, 1.0, 1.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]], shade: 1.0, kind: FaceKind::Top },
    FaceInfo { dir: (0, 0, -1), corners: [[1.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]], shade: 0.8, kind: FaceKind::Front },
    FaceInfo { dir: (0, 0, 1), corners: [[0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [1.0, 1.0, 1.0], [0.0, 1.0, 1.0]], shade: 0.8, kind: FaceKind::Back },
    FaceInfo { dir: (-1, 0, 0), corners: [[0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 1.0], [0.0, 1.0, 0.0]], shade: 0.65, kind: FaceKind::Left },
    FaceInfo { dir: (1, 0, 0), corners: [[1.0, 0.0, 1.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [1.0, 1.0, 1.0]], shade: 0.65, kind: FaceKind::Right },
];

const UV_FRACS: [[f32; 2]; 4] = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];

fn push_box<F>(
    verts: &mut Vec<Vertex>,
    indices: &mut Vec<u32>,
    transform: &F,
    min: [f32; 3],
    size: [f32; 3],
    uv_for_face: impl Fn(usize) -> [f32; 4],
) where
    F: Fn([f32; 3]) -> [f32; 3],
{
    for (fi, face) in FACES.iter().enumerate() {
        let uv = uv_for_face(fi);
        // Inset by a fraction of a texel to avoid atlas bleeding.
        let eu = (uv[2] - uv[0]) * 0.01;
        let ev = (uv[3] - uv[1]) * 0.01;
        let base = verts.len() as u32;
        for (ci, corner) in face.corners.iter().enumerate() {
            let local = [
                min[0] + corner[0] * size[0],
                min[1] + corner[1] * size[1],
                min[2] + corner[2] * size[2],
            ];
            let pos = transform(local);
            let (fu, fv) = (UV_FRACS[ci][0], UV_FRACS[ci][1]);
            let u = uv[0] + (uv[2] - uv[0]) * fu;
            let v = uv[1] + (uv[3] - uv[1]) * fv;
            let u = u.clamp(uv[0] + eu, uv[2] - eu);
            let v = v.clamp(uv[1] + ev, uv[3] - ev);
            verts.push(Vertex {
                pos,
                uv: [u, v],
                shade: face.shade,
            });
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
}

fn face_visible(current: u16, neighbour: u16) -> bool {
    if neighbour == block::AIR {
        return true;
    }
    if block::is_opaque(neighbour) {
        return false;
    }
    // Same-kind transparent blocks (glass/water/leaves) cull each
    // other's internal faces entirely.
    if neighbour == current {
        return false;
    }
    true
}

pub struct ChunkMeshData {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub bounds_min: Vec3,
    pub bounds_max: Vec3,
}

struct BoxSpec {
    min: [f32; 3],
    size: [f32; 3],
    shear_z: f32,
    tile: Option<&'static str>,
}

pub fn build_chunk_mesh(world: &World, cx: i32, cz: i32, atlas: &Atlas, smooth: bool) -> Option<ChunkMeshData> {
    let chunk = world.chunk(cx, cz)?;
    let mut verts: Vec<Vertex> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut bmin = Vec3::splat(f32::MAX);
    let mut bmax = Vec3::splat(f32::MIN);

    let base_x = cx * CHUNK_SIZE;
    let base_z = cz * CHUNK_SIZE;

    for y in 0..WORLD_HEIGHT {
        for lz in 0..16 {
            for lx in 0..16 {
                let id = chunk.get_local(lx, y, lz);
                if id == block::AIR {
                    continue;
                }
                let def: &BlockDef = block::def(id).unwrap_or_else(|| block::def(block::STONE).unwrap());
                let wx = base_x + lx;
                let wz = base_z + lz;
                let is_water = id == block::WATER;
                let above = world.get_block(minecraft_common::world::BlockPos::new(wx, y + 1, wz));
                let height = if is_water && above != block::WATER { 0.875 } else { 1.0 };

                // Per-block collision/render boxes (vanilla shapes for
                // redstone components; full cubes for everything else).
                let cube = |tile: Option<&'static str>| BoxSpec {
                    min: [0.0, 0.0, 0.0],
                    size: [1.0, height, 1.0],
                    shear_z: 0.0,
                    tile,
                };
                let boxes: Vec<BoxSpec> = match id {
                    block::REDSTONE_WIRE | block::REDSTONE_WIRE_ON => vec![BoxSpec {
                        min: [0.0, 0.0, 0.0],
                        size: [1.0, 0.0625, 1.0],
                        shear_z: 0.0,
                        tile: None,
                    }],
                    block::DOOR => vec![BoxSpec {
                        min: [0.375, 0.0, 0.0],
                        size: [0.25, 1.0, 1.0],
                        shear_z: 0.0,
                        tile: None,
                    }],
                    block::DOOR_OPEN => vec![BoxSpec {
                        min: [0.0, 0.0, 0.375],
                        size: [1.0, 1.0, 0.25],
                        shear_z: 0.0,
                        tile: None,
                    }],
                    block::LEVER | block::LEVER_ON => vec![
                        BoxSpec {
                            min: [0.375, 0.0, 0.375],
                            size: [0.25, 0.25, 0.25],
                            shear_z: 0.0,
                            tile: Some("stone"),
                        },
                        BoxSpec {
                            min: [0.46, 0.25, 0.46],
                            size: [0.08, 0.55, 0.08],
                            shear_z: if id == block::LEVER_ON { 0.55 } else { -0.55 },
                            tile: Some("planks"),
                        },
                    ],
                    block::BUTTON | block::BUTTON_PRESSED => vec![BoxSpec {
                        min: [0.3125, 0.0, 0.25],
                        size: [0.375, if id == block::BUTTON_PRESSED { 0.0625 } else { 0.125 }, 0.5],
                        shear_z: 0.0,
                        tile: Some("stone"),
                    }],
                    block::END_PORTAL => {
                        vec![BoxSpec { min: [0.0, 0.4375, 0.0], size: [1.0, 0.125, 1.0], shear_z: 0.0, tile: None }]
                    }
                    block::NETHER_PORTAL => {
                        let along_x = world.get_block(minecraft_common::world::BlockPos::new(wx + 1, y, wz))
                            == block::NETHER_PORTAL
                            || world.get_block(minecraft_common::world::BlockPos::new(wx - 1, y, wz))
                                == block::NETHER_PORTAL;
                        vec![if along_x {
                            BoxSpec { min: [0.0, 0.0, 0.469], size: [1.0, 1.0, 0.0625], shear_z: 0.0, tile: None }
                        } else {
                            BoxSpec { min: [0.469, 0.0, 0.0], size: [0.0625, 1.0, 1.0], shear_z: 0.0, tile: None }
                        }]
                    }
                    _ => vec![cube(None)],
                };

                for boxspec in &boxes {
                    for (fi, face) in FACES.iter().enumerate() {
                        let np = minecraft_common::world::BlockPos::new(
                            wx + face.dir.0,
                            y + face.dir.1,
                            wz + face.dir.2,
                        );
                        let nid = world.get_block(np);
                        if !face_visible(id, nid) {
                            continue;
                        }
                        let tile = boxspec.tile.unwrap_or_else(|| block::tile_for_face(def, fi));
                        let uv = atlas.uv(tile);
                        let origin = [wx as f32, y as f32, wz as f32];
                        let start_vert = verts.len() as u32;
                        let eu = (uv[2] - uv[0]) * 0.01;
                        let ev = (uv[3] - uv[1]) * 0.01;
                        // Per-vertex ambient occlusion (classic voxel AO).
                        let (u_axis, v_axis): ((i32, i32, i32), (i32, i32, i32)) = match face.dir {
                            (0, _, 0) => ((1, 0, 0), (0, 0, 1)),
                            (_, 0, 0) => ((0, 0, 1), (0, 1, 0)),
                            _ => ((1, 0, 0), (0, 1, 0)),
                        };
                        let axis_coord = |corner: [f32; 3], axis: (i32, i32, i32)| -> f32 {
                            if axis.0 != 0 { corner[0] } else if axis.1 != 0 { corner[1] } else { corner[2] }
                        };
                        let occ = |p: minecraft_common::world::BlockPos| {
                            block::is_opaque(world.get_block(p)) as u32
                        };
                        let ao_for = |corner: [f32; 3]| -> f32 {
                            if !smooth {
                                return 1.0;
                            }
                            let su = if axis_coord(corner, u_axis) < 0.5 { -1 } else { 1 };
                            let sv = if axis_coord(corner, v_axis) < 0.5 { -1 } else { 1 };
                            let side1 = np.offset(u_axis.0 * su, u_axis.1 * su, u_axis.2 * su);
                            let side2 = np.offset(v_axis.0 * sv, v_axis.1 * sv, v_axis.2 * sv);
                            let corner_cell = np.offset(
                                u_axis.0 * su + v_axis.0 * sv,
                                u_axis.1 * su + v_axis.1 * sv,
                                u_axis.2 * su + v_axis.2 * sv,
                            );
                            let (o1, o2, oc) = (occ(side1), occ(side2), occ(corner_cell));
                            let level = if o1 == 1 && o2 == 1 { 0 } else { 3 - (o1 + o2 + oc) };
                            [0.42, 0.62, 0.82, 1.0][level as usize]
                        };
                        for (ci, corner) in face.corners.iter().enumerate() {
                            let mut pos = [
                                origin[0] + boxspec.min[0] + corner[0] * boxspec.size[0],
                                origin[1] + boxspec.min[1] + corner[1] * boxspec.size[1],
                                origin[2] + boxspec.min[2] + corner[2] * boxspec.size[2],
                            ];
                            if boxspec.shear_z != 0.0 {
                                pos[2] += corner[1] * boxspec.size[1] * boxspec.shear_z;
                            }
                            bmin = bmin.min(Vec3::from(pos));
                            bmax = bmax.max(Vec3::from(pos));
                            let (fu, fv) = (UV_FRACS[ci][0], UV_FRACS[ci][1]);
                            let u = (uv[0] + (uv[2] - uv[0]) * fu).clamp(uv[0] + eu, uv[2] - eu);
                            let v = (uv[1] + (uv[3] - uv[1]) * fv).clamp(uv[1] + ev, uv[3] - ev);
                            verts.push(Vertex {
                                pos,
                                uv: [u, v],
                                shade: face.shade * ao_for(*corner),
                            });
                        }
                        indices.extend_from_slice(&[
                            start_vert,
                            start_vert + 1,
                            start_vert + 2,
                            start_vert,
                            start_vert + 2,
                            start_vert + 3,
                        ]);
                    }
                }
            }
        }
    }

    if indices.is_empty() {
        return None;
    }
    Some(ChunkMeshData {
        vertices: verts,
        indices,
        bounds_min: bmin,
        bounds_max: bmax,
    })
}

/// Build a textured player model from a skin, in world space.
/// `walk_phase` oscillates the limbs; `pitch` tilts the head.
pub fn build_player_mesh(
    skin: &Skin,
    feet: Vec3,
    yaw: f32,
    pitch: f32,
    walk_phase: f32,
    sneaking: bool,
    arm_forward: bool,
) -> (Vec<Vertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut indices = Vec::new();

    let right = Vec3::new(yaw.cos(), 0.0, -yaw.sin());
    let back = Vec3::new(yaw.sin(), 0.0, yaw.cos());
    let to_world = |local: [f32; 3]| -> [f32; 3] {
        let p = feet + right * local[0] + Vec3::new(0.0, local[1], 0.0) + back * local[2];
        [p.x, p.y, p.z]
    };

    let sw = walk_phase.sin() * 0.65;
    let head_drop = if sneaking { 0.12 } else { 0.0 };
    let head_fwd = if sneaking { -0.08 } else { 0.0 };

    // (part, min, size, pivot, swing_angle)
    let parts: [(BodyPart, [f32; 3], [f32; 3], Option<([f32; 3], f32)>); 6] = [
        (BodyPart::Head, [-0.25, 1.5 - head_drop, -0.25 + head_fwd], [0.5, 0.3, 0.5], Some(([0.0, 1.5, 0.0], -pitch))),
        (BodyPart::Torso, [-0.25, 0.75 - head_drop * 0.5, -0.125 + head_fwd * 0.5], [0.5, 0.75, 0.25], None),
        (BodyPart::RightArm, [0.25, 0.75, -0.125], [0.25, 0.75, 0.25], Some(([0.375, 1.5, 0.0], if arm_forward { -1.5 } else { -sw }))),
        (BodyPart::LeftArm, [-0.5, 0.75, -0.125], [0.25, 0.75, 0.25], Some(([-0.375, 1.5, 0.0], if arm_forward { -1.5 } else { sw }))),
        (BodyPart::RightLeg, [0.0, 0.0, -0.125], [0.25, 0.75, 0.25], Some(([0.125, 0.75, 0.0], sw))),
        (BodyPart::LeftLeg, [-0.25, 0.0, -0.125], [0.25, 0.75, 0.25], Some(([-0.125, 0.75, 0.0], -sw))),
    ];

    let (sw_w, sw_h) = (skin.width as f32, skin.height as f32);
    for (part, min, size, pivot_rot) in parts {
        let transform = move |p: [f32; 3]| -> [f32; 3] {
            let local = match pivot_rot {
                Some((pivot, angle)) => {
                    let rel = [p[0] - pivot[0], p[1] - pivot[1], p[2] - pivot[2]];
                    let (s, c) = angle.sin_cos();
                    [
                        pivot[0] + rel[0],
                        pivot[1] + rel[1] * c - rel[2] * s,
                        pivot[2] + rel[1] * s + rel[2] * c,
                    ]
                }
                None => p,
            };
            to_world(local)
        };
        push_box(&mut verts, &mut indices, &transform, min, size, |fi| {
            let (x, y, w, h) = Skin::face_rect(part, FACES[fi].kind, skin.modern);
            [
                x as f32 / sw_w,
                y as f32 / sw_h,
                (x + w) as f32 / sw_w,
                (y + h) as f32 / sw_h,
            ]
        });
    }
    (verts, indices)
}

/// A small held-block cube for the first-person view, in world space
/// relative to the camera basis.
pub fn build_held_block(
    atlas: &Atlas,
    block_id: u16,
    eye: Vec3,
    right: Vec3,
    up: Vec3,
    forward: Vec3,
    swing: f32,
) -> (Vec<Vertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut indices = Vec::new();
    let def = block::def(block_id);
    let size = 0.14f32;
    let centre = eye + right * 0.46 + up * -0.36 + forward * 0.78;
    let (s, c) = swing.sin_cos();
    let transform = move |p: [f32; 3]| -> [f32; 3] {
        // p is in unit-cube space (0..1): recentre, swing-rotate
        // around the camera-right axis, scale, place.
        let rel = Vec3::new(p[0] - 0.5, p[1] - 0.5, p[2] - 0.5);
        let rotated = Vec3::new(rel.x, rel.y * c - rel.z * s, rel.y * s + rel.z * c);
        let wp = centre + right * (rotated.x * size) + up * (rotated.y * size)
            + (-forward) * (rotated.z * size);
        [wp.x, wp.y, wp.z]
    };
    push_box(&mut verts, &mut indices, &transform, [0.0, 0.0, 0.0], [1.0, 1.0, 1.0], |fi| {
        match def {
            Some(d) => atlas.uv(block::tile_for_face(d, fi)),
            None => atlas.uv("missing"),
        }
    });
    (verts, indices)
}

/// Tube of a block's approximate HUD colour (hotbar swatches).
pub fn block_color(id: u16) -> [u8; 3] {
    match id {
        block::STONE => [128, 128, 128],
        block::GRASS_BLOCK => [106, 176, 64],
        block::DIRT => [134, 96, 67],
        block::COBBLESTONE => [120, 120, 120],
        block::PLANKS => [168, 135, 82],
        block::LOG => [104, 82, 50],
        block::LEAVES => [56, 118, 30],
        block::SAND => [219, 207, 163],
        block::GRAVEL => [130, 126, 126],
        block::GLASS => [200, 230, 240],
        block::WATER => [52, 95, 218],
        block::LAVA => [230, 100, 20],
        block::BEDROCK => [85, 85, 85],
        block::BRICKS => [150, 97, 83],
        block::SNOW_BLOCK => [240, 251, 251],
        block::ICE => [160, 200, 235],
        block::PACKED_ICE => [130, 175, 225],
        block::SANDSTONE => [216, 205, 160],
        block::STONE_BRICKS => [125, 125, 125],
        block::OBSIDIAN => [27, 18, 45],
        block::GLOWSTONE => [255, 200, 90],
        block::CRAFTING_TABLE => [168, 135, 82],
        block::FURNACE => [115, 115, 115],
        block::CHEST => [170, 125, 55],
        block::TNT => [219, 68, 18],
        block::DIAMOND_ORE => [93, 236, 231],
        block::IRON_ORE => [216, 175, 147],
        block::COAL_ORE => [90, 90, 90],
        block::GOLD_ORE => [252, 238, 75],
        block::DEEPSLATE => [70, 70, 78],
        block::CLAY => [159, 164, 177],
        block::BRITTLE_ICE => [190, 220, 245],
        block::CALCITE => [225, 225, 220],
        block::POLISHED_CALCITE => [220, 220, 215],
        block::CHISELED_PACKED_ICE => [140, 185, 230],
        block::PACKED_ICE_BRICKS => [135, 185, 232],
        block::SNOW_BRICKS => [238, 248, 248],
        block::ITEM_STICK => [138, 106, 59],
        block::ITEM_WOODEN_PICKAXE => [176, 160, 144],
        block::ITEM_RAW_PORKCHOP => [240, 160, 168],
        block::ITEM_COOKED_PORKCHOP => [168, 95, 63],
        block::ITEM_RAW_BEEF => [176, 58, 58],
        block::ITEM_COOKED_BEEF => [122, 59, 38],
        block::ITEM_LEATHER => [165, 113, 61],
        block::ITEM_FEATHER => [232, 232, 232],
        block::ITEM_RAW_CHICKEN => [242, 196, 196],
        block::ITEM_COOKED_CHICKEN => [201, 141, 90],
        block::ITEM_RAW_MUTTON => [224, 138, 138],
        block::ITEM_COOKED_MUTTON => [156, 90, 60],
        block::ITEM_ROTTEN_FLESH => [107, 122, 74],
        block::ITEM_LEATHER_HELMET => [165, 113, 61],
        block::ITEM_LEATHER_CHESTPLATE => [165, 113, 61],
        block::ITEM_LEATHER_LEGGINGS => [150, 100, 54],
        block::ITEM_LEATHER_BOOTS => [150, 100, 54],
        block::ITEM_IRON_HELMET => [216, 216, 216],
        block::ITEM_IRON_CHESTPLATE => [216, 216, 216],
        block::ITEM_IRON_LEGGINGS => [200, 200, 200],
        block::ITEM_IRON_BOOTS => [200, 200, 200],
        block::ITEM_IRON_INGOT => [216, 216, 216],
        block::ITEM_COAL => [43, 43, 43],
        block::ITEM_RAW_IRON => [216, 165, 140],
        block::ITEM_RAW_GOLD => [245, 215, 110],
        block::ITEM_DIAMOND => [95, 242, 232],
        block::ITEM_GOLD_INGOT => [252, 218, 90],
        block::ITEM_FLINT_AND_STEEL => [180, 180, 190],
        block::ITEM_FLINT => [40, 40, 48],
        block::ITEM_GOLD_NUGGET => [252, 218, 90],
        block::REDSTONE_WIRE => [160, 30, 30],
        block::REDSTONE_WIRE_ON => [255, 70, 40],
        block::REDSTONE_LAMP => [150, 90, 70],
        block::REDSTONE_LAMP_ON => [255, 190, 90],
        block::DOOR | block::DOOR_OPEN => [160, 120, 70],
        block::LEVER | block::LEVER_ON => [128, 128, 128],
        block::BUTTON | block::BUTTON_PRESSED => [128, 128, 128],
        _ => [255, 0, 255],
    }
}

// ------------------------------------------------------------------ //
// GPU resource helpers

pub struct GpuMesh {
    pub vertex_buffer: wgpu::Buffer,
    pub index_buffer: wgpu::Buffer,
    pub index_count: u32,
    pub bounds_min: Vec3,
    pub bounds_max: Vec3,
}

pub fn create_mesh(device: &wgpu::Device, data: &ChunkMeshData) -> GpuMesh {
    let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("chunk-vertices"),
        contents: bytemuck::cast_slice(&data.vertices),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let index_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("chunk-indices"),
        contents: bytemuck::cast_slice(&data.indices),
        usage: wgpu::BufferUsages::INDEX,
    });
    GpuMesh {
        vertex_buffer,
        index_buffer,
        index_count: data.indices.len() as u32,
        bounds_min: data.bounds_min,
        bounds_max: data.bounds_max,
    }
}

pub struct DynamicMesh {
    pub vertex_buffer: wgpu::Buffer,
    pub index_buffer: wgpu::Buffer,
    pub vertex_capacity: usize,
    pub index_capacity: usize,
    pub index_count: u32,
}

impl DynamicMesh {
    pub fn new(device: &wgpu::Device, label: &str) -> Self {
        let vertex_capacity = 8192usize;
        let index_capacity = 16384usize;
        DynamicMesh {
            vertex_buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: (vertex_capacity * std::mem::size_of::<Vertex>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            index_buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: (index_capacity * std::mem::size_of::<u32>()) as u64,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            vertex_capacity,
            index_capacity,
            index_count: 0,
        }
    }

    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        verts: &[Vertex],
        indices: &[u32],
    ) {
        if verts.len() > self.vertex_capacity || indices.len() > self.index_capacity {
            self.vertex_capacity = verts.len().max(8192);
            self.index_capacity = indices.len().max(16384);
            self.vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("dyn-vertices-grown"),
                size: (self.vertex_capacity * std::mem::size_of::<Vertex>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.index_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("dyn-indices-grown"),
                size: (self.index_capacity * std::mem::size_of::<u32>()) as u64,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        queue.write_buffer(&self.vertex_buffer, 0, bytemuck::cast_slice(verts));
        queue.write_buffer(&self.index_buffer, 0, bytemuck::cast_slice(indices));
        self.index_count = indices.len() as u32;
    }
}

/// Frustum planes (Gribb-Hartmann) from a view-projection matrix.
pub fn frustum_planes(m: &Mat4) -> [[f32; 4]; 6] {
    let r = |i: usize| -> [f32; 4] {
        // Row i, in column-major storage: elements m[i], m[4+i], ...
        [
            m.to_cols_array()[i],
            m.to_cols_array()[4 + i],
            m.to_cols_array()[8 + i],
            m.to_cols_array()[12 + i],
        ]
    };
    let add = |a: [f32; 4], b: [f32; 4]| [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]];
    let sub = |a: [f32; 4], b: [f32; 4]| [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]];
    [
        add(r(3), r(0)),
        sub(r(3), r(0)),
        add(r(3), r(1)),
        sub(r(3), r(1)),
        r(2),
        sub(r(3), r(2)),
    ]
}

pub fn aabb_visible(planes: &[[f32; 4]; 6], min: Vec3, max: Vec3) -> bool {
    for p in planes {
        let (a, b, c, d) = (p[0], p[1], p[2], p[3]);
        let px = if a >= 0.0 { max.x } else { min.x };
        let py = if b >= 0.0 { max.y } else { min.y };
        let pz = if c >= 0.0 { max.z } else { min.z };
        if a * px + b * py + c * pz + d < 0.0 {
            return false;
        }
    }
    true
}


// ------------------------------------------------------------------ //
// Mob models & textures (procedural, player-skin layout based)

use minecraft_common::entity::MobKind;

fn mob_rect(img: &mut image::RgbaImage, x: u32, y: u32, w: u32, h: u32, c: [u8; 4]) {
    for yy in y..y + h {
        for xx in x..x + w {
            if xx < img.width() && yy < img.height() {
                img.put_pixel(xx, yy, image::Rgba(c));
            }
        }
    }
}

/// Procedural mob skin in the classic 64x32 player layout
/// (64x64 for zombies, who use the humanoid model).
pub fn mob_skin(kind: MobKind) -> Skin {
    if kind == MobKind::Zombie {
        let mut skin = Skin::default_skin();
        // Recolor the default humanoid: green skin, dark clothes.
        let img = image::RgbaImage::from_raw(skin.width, skin.height, skin.rgba.clone()).unwrap();
        let mut out = image::RgbaImage::new(skin.width, skin.height);
        for (x, y, px) in img.enumerate_pixels() {
            let c = match px.0 {
                [196, 143, 105, 255] => [96, 140, 80, 255],
                [58, 38, 20, 255] => [40, 58, 28, 255],
                [0, 169, 169, 255] => [32, 96, 96, 255],
                [64, 64, 200, 255] => [42, 52, 92, 255],
                other => other,
            };
            out.put_pixel(x, y, image::Rgba(c));
        }
        skin.rgba = out.into_raw();
        return skin;
    }
    let (w, h) = (64u32, 32u32);
    let mut img = image::RgbaImage::new(w, h);
    let base: [u8; 4] = match kind {
        MobKind::Pig => [240, 160, 168, 255],
        MobKind::Cow => [138, 90, 59, 255],
        MobKind::Sheep => [232, 232, 232, 255],
        MobKind::Chicken => [242, 242, 242, 255],
        MobKind::Zombie => [96, 140, 80, 255],
        MobKind::PiglinZombie => [196, 140, 120, 255],
        MobKind::EnderDragon => [28, 26, 38, 255],
    };
    mob_rect(&mut img, 0, 0, w, h, base);
    // Head front region is (8,8)-(16,16) in the classic layout.
    let eye = |img: &mut image::RgbaImage, x: u32, y: u32| {
        mob_rect(img, x, y, 2, 2, [255, 255, 255, 255]);
        mob_rect(img, x, y, 1, 1, [16, 16, 16, 255]);
    };
    match kind {
        MobKind::Pig => {
            eye(&mut img, 10, 10);
            eye(&mut img, 13, 10);
            // Snout.
            mob_rect(&mut img, 10, 13, 4, 3, [222, 122, 134, 255]);
            mob_rect(&mut img, 11, 14, 1, 1, [150, 70, 80, 255]);
            mob_rect(&mut img, 13, 14, 1, 1, [150, 70, 80, 255]);
        }
        MobKind::Cow => {
            eye(&mut img, 10, 10);
            eye(&mut img, 14, 10);
            // Muzzle + nostrils + horns.
            mob_rect(&mut img, 9, 13, 6, 3, [201, 161, 138, 255]);
            mob_rect(&mut img, 10, 14, 1, 1, [90, 60, 44, 255]);
            mob_rect(&mut img, 13, 14, 1, 1, [90, 60, 44, 255]);
            mob_rect(&mut img, 6, 6, 3, 2, [226, 220, 200, 255]);
            mob_rect(&mut img, 15, 6, 3, 2, [226, 220, 200, 255]);
            // Cow patches on the body region.
            mob_rect(&mut img, 20, 22, 6, 4, [226, 220, 214, 255]);
            mob_rect(&mut img, 30, 26, 5, 3, [226, 220, 214, 255]);
        }
        MobKind::Sheep => {
            // Gray face, woolly (this texture is tinted white by the
            // body region noise below), dark eyes.
            mob_rect(&mut img, 8, 8, 8, 8, [122, 122, 122, 255]);
            eye(&mut img, 10, 11);
            eye(&mut img, 13, 11);
            for i in 0..60u32 {
                let x = (i * 37 + 11) % 64;
                let y = (i * 23 + 5) % 32;
                mob_rect(&mut img, x, y, 2, 2, [204, 204, 204, 255]);
            }
        }
        MobKind::Chicken => {
            eye(&mut img, 10, 10);
            eye(&mut img, 13, 10);
            // Beak + wattle + comb.
            mob_rect(&mut img, 11, 13, 3, 2, [240, 164, 32, 255]);
            mob_rect(&mut img, 11, 15, 2, 2, [208, 48, 48, 255]);
            mob_rect(&mut img, 11, 8, 2, 2, [208, 48, 48, 255]);
            mob_rect(&mut img, 13, 8, 1, 1, [208, 48, 48, 255]);
        }
        MobKind::PiglinZombie => {
            eye(&mut img, 10, 10);
            eye(&mut img, 13, 10);
            mob_rect(&mut img, 10, 13, 4, 3, [222, 158, 140, 255]);
            mob_rect(&mut img, 11, 14, 1, 1, [120, 70, 60, 255]);
            mob_rect(&mut img, 13, 14, 1, 1, [120, 70, 60, 255]);
            // Brown torso cloth + dark legs.
            mob_rect(&mut img, 16, 16, 24, 16, [110, 76, 48, 255]);
            mob_rect(&mut img, 4, 16, 8, 16, [70, 52, 40, 255]);
            mob_rect(&mut img, 16, 48 - 32, 8, 16, [70, 52, 40, 255]);
        }
        MobKind::EnderDragon => {
            mob_rect(&mut img, 10, 10, 2, 2, [205, 130, 255, 255]);
            mob_rect(&mut img, 13, 10, 2, 2, [205, 130, 255, 255]);
            mob_rect(&mut img, 9, 13, 6, 2, [90, 70, 120, 255]);
        }
        MobKind::Zombie => {}
    }
    Skin {
        width: w,
        height: h,
        rgba: img.into_raw(),
        modern: false,
        slim: false,
    }
}

/// Quadruped / chicken model in world space (front faces -Z local).
pub fn build_mob_mesh(
    kind: MobKind,
    skin: &Skin,
    feet: Vec3,
    yaw: f32,
    walk_phase: f32,
) -> (Vec<Vertex>, Vec<u32>) {
    if kind == MobKind::Zombie {
        return build_player_mesh(skin, feet, yaw, 0.0, walk_phase, false, true);
    }
    let mut verts = Vec::new();
    let mut indices = Vec::new();
    let right = Vec3::new(yaw.cos(), 0.0, -yaw.sin());
    let back = Vec3::new(yaw.sin(), 0.0, yaw.cos());
    let to_world = |local: [f32; 3]| -> [f32; 3] {
        let p = feet + right * local[0] + Vec3::new(0.0, local[1], 0.0) + back * local[2];
        [p.x, p.y, p.z]
    };
    let (sw_w, sw_h) = (skin.width as f32, skin.height as f32);
    let sw = walk_phase.sin() * 0.6;

    macro_rules! add_part {
        ($part:expr, $min:expr, $size:expr, $pivot:expr) => {{
            let part = $part;
            let pivot: Option<([f32; 3], f32)> = $pivot;
            let transform = move |p: [f32; 3]| -> [f32; 3] {
                let local = match pivot {
                    Some((pv, angle)) => {
                        let rel = [p[0] - pv[0], p[1] - pv[1], p[2] - pv[2]];
                        let (s, c) = angle.sin_cos();
                        [
                            pv[0] + rel[0],
                            pv[1] + rel[1] * c - rel[2] * s,
                            pv[2] + rel[1] * s + rel[2] * c,
                        ]
                    }
                    None => p,
                };
                to_world(local)
            };
            push_box(&mut verts, &mut indices, &transform, $min, $size, |fi| {
                let (x, y, w, h) = Skin::face_rect(part, FACES[fi].kind, skin.modern);
                [
                    x as f32 / sw_w,
                    y as f32 / sw_h,
                    (x + w) as f32 / sw_w,
                    (y + h) as f32 / sw_h,
                ]
            });
        }};
    }

    match kind {
        MobKind::Chicken => {
            add_part!(BodyPart::Torso, [-0.17, 0.28, -0.22], [0.34, 0.34, 0.44], None);
            add_part!(BodyPart::Head, [-0.15, 0.6, -0.34], [0.3, 0.3, 0.3], None);
            add_part!(BodyPart::Head, [-0.09, 0.66, -0.46], [0.18, 0.12, 0.12], None);
            add_part!(BodyPart::RightLeg, [0.055, 0.0, -0.02], [0.05, 0.28, 0.05], Some(([0.08, 0.28, 0.0], sw)));
            add_part!(BodyPart::LeftLeg, [-0.105, 0.0, -0.02], [0.05, 0.28, 0.05], Some(([-0.08, 0.28, 0.0], -sw)));
        }
        _ => {
            let leg_h = if kind == MobKind::Pig { 0.38 } else { 0.5 };
            let body_h = kind.height() - leg_h;
            let head_s = 0.45;
            add_part!(BodyPart::Torso, [-0.25, leg_h, -0.45], [0.5, body_h, 0.9], None);
            add_part!(
                BodyPart::Head,
                [-head_s / 2.0, leg_h + body_h - head_s, -0.45 - head_s * 0.82],
                [head_s, head_s, head_s * 0.9],
                None
            );
            // Trot: diagonal leg pairs swing together.
            add_part!(BodyPart::LeftLeg, [-0.2, 0.0, -0.35], [0.1, leg_h, 0.1], Some(([-0.15, leg_h, -0.3], sw)));
            add_part!(BodyPart::RightLeg, [0.1, 0.0, -0.35], [0.1, leg_h, 0.1], Some(([0.15, leg_h, -0.3], -sw)));
            add_part!(BodyPart::RightLeg, [0.1, 0.0, 0.25], [0.1, leg_h, 0.1], Some(([0.15, leg_h, 0.3], sw)));
            add_part!(BodyPart::LeftLeg, [-0.2, 0.0, 0.25], [0.1, leg_h, 0.1], Some(([-0.15, leg_h, 0.3], -sw)));
        }
    }
    (verts, indices)
}


/// First-person arm (right or left) textured from a player skin,
/// elongated along a down-forward axis that swings on attacks.
pub fn build_arm_mesh(
    skin: &Skin,
    eye: Vec3,
    right: Vec3,
    up: Vec3,
    forward: Vec3,
    swing: f32,
    left: bool,
) -> (Vec<Vertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut indices = Vec::new();
    let side = if left { -1.0 } else { 1.0 };
    let centre = eye + right * (0.55 * side) + up * -0.48 + forward * 1.0;
    let total = 0.35 + swing * 1.15;
    let arm_dir = (forward * total.sin() - up * total.cos()).normalize_or_zero();
    let ax = right * (0.11 * side);
    let ay = arm_dir * 0.45;
    let az = ax.cross(ay).normalize_or_zero() * 0.11;
    let corner0 = centre - (ax + ay + az) * 0.5;
    let part = if left { BodyPart::LeftArm } else { BodyPart::RightArm };
    let (sw_w, sw_h) = (skin.width as f32, skin.height as f32);
    let transform = move |p: [f32; 3]| -> [f32; 3] {
        let wp = corner0 + ax * p[0] + ay * p[1] + az * p[2];
        [wp.x, wp.y, wp.z]
    };
    push_box(&mut verts, &mut indices, &transform, [0.0, 0.0, 0.0], [1.0, 1.0, 1.0], |fi| {
        let (x, y, w, h) = Skin::face_rect(part, FACES[fi].kind, skin.modern);
        [
            x as f32 / sw_w,
            y as f32 / sw_h,
            (x + w) as f32 / sw_w,
            (y + h) as f32 / sw_h,
        ]
    });
    (verts, indices)
}
