//! Isolated A/B using the selected compact transport and actual endpoint API.
use super::*;
use crate::{
    catalog::EntryKind,
    journal::Kind,
    runtime::{Outcome, Phase, ProviderEvent},
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

struct Counted;
static ALLOCS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicU64 = AtomicU64::new(0);
// SAFETY: layouts and pointers forwarded unchanged to System.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(l.size() as u64, Relaxed);
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            LIVE.fetch_add(l.size() as u64, Relaxed);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(l.size() as u64, Relaxed);
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            LIVE.fetch_add(l.size() as u64, Relaxed);
        }
        p
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(n as u64, Relaxed);
        let result = unsafe { System.realloc(p, l, n) };
        if !result.is_null() {
            LIVE.fetch_add(n as u64, Relaxed);
            LIVE.fetch_sub(l.size() as u64, Relaxed);
        }
        result
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as u64, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static ALLOC: Counted = Counted;
pub(crate) fn snapshot() -> (u64, u64) {
    (ALLOCS.load(Relaxed), BYTES.load(Relaxed))
}
#[cfg(feature = "chatgpt-plan")]
pub(crate) fn live_bytes() -> u64 {
    LIVE.load(Relaxed)
}
fn usage(who: i32) -> libc::rusage {
    let mut r = std::mem::MaybeUninit::uninit();
    assert_eq!(unsafe { libc::getrusage(who, r.as_mut_ptr()) }, 0);
    unsafe { r.assume_init() }
}
fn cpu(r: &libc::rusage) -> i128 {
    let t = |v: libc::timeval| i128::from(v.tv_sec) * 1_000_000 + i128::from(v.tv_usec);
    t(r.ru_utime) + t(r.ru_stime)
}

// Exactly the same persistent fixture in all three modes. Strict request id
// is echoed by shell parameter expansion; no external process per request.
const SCRIPT: &str = r#"while IFS= read -r line; do
id=${line#*'"id":'}
id=${id%%,*}
printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"hello"}]}}\n' "$id"
done"#;
const ACTION: &str = r#"mock.echo: {"text":"hello"}"#;
const RESULT: &str = r#"{"content":[{"type":"text","text":"hello"}]}"#;
const N: u64 = 20;
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn reap_until(mut reap: impl FnMut() -> io::Result<Option<ExitStatus>>) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while reap().unwrap().is_none() {
        assert!(Instant::now() < deadline, "fixture reap deadline");
        std::thread::sleep(Duration::from_micros(100));
    }
}
#[derive(Clone, Copy, Debug)]
struct Sample {
    wall: u128,
    parent: i128,
    child: i128,
    allocs: u64,
    bytes: u64,
    launches: u64,
    polls: u64,
}
fn sample(mode: usize, tag: usize) -> (Sample, Vec<u8>) {
    let path =
        Temp(std::env::temp_dir().join(format!("ovvu-reuse-ab-{}-{tag}.bin", std::process::id())));
    let mut runtime = Runtime::default();
    let s = runtime.create(&path.0).unwrap();
    let t = runtime.submit(s, 1, "reuse probe", |_, _| Ok(())).unwrap();
    let mut c = Catalog::default();
    c.add(EntryKind::Tool, "mock.echo", "echo", r#"{"type":"object"}"#)
        .unwrap();
    let mut rpc = Rpc::default();
    let mut endpoint: Option<ProcessEndpoint> = None;
    let mut launches = 0;
    let mut polls = 0;
    let before = usage(libc::RUSAGE_SELF);
    let child_before = usage(libc::RUSAGE_CHILDREN);
    let alloc = snapshot();
    let start = Instant::now();
    for i in 0..N {
        let stamp = 2 + i * 3;
        let call = runtime
            .receive(t, stamp, ProviderEvent::ToolRequest(ACTION))
            .unwrap()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut job = if let Some(idle) = endpoint.take() {
            idle.start(
                &mut runtime,
                call,
                stamp + 1,
                ACTION,
                (&c, &mut rpc),
                deadline,
            )
            .unwrap()
        } else {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", SCRIPT]);
            launches += 1;
            ProcessCall::launch(
                &mut runtime,
                call,
                stamp + 1,
                ACTION,
                (&c, &mut rpc, "mock"),
                deadline,
                &mut cmd,
            )
            .unwrap()
        };
        let mut count = 0;
        loop {
            let progress = job
                .poll(
                    &mut runtime,
                    &mut rpc,
                    (Instant::now(), stamp + 2),
                    |id, result| {
                        assert_eq!(id, call);
                        assert_eq!(result, RESULT);
                        count += 1;
                        Ok(())
                    },
                )
                .unwrap();
            polls += 1;
            if progress == Progress::Ready {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_micros(100));
        }
        assert_eq!(count, 1);
        assert_eq!(runtime.phase(s).unwrap(), Phase::Running);
        if mode == 0 {
            reap_until(|| job.reap());
        } else {
            endpoint = Some(job.into_endpoint().ok().unwrap());
        }
    }
    if let Some(mut idle) = endpoint.take() {
        reap_until(|| idle.reap());
    }
    let wall = start.elapsed().as_micros();
    let counts = snapshot();
    let parent = cpu(&usage(libc::RUSAGE_SELF)) - cpu(&before);
    let child_cpu = cpu(&usage(libc::RUSAGE_CHILDREN)) - cpu(&child_before);
    runtime
        .receive(t, 1000, ProviderEvent::Terminal(Outcome::Completed))
        .unwrap();
    let mut results = 0;
    runtime
        .visit(s, |e| {
            if e.kind == Kind::ToolResult {
                assert_eq!(e.text, RESULT);
                results += 1;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(results, N);
    (
        Sample {
            wall,
            parent,
            child: child_cpu,
            allocs: counts.0 - alloc.0,
            bytes: counts.1 - alloc.1,
            launches,
            polls,
        },
        fs::read(&path.0).unwrap(),
    )
}
#[test]
#[ignore = "explicit isolated process reuse experiment; local fixed fixture"]
fn process_endpoint_ab() {
    let mut samples = [Vec::new(), Vec::new()];
    let mut expected = None;
    for round in 0..8 {
        for j in 0..2 {
            let mode = (round + j) % 2;
            let (s, journal) = sample(mode, round * 2 + mode);
            if let Some(ref bytes) = expected {
                assert_eq!(bytes, &journal);
            } else {
                expected = Some(journal);
            }
            println!("round={round} mode={mode} {s:?}");
            if round > 0 {
                samples[mode].push(s);
            }
        }
    }
    for (mode, rows) in samples.iter().enumerate() {
        let median = |f: fn(&Sample) -> i128| {
            let mut v = rows.iter().map(f).collect::<Vec<_>>();
            v.sort_unstable();
            v[3]
        };
        println!(
            "MEDIAN mode={mode} wall_us={} parent_cpu_us={} child_cpu_us={} total_cpu_us={} allocs={} bytes={} launches={} polls={}",
            median(|s| s.wall as i128),
            median(|s| s.parent),
            median(|s| s.child),
            median(|s| s.parent + s.child),
            median(|s| s.allocs as i128),
            median(|s| s.bytes as i128),
            median(|s| s.launches as i128),
            median(|s| s.polls as i128)
        );
    }
}
