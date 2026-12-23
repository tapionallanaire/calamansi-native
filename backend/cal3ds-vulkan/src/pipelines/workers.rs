// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-pipelines`: the threads that build shaders and pipelines, and where they run.
//!
//! While a game runs, the builds that nothing waits for give way to every other thread (idle scheduling) and keep to
//! the slowest cores where the system lets the app use them: a burst of them, which a new scene with cold caches brings,
//! was seen to take the cores the emulation thread wanted (Kid Icarus: Uprising on an Adreno 722 device, 4 frames of 25
//! to 38 ms in 90 s, the emulation thread ready without a core for up to 10 ms; the workers are made on the emulation
//! thread and had its cores). They come later for it, and a draw that cannot be left out still has its build done at
//! once, ahead of others. While caches load nothing is held back.
//!
//! Threads are placed on Android only.

use cal3ds_common::host::ThreadWorker;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

pub(super) struct Workers {
    pub pipelines: ThreadWorker,
    /// Build the pipelines that a draw waits for, so that those never queue behind the rest.
    pub urgent: ThreadWorker,
    pub shaders: ThreadWorker,
    /// Builds in one piece, at its leisure, the pipelines that were put together from parts.
    pub optimizer: ThreadWorker,
    /// How many it built since the driver's cache was last stored, and when the last of them was done.
    optimized: AtomicU32,
    last_optimized: parking_lot::Mutex<Option<Instant>>,
}
impl Workers {
    pub fn new() -> Self {
        let threads = std::thread::available_parallelism().map_or(2, usize::from).max(2) / 2;
        let workers = Self {
            pipelines: ThreadWorker::new(threads, "Pipeline workers"),
            urgent: ThreadWorker::new(2, "Pipeline urgent"),
            shaders: ThreadWorker::new(threads, "Shader workers"),
            optimizer: ThreadWorker::new(1, "Pipeline optimizer"),
            optimized: AtomicU32::new(0),
            last_optimized: Default::default(),
        };
        // Nothing waits for what it builds, so it gives way to everything else. One thread, so this runs on it. Waited
        // for because what is on its list may be taken off again.
        workers.optimizer.queue(|| cal3ds_common::host::set_low_priority(true));
        workers.optimizer.wait_idle();
        workers
    }
    /// Until all shaders and pipelines asked for are there. Shaders come first: pipelines wait for them.
    pub fn wait_idle(&self) {
        self.shaders.wait_idle();
        self.pipelines.wait_idle();
        self.urgent.wait_idle();
    }
    /// Where pipelines go away. After [`Self::wait_idle`], as the other workers add to the optimizer's list.
    ///
    /// It takes a tenth of a second and more over a pipeline, and nothing depends on what it builds: a pipeline it does
    /// not come to stays as it was put together from its parts, and is built in one piece in the session that has it next
    /// (what was built is in the driver's cache, which is stored after this). Waited for to the end of its list, the load
    /// of a save state and the end of a game stood still for as long as the list was, and it is long whenever the
    /// driver's cache has few of a title's pipelines in one piece: a first session, a new driver, lists made anew
    /// (Luigi's Mansion 2 on an Adreno 650 with 780 stored pipelines: 25 and 42 seconds before a save state loaded).
    pub fn end_optimizer(&self) {
        let dropped = self.optimizer.drop_queued();
        if dropped != 0 {
            log::info!(
                target: "Render.Vulkan",
                "{dropped} pipelines put together from parts were still to be built in one piece: left as they are"
            );
        }
        self.optimizer.wait_idle();
    }
    pub fn note_optimized(&self) {
        *self.last_optimized.lock() = Some(Instant::now());
        self.optimized.fetch_add(1, Relaxed);
    }
    /// How many are not stored yet, once there were none for so long or once there are so many. They count as stored then.
    pub fn take_optimized(&self, quiet: Duration, many: u32) -> u32 {
        let count = self.optimized.load(Relaxed);
        if count == 0 || count < many && self.last_optimized.lock().is_none_or(|last| last.elapsed() < quiet) {
            return 0;
        }
        self.optimized.swap(0, Relaxed)
    }
}

