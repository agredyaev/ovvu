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
fn release_version_and_help() {
    let exe = env!("CARGO_BIN_EXE_ovvu");
    let out = Command::new(exe).arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("ovvu {}\n", env!("CARGO_PKG_VERSION"))
    );
    let out = Command::new(exe).arg("--help").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("usage: ovvu"));
    assert!(
        !Command::new(exe)
            .args(["--version", "extra"])
            .output()
            .unwrap()
            .status
            .success()
    );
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

#[cfg(all(unix, feature = "chatgpt-plan"))]
#[test]
fn auth_list_and_use_existing_profile_without_reading_credentials() {
    use std::{
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    };
    let dir = Temp(std::env::temp_dir().join(format!(
        "ovvu-auth-cli-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )));
    fs::create_dir(&dir.0).unwrap();
    let root = dir.0.join("ovvu-home");
    let profile = dir.0.join("existing-profile");
    fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
    let mut credential = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(profile.join("connection.json"))
        .unwrap();
    credential.write_all(b"synthetic-not-a-token").unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ovvu"))
            .env("OVVU_HOME", &root)
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["auth", "list"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("chatgpt\tSign-in required"));
    assert!(!root.exists());
    let short = run(&["auth"]);
    assert!(short.status.success());
    assert_eq!(short.stdout, out.stdout);
    let filtered = run(&["auth", "list", "chatgpt"]);
    assert!(filtered.status.success());
    let filtered = String::from_utf8(filtered.stdout).unwrap();
    assert!(filtered.contains("ovvu auth login chatgpt"));
    assert_eq!(filtered.lines().count(), 1);
    assert!(!root.exists());
    assert!(
        run(&["auth", "import", "chatgpt", profile.to_str().unwrap()])
            .status
            .success()
    );
    let out = run(&["auth", "list"]);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("chatgpt\tSigned in locally (not verified)"));
    assert!(text.contains("copilot\tUnavailable"));
    assert!(text.contains("quick\tUnavailable"));
    assert!(!text.contains("synthetic-not-a-token"));
    assert!(!text.contains(profile.to_str().unwrap()));
    assert_eq!(
        run(&["auth", "list", "chatgpt"]).stdout,
        b"chatgpt\tSigned in locally (not verified)\n"
    );
    assert_eq!(
        fs::read(profile.join("connection.json")).unwrap(),
        b"synthetic-not-a-token"
    );
    assert_eq!(
        fs::metadata(root.join("chatgpt.profile"))
            .unwrap()
            .permissions()
            .mode()
            & 0o077,
        0
    );
    let link = dir.0.join("symlink");
    std::os::unix::fs::symlink(&profile, &link).unwrap();
    assert!(
        !run(&["auth", "use", "chatgpt", link.to_str().unwrap()])
            .status
            .success()
    );
    assert!(run(&["auth", "list"]).status.success());

    assert!(run(&["auto", "allow", "chatgpt"]).status.success());
    assert_eq!(run(&["auto", "list"]).stdout, b"chatgpt enabled\n");
    let replacement = dir.0.join("replacement-profile");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&replacement)
        .unwrap();
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(replacement.join("connection.json"))
        .unwrap();
    assert!(
        run(&["auth", "use", "chatgpt", replacement.to_str().unwrap()])
            .status
            .success()
    );
    assert!(run(&["auto", "list"]).stdout.is_empty());
    assert!(run(&["auto", "allow", "chatgpt"]).status.success());
    assert!(run(&["auto", "deny", "chatgpt"]).status.success());
    assert!(run(&["auto", "list"]).stdout.is_empty());
}
