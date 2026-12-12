//! Explicit matched release executable comparison; test-only process accounting.
//! Build the named candidate binaries before running this ignored test.
#![cfg(any(target_os = "macos", target_os = "linux"))]
use ovvu::journal::{self, Journal, Kind};
use std::{
    fs::{self, DirBuilder, File},
    os::unix::{fs::DirBuilderExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    time::Instant,
};

const NAMES: [&str; 5] = [
    "probe-base",
    "probe-strip",
    "probe-fast",
    "probe-small",
    "probe-tiny",
];
struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cpu_us(t: libc::timeval) -> i128 {
    i128::from(t.tv_sec) * 1_000_000 + i128::from(t.tv_usec)
}

struct Sample {
    wall: u128,
    cpu: i128,
    rss: i64,
    wire: Vec<u8>,
    journal: Vec<u8>,
}

// The child is explicitly reaped by wait4 below to collect its rusage.
#[allow(clippy::zombie_processes)]
fn sample(exe: &Path, root: &Path, script: &str, seed: Option<&Path>, tag: &str) -> Sample {
    sample_mode(exe, root, script, seed, tag, false)
}

#[allow(clippy::zombie_processes)]
fn sample_mode(
    exe: &Path,
    root: &Path,
    script: &str,
    seed: Option<&Path>,
    tag: &str,
    keyboard: bool,
) -> Sample {
    let dir = root.join(tag);
    fs::create_dir(&dir).unwrap();
    let journal = dir.join("initial.bin");
    let history = dir.join("history.bin");
    let input = dir.join("input");
    let output = dir.join("output");
    let errors = dir.join("errors");
    let script = if let Some(seed) = seed {
        fs::copy(seed, &history).unwrap();
        if keyboard {
            // Start directly with the copied history. Typing a unique
            // temporary path would make the captured ANSI differ by round.
            script.to_owned()
        } else {
            format!("open {}\n{script}", history.display())
        }
    } else {
        script.to_owned()
    };
    fs::write(&input, script).unwrap();
    let stdin = File::open(input).unwrap();
    let stdout = File::create(&output).unwrap();
    let stderr = File::create(&errors).unwrap();
    let start = Instant::now();
    let mut command = Command::new(exe);
    command
        .arg(if keyboard { "tui-keys" } else { "tui-edit" })
        .arg(if keyboard && seed.is_some() {
            &history
        } else {
            &journal
        })
        .args(["120", "40"]);
    if keyboard && seed.is_some() {
        command.arg("--open");
    }
    let child = command
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .unwrap();
    // This test exclusively owns the child. Reap exactly once via wait4 to
    // obtain per-child CPU and peak RSS rather than cumulative child RSS.
    // Child::drop does not wait or signal; no Child::wait is called here.
    let mut status = 0;
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    let pid = child.id().try_into().unwrap();
    loop {
        // SAFETY: valid child PID and writable status/rusage storage.
        let result = unsafe { libc::wait4(pid, &mut status, 0, usage.as_mut_ptr()) };
        if result == pid {
            break;
        }
        assert_eq!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::Interrupted
        );
    }
    let wall = start.elapsed().as_micros();
    // SAFETY: successful wait4 initializes rusage.
    let usage = unsafe { usage.assume_init() };
    let status = ExitStatus::from_raw(status);
    assert!(
        status.success(),
        "{exe:?}: {status:?}: {}",
        String::from_utf8_lossy(&fs::read(errors).unwrap())
    );
    let path = if seed.is_some() { &history } else { &journal };
    let mut turns = 0;
    let events = journal::visit(path, |e| {
        turns += usize::from(e.kind == Kind::TurnCompleted);
        Ok(())
    })
    .unwrap();
    assert_eq!(turns, 20);
    assert_eq!(events, 140 + if seed.is_some() { 1000 } else { 0 });
    let cpu = cpu_us(usage.ru_utime) + cpu_us(usage.ru_stime);
    let rss = i128::from(usage.ru_maxrss);
    // macOS reports bytes, Linux reports KiB.
    let rss_bytes = i64::try_from(if cfg!(target_os = "macos") {
        rss
    } else if cfg!(target_os = "linux") {
        rss * 1024
    } else {
        panic!("unqualified ru_maxrss units")
    })
    .unwrap();
    Sample {
        wall,
        cpu,
        rss: rss_bytes,
        wire: fs::read(output).unwrap(),
        journal: fs::read(path).unwrap(),
    }
}

