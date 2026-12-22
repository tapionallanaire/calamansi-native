// SPDX-License-Identifier: GPL-3.0-or-later
//! `Core::System` as code below the run loop sees it. Contract of wave 0.

use crate::framework::{Module, ModuleId, RunAheadPolicy};
use crate::ipc::Request;
use crate::kernel::Kernel;
use crate::objects::WakeReason;
use crate::perf::{FrameLimiter, PerfStats, absorb_as_limiter};
use crate::timing::{EventFn, EventId, Timing};
use cal3ds_api::dsp::{DspEvent, DspPort};
use cal3ds_api::gpu::{GpuPort, RaisedInterrupt};
use cal3ds_api::host::Host;
use cal3ds_api::pacing::Pacing;
use cal3ds_api::{ObjId, Settings, StateError, StateReader, StateWriter, VAddr};
use cal3ds_common::files::UserDirs;
use cal3ds_common::hitch_tracker;
use cal3ds_common::logging::trace_markers::{self, trace, trace_async_begin, trace_async_end};
use cal3ds_mem::GuestMemory;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

/// Everything the emulation thread owns except the CPU cores, which sit beside it in `Backend` so that a
/// core can run while its SVCs borrow this.
pub struct Machine {
    pub mem: Arc<GuestMemory>,
    pub kernel: Kernel,
    pub timing: Timing,
    pub gpu: Arc<dyn GpuPort>,
    pub dsp: Box<dyn DspPort>,
    pub host: Arc<dyn Host>,
    /// Swapped between frames, never during one.
    pub settings: Arc<Settings>,
    /// The speed a program set with `svcKernelSetState`, in place of `Settings::frame_limit`; `None` once it takes that
    /// back. `Backend` puts it into the settings between frames. New settings from the host with another limit end it.
    pub frame_limit_override: Option<f64>,
    pub pacing: Arc<Pacing>,
    pub perf: PerfStats,
    pub dirs: UserDirs,
    /// Title that was launched, for per-title hacks. 0 before.
    pub title_id: u64,
    pub hooks: Hooks,
    pub ext: Extensions,
    events: Vec<EventFn>,
    modules: Vec<ModuleSlot>,
    module_ids: HashMap<TypeId, ModuleId>,
    /// VBlanks that ended, to name them in a trace.
    frames: i32,
}

struct ModuleSlot {
    name: &'static str,
    /// `None` while the module runs.
    module: Option<Box<dyn DynModule>>,
}

/// Calls from the kernel and the ports up into code that depends on the kernel. Installed at boot, in
/// the same order each time, and not part of a state.
#[derive(Default)]
pub struct Hooks {
    /// `gsp` puts it in the relay queues.
    pub gpu_interrupt: Option<fn(&mut Machine, RaisedInterrupt)>,
    /// `dsp::DSP` signals the event the game registered.
    pub dsp_event: Option<fn(&mut Machine, DspEvent)>,
    /// After `GpuPort::vblank`: cheats, HID, plugin loader, movie.
    pub vblank: Vec<fn(&mut Machine)>,
    /// The time of a frame has come: `hid` reads the input at once. See [`Machine::end_frame`].
    pub frame_begin: Option<fn(&mut Machine)>,
    pub process_run: Vec<fn(&mut Machine, ObjId)>,
    pub process_exit: Vec<fn(&mut Machine, ObjId)>,
    pub thread_exit: Vec<fn(&mut Machine, ObjId)>,
    /// A service port appeared; `srv:` wakes who waits for it.
    pub service_registered: Vec<fn(&mut Machine, &str)>,
    /// Memory layout of a process changed; the plugin loader tells its plugin.
    pub memory_changed: Vec<fn(&mut Machine, ObjId)>,
    /// `svcOutputDebugString` with length 0: a file request to the debugger, at this address.
    pub debug_io: Option<fn(&mut Machine, VAddr)>,
    /// `svcBreak`, or `err:f` with the code of the error, and a report.
    pub guest_error: Vec<fn(&mut Machine, Option<u32>, &str)>,
}

