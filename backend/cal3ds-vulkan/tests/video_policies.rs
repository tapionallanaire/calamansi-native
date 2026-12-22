// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-tests-video-policies`: Policy tests: frame liveness, low latency, PICA, renderer, surface scale, work rules.
//!
//! The cases of six files of `tests/video_core` are beside what they test, where they can also see what is private:
//!
//! | C++ | here |
//! |---|---|
//! | `frame_liveness.cpp` | `cal3ds-video`: `liveness::{solver, memory_ranges, trust, column_use}` |
//! | `low_latency_policies.cpp`: `AutoFrameDelayPolicy` | `cal3ds-kernel`: `perf` |
//! | `low_latency_policies.cpp`: pacing, `RunAheadGpuSkipPolicy` | `cal3ds-video`: `policies`, `liveness::run_ahead` |
//! | `pica_policies.cpp` | `cal3ds-pica`: `wide_screen`, `program_analysis`, `list_repeat::policy`, `draw_facts` |
//! | `renderer_policies.cpp`: depth first, stores, suspended passes, clears, buffers, stand-in, memory budget | `cal3ds-vulkan`: `depth_first::policy`, `render_pass`, `clear_substitution`, `buffers::in_place`, `stand_in`, `device::budget` |
//! | `renderer_policies.cpp`: taps, culling, filters, vertex shaders | `cal3ds-pica`: `policies`, `vs_spirv`, `glsl` |
//! | `renderer_policies.cpp`: the rest | `cal3ds-video`: `policies`, `liveness::{memory_ranges, column_use}` |
//! | `surface_scale.cpp` | `cal3ds-video`: `surface`, `codec`; `cal3ds-common`: `math` |
//! | `work_rules.cpp` | `cal3ds-video`: `eye_rules`, `work_rules` |
//!
//! Below is what those leave out: which small buffer makes room for a new one when they differ in age.
//!
//! Missing: `MemoryBudgetPolicy` also limits the blocks of the allocator (16 MiB on low memory, 32 MiB on mid), which
//! `device::budget` has no value for.

use cal3ds_api::PAddr;
use cal3ds_pica::policies::BlurBuffer;
use cal3ds_video::policies::{BlurTargets, TexelSteppedBuffers};

/// Buffers that are remembered at a time.
const MOST: u32 = 16;

fn buffer(i: u32) -> BlurBuffer {
    BlurBuffer { addr: PAddr(0x1840_0000 + i * 0x1000), width: 64, height: 64 }
}

/// The end of `TexelSteppedPolicy`: the one not seen for longest goes, not the one that came first.
#[test]
fn a_texel_stepped_buffer_that_is_seen_again_stays() {
    let mut buffers = TexelSteppedBuffers::default();
    // Within the 8 VBlanks that a buffer counts for, so that only having made room can take one away.
    let seen = |i: u32| 10 + u64::from(i) / 4;
    for i in 0..MOST {
        assert!(buffers.note(buffer(i), seen(i)), "{i}");
    }
    assert!(!buffers.note(buffer(0), 14), "known");
    assert!(buffers.note(buffer(MOST), 15));
    let left: Vec<_> = (0..=MOST).filter(|&i| buffers.is_tracked(buffer(i), 15)).collect();
    assert_eq!(left, [&[0][..], &Vec::from_iter(2..=MOST)].concat());

    // One that made room is new when it comes back, and what was said of it is forgotten.
    buffers.note_depth_use(buffer(2), 15);
    assert!(!buffers.is_tracked(buffer(2), 15));
    assert!(buffers.note(buffer(1), 15), "in the place of 2");
    assert!(buffers.note(buffer(2), 15) && buffers.is_tracked(buffer(2), 15));
}

/// The end of `BlurTargetPolicy`.
#[test]
fn the_oldest_blur_target_makes_room() {
    let mut targets = BlurTargets::default();
    // The oldest is neither the first nor the last.
    for i in 0..MOST {
        let frame = if i == 5 { 100 } else { 101 };
        assert_eq!(targets.note_pair(buffer(i), buffer(i), frame), (true, false), "{i}");
    }
    assert_eq!(targets.note_pair(buffer(MOST), buffer(MOST), 102), (true, false));
    let gone: Vec<_> = (0..=MOST).filter(|&i| !targets.is_native(buffer(i), 102)).collect();
    assert_eq!(gone, [5]);
}
