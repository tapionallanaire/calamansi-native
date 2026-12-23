// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::accelerated::tests::{Hash, Random};

/// Random registers, as `frame_state_dump.cpp` got them.
fn registers(seed: u64) -> (RegsInternal, Random) {
    let mut random = Random(seed);
    let mut regs = RegsInternal::default();
    regs.words_mut().fill_with(|| random.next());
    let words = regs.words_mut();
    // Keeps the viewport in the range of an int, which the C++ needs.
    for size in [0x41, 0x43] {
        words[size] = words[size] & 0x87_FFFF | 0x40_0000;
    }
    // Depth scale and offset.
    let floats = [0, 0x80_0000, 0xBF_0000, 0x3E_8000, 0x2A_1234, 0xD6_1234, 0x7F_0000, 1];
    for id in [0x4D, 0x4E] {
        words[id] = floats[random.next() as usize % 8];
    }
    (regs, random)
}

#[test]
fn draws_match_the_original() {
    const CPP: u64 = 0xE17F_DA63_BC1A_F14B;
    let mut dump = FrameStateDump::new(String::new(), None, 1);
    dump.text.clear();
    for seed in 0..500 {
        let (regs, mut random) = registers(seed);
        dump.add_draw(&regs, if seed & 1 != 0 { "hw" } else { "sw" }, seed & 2 != 0, random.next().into());
    }
    let expected = [
        "draw 1 hw idx=false verts=3173486173 topo=2 gs=2 vs=00000000AC2E4185@C866 vsb=C077",
        "fb c=278153C0 cf=4 d=46789BF0 df=0 860x463",
        "vp -219,463--198,413 sc m=3 603,484-914,42",
        "z test=1 f=0 wr=1 wbuf=false scale=-0 off=-1",
        "mask=1010 atest=0/5/117 blend=0 eq=1/2 f=15,11,15,1 lop=3 st=0 cull=2 fop=3",
        "light n=0 cfg=2 bump=0 shadow=0 c0=850AB522 c1=161BA421",
        "t0 2A135A00 372x1773 f=3 type=4 wrap=6,2 filt=1,1",
        "t2 516EDD48 964x1896 f=4 type=1 wrap=4,5 filt=1,1",
        "proctex=0 fog=3 tev B25212A6:E41DE582:65BB6738:B3190B45 381AB62E:D68433E0:CC9E4967:89C1C2F3 447CD6C4:A8893ED9:28B04E0B:C780E8D A2636993:94A2FB8D:1437AAB9:6E4FFD1E 8513F820:D99F06C4:14077737:5028FAC3 2A613D1E:C3CB0BAC:8CD56C1B:A7391077",
    ]
    .join(" | ");
    assert_eq!(dump.text.lines().nth(1), Some(expected.as_str()));
    let mut hash = Hash::new();
    dump.text.bytes().for_each(|byte| hash.word(byte.into()));
    assert_eq!(hash.0, CPP);
}
#[test]
fn floats_like_fmt() {
    let cases =
        [0.0, -0.0, 1.0, 0.0001, 0.00001, 999999.0, 9999999.0, 1e7, -2.5e-20, f32::INFINITY, f32::NAN, -f32::NAN];
    let texts = ["0", "-0", "1", "0.0001", "1e-05", "999999", "9999999", "1e+07", "-2.5e-20", "inf", "nan", "-nan"];
    assert_eq!(cases.map(float_text), texts);
    // Half way between two shortest texts.
    assert_eq!([1.0 / 4096.0, 17.0 / 1024.0].map(float_text), ["0.00024414062", "0.016601562"]);
}
/// Every 128th positive float24, written by fmt 12.0, the version of the C++.
#[test]
fn depths_match_fmt() {
    const CPP: u64 = 0xD793_85FD_7764_3349;
    let mut hash = Hash::new();
    for raw in (0..0x80_0000).step_by(128) {
        let text = float_text(F24::from_raw(raw).get()) + "\n";
        text.bytes().for_each(|byte| hash.word(byte.into()));
    }
    assert_eq!(hash.0, CPP);
}

const VBLANK: Duration = Duration::from_micros(16_743);

/// Plays a game and notes which dumps end, and in which second of it.
struct Play {
    recorder: Recorder,
    start: Instant,
    now: Instant,
    times: Vec<u32>,
    automatic: bool,
    property: Option<&'static str>,
    /// What a dump records, if anything.
    drawn: &'static str,
}
impl Play {
    fn new() -> Self {
        let now = Instant::now() + Duration::from_secs(1000);
        Self {
            recorder: Recorder::new(),
            start: now,
            now,
            times: Vec::new(),
            automatic: false,
            property: None,
            drawn: "vk renderpass begin",
        }
    }
    fn vblanks(&mut self, count: u32, each: Duration) -> Vec<(String, u64)> {
        let mut ended = Vec::new();
        for _ in 0..count {
            let property = self.property.map(str::to_owned);
            if let Some(dump) = self.recorder.vblank(self.now, &self.times, self.automatic, || property) {
                ended.push((dump.name, (self.now - self.start).as_secs()));
            }
            if let Some(dump) = &mut self.recorder.dump {
                dump.line(self.drawn);
            }
            self.now += each;
        }
        ended
    }
}

