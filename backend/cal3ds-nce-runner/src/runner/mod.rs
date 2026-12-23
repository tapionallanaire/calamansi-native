// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-runner`: the runner's parts. The first four know nothing of the host, so tests on any host have
//! them.

mod filter;
mod insn;
mod nr;
mod watch;

#[cfg(target_arch = "arm")]
mod access;
#[cfg(target_arch = "arm")]
mod asm;
#[cfg(target_arch = "arm")]
mod run;
#[cfg(target_arch = "arm")]
mod sites;
#[cfg(target_arch = "arm")]
mod space;
#[cfg(target_arch = "arm")]
mod start;
#[cfg(target_arch = "arm")]
mod sys;

#[cfg(test)]
mod tests;
