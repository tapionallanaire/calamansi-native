// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-settings-hacks`: what `settings::build` says about this build.
// Ported from azahar-rf CMakeModules/GenerateBuildInfo.cmake and GenerateSCMRev.cmake. Copyright Citra / Azahar Emulator
// Project contributors.
//!
//! Only optimized builds look at the commit and at the other crates. Every crate of the backend depends on this one, so a
//! build for development would otherwise start from nothing after each commit and each change of the JIT.

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

/// What decides how a cached shader is made and stored.
const SHADERS: &[&str] = &[
    "cal3ds-pica/src/fs_config.rs",
    "cal3ds-pica/src/fs_spirv",
    "cal3ds-pica/src/fs_spirv.rs",
    "cal3ds-pica/src/glsl",
    "cal3ds-pica/src/glsl.rs",
    "cal3ds-pica/src/regs",
    "cal3ds-pica/src/regs.rs",
    "cal3ds-pica/src/shader",
    "cal3ds-pica/src/shader.rs",
    "cal3ds-pica/src/shader_gen",
    "cal3ds-pica/src/shader_gen.rs",
    "cal3ds-pica/src/vs_spirv",
    "cal3ds-pica/src/vs_spirv.rs",
    "cal3ds-vulkan/src/disk_cache",
    "cal3ds-vulkan/src/disk_cache.rs",
    "cal3ds-vulkan/src/pipelines",
    "cal3ds-vulkan/src/pipelines.rs",
];
/// The recompiler and the state that its code works on.
const RECOMPILER: &[&str] = &[
    "cal3ds-api/src/cpu.rs",
    "cal3ds-cpu/src/interface",
    "cal3ds-cpu/src/interface.rs",
    "cal3ds-cpu/src/jit_asm",
    "cal3ds-cpu/src/jit_asm.rs",
    "cal3ds-cpu/src/jit_direct",
    "cal3ds-cpu/src/jit_direct.rs",
    "cal3ds-cpu/src/jit_glue",
    "cal3ds-cpu/src/jit_glue.rs",
    "cal3ds-cpu/src/jit_ir",
    "cal3ds-cpu/src/jit_ir.rs",
    "cal3ds-cpu/src/jit_ops",
    "cal3ds-cpu/src/jit_ops.rs",
    "cal3ds-cpu/src/jit_runtime",
    "cal3ds-cpu/src/jit_runtime.rs",
    "cal3ds-cpu/src/jit_thumb",
    "cal3ds-cpu/src/jit_thumb.rs",
];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=GITHUB_REF_TYPE");
    println!("cargo::rerun-if-env-changed=GITHUB_REF_NAME");
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    set("DATE", &utc(now));

    let optimized = std::env::var("PROFILE").is_ok_and(|profile| profile == "release");
    let git = |args: &[&str]| if optimized { git(args) } else { None };
    let unknown = || "UNKNOWN".to_owned();
    let revision = git(&["rev-parse", "HEAD"]).unwrap_or_else(unknown);
    set("BRANCH", &git(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_else(unknown));
    set("DESCRIPTION", &git(&["describe", "--always", "--long", "--dirty"]).unwrap_or_else(unknown));
    // Written at each commit and each switch. In a worktree of its own it is not below `.git`.
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]).filter(|log| Path::new(log).exists()) {
        println!("cargo::rerun-if-changed={log}");
    }
    let tag = std::env::var("GITHUB_REF_TYPE").is_ok_and(|kind| kind == "tag");
    let tag = std::env::var("GITHUB_REF_NAME").ok().filter(|name| tag && !name.is_empty());
    set("VERSION", tag.as_deref().unwrap_or("0"));
    set("FULL_NAME", tag.as_deref().unwrap_or(revision.get(..7).unwrap_or(&revision)));
    set("REVISION", &revision);

    if optimized {
        set("SHADER_CACHE", &sources(SHADERS));
        set("RECOMPILER_CACHE", &sources(RECOMPILER));
    }
}

fn set(name: &str, value: &str) {
    println!("cargo::rustc-env=CAL3DS_BUILD_{name}={value}");
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok().filter(|output| output.status.success())?;
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned()).filter(|text| !text.is_empty())
}

/// A hash of the names and contents of these files and folders. A name that does not exist is passed over: a module may
/// have a folder or not.
fn sources(names: &[&str]) -> String {
    let mut files = Vec::new();
    for name in names {
        let path = Path::new("..").join(name);
        if path.exists() {
            // For a folder cargo looks at everything in it.
            println!("cargo::rerun-if-changed={}", path.display());
            collect(path, &mut files);
        }
    }
    assert!(!files.is_empty(), "the sources of the other crates are not beside this one");
    files.sort();
    let mut hasher = DefaultHasher::new();
    for file in files {
        // The separator of the host must not matter.
        hasher.write(file.to_string_lossy().replace('\\', "/").as_bytes());
        hasher.write(&std::fs::read(&file).unwrap());
    }
    format!("{:016x}", hasher.finish())
}

fn collect(path: PathBuf, files: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for entry in std::fs::read_dir(path).unwrap() {
            collect(entry.unwrap().path(), files);
        }
    } else {
        files.push(path);
    }
}

/// `2026-12-22T10:20:30Z`.
fn utc(seconds: u64) -> String {
    let (mut days, time) = (seconds / 86400, seconds % 86400);
    let leap = |year: u64| year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let mut year = 1970;
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let mut month = 1;
    for length in [31, 28 + u64::from(leap(year)), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    format!("{year}-{month:02}-{:02}T{:02}:{:02}:{:02}Z", days + 1, time / 3600, time / 60 % 60, time % 60)
}
