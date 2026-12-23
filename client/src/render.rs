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
                    // Water surface/bottom subtlety: don't draw the
                    // underside of a water block against air below a
                    // ledge twice; the generic rule already handles it.
                    let tile = block::tile_for_face(def, fi);
                    let uv = atlas.uv(tile);
                    let origin = [wx as f32, y as f32, wz as f32];
                    let start_vert = verts.len() as u32;
                    let before = indices.len();
                    let _ = before;
                    // Push one face with transformed corners.
                    let eu = (uv[2] - uv[0]) * 0.01;
                    let ev = (uv[3] - uv[1]) * 0.01;
                    // Per-vertex ambient occlusion: sample the three
                    // blocks touching this corner on the outer side
                    // of the face (classic 0fps voxel AO).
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
                        let pos = [
                            origin[0] + corner[0],
                            origin[1] + corner[1] * height,
                            origin[2] + corner[2],
                        ];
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
        (BodyPart::RightArm, [0.25, 0.75, -0.125], [0.25, 0.75, 0.25], Some(([0.375, 1.5, 0.0], -sw))),
        (BodyPart::LeftArm, [-0.5, 0.75, -0.125], [0.25, 0.75, 0.25], Some(([-0.375, 1.5, 0.0], sw))),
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
