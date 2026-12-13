//! Explicit release repaint benchmark; no native terminal or startup claim.
use ovvu::{composer::Editor, matrix::Screen};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    hint::black_box,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Instant,
};
use unicode_segmentation::UnicodeSegmentation;
struct Counted;
static CALLS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        CALLS.fetch_add(1, Relaxed);
        BYTES.fetch_add(l.size() as u64, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        CALLS.fetch_add(1, Relaxed);
        BYTES.fetch_add(l.size() as u64, Relaxed);
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        CALLS.fetch_add(1, Relaxed);
        BYTES.fetch_add(n as u64, Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static ALLOC: Counted = Counted;
fn snap() -> (u64, u64) {
    (CALLS.load(Relaxed), BYTES.load(Relaxed))
}
#[test]
#[ignore = "isolated release repaint A/B"]
fn repaint() {
    let drafts = [
        ("ascii-short", "hello world".into()),
        ("ascii-long", "x".repeat(4096)),
        ("ascii-multiline", "abcdefghij\n".repeat(370)),
        ("cyrillic-short", "Привет мир".into()),
        ("cyrillic-long", "Ж".repeat(2048)),
        ("cyrillic-multiline", "Привет мир\n".repeat(200)),
        ("combining", "e\u{301}".repeat(1365)),
        ("emoji", "👩\u{200d}💻".repeat(372)),
        ("mixed", "abc Ж e\u{301} 👋\n".repeat(200)),
        ("late-unicode", format!("{}Ж", "x".repeat(4094))),
        ("early-unicode", format!("Ж{}", "x".repeat(4094))),
    ];
    for (name, draft) in drafts {
        for (w, h) in [(12, 4), (120, 40)] {
            let mut editor = Editor::default();
            editor.insert(&draft).unwrap();
            let mut screen = Screen::new(w, h).unwrap();
            let mut wire = Vec::with_capacity(65536);
            for cursor in ["end", "middle", "start"] {
                if cursor == "middle" {
                    for _ in 0..draft.graphemes(true).count() / 2 {
                        editor.edit("left").unwrap();
                    }
                } else if cursor == "start" {
                    for _ in 0..draft.chars().count() {
                        editor.edit("left").unwrap();
                    }
                }
                // Independent wire oracle: draw from a fresh screen, then
                // alternate quiet modes in the measured warmed screen.
                let mut oracle = Screen::new(w, h).unwrap();
                editor.paint_mode(&mut oracle, false);
                wire.clear();
                oracle.draw(&mut wire).unwrap();
                let digest = wire.iter().fold(0xcbf29ce484222325u64, |a, b| {
                    (a ^ u64::from(*b)).wrapping_mul(0x100000001b3)
                });
                editor.paint_mode(&mut screen, false);
                editor.paint_mode(&mut screen, true);
                let mut samples = [0u128; 101];
                let before = snap();
                for sample in &mut samples {
                    let start = Instant::now();
                    for i in 0..64 {
                        black_box(&editor).paint_mode(black_box(&mut screen), i % 2 == 0);
                    }
                    *sample = start.elapsed().as_nanos() / 64;
                }
                let after = snap();
                samples.sort_unstable();
                println!(
                    "case={name}/{w}x{h}/{cursor} p50={} p95={} p99={} alloc={} bytes={} ansi={digest:016x}",
                    samples[50],
                    samples[95],
                    samples[99],
                    after.0 - before.0,
                    after.1 - before.1
                );
            }
        }
    }
}
