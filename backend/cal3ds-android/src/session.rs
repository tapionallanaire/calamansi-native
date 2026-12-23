// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/native.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `rf-delta-jni-session`: Session glue: boot order, pause, save-state slots, game info, cheats and multiplayer bridges, metadata cache.
//!
//! One running title for the app. The routing between native code and the backend is in `crates/ctr-android`, which
//! gives this the same calls as a native title.
//!
//! [`BackendSession`] is a title that is open. [`Frontend`] is there for as long as the app: it runs one title after
//! another on a thread of the app, and answers the rest of the app meanwhile. [`calls`] has what the app asks for in JSON.
//! Nothing here calls into Java: `crates/ctr-android` has the functions that Java calls, and asks for what there is to
//! show.

pub mod calls;
mod frontend;
mod rooms;

pub use frontend::{Ending, Frontend, Places, RunResult, Touch};

use cal3ds_api::Settings;
use cal3ds_api::host::{Host, HostEvent, NativeWindow};
use cal3ds_common::logging::checked::{Role, set_role};
use cal3ds_common::{hitch_tracker, settings_files};
use cal3ds_core::{Backend, BackendHandle, OpenError, OpenRequest, RunOutcome};
use cal3ds_kernel::perf::PerfResults;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::host::AndroidHost;
use crate::runtime::FrameReport;

pub struct BackendSession {
    backend: Backend,
    host: Arc<AndroidHost>,
    report: FrameReport,
}

impl BackendSession {
    /// On the thread that runs the title. Blocks for the load.
    pub fn open(
        request: OpenRequest,
        host: Arc<AndroidHost>,
        windows: [Option<NativeWindow>; 2],
    ) -> Result<Self, OpenError> {
        set_role(Role::Emulation);
        let backend = Backend::open(request, host.clone(), windows).inspect_err(|_| host.close())?;
        Ok(Self { backend, host, report: FrameReport::default() })
    }
    /// Before the first frame. `stop` ends it early. How far it is comes as [`HostEvent::ShaderProgress`].
    pub fn load_shaders(&self, stop: &AtomicBool) {
        let host = &self.host;
        self.backend.load_shader_cache(stop, &|stage, done, total, _| {
            host.event(HostEvent::ShaderProgress { stage: stage as u8, done: done as u32, total: total as u32 });
        });
    }
    /// On the emulation thread. Paces itself; the app must not.
    pub fn step_frame(&mut self) -> RunOutcome {
        let outcome = self.backend.run_frame();
        if outcome == RunOutcome::Frame {
            let floor = self.backend.run_ahead_work_floor();
            self.report.report(self.backend.machine(), floor);
        }
        outcome
    }
    /// Keep a clone outside the lock around this session: `step_frame` holds that lock for a frame.
    pub fn handle(&self) -> BackendHandle {
        self.backend.handle()
    }
    pub fn host(&self) -> &Arc<AndroidHost> {
        &self.host
    }
    pub fn stats(&mut self) -> PerfResults {
        self.backend.perf()
    }
    /// Text of the overlay about stalls and Run-Ahead.
    pub fn overlay(&mut self) -> String {
        hitch_tracker::take_report().unwrap_or_default()
    }
    /// A program can start another title, so this is not always the one that was opened. 0 for homebrew.
    pub fn title_id(&mut self) -> u64 {
        self.backend.machine().title_id
    }
}

impl Drop for BackendSession {
    fn drop(&mut self) {
        // The backend waits for its workers, and those may wait for the user.
        self.host.close();
    }
}

/// Settings of the app with those of the title on top.
pub fn settings_for(config_dir: &std::path::Path, title_id: u64) -> std::io::Result<Arc<Settings>> {
    settings_files::load(config_dir, Some(title_id)).map(Arc::new)
}

#[cfg(test)]
pub(crate) mod tests;