/// State that crates above the kernel keep in the machine, by type: the title loaders, the cheat engine,
/// the movie, the Artic client, the debugger. DESIGN.md lists each type and its owner.
#[derive(Default)]
pub struct Extensions(HashMap<TypeId, Box<dyn Any + Send>>);

impl Extensions {
    pub fn insert<T: Any + Send>(&mut self, value: T) {
        self.0.insert(TypeId::of::<T>(), Box::new(value));
    }
    pub fn get<T: Any + Send>(&self) -> Option<&T> {
        self.0.get(&TypeId::of::<T>())?.downcast_ref()
    }
    pub fn get_mut<T: Any + Send>(&mut self) -> Option<&mut T> {
        self.0.get_mut(&TypeId::of::<T>())?.downcast_mut()
    }
    pub fn take<T: Any + Send>(&mut self) -> Option<Box<T>> {
        self.0.remove(&TypeId::of::<T>())?.downcast().ok()
    }
}

/// Object-safe side of [`Module`]; `framework` implements it for every module.
pub trait DynModule: Any + Send {
    /// Runs the command and writes the reply, or an error reply if the handler failed.
    fn request(&mut self, m: &mut Machine, request: &mut Request);
    fn connected(&mut self, m: &mut Machine, target: crate::Target, session: ObjId);
    fn closed(&mut self, m: &mut Machine, target: crate::Target, session: ObjId);
    fn woken(&mut self, m: &mut Machine, request: &mut Request, wake: crate::Wake, why: WakeReason);
    fn save(&self, w: &mut StateWriter<'_>);
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError>;
    fn loaded(&mut self, m: &mut Machine);
    /// [`Module::RUN_AHEAD`]
    fn run_ahead(&self) -> RunAheadPolicy;
}

/// In [`Machine::ext`]: the program asked for the end of the emulation (`System::RequestShutdown`). `svcKernelSetState`,
/// `srv:`, `apt` and the debugger leave it there; the run loop takes it after the slice and ends the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShutdownRequest;

/// The ports and services that [`Machine::new`] connects.
pub struct MachineParts {
    pub mem: Arc<GuestMemory>,
    pub kernel: Kernel,
    pub gpu: Arc<dyn GpuPort>,
    pub dsp: Box<dyn DspPort>,
    pub host: Arc<dyn Host>,
    pub settings: Arc<Settings>,
    pub pacing: Arc<Pacing>,
    pub dirs: UserDirs,
}

impl Machine {
    pub fn new(parts: MachineParts, timing: Timing, perf: PerfStats) -> Self {
        Self {
            mem: parts.mem,
            kernel: parts.kernel,
            timing,
            gpu: parts.gpu,
            dsp: parts.dsp,
            host: parts.host,
            settings: parts.settings,
            frame_limit_override: None,
            pacing: parts.pacing,
            perf,
            dirs: parts.dirs,
            title_id: 0,
            hooks: Hooks::default(),
            ext: Extensions::default(),
            events: Vec::new(),
            modules: Vec::new(),
            module_ids: HashMap::new(),
            frames: 0,
        }
    }

    /// Register events in the same order in every run: a state stores their numbers.
    pub fn register_event(&mut self, name: &'static str, run: EventFn) -> EventId {
        let id = self.timing.register(name);
        assert_eq!(id.0 as usize, self.events.len(), "events must be registered through Machine");
        self.events.push(run);
        id
    }
    /// Runs the events that are due on `core`.
    pub fn run_events(&mut self, core: usize) {
        while let Some(due) = self.timing.pop_due(core) {
            self.events[due.event.0 as usize](self, due.user, due.late);
        }
    }
    /// Delivers what GPU and DSP raised. After each DSP call and at the end of a slice.
    pub fn pump_ports(&mut self) {
        let mut interrupts = Vec::new();
        self.gpu.take_interrupts(&mut interrupts);
        if let Some(hook) = self.hooks.gpu_interrupt {
            interrupts.into_iter().for_each(|raised| hook(self, raised));
        }
        let mut events = Vec::new();
        self.dsp.take_events(&mut events);
        if let Some(hook) = self.hooks.dsp_event {
            events.into_iter().for_each(|event| hook(self, event));
        }
    }

