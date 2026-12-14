#![cfg(not(feature = "fixtures"))]

use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn production_excludes_fixtures_and_preserves_journal_cli() {
    let dir = Temp(std::env::temp_dir().join(format!(
        "ovvu-production-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )));
    fs::create_dir(&dir.0).unwrap();
    let journal = dir.0.join("journal");
    let exe = env!("CARGO_BIN_EXE_ovvu");
    for args in [
        vec!["mock", journal.to_str().unwrap(), "allow"],
        vec!["chat", journal.to_str().unwrap()],
        vec!["tui-mock", journal.to_str().unwrap(), "allow"],
        vec!["tui-fixture", journal.to_str().unwrap()],
        vec!["tui-keys-fixture", journal.to_str().unwrap(), "80", "24"],
        vec!["tui-keys", journal.to_str().unwrap(), "80", "24"],
        vec!["tui-edit", journal.to_str().unwrap(), "80", "24"],
        vec!["fixture-stdio"],
    ] {
        let out = Command::new(exe).args(&args).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("usage: ovvu"),
            "{args:?}: {:?}",
            out.stderr
        );
        assert!(!journal.exists(), "{args:?}");
    }
    for name in ["init", "read", "frame"] {
        let out = Command::new(exe).arg(name).arg(&journal).output().unwrap();
        assert!(out.status.success(), "{name}: {:?}", out.stderr);
    }
    assert_eq!(fs::read(journal).unwrap(), b"LOGVYR\x01\0");
}

#[cfg(unix)]
#[test]
fn launcher_without_terminal_fails_closed() {
    let out = Command::new(env!("CARGO_BIN_EXE_ovvu")).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("launcher requires a terminal"));
    assert!(out.stdout.is_empty());
}