#[test]
fn a_new_value_of_the_property_starts_a_dump() {
    let mut play = Play::new();
    // From before the process started.
    play.property = Some("old");
    assert_eq!(play.vblanks(20, VBLANK), []);
    play.property = Some("new");
    assert_eq!(play.vblanks(5, VBLANK), []);
    assert_eq!(play.recorder.dump.as_ref().unwrap().text.matches(VBLANK_LINE).count(), 5);
    assert_eq!(play.vblanks(1, VBLANK), [("new".into(), 0)]);
    assert_eq!(play.vblanks(20, VBLANK), []);
    // One with times is a VBlank shorter.
    play.property = Some("gpud1");
    assert_eq!(play.vblanks(4, VBLANK), []);
    assert_eq!(play.vblanks(1, VBLANK).len(), 1);
    // Without the property and back with the same value is nothing new.
    play.property = None;
    play.vblanks(1, VBLANK);
    play.property = Some("gpud1");
    assert_eq!(play.vblanks(20, VBLANK), []);
    // The first value ever, in a process that saw the property unset.
    let mut play = Play::new();
    play.vblanks(1, VBLANK);
    play.property = Some("first");
    assert_eq!(play.vblanks(10, VBLANK).len(), 1);
}
#[test]
fn dumps_at_given_times_count_from_the_start_of_a_game() {
    let mut play = Play::new();
    play.times = vec![2, 5];
    let expected = [("gpu-at-2s".to_owned(), 2), ("gpu-at-5s".to_owned(), 5)];
    assert_eq!(play.vblanks(1000, VBLANK), expected);
    play.recorder.game_start();
    play.start = play.now;
    assert_eq!(play.vblanks(1000, VBLANK), expected);
}
#[test]
fn a_slow_game_is_dumped_unasked() {
    let slow = VBLANK * 2;
    let seconds = |play: &mut Play, each| {
        play.vblanks(20_000, each)
            .into_iter()
            .map(|(name, second)| {
                assert!(name.starts_with("gpu-slow-"), "{name}");
                second
            })
            .collect::<Vec<_>>()
    };
    let mut play = Play::new();
    play.automatic = true;
    assert_eq!(seconds(&mut play, VBLANK), []);
    // Slow from the start: after 45 s, two minutes apart, three at most.
    let mut play = Play::new();
    play.automatic = true;
    assert_eq!(seconds(&mut play, slow), [45, 165, 285]);
    // A dump in which nothing was drawn does not count, and the next needs five slow stretches (20 s) again.
    let mut play = Play::new();
    play.automatic = true;
    play.drawn = "nothing";
    let found = seconds(&mut play, slow);
    assert!(found.len() > 20 && found.windows(2).all(|pair| (19..=25).contains(&(pair[1] - pair[0]))), "{found:?}");
    // Not if `diag.txt` says when to dump.
    assert_eq!(seconds(&mut Play::new(), slow), []);
}

#[test]
fn a_dump_of_ones_own() {
    let dir = std::env::temp_dir().join(format!("cal3ds-frame-state-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("own.txt");
    let mut dump = FrameStateDump::start(&file, 2).unwrap();
    dump.line("a");
    dump.frame();
    dump.line("b");
    dump.frame();
    // It is over.
    dump.line("c");
    dump.frame();
    assert_eq!(fs::read_to_string(&file).unwrap(), "=== vblank\na\n=== vblank\nb\n");
    fs::remove_dir_all(&dir).unwrap();
    assert!(FrameStateDump::start(&file, 2).is_err());
}

/// The only test of the globals. Run it with `--features cal3ds-common/profiling` too.
#[test]
fn only_a_profiling_build_records() {
    let dir = std::env::temp_dir().join(format!("cal3ds-frame-state-globals-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("diag.txt"), "dump_frames_at=0\ndebug.azahar.dump_frame=gpud\n").unwrap();
    diagnostics::load_control_file(&dir);
    fs::remove_dir_all(&dir).unwrap();
    let regs = RegsInternal::default();

    on_game_start();
    on_vblank();
    assert_eq!([is_active(), times_gpu(), times_draws()], [PROFILING, PROFILING, false]);
    let mut asked = 0;
    line(|| {
        asked += 1;
        "a line".into()
    });
    draw(&regs, true, false, || {
        asked += 1;
        0xABC
    });
    assert_eq!(asked, if PROFILING { 2 } else { 0 });
    let text = recorder().dump.as_ref().map(|dump| dump.text.clone());
    assert_eq!(text.is_some_and(|text| text.starts_with("=== vblank\na line\ndraw 0 hw idx=false ")), PROFILING);
    for _ in 0..4 {
        assert_eq!(is_active(), PROFILING);
        on_vblank();
    }
    assert_eq!([is_active(), times_gpu(), times_draws()], [false; 3]);
    line(|| unreachable!());
}
