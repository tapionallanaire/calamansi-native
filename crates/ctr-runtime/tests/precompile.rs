//! The precompile of a built game on this machine's own Vulkan driver, in a process of its own
//! as the app has it.

use ctr_runtime::build_identity::CodeSources;
use ctr_runtime::precompile::{pipeline_cache_path, run};
use recomp3ds::abi::Memory;
use std::sync::atomic::AtomicBool;

#[test]
fn a_game_is_precompiled_once_per_driver_and_can_be_stopped() {
    if zakuro_gpu::precompile::own_device().is_err() {
        eprintln!("no Vulkan GPU here, nothing to precompile with");
        return;
    }
    let dir = std::env::temp_dir().join(format!("calamansi-precompile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = serde_json::json!({
        "schema_version": ctr_runtime::builder::BUILD_SCHEMA_VERSION,
        "dump_path": "", "library_path": "", "vertex_dir": "",
        "info": { "title_id": 1, "title_id_hex": "0000000000000001", "app_title": "", "product_code": "", "is_new3ds": false },
        "profile": null, "generated_files": 0, "generated_bytes": 0, "override_count": 0,
        "vertex_shaders_extracted": 0, "build_secs": 0.0,
        "identity": CodeSources::default().identity(1, Memory::here()),
    });
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    let go = |build: &str, stop: bool, seen: &mut (usize, usize)| {
        run(&dir, &dir, None, build, &AtomicBool::new(stop), &mut |done, total| *seen = (done, total)).map_err(|e| e.to_string())
    };

    let mut seen = (0, 0);
    assert_eq!(go("first", true, &mut seen), Err("Stopped.".to_owned()));
    let said = go("first", false, &mut seen).unwrap();
    assert!(said.starts_with("Precompiled "), "{said}");
    assert!(seen.1 > 0 && seen.0 == seen.1, "{seen:?}");
    assert!(pipeline_cache_path(&dir).is_file());

    seen = (0, 0);
    assert!(go("first", false, &mut seen).unwrap().contains("already"));
    assert_eq!(seen, (0, 0));
    assert!(go("second", false, &mut seen).unwrap().starts_with("Precompiled "));
    std::fs::remove_dir_all(&dir).unwrap();
}
