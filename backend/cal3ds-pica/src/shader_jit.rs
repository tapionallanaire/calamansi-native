// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-jit-a64`: ARM64 shader JIT and background compile with interpreter fallback.
//!
//! PICA shaders as A64 code. `cal3ds-cpu` has an encoder too, but it sits beside this crate, not below;
//! the few instructions needed here are encoded locally.

use crate::shader::{Emitter, Interpreter, PROGRAM_WORDS, ShaderEngine, ShaderSetup, ShaderUnit};
use cal3ds_common::host::{ThreadWorker, sync_instruction_cache};
use cal3ds_common::logging::trace_markers::{Counter, trace, trace_count};
use cal3ds_common::math::{HashKeyMap, hash_combine};
use memmap2::{Mmap, MmapMut};
use std::any::Any;
use std::collections::hash_map::Entry;
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

mod assembler;
mod compiler;
#[cfg(test)]
mod tests;

/// The emitter of a run, as compiled code hands it back to the functions it calls.
type EmitterSlot<'a> = Option<&'a mut dyn Emitter>;

/// A program that was compiled from every entry point.
struct JitShader {
    memory: Mmap,
    /// Byte offset of each instruction in the code.
    entries: Box<[u32]>,
}

impl JitShader {
    fn new(program: &[u32; PROGRAM_WORDS], swizzles: &[u32; PROGRAM_WORDS]) -> io::Result<Self> {
        let code = compiler::compile(program, swizzles);
        let bytes: &[u8] = bytemuck::cast_slice(&code.words);
        // Never writable and executable at once, which Android may refuse.
        let mut memory = MmapMut::map_anon(bytes.len())?;
        memory[..bytes.len()].copy_from_slice(bytes);
        let memory = memory.make_exec()?;
        // SAFETY: the mapping is that long.
        unsafe { sync_instruction_cache(memory.as_ptr(), bytes.len()) };
        Ok(Self { memory, entries: code.entries })
    }

