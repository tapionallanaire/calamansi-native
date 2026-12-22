// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-rpc`: UDP scripting/RPC server.
//!
//! Scripts over UDP: memory, process list, screenshots, states, input and the free camera.

use std::io;

use crate::system::Backend;

pub struct RpcServer {
    _private: (),
}

impl RpcServer {
    /// On the loopback address only.
    pub fn listen() -> io::Result<Self> {
        todo!("applets-misc-rpc")
    }
}

impl Backend {
    /// Between frames.
    pub(crate) fn poll_rpc(&mut self) {
        todo!("applets-misc-rpc")
    }
}
