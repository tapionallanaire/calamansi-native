// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-app-loaders`: a machine for the tests of loaders, and files for them. No data of any game is in it.

use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, StereoFrame};
use cal3ds_api::gpu::*;
use cal3ds_api::host::{Display, Host, HostEvent, InputState, NativeWindow};
use cal3ds_api::{KResult, PAddr, Settings, State, StateError, StateReader, StateWriter, VAddr};
use cal3ds_common::files::UserDirs;
use cal3ds_fs::smdh::Smdh;
use cal3ds_fs::title::{Content, TitleMetadata, signature_type};
use cal3ds_hle::fs::Fs;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::machine::MachineParts;
use cal3ds_kernel::perf::PerfStats;
use cal3ds_kernel::process::MemoryMode;
use cal3ds_kernel::{Kernel, Machine, Timing};
use cal3ds_mem::GuestMemory;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;

/// GPU, DSP and frontend that do nothing.
struct Nothing;
#[rustfmt::skip]
impl RasterizerHooks for Nothing {
    fn flush(&self, _: PAddr, _: u32) {}
    fn invalidate(&self, _: PAddr, _: u32) {}
    fn flush_and_invalidate(&self, _: PAddr, _: u32) {}
    fn has_pending(&self) -> bool { false }
    fn wait_idle(&self, _: GpuWait) {}
    fn note_access(&self, _: GpuWait) {}
    fn note_game_access(&self, _: PAddr, _: u32, _: bool) {}
    fn read_reg(&self, _: VAddr) -> u32 { 0 }
    fn write_reg(&self, _: VAddr, _: u32) {}
}
#[rustfmt::skip]
impl GpuPort for Nothing {
    fn submit(&self, _: i64, _: &GxCommand) -> KResult { Ok(()) }
    fn set_buffer_swap(&self, _: u32, _: &FramebufferInfo) {}
    fn set_color_fill(&self, _: u32) {}
    fn vblank(&self, _: i64) {}
    fn end_frame(&self) {}
    fn completes_early(&self) -> bool { false }
    fn take_interrupts(&self, _: &mut Vec<RaisedInterrupt>) {}
    fn switch_disk_resources(&self, _: u64) {}
    fn disk_resources_load_crashed(&self) -> bool { false }
    fn apply_settings(&self, _: &Arc<Settings>, _: u64) {}
    fn reset_heuristics(&self, _: ResetReason) {}
    fn set_window(&self, _: Display, _: Option<NativeWindow>) {}
    fn resize(&self, _: Display, _: u32, _: u32, _: bool) {}
    fn set_visible(&self, _: Display, _: bool) {}
    fn redraw(&self) {}
    fn screenshot(&self) -> Option<Screenshot> { None }
    fn set_free_camera(&self, _: &[f32; 16], _: bool) {}
    fn last_gpu_time(&self) -> Option<u64> { None }
    fn want_gpu_time(&self, _: bool) {}
    fn set_run_ahead_suppressed(&self, _: bool) {}
    fn invalidate_run_ahead_pages(&self, _: &[PAddr]) {}
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
    fn sync_next_vblank(&self, _: i64) {}
}
#[rustfmt::skip]
impl State for Nothing {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
}
#[rustfmt::skip]
impl DspPort for Nothing {
    fn load_component(&mut self, _: &[u8]) {}
    fn unload_component(&mut self) {}
    fn recv_ready(&self, _: u32) -> bool { false }
    fn recv(&mut self, _: u32) -> u16 { 0 }
    fn set_semaphore(&mut self, _: u16) {}
    fn pipe_read(&mut self, _: DspPipe, _: usize) -> Vec<u8> { Vec::new() }
    fn pipe_readable(&self, _: DspPipe) -> usize { 0 }
    fn pipe_write(&mut self, _: DspPipe, _: &[u8]) {}
    fn tick(&mut self, _: f64) -> i64 { 0 }
    fn take_events(&mut self, _: &mut Vec<DspEvent>) {}
    fn output_csnd_frame(&mut self, _: &StereoFrame) {}
    fn set_run_ahead(&mut self, _: bool, _: u32) {}
    fn allow_mix_ahead(&mut self, _: bool) {}
    fn set_recording(&mut self, _: Option<cal3ds_api::dsp::Record>) {}
    fn apply_settings(&mut self, _: &Settings) {}
}
#[rustfmt::skip]
impl Host for Nothing {
    fn input(&self) -> InputState { InputState::default() }
    fn event(&self, _: HostEvent) {}
}

