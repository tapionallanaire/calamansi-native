// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-gpu`: the rasterizer, for work rules that are asked while it is lent out.
//!
//! A rule may have to carry out a copy it had put off, or to read an image back for a check, before it answers. While a
//! command list runs the rasterizer is with `PicaCore`, which is what asks the rule. So a list gets a [`Lent`] one, that
//! passes every call on and takes the real one for that call only. In between, the closures given to the rules reach it
//! with [`borrowed`].

use cal3ds_api::{PAddr, Settings};
use cal3ds_common::math::Rect;
use cal3ds_pica::PicaState;
use cal3ds_pica::rasterizer::{DrawHints, LeftOutDraw, ListResults, LoadProgress, Rasterizer};
use cal3ds_pica::regs::{DisplayTransferConfig, MemoryFillConfig};
use cal3ds_pica::shader::OutputVertex;
use parking_lot::{Mutex, MutexGuard};
use std::cell::Cell;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

struct Lent<'a>(Mutex<&'a mut dyn Rasterizer>);

thread_local! {
    /// The one of the [`lend`] that this thread is in.
    static LENT: Cell<Option<NonNull<Lent<'static>>>> = const { Cell::new(None) };
}
struct PutBack(Option<NonNull<Lent<'static>>>);
impl Drop for PutBack {
    fn drop(&mut self) {
        LENT.set(self.0);
    }
}

/// Runs `work` with the rasterizer, which [`borrowed`] finds until it is done.
pub(super) fn lend<R>(rasterizer: &mut dyn Rasterizer, work: impl FnOnce(&mut dyn Rasterizer) -> R) -> R {
    let lent = Lent(Mutex::new(rasterizer));
    let _put_back = PutBack(LENT.replace(Some(NonNull::from(&lent).cast())));
    work(&mut &lent)
}

/// The rasterizer of the [`lend`] that called into this. `None` outside of one.
pub(super) fn borrowed<R>(work: impl FnOnce(&mut dyn Rasterizer) -> R) -> Option<R> {
    let lent = LENT.get()?;
    // SAFETY: `lend` put it there on this thread and takes it away before `lent` ends, also when it unwinds. Only its
    // lifetime was changed, and `work` cannot keep what it is given.
    let lent: &Lent<'_> = unsafe { lent.as_ref() };
    Some(work(&mut **lent.take()))
}

impl<'a> Lent<'a> {
    /// A rasterizer does not ask the rules anything, so nobody has it while a rule runs.
    fn take(&self) -> MutexGuard<'_, &'a mut dyn Rasterizer> {
        self.0.try_lock().expect("the rasterizer called into a work rule")
    }
}

impl Rasterizer for &Lent<'_> {
    fn draw_accelerated(&mut self, pica: &mut PicaState, indexed: bool, hints: &DrawHints) -> bool {
        self.take().draw_accelerated(pica, indexed, hints)
    }
    fn draw_triangles(&mut self, pica: &mut PicaState, triangles: &[OutputVertex], hints: &DrawHints) {
        self.take().draw_triangles(pica, triangles, hints);
    }
    fn fill(&mut self, config: &MemoryFillConfig) -> bool {
        self.take().fill(config)
    }
    fn display_transfer(&mut self, config: &DisplayTransferConfig) -> bool {
        self.take().display_transfer(config)
    }
    fn texture_copy(&mut self, config: &DisplayTransferConfig) -> bool {
        self.take().texture_copy(config)
    }
    fn flush(&mut self, addr: PAddr, len: u32) {
        self.take().flush(addr, len);
    }
    fn invalidate(&mut self, addr: PAddr, len: u32) {
        self.take().invalidate(addr, len);
    }
    fn flush_and_invalidate(&mut self, addr: PAddr, len: u32) {
        self.take().flush_and_invalidate(addr, len);
    }
    fn write_back_for_check(&mut self, addr: PAddr, len: u32) {
        self.take().write_back_for_check(addr, len);
    }
    fn flush_all(&mut self) {
        self.take().flush_all();
    }
    fn clear_all(&mut self, flush: bool) {
        self.take().clear_all(flush);
    }
    fn submit_pending(&mut self) {
        self.take().submit_pending();
    }
    fn is_upscaled(&self) -> bool {
        self.take().is_upscaled()
    }
    fn reset_heuristics(&mut self) {
        self.take().reset_heuristics();
    }
    fn wants_depth_resets(&self, stencil_too: bool) -> bool {
        self.take().wants_depth_resets(stencil_too)
    }
    fn partly_left_out(&self) -> Option<(PAddr, PAddr)> {
        self.take().partly_left_out()
    }
    fn holds_newer(&self, addr: PAddr, len: u32) -> bool {
        self.take().holds_newer(addr, len)
    }
    fn take_left_out_draw(&mut self) -> Option<LeftOutDraw> {
        self.take().take_left_out_draw()
    }
    fn draws_not_drawn(&self) -> u64 {
        self.take().draws_not_drawn()
    }
    fn list_results(&mut self) -> Option<&mut dyn ListResults> {
        let has_results = self.take().list_results().is_some();
        has_results.then_some(self)
    }
    fn load_disk_resources(&mut self, stop: &AtomicBool, progress: LoadProgress<'_>) {
        self.take().load_disk_resources(stop, progress);
    }
    fn switch_disk_resources(&mut self, title_id: u64) {
        self.take().switch_disk_resources(title_id);
    }
    fn disk_resources_load_crashed(&self, title_id: u64) -> bool {
        self.take().disk_resources_load_crashed(title_id)
    }
    fn set_free_camera(&mut self, matrix: &[f32; 16], skip_2d: bool) {
        self.take().set_free_camera(matrix, skip_2d);
    }
    fn set_accurate_mul(&mut self, on: bool) {
        self.take().set_accurate_mul(on);
    }
    fn apply_settings(&mut self, settings: &Arc<Settings>) {
        self.take().apply_settings(settings);
    }
}

/// Only handed out where the real one has results too.
impl ListResults for &Lent<'_> {
    fn capture(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        self.take().list_results().is_some_and(|results| results.capture(pica, slot, area, depth))
    }
    fn restore(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        self.take().list_results().is_some_and(|results| results.restore(pica, slot, area, depth))
    }
    fn release(&mut self, slot: u32) {
        if let Some(results) = self.take().list_results() {
            results.release(slot);
        }
    }
    fn fits(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        self.take().list_results().is_some_and(|results| results.fits(pica, slot, area, depth))
    }
    fn verify(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>) -> Option<u32> {
        self.take().list_results()?.verify(pica, slot, area)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_pica::rasterizer::NullRasterizer;

    #[test]
    fn a_rule_reaches_what_was_lent_and_nobody_else_does() {
        assert_eq!(borrowed(|_| ()), None);
        let mut rasterizer = NullRasterizer;
        lend(&mut rasterizer, |outer| {
            assert_eq!(borrowed(|inner| inner.draws_not_drawn()), Some(0));
            assert!(outer.list_results().is_none());
            // One in the other, and the outer one is there again afterwards.
            lend(&mut NullRasterizer, |_| assert!(borrowed(|_| ()).is_some()));
            assert!(borrowed(|_| ()).is_some());
            assert_eq!(std::thread::spawn(|| borrowed(|_| ())).join().unwrap(), None);
        });
        assert_eq!(borrowed(|_| ()), None);

        let unwound = std::panic::catch_unwind(|| lend(&mut NullRasterizer, |_| panic!("on purpose")));
        assert!(unwound.is_err() && borrowed(|_| ()).is_none());
    }
}