    #[cfg(target_arch = "aarch64")]
    fn run(&self, setup: &ShaderSetup, unit: &mut ShaderUnit, mut emitter: EmitterSlot<'_>) {
        type Code =
            unsafe extern "C" fn(*const crate::shader::Uniforms, *mut ShaderUnit, *const u8, *mut EmitterSlot<'_>);
        let entry = &self.memory[self.entries[setup.entry as usize] as usize..];
        // SAFETY: the mapping starts with a function of this type, whose code reads the uniforms, works on the unit and
        // jumps to the entry, which is the place of an instruction in it. It takes the slot to `emit` and `set_emit` only.
        unsafe {
            let code: Code = std::mem::transmute(self.memory.as_ptr());
            code(&setup.uniforms, unit, entry.as_ptr(), &mut emitter);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    fn run(&self, _: &ShaderSetup, _: &mut ShaderUnit, _: EmitterSlot<'_>) {
        unreachable!("there is no engine on this host");
    }
}

/// What became of a program: `None` while the background thread compiles it.
///
/// Where the host gives no executable memory the inner one is `None`, and the program is interpreted.
type Compiled = Option<Option<Arc<JitShader>>>;

#[derive(Default)]
struct Cache {
    /// By the hashes of program and operand descriptors.
    shaders: Mutex<HashKeyMap<Compiled>>,
    /// The background thread has finished one.
    compiled: Condvar,
}

impl Cache {
    fn lock(&self) -> MutexGuard<'_, HashKeyMap<Compiled>> {
        self.shaders.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn compile(&self, key: u64, program: &[u32; PROGRAM_WORDS], swizzles: &[u32; PROGRAM_WORDS], by: &str) {
        let start = Instant::now();
        let shader = JitShader::new(program, swizzles)
            .inspect_err(|error| log::error!("no memory for a compiled PICA shader, it is interpreted: {error}"));
        self.lock().insert(key, Some(shader.ok().map(Arc::new)));
        self.compiled.notify_all();
        log::debug!("PICA shader compiled for the CPU {by}: {:.1} ms", start.elapsed().as_secs_f64() * 1e3);
    }
}

pub struct JitEngine {
    cache: Arc<Cache>,
    /// Compiles the shaders that small batches came across.
    compiler: ThreadWorker,
}

impl JitEngine {
    /// `None` if the host is not arm64.
    pub fn new() -> Option<Self> {
        cfg!(target_arch = "aarch64")
            .then(|| Self { cache: Arc::default(), compiler: ThreadWorker::new(1, "PICA shader JIT") })
    }
}

fn select(setup: &mut ShaderSetup, shader: &Option<Arc<JitShader>>) {
    setup.cached_shader = shader.clone().map(|shader| shader as Arc<dyn Any + Send + Sync>);
}
/// Sets the entry point and gives the key of the program.
fn enter(setup: &mut ShaderSetup, entry: u32) -> u64 {
    assert!((entry as usize) < PROGRAM_WORDS);
    setup.entry = entry;
    hash_combine(setup.program_hash(), setup.swizzle_hash())
}

impl ShaderEngine for JitEngine {
    fn prepare(&mut self, setup: &mut ShaderSetup, entry: u32) {
        let key = enter(setup, entry);
        let mut shaders = self.cache.lock();
        // Only this thread adds programs, so one that is missing is not begun meanwhile.
        if let Entry::Vacant(place) = shaders.entry(key) {
            place.insert(None);
            drop(shaders);
            let _trace = trace("ShaderJit::Compile");
            let _hitch = compile_scope();
            trace_count(Counter::ShaderJitCompiles, 1);
            self.cache.compile(key, &setup.program, &setup.swizzles, "by its caller");
            shaders = self.cache.lock();
        } else if shaders[&key].is_none() {
            // On its way through the background thread, for a small batch that came before.
            let _hitch = compile_scope();
            let waited = self.cache.compiled.wait_while(shaders, |shaders| shaders[&key].is_none());
            shaders = waited.unwrap_or_else(PoisonError::into_inner);
        }
        select(setup, shaders[&key].as_ref().expect("compiled above, or waited for"));
    }

    fn prepare_if_ready(&mut self, setup: &mut ShaderSetup, entry: u32) -> bool {
        let key = enter(setup, entry);
        match self.cache.lock().entry(key) {
            Entry::Occupied(known) => {
                let Some(shader) = known.get() else { return false };
                select(setup, shader);
                return true;
            }
            Entry::Vacant(place) => place.insert(None),
        };
        // Compiling a program takes around ten milliseconds on a phone, most of a frame, and a handful of vertices are
        // interpreted in a fraction of that. So it is done in the background, from copies: the game may have loaded
        // other code by the time it is its turn.
        let (cache, program, swizzles) = (self.cache.clone(), setup.program.clone(), setup.swizzles.clone());
        self.compiler.queue(move || {
            let _trace = trace("ShaderJit::Compile (background)");
            cache.compile(key, &program, &swizzles, "in the background");
        });
        false
    }

    fn run(&self, setup: &ShaderSetup, unit: &mut ShaderUnit, emitter: Option<&mut dyn Emitter>) {
        match setup.cached_shader.as_deref().and_then(|shader| shader.downcast_ref::<JitShader>()) {
            Some(shader) => shader.run(setup, unit, emitter),
            None => Interpreter.run(setup, unit, emitter),
        }
    }
}

/// Counts for the hitch summary, which is not there in the tests of this crate.
#[cfg(not(test))]
fn compile_scope() -> cal3ds_common::hitch_tracker::HitchScope {
    use cal3ds_common::hitch_tracker::{Category, ScopeMode, hitch_scope};
    hitch_scope(Category::ShaderCompile, ScopeMode::Exclusive)
}
#[cfg(test)]
fn compile_scope() -> Option<()> {
    None
}
