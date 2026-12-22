// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-codec-packs`: Texture codec (tiled/linear encode and decode) and custom texture packs.
//!
//! Texture packs: finding, decoding on workers, and dumping. `image_interface` reads the pictures.

use crate::surface::SurfaceParams;
use cal3ds_api::Settings;
use cal3ds_common::files::UserDirs;
use cal3ds_pica::rasterizer::LoadProgress;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CustomFormat {
    Rgba8 = 0,
    Bc1 = 1,
    Bc3 = 2,
    Bc5 = 3,
    Bc7 = 4,
    Astc4 = 5,
    Astc6 = 6,
    Astc8 = 7,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomImage {
    pub width: u32,
    pub height: u32,
    pub format: CustomFormat,
    pub levels: Vec<Vec<u8>>,
}
/// Pictures that replace one texture. Images are set once a worker has decoded them.
#[derive(Debug)]
pub struct Material {
    pub hash: u64,
    pub colour_file: PathBuf,
    pub normal_file: Option<PathBuf>,
    /// Colour and normal map; `None` inside if decoding failed.
    pub images: OnceLock<Option<(CustomImage, Option<CustomImage>)>>,
}

pub struct TexturePack {
    _private: (),
}
impl TexturePack {
    pub fn load(dirs: &UserDirs, title_id: u64, settings: &Settings) -> Self {
        todo!("raster-cache-codec-packs")
    }
    pub fn preload(&self, stop: &AtomicBool, progress: LoadProgress<'_>) {
        todo!("raster-cache-codec-packs")
    }
    pub fn material(&self, hash: u64) -> Option<Arc<Material>> {
        todo!("raster-cache-codec-packs")
    }
    /// Decodes now, or on a worker if the settings say so. `true` once the images are there.
    pub fn decode(&self, material: &Arc<Material>) -> bool {
        todo!("raster-cache-codec-packs")
    }
    pub fn dump(&self, params: &SurfaceParams, level: u32, rgba: &[u8], hash: u64) {
        todo!("raster-cache-codec-packs")
    }
    pub fn skip_mipmaps(&self) -> bool {
        todo!("raster-cache-codec-packs")
    }
    pub fn uses_new_hash(&self) -> bool {
        todo!("raster-cache-codec-packs")
    }
}
