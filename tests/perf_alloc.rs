//! Explicit isolated release microbenchmarks; test-only allocator accounting.
use ovvu::{composer::Editor, matrix::Screen, runtime::Runtime};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    hint::black_box,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Instant,
};

struct Counted;
static CALLS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);

// SAFETY: forward unchanged layouts and pointers to the system allocator;
// counters report requested sizes, not allocator usable size or live RSS.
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
fn snapshot() -> (u64, u64) {
    (CALLS.load(Relaxed), BYTES.load(Relaxed))
}
fn delta(before: (u64, u64)) -> (u64, u64) {
    let after = snapshot();
    (after.0 - before.0, after.1 - before.1)
}

#[test]
#[ignore = "explicit isolated release benchmark; no physical terminal"]
fn allocations_and_frame_latency() {
    let mut screen = Screen::new(120, 40).unwrap();
    let mut editor = Editor::default();
    editor.insert(&"x".repeat(4096)).unwrap();
    editor.clear();
    let mut wire = Vec::with_capacity(65536);
    editor.paint(&mut screen);
    screen.draw(&mut wire).unwrap();
    let mut samples = [0u128; 5000];
    let start_alloc = snapshot();
    let mut bytes = 0;
    for (i, sample) in samples.iter_mut().enumerate() {
        wire.clear();
        let start = Instant::now();
        if i % 2 == 0 {
            editor.insert("a").unwrap()
        } else {
            editor.edit("backspace").unwrap()
        }
        editor.paint(&mut screen);
        black_box(screen.draw(&mut wire).unwrap());
        *sample = start.elapsed().as_nanos();
        bytes += wire.len();
        black_box(&wire);
    }
    let editing = delta(start_alloc);
    samples.sort_unstable();
    println!(
        "edit_frame n={} p50_ns={} p95_ns={} p99_ns={} allocations={} requested_bytes={} ansi_bytes={}",
        samples.len(),
        samples[2500],
        samples[4750],
        samples[4950],
        editing.0,
        editing.1,
        bytes
    );
    let path = std::env::temp_dir().join(format!("ovvu-alloc-{}.bin", std::process::id()));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let guard = Cleanup(path);
    let mut r = Runtime::default();
    let s = r.create(&guard.0).unwrap();
    let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
    let c = r
        .receive(
            t,
            2,
            ovvu::runtime::ProviderEvent::ToolRequest("mock.echo: {\"text\":\"hello\"}"),
        )
        .unwrap()
        .unwrap();
    let before = snapshot();
    let shown = r.pending_action(c).unwrap();
    let display = delta(before);
    let before = snapshot();
    r.approve_tool(c, 3, &shown, |_, _| Ok(())).unwrap();
    let approval = delta(before);
    println!(
        "pending_action allocations={} requested_bytes={} approval allocations={} requested_bytes={}",
        display.0, display.1, approval.0, approval.1
    );
}

#[test]
#[ignore = "explicit synthetic provider codec allocation benchmark"]
fn provider_codec_ab() {
    use ovvu::chatgpt_plan::{models, stream};
    use std::io::Cursor;
    let mut wire = Vec::new();
    let mut expected = 0usize;
    for i in 0..10000 {
        let (line, len) = if i % 10 == 0 {
            (
                br#"data: {"type":"response.output_text.delta","delta":"escaped\ntext"}"#
                    .as_slice(),
                12,
            )
        } else {
            (
                br#"data: {"type":"response.output_text.delta","delta":"plain token"}"#.as_slice(),
                11,
            )
        };
        wire.extend_from_slice(line);
        wire.extend_from_slice(b"\n\n");
        expected += len;
    }
    wire.extend_from_slice(b"data: {\"type\":\"response.completed\"}\n\n");
    let mut catalog = String::from("{\"models\":[");
    for i in 0..1000 {
        if i != 0 {
            catalog.push(',');
        }
        use std::fmt::Write as _;
        write!(
            catalog,
            "{{\"slug\":\"model-{i}\",\"display_name\":\"Model {i}\",\"visibility\":\"list\"}}"
        )
        .unwrap();
    }
    catalog.push_str("]}");
    for round in 0..6 {
        let before = snapshot();
        let start = Instant::now();
        let mut bytes = 0;
        stream(Cursor::new(black_box(&wire)), |s| {
            bytes += black_box(s).len();
            Ok(())
        })
        .unwrap();
        let us = start.elapsed().as_micros();
        let alloc = delta(before);
        assert_eq!(bytes, expected);
        println!(
            "round={round} stream_us={us} alloc={} requested_bytes={} text_bytes={bytes}",
            alloc.0, alloc.1
        );
        let before = snapshot();
        let start = Instant::now();
        let mut count = 0;
        models(black_box(catalog.as_bytes()), |slug, name| {
            black_box((slug, name));
            count += 1;
            Ok(())
        })
        .unwrap();
        let us = start.elapsed().as_micros();
        let alloc = delta(before);
        assert_eq!(count, 1000);
        println!(
            "round={round} catalog_us={us} alloc={} requested_bytes={} rows={count}",
            alloc.0, alloc.1
        );
    }
}
