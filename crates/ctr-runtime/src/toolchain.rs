//! The C compiler and linker a build runs, and the C library it builds against.

use anyhow::{anyhow, Result};
use recomp3ds::compile::Compiler;
use std::path::{Path, PathBuf};

/// minSdk in android/app/build.gradle.kts, and the level tools/android_sysroot.py packs.
const API: u32 = 29;
const TRIPLE: &str = "aarch64-linux-android";
/// What every Android build compiles with, on the device and on a PC, besides the paths. Part of a
/// build's identity (`builder::identity`).
pub const ANDROID_FLAGS: &str = "-mno-outline-atomics -fPIC -fvisibility=hidden";
/// Android runs programs of an app's own files through its loader only.
const LOADER: &str = "/system/bin/linker64";
/// What LlvmToolchain.kt leaves in the unpacked sysroot: which zip it came from.
const SYSROOT_STAMP: &str = ".stamp";

#[derive(Debug, Clone)]
pub struct Toolchain {
    clang: PathBuf,
    linker: PathBuf,
    /// the compiler's own headers, when it can't find them by itself
    compiler_headers: Option<PathBuf>,
    sysroot: PathBuf,
    loader: Option<&'static str>,
}

impl Toolchain {
    /// The clang and lld the app carries, unpacked at `llvm`, and the C library headers and stubs
    /// (tools/android_sysroot.py) unpacked at `sysroot`.
    pub fn on_device(llvm: &Path, sysroot: &Path) -> Toolchain {
        Toolchain {
            clang: llvm.join("bin/clang"),
            linker: llvm.join("bin/ld.lld"),
            // started by the loader, clang takes the loader's folder for its own
            compiler_headers: Some(llvm.join("include")),
            sysroot: sysroot.to_owned(),
            loader: Some(LOADER),
        }
    }

    /// An installed NDK, for building on a PC.
    pub fn ndk(ndk: &Path) -> Result<Toolchain> {
        // absolute, not canonical: clang doesn't take Windows' \\?\ paths
        let ndk = std::path::absolute(ndk)?;
        let host = if cfg!(windows) {
            "windows-x86_64"
        } else if cfg!(target_os = "macos") {
            "darwin-x86_64"
        } else {
            "linux-x86_64"
        };
        let root = ndk.join("toolchains/llvm/prebuilt").join(host);
        let program = |name: &str| root.join("bin").join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let toolchain = Toolchain {
            clang: program("clang"),
            linker: program("ld.lld"),
            compiler_headers: None,
            sysroot: root.join("sysroot"),
            loader: None,
        };
        if !toolchain.clang.is_file() {
            return Err(anyhow!("there is no Android NDK compiler at {}", toolchain.clang.display()));
        }
        Ok(toolchain)
    }

    /// Points recomp3ds at this toolchain. It reads the environment, which is the process's, so only
    /// the one build that runs at a time (`builder`) calls this.
    pub(crate) fn select(&self) -> Compiler {
        let vars = [
            ("RECOMP_LOADER", self.loader.unwrap_or_default().to_owned()),
            ("RECOMP_LD", self.linker.display().to_string()),
            ("RECOMP_TARGET", format!("{TRIPLE}{API}")),
            ("RECOMP_CFLAGS", self.cflags()),
            ("RECOMP_LDFLAGS", self.ldflags()),
        ];
        for (name, value) in vars {
            // SAFETY: nothing else in the process reads or writes these while a build runs
            unsafe { std::env::set_var(name, value) };
        }
        Compiler::new(&self.clang, &[])
    }

    fn cflags(&self) -> String {
        let headers = match &self.compiler_headers {
            Some(own) => {
                let system = self.sysroot.join("usr/include");
                // the compiler's before the C library's, which wrap them
                format!(
                    "-nostdlibinc -nobuiltininc -isystem {} -isystem {} -isystem {}",
                    own.display(),
                    system.display(),
                    system.join(TRIPLE).display()
                )
            }
            None => format!("--sysroot={}", self.sysroot.display()),
        };
        format!("{ANDROID_FLAGS} {headers}")
    }

    fn ldflags(&self) -> String {
        let libraries = self.sysroot.join("usr/lib").join(TRIPLE).join(API.to_string());
        format!("-L {} --as-needed -lc -lm -ldl", libraries.display())
    }

    /// Which C library headers objects are compiled against, for the object cache's keys: the zip
    /// they came from, or none for an NDK's, which its clang's version tells.
    pub(crate) fn sysroot_version(&self) -> String {
        std::fs::read_to_string(self.sysroot.join(SYSROOT_STAMP)).unwrap_or_default()
    }
}
