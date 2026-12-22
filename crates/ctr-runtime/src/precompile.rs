//! Makes a built game's pipelines ahead of play, into the cache its session reads, with the
//! driver and switches that session would have (`zakuro_gpu::precompile`).
//!
//! It loads the game's Vulkan driver and sets process-wide renderer options, so it needs a
//! process of its own: the app runs it in `:shaders`, never beside a session.

use crate::builder::load_build_manifest;
use crate::gates::apply_profile_env;
use crate::profiles::profile_for_title;
use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use zakuro_gpu::backend::{set_renderer_options, RendererOptions};
use zakuro_gpu::precompile;

/// Where a built game keeps its pipelines; the keys and the precompile's manifest lie beside.
pub fn pipeline_cache_path(build_dir: &Path) -> PathBuf {
    build_dir.join("vk_pipeline_cache.bin")
}

/// Precompiles the game built in `build_dir`, and says in a sentence for the player what was
/// done. `system_build` names the Android build, whose update can bring another driver.
pub fn run(
    build_dir: &Path,
    data_dir: &Path,
    custom_driver: Option<&Path>,
    system_build: &str,
    cancelled: &AtomicBool,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<String> {
    let manifest = load_build_manifest(build_dir)?;
    let title = manifest.info.title_id;
    let profile = profile_for_title(title).or_else(|| manifest.profile.clone());
    let env = apply_profile_env(
        &manifest.info.title_id_hex,
        profile.as_ref(),
        data_dir,
        &pipeline_cache_path(build_dir),
        custom_driver,
    );
    let set = |key: &str| std::env::var(key).unwrap_or_default();
    if env.active_switches.iter().any(|s| s.key == "ZAKURO_RASTERIZER" && s.value == "software") {
        return Ok("This game draws in software and has no shaders to precompile.".to_owned());
    }

    let driver = set("CALAMANSI_VK_DRIVER");
    let driver = (!driver.is_empty()).then(|| PathBuf::from(driver));
    // these change the pipelines made too
    let identity = format!(
        "{} guard={} tu={}",
        crate::driver::identity(driver.as_deref(), system_build),
        set("CALAMANSI_SAFE_GPU_SHADERS"),
        set("TU_DEBUG")
    );
    let game = RendererOptions::from_environment();
    let already = "This game's shaders are already precompiled for this graphics driver.";
    if precompile::current(title, game, &identity) {
        return Ok(already.to_owned());
    }
    set_renderer_options(precompile::options(game));
    let device = precompile::own_device().map_err(|e| anyhow!(e))?;
    let outcome = precompile::run(device, title, game, &identity, cancelled, progress).map_err(|e| anyhow!(e))?;
    log::info!("shader precompile of {}: {outcome:?}", manifest.info.title_id_hex);
    if outcome.already {
        return Ok(already.to_owned());
    }
    let seconds = outcome.seconds.round().max(1.0);
    Ok(match outcome.recorded {
        0 => format!(
            "Precompiled {} common shaders in {seconds} s. Play the game once and its own shaders can be precompiled too.",
            outcome.pipelines
        ),
        recorded => format!(
            "Precompiled {} shaders in {seconds} s, {recorded} of them from your earlier play.",
            outcome.pipelines
        ),
    })
}
