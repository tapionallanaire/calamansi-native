// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: on the GPU of this computer. Computers without Vulkan pass.

use super::*;
use cal3ds_api::Settings;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};

/// What the validation layer finds wrong, where there is one (`VK_ADD_LAYER_PATH`).
static MISUSE: Mutex<Vec<String>> = Mutex::new(Vec::new());
struct Collect;
impl log::Log for Collect {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        let text = record.args().to_string();
        if text.starts_with("VUID") {
            MISUSE.lock().push(text);
        } else if record.level() <= log::Level::Warn {
            eprintln!("{text}");
        }
    }
    fn flush(&self) {}
}
/// One device that lives as long as the process. The driver of NVIDIA is unloaded with the last one while threads of its
/// own still run, which now and then crashes tests that make many devices. So whoever makes one calls this first.
pub(crate) fn kept_device() -> Option<&'static Arc<Device>> {
    static KEPT: std::sync::LazyLock<Option<Arc<Device>>> = std::sync::LazyLock::new(new_device);
    KEPT.as_ref()
}
/// For who has a [`BlitHelper`](crate::blit_helper::BlitHelper), until it is gone: a PC may have only 256 MiB of the
/// memory that its buffers are in.
pub(crate) static ONE_BLIT_HELPER: Mutex<()> = Mutex::new(());
/// A device of its own for each test.
pub(crate) fn device() -> Option<Arc<Device>> {
    kept_device()?;
    new_device()
}
fn new_device() -> Option<Arc<Device>> {
    if log::set_logger(&Collect).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    Device::new(None, None, &Settings { renderer_debug: true, ..Default::default() })
        .inspect_err(|error| eprintln!("not tested, there is no Vulkan here: {error}"))
        .ok()
}
pub(crate) fn assert_no_misuse() {
    assert_eq!(*MISUSE.lock(), Vec::<String>::new());
}
/// With a timeline semaphore, and with fences.
pub(crate) fn schedulers(device: &Arc<Device>) -> Vec<Scheduler> {
    let kinds = [device.features.timeline_semaphore, false];
    kinds.into_iter().map(|timeline| Scheduler::with(device, Ticks::with(device, timeline))).collect()
}

/// More than fits into a chunk, so that chunks end anywhere.
const MANY: u32 = 5000;
type Log = Arc<Mutex<Vec<u32>>>;
fn note(scheduler: &mut Scheduler, log: &Log, numbers: std::ops::Range<u32>) {
    for number in numbers {
        let log = log.clone();
        scheduler.record(move |_, _| log.lock().push(number));
    }
}

#[test]
fn commands_run_in_order() {
    let Some(device) = device() else { return };
    for mut scheduler in schedulers(&device) {
        let log = Log::default();
        assert!(!scheduler.has_unsent());
        note(&mut scheduler, &log, 0..MANY);
        assert!(scheduler.has_unsent());
        scheduler.flush(None, None);
        assert!(!scheduler.has_unsent());
        assert_eq!(scheduler.ticks().current(), 2);
        note(&mut scheduler, &log, MANY..2 * MANY);
        scheduler.wait_worker();
        assert_eq!(*log.lock(), (0..2 * MANY).collect::<Vec<_>>());
        assert!(scheduler.has_unsent());
    }
    assert_no_misuse();
}

#[test]
fn what_is_held_comes_after_the_rest() {
    let Some(device) = device() else { return };
    let mut scheduler = Scheduler::new(&device);
    let log = Log::default();
    note(&mut scheduler, &log, 0..10);
    scheduler.begin_holding();
    assert!(scheduler.is_holding() && scheduler.has_held());
    note(&mut scheduler, &log, 2 * MANY..3 * MANY);
    scheduler.wait_worker();
    assert_eq!(log.lock().len(), 10);
    scheduler.pause_holding();
    note(&mut scheduler, &log, 10..2 * MANY);
    scheduler.resume_holding();
    note(&mut scheduler, &log, 3 * MANY..4 * MANY);
    // As a render pass that ends: its beginning is recorded at last, and goes before what was held.
    scheduler.release_held();
    assert!(!scheduler.is_holding() && !scheduler.has_held());
    note(&mut scheduler, &log, 4 * MANY..4 * MANY + 10);
    scheduler.wait_worker();
    assert_eq!(*log.lock(), (0..4 * MANY + 10).collect::<Vec<_>>());

    // A submission lets go what is still held.
    log.lock().clear();
    scheduler.begin_holding();
    note(&mut scheduler, &log, 1..2);
    scheduler.pause_holding();
    note(&mut scheduler, &log, 0..1);
    scheduler.finish();
    assert_eq!(*log.lock(), [0, 1]);
    assert!(!scheduler.has_held());
}