/// Something that is made once, by whoever comes to need it first or by a worker.
pub(super) struct Build<T> {
    result: OnceLock<T>,
    claimed: AtomicBool,
    /// The thread that makes it, 0 while none does.
    builder: AtomicI32,
}
impl<T> Default for Build<T> {
    fn default() -> Self {
        Self { result: OnceLock::new(), claimed: AtomicBool::new(false), builder: AtomicI32::new(0) }
    }
}
impl<T> Build<T> {
    pub fn get(&self) -> Option<&T> {
        self.result.get()
    }
    /// True for one caller, who then has to finish it.
    pub fn claim(&self) -> bool {
        !self.claimed.swap(true, Relaxed)
    }
    /// For who comes to wait for it.
    pub fn note_builder(&self) {
        self.builder.store(builder_id(), Relaxed);
    }
    pub fn finish(&self, result: T) {
        let _ = self.result.set(result);
        self.builder.store(0, Relaxed);
    }
    /// A worker has it. If that one is held back it is let go, where the caller is on the errand of a waiting draw.
    pub fn wait(&self) -> &T {
        if self.get().is_none() {
            let_builder_go(self.builder.load(Relaxed));
        }
        self.result.wait()
    }
}

static THROTTLED: AtomicBool = AtomicBool::new(false);

/// See the head of this file.
pub(super) fn set_background_throttled(throttled: bool) {
    if THROTTLED.swap(throttled, Relaxed) != throttled && cfg!(target_os = "android") {
        let how =
            if throttled { "held back (idle scheduling, the slowest cores where allowed)" } else { "on all cores" };
        log::info!(target: "Render.Vulkan", "Shader and pipeline builds nothing waits for: {how}");
    }
}

pub(super) use place::{builder_id, current_core, let_builder_go, place_worker, run_ahead};

#[cfg(not(target_os = "android"))]
mod place {
    pub fn builder_id() -> i32 {
        0
    }
    pub fn let_builder_go(_: i32) {}
    pub fn place_worker(_: bool, _: i32) {}
    pub fn run_ahead() {}
    pub fn current_core() -> i32 {
        -1
    }
}

