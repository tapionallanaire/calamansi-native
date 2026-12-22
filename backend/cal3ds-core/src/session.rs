// SPDX-License-Identifier: GPL-3.0-or-later
//! What the app opens a title with, and how it talks to a running one from other threads.

use cal3ds_api::Settings;
use cal3ds_api::gpu::GpuPort;
use cal3ds_api::host::{Display, HostCommand, NativeWindow};
use cal3ds_fs::LoadError;
use cal3ds_net::room_member::RoomMember;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;

pub struct OpenRequest {
    /// A file any loader takes, or `articbase://address:port`. Updates and DLC are those that are installed
    /// (`am_install`), or that are in the same bundle as the title.
    pub dump: PathBuf,
    /// The card in the slot, for the HOME menu.
    pub game_card: Option<PathBuf>,
    pub user_dir: PathBuf,
    pub cache_dir: PathBuf,
    /// The mods that come with the app, unpacked.
    pub bundled_mods: Option<PathBuf>,
    /// Those of the title already merged in.
    pub settings: Arc<Settings>,
    /// The Vulkan driver, already opened by the app. `None` is the one of the system.
    pub driver: Option<Arc<libloading::Library>>,
    /// Loaded once the title is up.
    pub start_state: Option<u32>,
    /// The program that runs code of the guest on the processor itself (`cal3ds-nce-runner`), for
    /// `Settings::use_native_execution`.
    pub nce_runner: Option<PathBuf>,
    /// The room of the user, joined or not. The console plays with those in it.
    pub room: Option<Arc<RoomMember>>,
    pub movie: Option<MovieRequest>,
}

/// A movie of the input, from the first frame on.
#[derive(Clone, Debug)]
pub struct MovieRequest {
    pub path: PathBuf,
    /// Records one with this author. `None` plays the one that is there; ask `Movie::validate` before.
    pub record_as: Option<String>,
    /// Whether save states leave the movie as it is, see `Movie`.
    pub read_only: bool,
}

#[derive(Debug)]
pub enum OpenError {
    NoDump,
    Encrypted,
    BadFormat,
    GbaTitle,
    /// Titles of the console the user has to install first.
    MissingSystemFiles(Vec<u64>),
    /// The server of an Artic session is gone.
    ArticDisconnected,
    Vulkan(String),
    Load(LoadError),
    Io(io::Error),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDump => f.write_str("the game file is not there"),
            Self::Encrypted => f.write_str("the game file is encrypted"),
            Self::BadFormat => f.write_str("the file is not a 3DS game"),
            Self::GbaTitle => f.write_str("GBA titles do not run"),
            Self::MissingSystemFiles(titles) => write!(f, "system files are missing: {titles:016X?}"),
            Self::ArticDisconnected => f.write_str("the console closed the connection"),
            Self::Vulkan(error) => write!(f, "Vulkan: {error}"),
            Self::Load(error) => write!(f, "the game did not load: {error:?}"),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for OpenError {}

impl From<io::Error> for OpenError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunOutcome {
    /// A console frame is done, at its VBlank.
    Frame,
    /// Paused: nothing ran, and the call waited a little.
    Paused,
    Exited,
    /// The guest crashed, or the emulator may. `HostEvent::GuestError` or `ShaderCacheCrash` said how. The user may want to
    /// go on all the same.
    Fault,
}

/// For the UI thread, which must not wait for a frame.
#[derive(Clone)]
pub struct BackendHandle {
    commands: Sender<HostCommand>,
    gpu: Arc<dyn GpuPort>,
}

impl BackendHandle {
    pub fn new(commands: Sender<HostCommand>, gpu: Arc<dyn GpuPort>) -> Self {
        Self { commands, gpu }
    }
    /// Handled before the next frame. Ignored if the session is over.
    pub fn send(&self, command: HostCommand) {
        let _ = self.commands.send(command);
    }
    /// Returns only after the old window is out of use.
    pub fn set_window(&self, display: Display, window: Option<NativeWindow>) {
        self.gpu.set_window(display, window);
    }
    /// For what needs no turn of the emulation thread: visibility, size, redraw, screenshot.
    pub fn gpu(&self) -> &Arc<dyn GpuPort> {
        &self.gpu
    }
}