#[test]
fn a_new_command_buffer_has_no_state() {
    let Some(device) = device() else { return };
    let mut scheduler = Scheduler::new(&device);
    type Change = fn(&mut Scheduler);
    let changes: [(&str, Change); 5] = [
        ("begin", Scheduler::begin_holding),
        ("pause", Scheduler::pause_holding),
        ("resume", Scheduler::resume_holding),
        ("release", Scheduler::release_held),
        ("flush", |scheduler| scheduler.flush(None, None)),
    ];
    for (name, change) in changes {
        assert!(scheduler.is_dirty(Bound::Pipeline) && scheduler.is_dirty(Bound::DescriptorSets));
        scheduler.mark_clean(Bound::Pipeline);
        assert!(!scheduler.is_dirty(Bound::Pipeline) && scheduler.is_dirty(Bound::DescriptorSets));
        scheduler.mark_clean(Bound::DescriptorSets);
        change(&mut scheduler);
        assert!(scheduler.is_dirty(Bound::Pipeline) && scheduler.is_dirty(Bound::DescriptorSets), "{name}");
    }
    // The commands of a worker that goes on with the same command buffer keep it.
    scheduler.mark_clean(Bound::Pipeline);
    scheduler.record(|_, _| ());
    scheduler.wait_worker();
    scheduler.release_held();
    assert!(!scheduler.is_dirty(Bound::Pipeline));
    scheduler.mark_dirty(Bound::Pipeline);
    assert!(scheduler.is_dirty(Bound::Pipeline));
}

/// Whatever binds a descriptor set finds it written.
#[test]
fn hooks_run_before_the_commands() {
    let Some(device) = device() else { return };
    let mut scheduler = Scheduler::new(&device);
    let (recorded, written, submits) = (AtomicU64::new(0), Arc::new(AtomicU64::new(0)), Arc::new(AtomicUsize::new(0)));
    let recorded = Arc::new(recorded);
    scheduler.before_dispatch({
        let (recorded, written) = (recorded.clone(), written.clone());
        move || written.store(recorded.load(SeqCst), SeqCst)
    });
    scheduler.before_submit({
        let submits = submits.clone();
        move || _ = submits.fetch_add(1, SeqCst)
    });
    let late = Arc::new(AtomicUsize::new(0));
    let record = |scheduler: &mut Scheduler, count| {
        for _ in 0..count {
            let number = recorded.fetch_add(1, SeqCst) + 1;
            let (written, late) = (written.clone(), late.clone());
            scheduler.record(move |_, _| _ = late.fetch_add((written.load(SeqCst) < number).into(), SeqCst));
            // The dispatch of a full chunk comes while this one is recorded, which then goes into the next.
        }
    };
    record(&mut scheduler, MANY);
    scheduler.begin_holding();
    record(&mut scheduler, MANY);
    scheduler.release_held();
    record(&mut scheduler, 1);
    scheduler.finish();
    assert_eq!((late.load(SeqCst), submits.load(SeqCst)), (0, 1));
}

#[test]
fn ticks_follow_the_gpu() {
    let Some(device) = device() else { return };
    for mut scheduler in schedulers(&device) {
        assert!(scheduler.is_gpu_running_out(), "nothing was sent");
        for tick in 1..=20 {
            assert_eq!(scheduler.ticks().current(), tick);
            assert!(!scheduler.ticks().is_free(tick));
            match tick % 3 {
                0 => scheduler.finish(),
                1 => scheduler.wait(tick),
                _ => scheduler.flush(None, None),
            }
            assert!(scheduler.ticks().is_free(tick) || tick % 3 == 2);
        }
        scheduler.wait(20);
        assert_eq!(scheduler.ticks().current(), 21, "no submission for a tick that was sent");
        assert!(scheduler.ticks().known() == 20 && scheduler.is_gpu_running_out());
        // Another thread waits for what is sent later.
        let ticks = scheduler.ticks().clone();
        let waiter = std::thread::spawn(move || ticks.wait(21));
        scheduler.flush(None, None);
        waiter.join().unwrap();
        assert_eq!(scheduler.ticks().known(), 21);
    }
    assert_no_misuse();
}

/// The semaphores of the second one are made by a command before it.
#[test]
fn semaphores_that_are_known_late() {
    let Some(device) = device() else { return };
    for mut scheduler in schedulers(&device) {
        // SAFETY: destroyed below, when the GPU is done.
        let semaphore = unsafe { device.raw.create_semaphore(&Default::default(), None).unwrap() };
        let known = Arc::new(Mutex::new(None));
        scheduler.flush(Some(semaphore), None);
        scheduler.record({
            let known = known.clone();
            move |_, _| *known.lock() = Some(semaphore)
        });
        scheduler.flush_late({
            let known = known.clone();
            move || (None, known.lock().take())
        });
        scheduler.finish();
        assert_eq!(*known.lock(), None);
        // It is unsignalled again, or this were wrong.
        scheduler.flush(Some(semaphore), None);
        scheduler.flush(None, Some(semaphore));
        scheduler.finish();
        unsafe { device.raw.destroy_semaphore(semaphore, None) };
    }
    assert_no_misuse();
}