#[cfg(target_os = "android")]
mod place {
    use super::{BuildCores, Cores, Relaxed, THROTTLED};
    use parking_lot::Mutex;
    use std::cell::Cell;
    use std::io::Error;
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicBool, AtomicI32};

    mod sys {
        use std::ffi::{c_int, c_ulong, c_void};
        pub const PRIO_PROCESS: c_int = 0;
        pub const SCHED_OTHER: c_int = 0;
        pub const SCHED_IDLE: c_int = 5;
        unsafe extern "C" {
            pub fn gettid() -> c_int;
            pub fn sched_getcpu() -> c_int;
            pub fn setpriority(which: c_int, who: c_ulong, priority: c_int) -> c_int;
            pub fn sched_setaffinity(thread: c_int, size: usize, set: *const c_void) -> c_int;
            pub fn sched_setscheduler(thread: c_int, policy: c_int, param: *const c_int) -> c_int;
        }
    }
    fn result(value: i32) -> Result<(), Error> {
        if value == 0 { Ok(()) } else { Err(Error::last_os_error()) }
    }
    // Of a thread by its id, or of the calling one with 0.
    fn set_nice(thread: i32, nice: i32) -> Result<(), Error> {
        // SAFETY: no pointers.
        result(unsafe { sys::setpriority(sys::PRIO_PROCESS, thread as _, nice) })
    }
    fn set_cores(thread: i32, cores: &Cores) -> Result<(), Error> {
        // SAFETY: the set lives through the call and has this size.
        result(unsafe { sys::sched_setaffinity(thread, size_of::<Cores>(), cores.as_ptr().cast()) })
    }
    fn set_idle(thread: i32, idle: bool) -> Result<(), Error> {
        let policy = if idle { sys::SCHED_IDLE } else { sys::SCHED_OTHER };
        // SAFETY: `sched_param` is one integer, 0 for these two policies.
        result(unsafe { sys::sched_setscheduler(thread, policy, &0) })
    }
    fn warn(what: &str, result: Result<(), Error>) {
        if let Err(error) = result {
            log::warn!(target: "Render.Vulkan", "Could not {what}: {error}");
        }
    }

    /// The calling thread as build workers are known by.
    pub fn builder_id() -> i32 {
        // SAFETY: no arguments.
        unsafe { sys::gettid() }
    }

    /// The core the calling thread is on, to tell work done on a slow one.
    pub fn current_core() -> i32 {
        // SAFETY: no arguments.
        unsafe { sys::sched_getcpu() }
    }

    static CORES: LazyLock<BuildCores> = LazyLock::new(|| {
        let speed = |cpu: usize| {
            let path = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq");
            std::fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
        };
        super::build_cores(&(0..1024).map_while(speed).collect::<Vec<_>>())
    });
    #[derive(Clone, Copy, PartialEq)]
    enum Placement {
        /// As it was made. The workers are made on the emulation thread and so came to its cores, the fast ones, where
        /// every build then competed with it.
        AsMade,
        AllCores,
        HeldBack,
    }

    /// A build worker's place from its first job to its end, so that one a draw comes to wait for can be let go by the
    /// thread that waits.
    struct Place {
        thread: AtomicI32,
        /// Tells the worker at its next job that it is not held back any more.
        let_go: AtomicBool,
    }
    static PLACES: [Place; 64] = [const { Place { thread: AtomicI32::new(0), let_go: AtomicBool::new(false) } }; 64];
    /// Which are held back. That and the scheduling that goes with it change under this lock, by the worker itself or by
    /// who lets it go.
    static HELD: Mutex<[bool; 64]> = Mutex::new([false; 64]);

    struct OwnPlace(Option<usize>);
    impl OwnPlace {
        /// None if all are taken. The worker is then never held back.
        fn take() -> Self {
            let mut held = HELD.lock();
            let free = PLACES.iter().position(|place| place.thread.load(Relaxed) == 0);
            if let Some(index) = free {
                held[index] = false;
                PLACES[index].let_go.store(false, Relaxed);
                PLACES[index].thread.store(builder_id(), Relaxed);
            }
            Self(free)
        }
    }
    impl Drop for OwnPlace {
        fn drop(&mut self) {
            if let Some(index) = self.0 {
                HELD.lock()[index] = false;
                PLACES[index].thread.store(0, Relaxed);
            }
        }
    }
    thread_local! {
        static OWN: OwnPlace = OwnPlace::take();
        static PLACEMENT: Cell<Placement> = const { Cell::new(Placement::AsMade) };
        static AHEAD: Cell<bool> = const { Cell::new(false) };
    }

    /// Puts the calling worker ahead of threads of ordinary priority, once. It builds what a draw is waiting for, while
    /// the other build workers, as many as there are fast cores, are busy with a dozen pipelines the scene just brought:
    /// sharing the cores with them a fragment stage of 4 ms was seen to take 15 to 39.
    pub fn run_ahead() {
        /// The level Android gives the threads that draw the display.
        const NICE: i32 = -8;
        if !AHEAD.replace(true) {
            warn("raise a build worker's priority", set_nice(0, NICE));
        }
    }

    /// At the start of each job of a build worker: puts the thread where background builds go if nothing waits for the
    /// job, on all cores otherwise. `nice` is its priority when it is not held back.
    pub fn place_worker(background: bool, nice: i32) {
        /// Of the threads that are given way to.
        const BELOW_OTHERS: i32 = 10;
        static SLOWEST_REFUSED: AtomicBool = AtomicBool::new(false);
        let own = OWN.with(|own| own.0);
        let held_back = background && own.is_some() && THROTTLED.load(Relaxed);
        let wanted = if held_back { Placement::HeldBack } else { Placement::AllCores };
        if let (Placement::HeldBack, Some(own)) = (PLACEMENT.get(), own)
            && PLACES[own].let_go.swap(false, Relaxed)
        {
            // Let go while a draw waited for what it had in hand: it has run as a worker on all cores since.
            PLACEMENT.set(Placement::AllCores);
        }
        if PLACEMENT.replace(wanted) == wanted {
            return;
        }

        // Under the lock, so that a thread that comes to wait for this worker finds it either held back, scheduling and
        // all, or not.
        let mut held = HELD.lock();
        if let Some(own) = own {
            held[own] = held_back;
            PLACES[own].let_go.store(false, Relaxed);
        }
        // The slowest cores only where the system lets the app's threads on them: some devices keep the app in front to
        // the fast cores (the Adreno 722 device: cores 3 to 7 of 8, cpuset top-app), and there the whole app shares
        // those. Once refused, not tried again.
        let slowest = CORES.slowest.as_ref().filter(|_| held_back && !SLOWEST_REFUSED.load(Relaxed));
        let on_slowest = slowest.is_some_and(|slowest| {
            let placed = set_cores(0, slowest);
            if let Err(error) = &placed
                && !SLOWEST_REFUSED.swap(true, Relaxed)
            {
                log::info!(
                    target: "Render.Vulkan",
                    "The slowest cores are not the app's to use here ({error}): builds held back on the cores it has"
                );
            }
            placed.is_ok()
        });
        if !on_slowest && CORES.all != [0; 16] {
            // As far as the system lets the app have them. It leaves out the others.
            warn("place a build worker", set_cores(0, &CORES.all));
        }
        // Held back, a worker runs only on a core no ordinary thread wants: one that wakes up, the emulation thread above
        // all, takes the core from it at once. A lower priority alone still shares the core for a while.
        warn("set a build worker's scheduling", set_idle(0, held_back));
        warn("set a build worker's priority", set_nice(0, if held_back { nice.max(BELOW_OTHERS) } else { nice }));
    }

    /// Lets the worker of that id, if it is held back, run as on all cores until its next job: called where a draw, or a
    /// build a draw waits for, comes to wait for a pipeline, a shader or a part that the worker has in hand, which would
    /// otherwise come as late as everything held back (waits of 36 and 38 ms were seen where a draw's pipeline waited for
    /// held-back shader compiles). Only that worker: letting all of them go at every such wait, 50 times in a minute and a
    /// half of a new scene, had them take the emulation thread's cores again.
    pub fn let_builder_go(builder: i32) {
        if builder == 0 {
            return;
        }
        // A held-back worker that waits for another is background work itself, unless it was let go for a waiting draw
        // and is on that draw's errand now.
        if PLACEMENT.get() == Placement::HeldBack
            && !OWN.with(|own| own.0).is_some_and(|own| PLACES[own].let_go.load(Relaxed))
        {
            return;
        }
        let mut held = HELD.lock();
        let found = PLACES.iter().position(|place| place.thread.load(Relaxed) == builder);
        let Some(index) = found.filter(|index| std::mem::take(&mut held[*index])) else { return };
        PLACES[index].let_go.store(true, Relaxed);
        // It may have ended by now, which does no harm.
        let _ = set_idle(builder, false);
        let _ = set_nice(builder, 0);
        if CORES.all != [0; 16] {
            let _ = set_cores(builder, &CORES.all);
        }
    }
}

