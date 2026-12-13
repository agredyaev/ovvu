//! Independent GEN95 oracle, actual journal and bounded streaming encoder.
#[path = "../src/history_reference.rs"]
mod history_reference;
use history_reference::history_input;
use ovvu::{
    chatgpt_plan::{Message, encode, encode_history},
    journal::{self, Kind, MAX_PAYLOAD},
    runtime::{Outcome, Phase, ProviderEvent, Runtime, SessionId},
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Instant,
};
struct Meter;
static LIVE: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
fn increase(n: usize) {
    PEAK.fetch_max(LIVE.fetch_add(n as u64, Relaxed) + n as u64, Relaxed);
}
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            CALLS.fetch_add(1, Relaxed);
            increase(l.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            CALLS.fetch_add(1, Relaxed);
            increase(l.size());
        }
        p
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let p = unsafe { System.realloc(p, l, n) };
        if !p.is_null() {
            CALLS.fetch_add(1, Relaxed);
            if n >= l.size() {
                increase(n - l.size());
            } else {
                LIVE.fetch_sub((l.size() - n) as u64, Relaxed);
            }
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as u64, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static ALLOC: Meter = Meter;
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "ovvu-history-{}-{}.bin",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        )))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn old(
    r: &mut Runtime,
    s: SessionId,
    model: &str,
    prompt: &str,
    out: &mut Vec<u8>,
) -> io::Result<()> {
    out.clear();
    let owned = history_input(r, s, prompt)?;
    let input: Vec<_> = owned
        .iter()
        .map(|(role, content)| Message {
            role: *role,
            content,
        })
        .collect();
    encode(model, &input, out)
}
fn new(
    r: &mut Runtime,
    s: SessionId,
    model: &str,
    prompt: &str,
    out: &mut Vec<u8>,
) -> io::Result<()> {
    encode_history(model, prompt, out, |f| r.visit(s, f))
}
fn turn(r: &mut Runtime, s: SessionId, prompt: &str, parts: &[&str], outcome: Outcome) {
    let t = r.submit(s, 1, prompt, |_, _| Ok(())).unwrap();
    for part in parts {
        if !part.is_empty() {
            r.receive(t, 2, ProviderEvent::Delta(part)).unwrap();
        }
    }
    r.receive(t, 3, ProviderEvent::Terminal(outcome)).unwrap();
}
fn compare(r: &mut Runtime, s: SessionId, model: &str, prompt: &str) {
    let (mut a, mut b) = (Vec::new(), Vec::new());
    old(r, s, model, prompt, &mut a).unwrap();
    new(r, s, model, prompt, &mut b).unwrap();
    assert_eq!(a, b);
}
#[test]
fn explicitly_reopened_text_journal_preserves_only_completed_selected_turns() {
    let selected = Temp::new();
    let unrelated = Temp::new();
    let mut r = Runtime::default();
    let s = r.create(&selected.0).unwrap();
    turn(
        &mut r,
        s,
        "remember alpha",
        &["alpha answer"],
        Outcome::Completed,
    );
    turn(&mut r, s, "failed", &["failed answer"], Outcome::Failed);
    let other = r.create(&unrelated.0).unwrap();
    turn(
        &mut r,
        other,
        "unrelated",
        &["unrelated answer"],
        Outcome::Completed,
    );
    let mut before = Vec::new();
    new(&mut r, s, "m", "continue", &mut before).unwrap();
    r.close(s).unwrap();
    let reopened = r.open(&selected.0).unwrap();
    assert_eq!(r.phase(reopened).unwrap(), Phase::Idle);
    let mut after = Vec::new();
    new(&mut r, reopened, "m", "continue", &mut after).unwrap();
    assert_eq!(before, after);
    let request: serde_json::Value = serde_json::from_slice(&after).unwrap();
    assert_eq!(
        request["input"],
        serde_json::json!([
            {"role":"user","content":"remember alpha"},
            {"role":"assistant","content":"alpha answer"},
            {"role":"user","content":"continue"}
        ])
    );
    let pending = r.submit(reopened, 10, "unfinished", |_, _| Ok(())).unwrap();
    r.receive(pending, 11, ProviderEvent::Delta("partial"))
        .unwrap();
    // Simulate process loss; ordinary close correctly refuses active turns.
    drop(r);
    let mut r = Runtime::default();
    let reopened = r.open(&selected.0).unwrap();
    assert_eq!(r.phase(reopened).unwrap(), Phase::Unresolved);
    assert!(new(&mut r, reopened, "m", "continue", &mut after).is_err());
    assert!(after.is_empty());
}

