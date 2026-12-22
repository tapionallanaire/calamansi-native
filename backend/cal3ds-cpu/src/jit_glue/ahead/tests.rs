// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: the thread's side without the thread, and the thread.

use super::super::store::Kept;
use super::super::tests::{BX_LR, CODE, TempDir, chain, config, location};
use super::*;

const PROGRAM: u64 = 0x0004_0000_0012_3400;

fn worker(folder: Option<&TempDir>) -> Worker {
    Worker::new(Arc::default(), folder.map(|folder| folder.0.clone()), PROGRAM)
}
fn function(n: u32) -> Location {
    location(CODE + n * 0x20)
}
fn copy_of(words: Vec<u32>) -> Request {
    Request::Copy(Arc::new(CodeCopy::new(CODE, words, true)))
}
/// The functions of a chain that there is code for.
fn functions(worker: &Worker, kind: u32) -> Vec<u32> {
    (0..16).filter(|&n| worker.store.find(function(n), kind).is_some()).collect()
}
fn finish(worker: &mut Worker) {
    while worker.do_one() {}
}

#[test]
fn copies() {
    let mut copies = Copies::default();
    copies.add(Arc::new(CodeCopy::new(0x1000, vec![1, 2, 3, 4], true)));
    copies.add(Arc::new(CodeCopy::new(0x1010, vec![5], true)));
    assert_eq!(
        [0xFFC, 0x1000, 0x100C, 0x1010, 0x1014].map(|at| copies.read(at)),
        [None, Some(1), Some(4), Some(5), None]
    );
    copies.cover(0x1004..0x100C);
    assert_eq!(
        [0x1000, 0x1004, 0x1008, 0x100C, 0x2000].map(|at| copies.is_covered(at)),
        [false, true, true, false, false]
    );
    // One that overlaps takes the place of the other.
    copies.add(Arc::new(CodeCopy::new(0x1008, vec![7], true)));
    assert_eq!([0x1004, 0x1008, 0x1010].map(|at| copies.read(at)), [None, Some(7), Some(5)]);
}

#[test]
fn leads_go_so_far() {
    let mut worker = worker(None);
    worker.take_request(copy_of(chain(8)));
    assert!(!worker.do_one(), "nobody has said what code looks like");
    let kind = worker.store.configure(&config());
    assert!(!worker.do_one(), "nothing is known");
    // What ran, and was translated because it was needed.
    worker.store.translate(function(0), &worker.copies).unwrap();
    worker.take_request(Request::OnDemand(Entry { location: function(0), first_word: 0xE52D_E004 }));
    finish(&mut worker);
    assert_eq!(functions(&worker, kind), [0, 1, 2, 3], "three further");
    assert_eq!(worker.list.entries().len(), 1, "what may never run is not in the list");
}

#[test]
fn leads_come_to_so_much() {
    let mut worker = worker(None);
    worker.take_request(copy_of(chain(8)));
    let kind = worker.store.configure(&config());
    worker.store.translate(function(0), &worker.copies).unwrap();
    worker.follow_up(function(0), 0);
    worker.led_to_bytes = MOST_LED_TO_BYTES;
    assert!(!worker.do_one());
    assert_eq!(functions(&worker, kind), [0]);
}

#[test]
fn known_places_come_first() {
    let folder = TempDir::new();
    let mut before = worker(Some(&folder));
    for (n, first_word) in [(4, 0xE52D_E004), (2, 0xE52D_E004), (6, 0xBAD)] {
        before.take_request(Request::OnDemand(Entry { location: function(n), first_word }));
    }
    before.write_out(true);

    let mut worker = worker(Some(&folder));
    let kind = worker.store.configure(&config());
    worker.take_request(copy_of(chain(8)));
    assert!(worker.do_one());
    assert_eq!(functions(&worker, kind), [4], "in the order they ran");
    finish(&mut worker);
    assert_eq!(functions(&worker, kind), [2, 4], "the third is something else now");
    // It comes later, with a new copy.
    let mut words = chain(8);
    words[6 * 8..6 * 8 + 2].copy_from_slice(&[0xBAD, BX_LR]);
    worker.take_request(copy_of(words));
    assert_eq!(worker.next_entry, 0);
    finish(&mut worker);
    assert_eq!(worker.next_entry, 3);
}

