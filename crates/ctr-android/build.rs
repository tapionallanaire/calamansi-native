//! Writes `READY`, the settings that emulation reads in this build, for `src/emulation.rs`.

use std::fs;
use std::path::Path;

#[path = "src/emulation_ready.rs"]
mod emulation_ready;

fn main() {
    let read = |path: &str| {
        println!("cargo:rerun-if-changed={path}");
        fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"))
    };
    let (features, port_map) = (read("src/emulation_features.tsv"), read("../../backend/port_map.tsv"));
    let ready = emulation_ready::ready(&features, &port_map).unwrap_or_else(|e| panic!("{e}"));
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("emulation_features.rs");
    fs::write(&out, format!("const READY: &[&str] = &{ready:?};\n")).unwrap();
}
