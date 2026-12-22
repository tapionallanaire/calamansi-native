// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-artic`: Artic Base: remote archives, cache, secure values and network loader.
//!
//! A title that a console serves over the network, and the setup title that hands over its keys and files.

use cal3ds_common::files::UserDirs;
use cal3ds_fs::LoadResult;
use cal3ds_hle::loader_api::AppLoader;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Setup {
    None,
    Old3ds,
    New3ds,
}

pub fn open(address: &str, setup: Setup, dirs: &UserDirs) -> LoadResult<Box<dyn AppLoader>> {
    todo!("fs-artic")
}
