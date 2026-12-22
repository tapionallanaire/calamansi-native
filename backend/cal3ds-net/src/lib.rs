// SPDX-License-Identifier: GPL-3.0-or-later
//! Network code that knows nothing of the kernel: multiplayer rooms, the web service of the room list,
//! and the Artic Base client that reads a game from a real console.
#![allow(unused_variables, dead_code)] // Stubs. The integrator removes this with the last todo!.

pub mod artic;
pub mod room;
pub mod room_member;
pub mod web;