#[test]
fn exact_history_with_unicode_empty_cancel_failed_abandoned() {
    let tmp = Temp::new();
    let mut r = Runtime::default();
    let s = r.create(&tmp.0).unwrap();
    compare(&mut r, s, "m\"é", "next");
    let controls: String = (0..128).map(char::from).collect();
    turn(
        &mut r,
        s,
        &controls,
        &["é", "🙂", "中", "\0\n\"\\", ""],
        Outcome::Completed,
    );
    turn(&mut r, s, "empty", &[], Outcome::Completed);
    turn(&mut r, s, "failed", &["private failed"], Outcome::Failed);
    let t = r.submit(s, 1, "cancelled", |_, _| Ok(())).unwrap();
    r.cancel(t, 2, |_| Ok(())).unwrap();
    r.receive(t, 3, ProviderEvent::Terminal(Outcome::Cancelled))
        .unwrap();
    let t = r.submit(s, 1, "abandoned", |_, _| Ok(())).unwrap();
    r.receive(t, 2, ProviderEvent::Delta("private lost"))
        .unwrap();
    r.receive(t, 3, ProviderEvent::Lost).unwrap();
    r.abandon(s, 4).unwrap();
    compare(&mut r, s, "m", "next\u{10ffff}\n");
    let mut out = Vec::new();
    new(&mut r, s, "m", "next", &mut out).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["input"].as_array().unwrap().len(), 5);
    assert_eq!(v["input"][1]["content"], "é🙂中\0\n\"\\");
    assert_eq!(v["input"][3]["content"], "");
}
#[test]
fn discard_escaped_overflow_but_fail_closed_completed_overflow() {
    let tmp = Temp::new();
    let mut r = Runtime::default();
    let s = r.create(&tmp.0).unwrap();
    turn(&mut r, s, "kept", &["first"], Outcome::Completed);
    let text = "\0".repeat(180_000);
    turn(&mut r, s, "failed", &[&text], Outcome::Failed);
    compare(&mut r, s, "m", "next");
    turn(&mut r, s, "completed", &[&text], Outcome::Completed);
    let mut a = Vec::new();
    let mut b = vec![7];
    assert!(old(&mut r, s, "m", "next", &mut a).is_err());
    assert!(new(&mut r, s, "m", "next", &mut b).is_err());
    assert!(a.is_empty() && b.is_empty());
    assert_eq!(r.phase(s).unwrap(), Phase::Idle);
    // A later discarded turn must not revive an earlier encoding error.
    turn(&mut r, s, "later", &["discard"], Outcome::Failed);
    assert!(new(&mut r, s, "m", "next", &mut b).is_err());
    assert!(b.is_empty());
}
#[test]
fn adaptive_replays_only_completed_high_expansion() {
    let tmp = Temp::new();
    let mut r = Runtime::default();
    let s = r.create(&tmp.0).unwrap();
    let text = "\0".repeat(100_000);
    turn(&mut r, s, "discarded", &[&text], Outcome::Failed);
    let mut out = Vec::new();
    let mut scans = 0;
    encode_history("m", "next", &mut out, |f| {
        scans += 1;
        r.visit(s, f)
    })
    .unwrap();
    assert_eq!(scans, 1);
    turn(&mut r, s, "kept", &[&text], Outcome::Completed);
    scans = 0;
    encode_history("m", "next", &mut out, |f| {
        scans += 1;
        r.visit(s, f)
    })
    .unwrap();
    assert_eq!(scans, 2);
    let mut reference = Vec::new();
    old(&mut r, s, "m", "next", &mut reference).unwrap();
    assert_eq!(out, reference);
}

