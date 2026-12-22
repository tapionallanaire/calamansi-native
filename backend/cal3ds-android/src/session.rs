// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-jni-session`: Session glue: boot order, pause, save-state slots, game info, cheats and multiplayer bridges, metadata cache.
//!
//! One running title for the app. The routing between native code and the backend is in `crates/ctr-android`, which
//! gives this the same calls as a native title.

use cal3ds_api::Settings;
use cal3ds_api::host::NativeWindow;
use cal3ds_core::{Backend, BackendHandle, OpenError, OpenRequest, RunOutcome};
use cal3ds_kernel::perf::PerfResults;
use std::sync::Arc;

use crate::host::AndroidHost;

pub struct BackendSession {
    backend: Backend,
    host: Arc<AndroidHost>,
}

impl BackendSession {
    /// Blocks for the load. Progress of the shader cache comes as `HostEvent::ShaderProgress`.
    pub fn open(
        request: OpenRequest,
        host: Arc<AndroidHost>,
        windows: [Option<NativeWindow>; 2],
    ) -> Result<Self, OpenError> {
        todo!("rf-delta-jni-session")
    }
    /// On the emulation thread. Paces itself; the app must not.
    pub fn step_frame(&mut self) -> RunOutcome {
        self.backend.run_frame()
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
        todo!("rf-delta-jni-session")
    }
}

/// Settings of the app with those of the title on top.
pub fn settings_for(config_dir: &std::path::Path, title_id: u64) -> std::io::Result<Arc<Settings>> {
    todo!("rf-delta-jni-session")
}
