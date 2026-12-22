//! Fire Emblem Awakening's overrides, compiled for this PC from `titles/` for both releases: they
//! get every function they ask the app for, and the feet mod's math holds.

use ctr_runtime::title_code::{self, CodeBuild};
use ctr_runtime::title_host;
use recomp3ds::compile;
use std::fs;

#[test]
fn both_releases_overrides_build_and_get_their_functions() {
    let compiler = compile::check(None).expect("a C compiler");
    for (program_id, feet) in [(awakening_mods::USA, "0x00306300"), (awakening_mods::EUR, "0x00306964")] {
        let dir = std::env::temp_dir().join(format!("ctr-overrides-{program_id:X}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let overrides = title_code::overrides(program_id, CodeBuild::Cartridge(0));
        assert_eq!(overrides.len(), 3);
        assert!(title_code::overrides(program_id, CodeBuild::Update(0)).is_empty(), "their addresses are the cartridge's");
        let mut header = String::from("#include \"recomp.h\"\n");
        for (name, text) in overrides {
            for replaced in text.lines().filter_map(|line| line.strip_prefix("RECOMP_OVERRIDE(")?.split(')').next()) {
                header += &format!("static uint32_t original_{replaced}(Context *ctx) {{ (void)ctx; return 0; }}\n");
            }
            fs::write(dir.join(name), text.as_bytes()).unwrap();
        }
        assert!(header.contains(&format!("original_{feet}(")), "the feet override replaces {feet}");
        fs::write(dir.join("recomp.h"), recomp3ds::codegen::HEADER).unwrap();
        fs::write(dir.join("overrides.h"), header).unwrap();
        fs::write(dir.join("feet_test.c"), include_str!("feet_test.c")).unwrap();
        let sources = ["recall_fate.c", "bonus_box.c", "feet_test.c"].map(str::to_owned);
        let library = dir.join(format!("overrides{}", std::env::consts::DLL_SUFFIX));
        compile::compile(&compiler, &dir, &sources, &library, &|_, _, _| true, false).unwrap();
        // SAFETY: the library was just made from sources that run nothing when loaded, and
        // feet_test takes nothing and gives a u32
        unsafe {
            let loaded = libloading::Library::new(&library).unwrap();
            assert_eq!(title_host::bind(&library).unwrap(), 9);
            let test = loaded.get::<extern "C" fn() -> u32>(b"feet_test").unwrap();
            assert_eq!(test(), 0, "a bit for each of feet_test.c's checks that failed");
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
