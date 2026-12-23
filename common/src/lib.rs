//! Shared engine core for the Rust reimplementation.
//!
//! Everything both binaries agree on lives here: the two target editions
//! (1.8.9 and 26.4), the block registry, deterministic world generation,
//! voxel physics, the binary multiplayer protocol, skin handling, the
//! generated 32px default texture atlas, and resource-pack loading
//! (legacy 1.8.9 and modern layouts).

pub mod anticheat;
pub mod crafting;
pub mod entity;
pub mod block;
pub mod faithful;
pub mod physics;
pub mod player;
pub mod protocol;
pub mod resource_pack;
pub mod skin;
pub mod textures;
pub mod version;
pub mod world;
pub mod worldgen;

pub use glam::Vec3;