#[test]
#[ignore = "explicit matched release profile benchmark"]
fn release_profiles_ab() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    let exe = NAMES.map(|n| base.join(n).join("ovvu"));
    let path = std::env::temp_dir().join(format!("ovvu-profile-ab-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let root = Root(path);
    let seed = root.0.join("seed.bin");
    let mut j = Journal::create(&seed).unwrap();
    let payload = "synthetic prior history ".repeat(12);
    for i in 0..1000 {
        j.append(Kind::Note, i, &payload).unwrap();
    }
    drop(j);
    println!("seed_bytes={}", fs::metadata(&seed).unwrap().len());
    for (name, path) in NAMES.into_iter().zip(&exe) {
        println!("profile={name} bytes={}", fs::metadata(path).unwrap().len());
    }
    let script = format!(
        "{}quit\n",
        "insert benchmark prompt\nsubmit allow\n".repeat(20)
    );
    for (workload, seed) in [("short", None), ("long", Some(seed.as_path()))] {
        let mut golden = None;
        // A warmup round for each executable, then balanced rotation so each
        // profile visits every position once. Compare exact output and journal.
        for round in 0..6 {
            for offset in 0..NAMES.len() {
                let i = (offset + round) % NAMES.len();
                let tag = format!("{workload}-{round}-{i}");
                let Sample {
                    wall,
                    cpu,
                    rss,
                    wire,
                    journal,
                } = sample(&exe[i], &root.0, &script, seed, &tag);
                if let Some((a, b)) = &golden {
                    assert_eq!(&wire, a, "ANSI mismatch: {}", NAMES[i]);
                    assert_eq!(&journal, b, "journal mismatch: {}", NAMES[i]);
                } else {
                    golden = Some((wire, journal));
                }
                println!(
                    "workload={workload} round={round} profile={} wall_us={wall} cpu_us={cpu} rss_bytes={rss}",
                    NAMES[i]
                );
            }
        }
    }
}

#[test]
#[ignore = "explicit GEN62 matched crypto-backend executable comparison"]
fn crypto_backend_ab() {
    compare_release(["gen62-a", "gen62-b"], true, false);
}

#[test]
#[ignore = "explicit GEN63 matched feature release profile comparison"]
fn feature_release_profiles_ab() {
    compare_release(
        ["gen62-b", "gen63-s-fat", "gen63-z-thin", "gen63-z-fat"],
        true,
        false,
    );
}

#[test]
#[ignore = "explicit GEN63 final thin/fat LTO comparison"]
fn final_lto_ab() {
    compare_release(["gen63-default-thin", "gen63-default-fat"], false, true);
    compare_release(["gen63-final-thin", "gen63-final-fat"], true, true);
}

fn compare_release<const N: usize>(names: [&str; N], feature: bool, long: bool) {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    // Historical GEN62/63 candidates predate the product rename; preserve
    // their original binaries and exact output comparisons.
    let exe = names.map(|n| base.join(n).join("release/logvyr"));
    let path = std::env::temp_dir().join(format!("ovvu-crypto-ab-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let root = Root(path);
    for (name, path) in names.into_iter().zip(&exe) {
        // Guard against Cargo replacing a feature binary with the default build.
        // An empty private profile stops before any network access.
        let empty = root.0.join(name);
        DirBuilder::new().mode(0o700).create(&empty).unwrap();
        let probe = Command::new(path)
            .arg("chatgpt-models")
            .arg(&empty)
            .output()
            .unwrap();
        assert!(!probe.status.success());
        assert_eq!(
            String::from_utf8_lossy(&probe.stderr).contains("sign in with ChatGPT first"),
            feature,
            "wrong feature status: {name}"
        );
        println!("backend={name} bytes={}", fs::metadata(path).unwrap().len());
    }
    let script = format!(
        "{}quit\n",
        "insert benchmark prompt\nsubmit allow\n".repeat(20)
    );
    let seed = root.0.join("seed.bin");
    if long {
        let mut j = Journal::create(&seed).unwrap();
        let payload = "synthetic prior history ".repeat(12);
        for i in 0..1000 {
            j.append(Kind::Note, i, &payload).unwrap();
        }
    }
    for (workload, seed) in [("short", None), ("long", Some(seed.as_path()))] {
        if workload == "long" && !long {
            break;
        }
        let mut golden = None;
        for round in 0..=if N == 2 { 5 } else { N } {
            for offset in 0..names.len() {
                let i = (offset + round) % names.len();
                let Sample {
                    wall,
                    cpu,
                    rss,
                    wire,
                    journal,
                } = sample(
                    &exe[i],
                    &root.0,
                    &script,
                    seed,
                    &format!("{workload}-{round}-{i}"),
                );
                if let Some((a, b)) = &golden {
                    assert_eq!(&wire, a, "ANSI mismatch: {}", names[i]);
                    assert_eq!(&journal, b, "journal mismatch: {}", names[i]);
                } else {
                    golden = Some((wire, journal));
                }
                println!(
                    "workload={workload} round={round} backend={} wall_us={wall} cpu_us={cpu} rss_bytes={rss}",
                    names[i]
                );
            }
        }
    }
}

#[test]
#[ignore = "explicit matched GEN65 quiet UI executable comparison"]
fn quiet_ui_ab() {
    compare_quiet(["gen65-a", "gen65-b"]);
}

#[test]
#[ignore = "explicit matched GEN66 whitespace comparison"]
fn quiet_spacing_ab() {
    compare_quiet(["gen65-b", "gen66-b"]);
}

#[test]
#[ignore = "explicit matched GEN67 outer gutter comparison"]
fn quiet_gutter_ab() {
    compare_quiet(["gen66-b", "gen67-b"]);
}

fn compare_quiet(names: [&str; 2]) {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    let exe = names.map(|n| base.join(n).join("release/ovvu"));
    let path = std::env::temp_dir().join(format!("ovvu-quiet-ab-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let root = Root(path);
    let seed = root.0.join("seed.bin");
    {
        let mut j = Journal::create(&seed).unwrap();
        let payload = "synthetic prior history ".repeat(12);
        for i in 0..1000 {
            j.append(Kind::Note, i, &payload).unwrap();
        }
    }
    for (name, path) in names.into_iter().zip(&exe) {
        println!(
            "candidate={name} bytes={}",
            fs::metadata(path).unwrap().len()
        );
    }
    let script = format!("{}\x11", "benchmark prompt\ry".repeat(20));
    for (workload, seed) in [("short", None), ("long", Some(seed.as_path()))] {
        let mut journal_golden = None;
        let mut wire_golden = [None, None];
        for round in 0..6 {
            for offset in 0..2 {
                let i = (round + offset) % 2;
                let Sample {
                    wall,
                    cpu,
                    rss,
                    wire,
                    journal,
                } = sample_mode(
                    &exe[i],
                    &root.0,
                    &script,
                    seed,
                    &format!("{workload}-{round}-{i}"),
                    true,
                );
                if let Some(golden) = &journal_golden {
                    assert_eq!(&journal, golden, "journal mismatch: {}", names[i]);
                } else {
                    journal_golden = Some(journal);
                }
                let ansi = wire.len();
                if let Some(golden) = &wire_golden[i] {
                    assert!(&wire == golden, "nondeterministic ANSI: {}", names[i]);
                } else {
                    wire_golden[i] = Some(wire);
                }
                println!(
                    "workload={workload} round={round} candidate={} wall_us={wall} cpu_us={cpu} rss_bytes={rss} ansi_bytes={ansi}",
                    names[i]
                );
            }
        }
        assert_ne!(
            wire_golden[0], wire_golden[1],
            "candidate must change presentation"
        );
    }
}
