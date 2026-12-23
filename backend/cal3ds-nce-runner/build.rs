// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-runner`: how the runner is linked: no library, no start files, at an address above the emulated
//! address space. `build_runner.py` adds the compiler's part.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("arm") {
        return;
    }
    for argument in [
        "-nostdlib",
        "-static",
        "-Wl,--image-base=0x70000000",
        "-Wl,-z,max-page-size=16384",
        "-Wl,--build-id=none",
        "-Wl,-e,_start",
    ] {
        println!("cargo:rustc-link-arg-bin=cal3ds-nce-runner={argument}");
    }
}