#[test]
fn limits_and_journal_error_are_distinct() {
    let tmp = Temp::new();
    let mut r = Runtime::default();
    let s = r.create(&tmp.0).unwrap();
    let mut a = Vec::new();
    let mut b = vec![7];
    let base = {
        new(&mut r, s, "m", "", &mut b).unwrap();
        b.len()
    };
    let exact = "x".repeat(MAX_PAYLOAD - base);
    compare(&mut r, s, "m", &exact);
    assert!(new(&mut r, s, "m", &format!("{exact}x"), &mut b).is_err());
    assert!(b.is_empty());
    assert_eq!(r.phase(s).unwrap(), Phase::Idle);
    assert!(new(&mut r, s, "m", &"x".repeat(MAX_PAYLOAD + 1), &mut b).is_err());
    assert_eq!(r.phase(s).unwrap(), Phase::Idle);
    assert!(new(&mut r, s, "", "next", &mut b).is_err());
    assert!(b.is_empty());
    // Complete raw history fits individually but exceeds aggregate budget.
    turn(
        &mut r,
        s,
        "u",
        &[&"a".repeat(MAX_PAYLOAD)],
        Outcome::Completed,
    );
    assert!(new(&mut r, s, "m", "next", &mut a).is_err());
    assert!(a.is_empty());
    assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
}
#[test]
fn corrupted_or_unrelated_history_never_yields_wire() {
    use std::io::{Seek, SeekFrom, Write};
    let tmp = Temp::new();
    let mut r = Runtime::default();
    let s = r.create(&tmp.0).unwrap();
    turn(&mut r, s, "first", &["answer"], Outcome::Completed);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(&tmp.0)
        .unwrap();
    file.seek(SeekFrom::Start(8 + 28)).unwrap();
    file.write_all(b"X").unwrap();
    let mut out = vec![1];
    assert!(new(&mut r, s, "m", "next", &mut out).is_err());
    assert!(out.is_empty());
    assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
    let tmp = Temp::new();
    let mut j = journal::Journal::create(&tmp.0).unwrap();
    j.append(Kind::Note, 1, "unrelated").unwrap();
    drop(j);
    let s = r.open(&tmp.0).unwrap();
    assert!(new(&mut r, s, "m", "next", &mut out).is_err());
    assert!(out.is_empty());
}
#[test]
fn maximum_history_count_and_unresolved_rejected() {
    let tmp = Temp::new();
    let mut r = Runtime::default();
    let s = r.create(&tmp.0).unwrap();
    for _ in 0..255 {
        turn(&mut r, s, "u", &["a"], Outcome::Completed);
    }
    compare(&mut r, s, "m", "next");
    turn(&mut r, s, "u", &["a"], Outcome::Completed);
    let mut out = Vec::new();
    assert!(new(&mut r, s, "m", "next", &mut out).is_err());
    assert_eq!(r.phase(s).unwrap(), Phase::Idle);
    let t = r.submit(s, 1, "extra", |_, _| Ok(())).unwrap();
    r.receive(t, 2, ProviderEvent::Delta("partial")).unwrap();
    assert!(new(&mut r, s, "m", "next", &mut out).is_err());
    assert!(out.is_empty());
}
fn fixture(path: &Path, case: &str) {
    let mut j = journal::Journal::create(path).unwrap();
    match case {
        "empty" => {}
        "history511" => {
            for _ in 0..255 {
                j.append(Kind::TurnStarted, 1, &"u".repeat(1024)).unwrap();
                j.append(Kind::TextDelta, 2, &"a".repeat(1024)).unwrap();
                j.append(Kind::TurnCompleted, 3, "").unwrap();
            }
        }
        "64k" | "900k" | "mixed" | "discard" | "escaped" => {
            let (total, chunk, terminal) = match case {
                "64k" => (65_536, "a".repeat(4096), Kind::TurnCompleted),
                "900k" => (900_000, "a".repeat(4096), Kind::TurnCompleted),
                "mixed" => (240_000, "é中🙂\n\"\\\0".repeat(256), Kind::TurnCompleted),
                "escaped" => (100_000, "\0".repeat(4096), Kind::TurnCompleted),
                _ => (180_000, "\0".repeat(4096), Kind::TurnFailed),
            };
            j.append(Kind::TurnStarted, 1, "first").unwrap();
            let mut left = total;
            while left != 0 {
                let mut n = left.min(chunk.len());
                while !chunk.is_char_boundary(n) {
                    n -= 1;
                }
                if n == 0 {
                    break;
                }
                j.append(Kind::TextDelta, 2, &chunk[..n]).unwrap();
                left -= n;
            }
            j.append(terminal, 3, "").unwrap();
        }
        _ => panic!("unknown fixture"),
    }
}
#[cfg(target_os = "macos")]
fn memory() -> (u64, u64) {
    #[repr(C)]
    struct Usage {
        uuid: [u8; 16],
        user: u64,
        system: u64,
        pkg: u64,
        irq: u64,
        pageins: u64,
        wired: u64,
        resident: u64,
        footprint: u64,
        start: u64,
        exit: u64,
    }
    #[link(name = "proc")]
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut std::ffi::c_void) -> i32;
    }
    let mut u = std::mem::MaybeUninit::<Usage>::uninit();
    assert_eq!(
        unsafe { proc_pid_rusage(std::process::id() as i32, 0, u.as_mut_ptr().cast()) },
        0
    );
    let u = unsafe { u.assume_init() };
    (u.resident, u.footprint)
}
#[cfg(not(target_os = "macos"))]
fn memory() -> (u64, u64) {
    (0, 0)
}
#[test]
#[ignore = "fresh-process physical A/B; explicit fixture path and mode"]
fn history_ab() {
    let path = PathBuf::from(std::env::var_os("OVVU_HISTORY_PATH").unwrap());
    let mode = std::env::var("OVVU_HISTORY_MODE").unwrap();
    if mode == "setup" {
        fixture(&path, &std::env::var("OVVU_HISTORY_CASE").unwrap());
        return;
    }
    let mut r = Runtime::default();
    let s = r.open(&path).unwrap();
    let mut out = Vec::new();
    let rss0 = memory();
    let live = LIVE.load(Relaxed);
    PEAK.store(live, Relaxed);
    let calls = CALLS.load(Relaxed);
    let start = Instant::now();
    if mode == "old" {
        old(&mut r, s, "fixture-model", "next", &mut out).unwrap();
    } else {
        assert_eq!(mode, "adaptive");
        new(&mut r, s, "fixture-model", "next", &mut out).unwrap();
    }
    let ns = start.elapsed().as_nanos();
    let peak = PEAK.load(Relaxed).saturating_sub(live);
    let allocs = CALLS.load(Relaxed) - calls;
    let rss1 = memory();
    println!(
        "history_ab mode={mode} ns={ns} peak_heap={peak} allocs={allocs} rss_before={} rss_after={} footprint_before={} footprint_after={} wire_bytes={}",
        rss0.0,
        rss1.0,
        rss0.1,
        rss1.1,
        out.len()
    );
    std::fs::write(std::env::var_os("OVVU_HISTORY_WIRE").unwrap(), &out).unwrap();
    r.close(s).unwrap();
}