/// As `cpu_set_t`, which has room for 1024.
#[cfg(any(target_os = "android", test))]
type Cores = [u64; 16];
#[cfg(any(target_os = "android", test))]
struct BuildCores {
    all: Cores,
    /// Those of the slowest cluster, if the cores are not all alike.
    slowest: Option<Cores>,
}
/// From the highest frequency of each core.
#[cfg(any(target_os = "android", test))]
fn build_cores(speeds: &[u64]) -> BuildCores {
    let lowest = speeds.iter().min();
    let (mut all, mut slowest) = ([0; 16], [0; 16]);
    for (cpu, speed) in speeds.iter().enumerate() {
        let bit = 1 << (cpu % 64);
        all[cpu / 64] |= bit;
        slowest[cpu / 64] |= if Some(speed) == lowest { bit } else { 0 };
    }
    BuildCores { all, slowest: (slowest != all).then_some(slowest) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn slowest_cores() {
        let cores = build_cores(&[1800, 1800, 2400, 2400, 1800, 3000]);
        assert_eq!((cores.all[0], cores.slowest.map(|cores| cores[0])), (0b111111, Some(0b010011)));
        assert_eq!(build_cores(&[3000; 65]).all[..3], [u64::MAX, 1, 0]);
        assert!(build_cores(&[3000; 8]).slowest.is_none());
        let none = build_cores(&[]);
        assert!(none.all == [0; 16] && none.slowest.is_none());
    }

    #[test]
    fn one_builds_and_the_others_wait() {
        let build = Arc::new(Build::<u32>::default());
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let build = build.clone();
                std::thread::spawn(move || {
                    let mine = build.claim();
                    if mine {
                        build.note_builder();
                        std::thread::sleep(Duration::from_millis(20));
                        build.finish(7);
                    }
                    (mine, *build.wait())
                })
            })
            .collect();
        let results: Vec<_> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|(mine, _)| *mine).count(), 1);
        assert!(results.iter().all(|(_, value)| *value == 7));
    }

    #[test]
    fn optimized_pipelines_are_stored_once_it_is_quiet() {
        let workers = Workers::new();
        let quiet = Duration::from_millis(50);
        assert_eq!(workers.take_optimized(Duration::ZERO, 1), 0);
        workers.note_optimized();
        workers.note_optimized();
        assert_eq!(workers.take_optimized(Duration::from_secs(60), 3), 0);
        assert_eq!(workers.take_optimized(Duration::from_secs(60), 2), 2);
        workers.note_optimized();
        std::thread::sleep(quiet);
        assert_eq!(workers.take_optimized(quiet, 100), 1);
        assert_eq!(workers.take_optimized(quiet, 100), 0);
    }

    /// Runs on any Linux in a binary for Android. Android lets an app take a thread's priority back up, a container only
    /// with `--ulimit nice=40`.
    #[cfg(target_os = "android")]
    #[test]
    fn a_held_back_worker_is_let_go() {
        use std::sync::mpsc::channel;
        fn scheduling(thread: i32) -> (i32, i32) {
            unsafe extern "C" {
                fn sched_getscheduler(thread: i32) -> i32;
                fn getpriority(which: i32, who: std::ffi::c_ulong) -> i32;
            }
            // SAFETY: no pointers.
            unsafe { (sched_getscheduler(thread), getpriority(0, thread as _)) }
        }
        let may_go_up = std::thread::spawn(|| {
            cal3ds_common::host::set_low_priority(true);
            cal3ds_common::host::set_low_priority(false);
            scheduling(builder_id()).1 == 0
        });
        if !may_go_up.join().unwrap() {
            return eprintln!("not tested, priorities cannot be raised here");
        }
        const IDLE: i32 = 5;
        set_background_throttled(true);
        let (to_worker, jobs) = channel::<bool>();
        let (done, results) = channel();
        let worker = std::thread::spawn(move || {
            for background in jobs {
                place_worker(background, 0);
                done.send(builder_id()).unwrap();
            }
        });
        let run = |background| {
            to_worker.send(background).unwrap();
            results.recv().unwrap()
        };
        let id = run(true);
        assert_eq!(scheduling(id), (IDLE, 10));
        let_builder_go(0);
        let_builder_go(builder_id());
        assert_eq!(scheduling(id), (IDLE, 10));
        let_builder_go(id);
        assert_eq!(scheduling(id), (0, 0));
        // Its next job is in the background again.
        run(true);
        assert_eq!(scheduling(id), (IDLE, 10));
        run(false);
        assert_eq!(scheduling(id), (0, 0));
        set_background_throttled(false);
        run(true);
        assert_eq!(scheduling(id), (0, 0));
        drop(to_worker);
        worker.join().unwrap();
    }
}