#[test]
fn guesses_that_are_not_covered() {
    let mut worker = worker(None);
    let kind = worker.store.configure(&config());
    let entry = |pc: u32, first_word| Entry { location: location(pc), first_word };
    // The second is in the middle of what the first makes.
    worker.guesses = vec![entry(CODE, 0xE52D_E004), entry(CODE + 4, 0xE280_0001), entry(CODE + 0x20, 0xE52D_E004)];
    worker.take_request(copy_of(chain(3)));
    finish(&mut worker);
    assert_eq!(functions(&worker, kind), [0, 1]);
    assert_eq!(worker.list.entries(), [worker.guesses[0], worker.guesses[2]]);
}

#[test]
fn the_store() {
    let mut copies = Copies::default();
    copies.add(Arc::new(CodeCopy::new(CODE, chain(3), true)));
    let store = Store::default();
    assert!(!store.is_ready() && store.translate(function(0), &copies).is_none());
    let kind = store.configure(&config());
    assert_eq!(store.configure(&config()), kind);
    assert!(store.translate(function(0), &copies).is_some());
    assert!(store.translate(function(0), &copies).is_none(), "it is there");
    let found = store.find(function(0), kind).unwrap();
    assert!(store.leads_to(function(0)).contains(&function(1).pc()));

    let words = chain(3);
    let holds = |words: &[u32], at: u32, wanted: &[u32]| words[(at - CODE) as usize / 4..].starts_with(wanted);
    assert!(found.matches(|at, wanted| holds(&words, at, wanted)));
    let mut changed = words.clone();
    changed[1] ^= 1;
    assert!(!found.matches(|at, wanted| holds(&changed, at, wanted)));

    // Dropped once, also if two say so.
    store.drop_region(&found);
    store.drop_region(&found);
    assert_eq!(store.size(), super::super::store::Size { regions: 0, locations: 0, host_bytes: 0 });
    store.keep(found.clone(), kind);
    store.keep(found.clone(), kind);
    assert_eq!(store.size().regions, 1);
    assert_eq!(store.size().locations, found.region.entries.len());

    // Other code: what there was goes, and who came before gets nothing.
    let other = store.configure(&Config { merge_time: false, ..config() });
    assert_ne!(other, kind);
    assert!(store.find(function(0), other).is_none());
    store.keep(found, kind);
    assert_eq!(store.size().regions, 0);
    assert!(store.translate(function(0), &copies).is_some());
    assert!(store.find(function(0), kind).is_none() && store.find(function(0), other).is_some());

    // Memory that could not be read.
    let region = crate::jit_direct::Region { guest_ranges: vec![(VAddr(CODE), VAddr(CODE + 3))], ..Default::default() };
    assert!(!Kept::new(region, |_| None).matches(|_, _| true));
}

#[test]
fn the_thread() {
    let folder = TempDir::new();
    let entry = |n| Entry { location: function(n), first_word: 0xE52D_E004 };
    let on_demand = |ahead: &AheadTranslation, n| {
        ahead.shared.want(|wanted| wanted.requests.push_back(Request::OnDemand(entry(n))));
    };
    let ahead = AheadTranslation::new(Some(&folder.0), PROGRAM);
    ahead.shared.want(|wanted| wanted.requests.push_back(copy_of(chain(8))));
    on_demand(&ahead, 1);
    let kind = ahead.configure(&config());
    let start = Instant::now();
    while ahead.store.find(function(1), kind).is_none() {
        assert!(start.elapsed() < Duration::from_secs(60), "it never came");
        std::thread::sleep(Duration::from_millis(1));
    }
    on_demand(&ahead, 2);
    drop(ahead);
    let list = CodeList::load(Some(&folder.0), PROGRAM);
    assert_eq!(list.entries(), [entry(1), entry(2)], "also what came last is in the file");
}