#[test]
fn work_that_was_only_recorded_goes_with_the_scheduler() {
    let Some(device) = device() else { return };
    for mut scheduler in schedulers(&device) {
        let log = Log::default();
        note(&mut scheduler, &log, 0..3);
        scheduler.flush(None, None);
        scheduler.begin_holding();
        note(&mut scheduler, &log, 3..6);
        drop(scheduler);
        assert_eq!(*log.lock(), [0, 1, 2]);
        assert_eq!(Arc::strong_count(&log), 1);
    }
    assert_no_misuse();
}

/// Fills a buffer often enough to take a while.
fn work(scheduler: &mut Scheduler, buffer: vk::Buffer) {
    scheduler.record(move |device, commands| {
        let barrier = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
        for value in 0..20 {
            // SAFETY: the buffer outlives the test's wait.
            unsafe {
                device.cmd_fill_buffer(commands, buffer, 0, vk::WHOLE_SIZE, value);
                let transfer = vk::PipelineStageFlags::TRANSFER;
                device.cmd_pipeline_barrier(commands, transfer, transfer, Default::default(), &[barrier], &[], &[]);
            }
        }
    });
}

#[test]
fn meters_tell_the_time() {
    let Some(device) = device() else { return };
    let info = vk::BufferCreateInfo::default().size(32 << 20).usage(vk::BufferUsageFlags::TRANSFER_DST);
    let buffer = device.create_buffer(&info, false).unwrap();
    for mut scheduler in schedulers(&device) {
        let (spans, passes) = (Arc::new(GpuSpanMeter::new(&device)), Arc::new(GpuPassMeter::new(&device)));
        passes.count_fragments(true);
        if scheduler.take_gpu_time(true).is_none() {
            return eprintln!("not tested, there are no time stamps here");
        }
        scheduler.finish(); // Begun before the measuring.
        let target = PassTarget { width: 400, height: 240, ..Default::default() };
        // More often than there are slots.
        let (mut total, mut by_kind, mut of_passes) = (Duration::ZERO, [SpanSum::default(); 4], PassSum::default());
        let start = Instant::now();
        for round in 0..150 {
            let (span, pass) = (spans.clone(), passes.clone());
            scheduler.record(move |_, commands| (span.begin(commands), pass.begin(commands)).0);
            work(&mut scheduler, buffer.handle);
            let (span, pass) = (spans.clone(), passes.clone());
            scheduler.record(move |_, commands| {
                pass.end(commands, &target, 3);
                span.end(commands, round % 4);
            });
            if round % 50 == 49 {
                scheduler.finish();
            } else {
                scheduler.flush(None, None);
            }
            total += scheduler.take_gpu_time(true).unwrap();
            for (sum, new) in by_kind.iter_mut().zip(spans.take()) {
                sum.time += new.time;
                sum.spans += new.spans;
            }
            if let [new] = passes.take()[..] {
                assert_eq!(new.target, target);
                of_passes.time += new.time;
                of_passes.passes += new.passes;
                of_passes.draws += new.draws;
            }
        }
        scheduler.finish();
        total += scheduler.take_gpu_time(true).unwrap();
        let limit = start.elapsed();
        let in_spans: Duration = by_kind.iter().map(|sum| sum.time).sum();
        eprintln!("{total:?} of {limit:?}, in spans {in_spans:?}, {by_kind:?}, {of_passes:?}");
        assert!(total > Duration::ZERO && total <= limit);
        assert!(in_spans > Duration::ZERO && in_spans <= limit);
        assert!(by_kind.iter().all(|sum| sum.spans > 0));
        assert!(of_passes.passes > 100 && of_passes.draws == 3 * of_passes.passes && of_passes.time > Duration::ZERO);

        assert_eq!(scheduler.take_gpu_time(false), None);
        scheduler.finish(); // Still measured, nobody takes it.
        work(&mut scheduler, buffer.handle);
        scheduler.finish();
        scheduler.take_gpu_time(false);
        assert_eq!(scheduler.take_gpu_time(true), Some(Duration::ZERO));
    }
    device.destroy_buffer(buffer);
    // Known, and in the C++ too: a slot is asked for before the GPU has come to its first reset. The answer is that
    // nothing is there yet.
    MISUSE.lock().retain(|text| !text.starts_with("VUID-vkGetQueryPoolResults-None-09401"));
    assert_no_misuse();
}