    /// The emulation's part of a frame's end (`RendererBase::EndEmulatedFrame`), after `GpuPort::vblank`: figures, the wait
    /// for the time of the frame, and the clock of the emulated processor. The run loop calls it, but not for a frame that
    /// Run-Ahead plays without showing it.
    pub fn end_frame(&mut self, limiter: &mut FrameLimiter) {
        trace_async_end("EmuFrame", self.frames);
        trace_markers::end_frame();
        hitch_tracker::end_period();
        self.frames = self.frames.wrapping_add(1);
        let now_us = self.timing.global_time_us();
        self.perf.note_presented(now_us);
        self.perf.end_system_frame();

        self.gpu.end_frame();

        {
            let _trace = trace("FrameLimiter");
            let _hitch = absorb_as_limiter();
            limiter.limit(now_us, self.settings.frame_limit);
        }
        let (emulated, work, cpu) = limiter.last_interval();
        self.timing.govern_clock(emulated, work, cpu, self.settings.frame_limit / 100.0);

        // The wait spans most of a frame on a fast host. An input in it would only show at the next update of HID, which a
        // game that looks right after VBlank misses until the frame after. So HID updates now, at the cost of its timing.
        if let Some(hook) = self.hooks.frame_begin {
            hook(self);
        }
        self.perf.begin_system_frame();
        trace_async_begin("EmuFrame", self.frames);
    }

    /// Adds a module before its ports are registered. `framework::install` is the caller.
    pub(crate) fn add_module<M: Module>(&mut self, module: Box<dyn DynModule>) -> ModuleId {
        let id = ModuleId(self.modules.len() as u16);
        self.modules.push(ModuleSlot { name: M::NAME, module: Some(module) });
        self.module_ids.insert(TypeId::of::<M>(), id);
        id
    }
    pub fn module_id<M: Module>(&self) -> Option<ModuleId> {
        self.module_ids.get(&TypeId::of::<M>()).copied()
    }
    pub fn module_name(&self, id: ModuleId) -> &'static str {
        self.modules.get(id.0 as usize).map_or("", |slot| slot.name)
    }
    /// Every module with its name, for states. Skips one that runs.
    pub fn modules(&self) -> impl Iterator<Item = (&'static str, &dyn DynModule)> {
        self.modules.iter().filter_map(|slot| Some((slot.name, slot.module.as_deref()?)))
    }
    /// The same by number.
    pub fn modules_by_id(&self) -> impl Iterator<Item = (ModuleId, &dyn DynModule)> {
        self.modules.iter().enumerate().filter_map(|(id, slot)| Some((ModuleId(id as u16), slot.module.as_deref()?)))
    }

    /// Takes the module out while `f` runs, so that `f` can use both. `None` if it is not installed (or
    /// is the console's own module), or if it already runs further up the stack: a module that is called
    /// back must not need itself. Put such a call off with `timing.schedule`.
    pub fn with<M: Module, R>(&mut self, f: impl FnOnce(&mut M, &mut Machine) -> R) -> Option<R> {
        let id = self.module_id::<M>()?;
        self.with_dyn(id, |module, m| {
            let any: &mut dyn Any = module;
            any.downcast_mut::<M>().map(|module| f(module, m))
        })?
    }
    pub fn with_dyn<R>(&mut self, id: ModuleId, f: impl FnOnce(&mut dyn DynModule, &mut Machine) -> R) -> Option<R> {
        let mut module = self.modules.get_mut(id.0 as usize)?.module.take()?;
        let result = f(&mut *module, self);
        self.modules[id.0 as usize].module = Some(module);
        Some(result)
    }
    /// The same for a value in [`Machine::ext`].
    pub fn with_ext<T: Any + Send, R>(&mut self, f: impl FnOnce(&mut T, &mut Machine) -> R) -> Option<R> {
        let mut value = self.ext.take::<T>()?;
        let result = f(&mut value, self);
        self.ext.0.insert(TypeId::of::<T>(), value);
        Some(result)
    }

    /// Signals an event and readies who waits for it.
    pub fn signal(&mut self, event: ObjId) {
        self.kernel.signal(&mut self.timing, event);
    }
}