/// With `fs`, and ready to run a program.
pub(crate) fn machine(folder: &Folder, settings: Settings) -> Machine {
    let mem = GuestMemory::new(false).unwrap();
    let mut kernel = Kernel::new(mem.clone(), 2);
    kernel.init_memory(if settings.is_new_3ds { MemoryMode::NewProd } else { MemoryMode::Prod }, Some(1000));
    kernel.init_resource_limits();
    let parts = MachineParts {
        kernel,
        mem,
        gpu: Arc::new(Nothing),
        dsp: Box::new(Nothing),
        host: Arc::new(Nothing),
        settings: Arc::new(settings),
        pacing: Arc::default(),
        dirs: folder.dirs(),
    };
    let mut m = Machine::new(parts, Timing::new(2, 100, 0), PerfStats::new(0, Arc::default()));
    m.register_kernel_events();
    install::<Fs>(&mut m);
    m
}

pub(crate) struct Folder(pub PathBuf);
impl Folder {
    /// `name` is for one test only.
    pub fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-loader-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    pub fn dirs(&self) -> UserDirs {
        UserDirs::new(self.0.join("user"))
    }
    pub fn put(&self, path: &str, data: &[u8]) -> PathBuf {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, data).unwrap();
        path
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn put(data: &mut [u8], at: usize, bytes: &[u8]) {
    data[at..at + bytes.len()].copy_from_slice(bytes);
}
pub(crate) fn put_words(data: &mut [u8], at: usize, words: &[u32]) {
    put(data, at, bytemuck::cast_slice(words));
}

/// For Europe and Korea.
pub(crate) fn smdh(title: &str) -> Vec<u8> {
    let mut data = vec![0; Smdh::SIZE];
    put(&mut data, 0, b"SMDH");
    for (i, unit) in title.encode_utf16().enumerate() {
        put(&mut data, 0x208 + i * 2, &unit.to_le_bytes());
    }
    put_words(&mut data, 0x2018, &[0b10_0100]);
    data
}

/// Two pages of code, one of read-only data, one of data and one of .bss. An application for an Old 3DS.
pub(crate) fn exheader(program_id: u64) -> Vec<u8> {
    let mut data = vec![0; 0x800];
    put(&mut data, 0, b"Process\0");
    put(&mut data, 0x0E, &7u16.to_le_bytes());
    put_words(&mut data, 0x10, &[0x10_0000, 2, 0x1800, 0x4000, 0x10_2000, 1, 0x800, 0, 0x10_3000, 1, 0x700, 0x900]);
    put(&mut data, 0x1C8, &program_id.to_le_bytes());
    put(&mut data, 0x200, &program_id.to_le_bytes());
    put_words(&mut data, 0x208, &[0x45]);
    // Memory mode Dev1 on core 1, priority 0x30, 40 % of core 1.
    put(&mut data, 0x20C, &[0, 0, 0x21, 0x30, 0x80 | 40]);
    put(&mut data, 0x230, &0x1234u64.to_le_bytes());
    put_words(&mut data, 0x370, &[u32::MAX; 28]);
    // Kernel 2.44, and memory of the application.
    put_words(&mut data, 0x370, &[0xFC00_022C, 0xFF00_0100]);
    data
}
/// All pages of [`exheader`] but the .bss.
pub(crate) fn code() -> Vec<u8> {
    let page = |fill: u8| [fill; 0x1000];
    [page(0xC1), page(0xC2), page(0x40), page(0xDA)].concat()
}
/// An NCCH without encryption: extended header and the files of the ExeFS.
pub(crate) fn ncch(program_id: u64, exheader: &[u8], sections: &[(&str, &[u8])]) -> Vec<u8> {
    let mut files = vec![0; 0x200];
    for (i, (name, content)) in sections.iter().enumerate() {
        let at = files.len();
        put(&mut files, i * 16, name.as_bytes());
        put_words(&mut files, i * 16 + 8, &[at as u32 - 0x200, content.len() as u32]);
        files.extend(*content);
        files.resize(files.len().next_multiple_of(0x200), 0);
    }
    let mut data = vec![0; 0x200];
    put(&mut data, 0x100, b"NCCH");
    put_words(&mut data, 0x104, &[(0xA00 + files.len() as u32) / 0x200]);
    put(&mut data, 0x110, b"01\x03\0");
    put(&mut data, 0x118, &program_id.to_le_bytes());
    put(&mut data, 0x150, b"CTR-P-TEST");
    put_words(&mut data, 0x180, &[0x400]);
    put(&mut data, 0x18D, &[0b11, 0, 4]);
    put_words(&mut data, 0x1A0, &[5, files.len() as u32 / 0x200]);
    data.extend(exheader);
    data.extend(files);
    data
}
/// Puts an NCCH on a game card.
pub(crate) fn ncsd(ncch: &[u8]) -> Vec<u8> {
    let mut data = vec![0; 0x4000];
    put(&mut data, 0x100, b"NCSD");
    put_words(&mut data, 0x120, &[0x20, ncch.len() as u32 / 0x200]);
    data.extend(ncch);
    data
}

/// An IPS patch of plain records.
pub(crate) fn ips(records: &[(u32, &[u8])]) -> Vec<u8> {
    let mut out = b"PATCH".to_vec();
    for (at, bytes) in records {
        out.extend(&at.to_be_bytes()[1..]);
        out.extend((bytes.len() as u16).to_be_bytes());
        out.extend(*bytes);
    }
    out.extend(b"EOF");
    out
}
/// A CIA with one content. Nothing in it is encrypted or signed. With an icon it has the part behind the contents.
pub(crate) fn cia(title_id: u64, version: u16, ncch: &[u8], icon: &[u8]) -> Vec<u8> {
    let signature = || {
        let mut out = signature_type::RSA_2048_SHA256.to_be_bytes().to_vec();
        out.resize(0x140, 0);
        out
    };
    let mut ticket = [signature(), vec![0; 0x164 + 0x28]].concat();
    put(&mut ticket, 0x140 + 0x9C, &title_id.to_be_bytes());
    put(&mut ticket, 0x140 + 0x164 + 4, &0x28u32.to_be_bytes());
    let mut tmd = TitleMetadata::parse(&[signature(), vec![0; 0x9C4]].concat()).unwrap();
    (tmd.title_id, tmd.title_version, tmd.title_type) = (title_id, version, 0x40);
    tmd.contents =
        vec![Content { id: 0, index: 0, kind: 0, size: ncch.len() as u64, hash: Sha256::digest(ncch).into() }];
    let tmd = tmd.to_bytes();
    let about = if icon.is_empty() { Vec::new() } else { [&[0; 0x400], icon].concat() };

    let mut header = vec![0; 0x2020];
    put_words(&mut header, 0, &[0x2020, 0, 0, ticket.len() as u32, tmd.len() as u32, about.len() as u32]);
    put_words(&mut header, 0x18, &[ncch.len() as u32]);
    header[0x20] = 0x80;
    let mut out = Vec::new();
    for section in [&header, &ticket, &tmd, ncch, &about] {
        out.resize(out.len().next_multiple_of(0x40), 0);
        out.extend_from_slice(section);
    }
    out
}
