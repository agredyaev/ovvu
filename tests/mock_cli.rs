#![cfg(feature = "fixtures")]

use ovvu::journal::{self, Kind};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!("ovvu-cli-{}-{n}.bin", std::process::id())))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn executable_drives_each_mock_decision() {
    use Kind::*;
    let cases: [(&str, &[Kind]); 3] = [
        (
            "allow",
            &[
                TurnStarted,
                TextDelta,
                ToolRequested,
                ToolApproved,
                ToolResult,
                TextDelta,
                TurnCompleted,
            ],
        ),
        (
            "deny",
            &[
                TurnStarted,
                TextDelta,
                ToolRequested,
                ToolDenied,
                TextDelta,
                TurnCompleted,
            ],
        ),
        (
            "cancel",
            &[
                TurnStarted,
                TextDelta,
                ToolRequested,
                CancelRequested,
                TurnCancelled,
            ],
        ),
    ];
    for (decision, expected) in cases {
        let p = Temp::new();
        let out = Command::new(env!("CARGO_BIN_EXE_ovvu"))
            .arg("mock")
            .arg(&p.0)
            .arg(decision)
            .output()
            .unwrap();
        assert!(out.status.success(), "{decision}: {:?}", out);
        let mut actual = Vec::new();
        journal::visit(&p.0, |event| {
            actual.push(event.kind);
            Ok(())
        })
        .unwrap();
        assert_eq!(actual, expected);
        let mut runtime = ovvu::runtime::Runtime::default();
        let session = runtime.open(&p.0).unwrap();
        assert_eq!(runtime.phase(session).unwrap(), ovvu::runtime::Phase::Idle);
    }
}

#[test]
fn executable_rejects_bad_decision_and_existing_journal() {
    let p = Temp::new();
    let run = |decision| {
        Command::new(env!("CARGO_BIN_EXE_ovvu"))
            .arg("mock")
            .arg(&p.0)
            .arg(decision)
            .output()
            .unwrap()
    };
    assert!(!run("unknown").status.success());
    assert!(!p.0.exists());
    assert!(run("allow").status.success());
    let original = fs::read(&p.0).unwrap();
    assert!(!run("deny").status.success());
    assert_eq!(fs::read(&p.0).unwrap(), original);
}

fn run_chat(path: &std::path::Path, input: &[u8]) -> std::process::Output {
    run_chat_with_args(path, input, &[])
}

fn run_chat_with_args(path: &std::path::Path, input: &[u8], args: &[&str]) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("chat")
        .arg(path)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn interactive_chat_reuses_session_for_allow_deny_cancel() {
    use Kind::*;
    let p = Temp::new();
    let out = run_chat(&p.0, b"one\ny\ntwo\nn\nthree\nc\n:quit\n");
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        stdout
            .matches(r#"Permission required: "mock.echo: {\"text\":\"hello\"}""#)
            .count(),
        3
    );
    assert_eq!(stdout.matches("Mock outcome: Completed").count(), 2);
    assert_eq!(stdout.matches("Mock outcome: Cancelled").count(), 1);
    let mut kinds = Vec::new();
    let mut prompts = Vec::new();
    journal::visit(&p.0, |event| {
        kinds.push(event.kind);
        if event.kind == TurnStarted {
            prompts.push(event.text.to_owned());
        }
        if event.kind == ToolResult {
            let result: serde_json::Value = serde_json::from_str(event.text).unwrap();
            assert_eq!(result["content"][0]["text"], "hello");
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(prompts, ["one", "two", "three"]);
    assert_eq!(
        kinds,
        [
            TurnStarted,
            TextDelta,
            ToolRequested,
            ToolApproved,
            ToolResult,
            TextDelta,
            TurnCompleted,
            TurnStarted,
            TextDelta,
            ToolRequested,
            ToolDenied,
            TextDelta,
            TurnCompleted,
            TurnStarted,
            TextDelta,
            ToolRequested,
            CancelRequested,
            TurnCancelled,
        ]
    );
}

#[test]
fn interactive_chat_input_failure_never_approves() {
    use Kind::*;
    let mut oversized = b"prompt\n".to_vec();
    oversized.extend(std::iter::repeat_n(b'y', 4097));
    oversized.push(b'\n');
    for (input, success) in [
        (b"prompt\n".as_slice(), true),
        (b"prompt\nYES\n:quit\n".as_slice(), true),
        (b"prompt\ny".as_slice(), false),
        (b"prompt\n\xff\n".as_slice(), false),
        (oversized.as_slice(), false),
    ] {
        let p = Temp::new();
        let out = run_chat(&p.0, input);
        assert_eq!(out.status.success(), success, "{out:?}");
        let mut kinds = Vec::new();
        journal::visit(&p.0, |event| {
            kinds.push(event.kind);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            kinds,
            [
                TurnStarted,
                TextDelta,
                ToolRequested,
                CancelRequested,
                TurnCancelled
            ]
        );
    }
}

#[test]
fn selected_role_is_snapshotted_once_and_does_not_authorize_tools() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("skills");
    let root_str = root.to_str().unwrap();
    let mut catalog = ovvu::catalog::Catalog::default();
    let mut scratch = String::new();
    assert_eq!(catalog.discover_skills(&root, &mut scratch).unwrap(), 3);
    for role in ["orchestrator", "implementer", "validator"] {
        catalog.load_skill(&root, role, &mut scratch).unwrap();
        assert!(!scratch.is_empty());
    }
    let p = Temp::new();
    let out = run_chat_with_args(
        &p.0,
        b"review this\nn\nsecond request\nc\n:quit\n",
        &["--skill", root_str, "validator"],
    );
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("Selected skill: \"validator\""));
    assert_eq!(stdout.matches("Permission required:").count(), 2);
    let mut count = 0;
    journal::visit(&p.0, |event| {
        assert!(!matches!(event.kind, Kind::ToolApproved | Kind::ToolResult));
        if event.kind == Kind::TurnStarted {
            count += 1;
            if count == 1 {
                let v: serde_json::Value = serde_json::from_str(event.text).unwrap();
                assert_eq!(v["skill"], "validator");
                assert_eq!(v["instructions"], scratch);
                assert_eq!(v["prompt"], "review this");
            } else {
                assert_eq!(event.text, "second request");
            }
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(count, 2);
}

#[test]
fn invalid_skill_selection_is_rejected_before_journal_creation() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("skills");
    let root_str = root.to_str().unwrap();
    for args in [
        vec!["--skill", root_str, "unknown"],
        vec!["--skill", root_str, "../validator"],
        vec!["--skill", root_str],
        vec!["--skill", root_str, "validator", "extra"],
    ] {
        let p = Temp::new();
        let out = run_chat_with_args(&p.0, b":quit\n", &args);
        assert!(!out.status.success(), "{out:?}");
        assert!(!p.0.exists());
    }
}

#[test]
fn diagnostic_view_is_read_only_and_bounded() {
    let p = Temp::new();
    let out = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("mock")
        .arg(&p.0)
        .arg("deny")
        .output()
        .unwrap();
    assert!(out.status.success());
    let before = fs::read(&p.0).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("view")
        .arg(&p.0)
        .args(["40", "3"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "- Denied\nAgent: finished\n+ Completed\n"
    );
    assert_eq!(fs::read(&p.0).unwrap(), before);
}

#[test]
fn matrix_preview_reads_journal_without_mutation() {
    let p = Temp::new();
    let out = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .args(["mock"])
        .arg(&p.0)
        .arg("deny")
        .output()
        .unwrap();
    assert!(out.status.success());
    let before = fs::read(&p.0).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("frame")
        .arg(&p.0)
        .args(["40", "5"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let rendered = String::from_utf8(out.stdout).unwrap();
    assert!(rendered.starts_with("\x1b[0m\x1b[2J"));
    assert!(rendered.contains("OVVU"));
    assert!(rendered.contains("OFFLINE PREVIEW"));
    assert!(rendered.contains("- Denied"));
    assert!(rendered.contains("Agent: finished"));
    assert!(rendered.contains("+ Completed"));
    assert!(rendered.contains("Read-only journal preview"));
    assert!(!rendered.contains("synthetic prompt"));
    assert_eq!(fs::read(&p.0).unwrap(), before);
}

// Independent restricted ANSI consumer for the fixture's cursor, clear and
// SGR operations. Compare the resulting cells, not merely output substrings.
fn screen_cells(wire: &[u8], width: usize, rows: usize) -> Vec<u8> {
    let mut cells = vec![b' '; width * rows];
    let (mut row, mut col) = (0, 0);
    let mut i = 0;
    while i < wire.len() {
        if wire[i] == 0x1b {
            assert_eq!(wire[i + 1], b'[');
            let start = i + 2;
            let mut end = start;
            while !wire[end].is_ascii_alphabetic() {
                end += 1;
            }
            let arg = std::str::from_utf8(&wire[start..end]).unwrap();
            match wire[end] {
                b'H' => {
                    let (r, c) = arg.split_once(';').unwrap();
                    row = r.parse::<usize>().unwrap() - 1;
                    col = c.parse::<usize>().unwrap() - 1;
                    assert!(row < rows && col < width);
                }
                b'J' => {
                    assert_eq!(arg, "2");
                    cells.fill(b' ');
                }
                b'm' => {}
                _ => panic!("unexpected ANSI opcode"),
            }
            i = end + 1;
        } else {
            assert!(row < rows && col < width);
            // Fixed width-one trusted UI chevron. Preserve the existing
            // ASCII cell fixture's logical prompt marker for geometry checks.
            if wire[i..].starts_with("❯".as_bytes()) {
                cells[row * width + col] = b'>';
                i += "❯".len();
            } else {
                assert!((b' '..=b'~').contains(&wire[i]));
                cells[row * width + col] = wire[i];
                i += 1;
            }
            col += 1;
        }
    }
    cells
}

#[test]
fn streamed_mock_matches_replayed_frame_and_journal() {
    for decision in ["allow", "deny", "cancel"] {
        let p = Temp::new();
        let plain = Temp::new();
        let run = |cmd, path: &std::path::Path| {
            Command::new(env!("CARGO_BIN_EXE_ovvu"))
                .arg(cmd)
                .arg(path)
                .arg(decision)
                .output()
                .unwrap()
        };
        let out = run("tui-mock", &p.0);
        assert!(out.status.success(), "{out:?}");
        assert!(run("mock", &plain.0).status.success());
        assert_eq!(fs::read(&p.0).unwrap(), fs::read(&plain.0).unwrap());
        assert_eq!(
            out.stdout.windows(4).filter(|w| *w == b"\x1b[2J").count(),
            1
        );
        let replay = Command::new(env!("CARGO_BIN_EXE_ovvu"))
            .arg("frame")
            .arg(&p.0)
            .args(["80", "24"])
            .output()
            .unwrap();
        assert!(replay.status.success(), "{replay:?}");
        let streamed = screen_cells(&out.stdout, 80, 24);
        let replayed = screen_cells(&replay.stdout, 80, 24);
        // Only the footer describes different modes.
        assert_eq!(&streamed[..80 * 23], &replayed[..80 * 23]);
        assert!(
            std::str::from_utf8(&streamed[80..80 * 23])
                .unwrap()
                .contains(if decision == "cancel" {
                    "- Cancelled"
                } else {
                    "+ Completed"
                })
        );
    }
}

fn run_editor(path: &std::path::Path, script: &[u8]) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("tui-edit")
        .arg(path)
        .args(["40", "12"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(script).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn editor_resize_preserves_exact_draft_and_never_replays_effects() {
    let p = Temp::new();
    let script = b"insert hello!\nleft\nbackspace\ninsert o\nend\nnewline\npaste \"second\\nthird\"\nresize 30 6\nsubmit allow\nresize 80 24\ninsert next\nsubmit deny\ninsert private draft\nquit\n";
    let out = run_editor(&p.0, script);
    assert!(out.status.success(), "{out:?}");
    let mut prompts = Vec::new();
    let mut approvals = 0;
    let mut results = 0;
    let mut denied = 0;
    journal::visit(&p.0, |event| {
        match event.kind {
            Kind::TurnStarted => prompts.push(event.text.to_owned()),
            Kind::ToolApproved => approvals += 1,
            Kind::ToolResult => results += 1,
            Kind::ToolDenied => denied += 1,
            _ => {}
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(prompts, ["hello!\nsecond\nthird", "next"]);
    assert_eq!((approvals, results, denied), (1, 1, 1));
    let clear = b"\x1b[2J";
    let last = out
        .stdout
        .windows(clear.len())
        .rposition(|w| w == clear)
        .unwrap();
    let cells = screen_cells(&out.stdout[last..], 80, 24);
    let view = std::str::from_utf8(&cells).unwrap();
    assert!(view.contains("+ Completed"));
    assert!(view.contains("private draft"));
    assert!(view.contains("Scripted editor"));
    assert!(
        !fs::read(&p.0)
            .unwrap()
            .windows(13)
            .any(|s| s == b"private draft")
    );
}

#[test]
fn editor_rejects_bad_input_without_submitting() {
    for script in [
        b"insert okay\npaste \"\\u001b[2J\"\nsubmit allow\n".as_slice(),
        b"insert okay\nsubmit unknown\n",
        b"insert okay\nresize 80 3\n",
        b"submit allow\n",
    ] {
        let p = Temp::new();
        let out = run_editor(&p.0, script);
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(
            journal::visit(&p.0, |_| panic!("unexpected journal event")).unwrap(),
            0
        );
    }
}

#[test]
fn formatted_frame_preserves_source_journal_and_escapes_control_bytes() {
    let p = Temp::new();
    let mut journal = journal::Journal::create(&p.0).unwrap();
    journal.append(Kind::User, 1, "first\nsecond").unwrap();
    journal
        .append(
            Kind::Assistant,
            2,
            "# Result\n\x60\x60\x60rust\nlet x = 1;\n\x60\x60\x60\nsafe \x1b[2J",
        )
        .unwrap();
    drop(journal);
    let before = fs::read(&p.0).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("frame")
        .arg(&p.0)
        .args(["40", "12"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let cells = screen_cells(&out.stdout, 40, 12);
    let rows: Vec<_> = cells
        .as_chunks::<40>()
        .0
        .iter()
        .map(|r| std::str::from_utf8(r).unwrap().trim_end())
        .collect();
    assert_eq!(
        &rows[1..8],
        [
            "You: first",
            "second",
            "Agent: # Result",
            "\x60\x60\x60rust",
            "let x = 1;",
            "\x60\x60\x60",
            "safe \\u{1b}[2J"
        ]
    );
    assert_eq!(
        out.stdout.windows(4).filter(|w| *w == b"\x1b[2J").count(),
        1
    );
    assert_eq!(fs::read(&p.0).unwrap(), before);
}

#[test]
fn editor_switches_sessions_without_mixing_drafts_or_replaying_effects() {
    let a = Temp::new();
    let b = Temp::new();
    let existing = Temp::new();
    let mut journal = journal::Journal::create(&existing.0).unwrap();
    journal.append(Kind::User, 1, "existing history").unwrap();
    drop(journal);
    let before = fs::read(&existing.0).unwrap();
    let script = format!(
        "insert alpha\nnew {}\nsubmit allow\nnew {}\ninsert beta\nselect 1\nsubmit deny\nopen {}\nnext-session\nprev-session\nselect 1\nresize 80 24\nquit\n",
        b.0.display(),
        b.0.display(),
        existing.0.display()
    );
    let out = run_editor(&a.0, script.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let mut a_prompts = Vec::new();
    let mut b_prompts = Vec::new();
    let mut a_results = 0;
    let mut b_denials = 0;
    journal::visit(&a.0, |event| {
        if event.kind == Kind::TurnStarted {
            a_prompts.push(event.text.to_owned());
        }
        if event.kind == Kind::ToolResult {
            a_results += 1;
        }
        Ok(())
    })
    .unwrap();
    journal::visit(&b.0, |event| {
        if event.kind == Kind::TurnStarted {
            b_prompts.push(event.text.to_owned());
        }
        if event.kind == Kind::ToolDenied {
            b_denials += 1;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(a_prompts, ["alpha"]);
    assert_eq!(b_prompts, ["beta"]);
    assert_eq!((a_results, b_denials), (1, 1));
    assert_eq!(fs::read(&existing.0).unwrap(), before);
    let last = out
        .stdout
        .windows(4)
        .rposition(|w| w == b"\x1b[2J")
        .unwrap();
    let cells = screen_cells(&out.stdout[last..], 80, 24);
    let view = std::str::from_utf8(&cells).unwrap();
    assert!(view.contains("OVVU S1/3"));
    assert!(view.contains("You: alpha"));
    assert!(!view.contains("beta"));
    assert!(!view.contains("existing history"));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Clear or submit draft before switching")
    );
}

#[test]
fn editor_can_view_unresolved_session_but_cannot_submit() {
    let a = Temp::new();
    let b = Temp::new();
    let mut j = journal::Journal::create(&b.0).unwrap();
    j.append(Kind::TurnStarted, 1, "unfinished").unwrap();
    drop(j);
    let before = fs::read(&b.0).unwrap();
    let script = format!("open {}\ninsert new prompt\nsubmit allow\n", b.0.display());
    let out = run_editor(&a.0, script.as_bytes());
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("Unresolved"));
    assert_eq!(fs::read(&b.0).unwrap(), before);
    assert_eq!(
        journal::visit(&a.0, |_| panic!("unexpected event")).unwrap(),
        0
    );
}

#[test]
fn editor_mock_models_share_core_and_preserve_attribution() {
    let a = Temp::new();
    let script = b"model copilot\ninsert plan\nsubmit allow\nmodel claude/mock\ninsert review\nsubmit deny\nmodel codex\ninsert implement\nsubmit cancel\nmodel quick\ninsert analyze\nsubmit allow\nmodel invalid/live\nresize 100 30\nquit\n";
    let out = run_editor(&a.0, script);
    assert!(out.status.success(), "{out:?}");
    let mut prompts = Vec::new();
    let mut providers = Vec::new();
    let mut results = 0;
    let mut cancelled = 0;
    journal::visit(&a.0, |event| {
        if event.kind == Kind::TurnStarted {
            prompts.push(event.text.to_owned());
        }
        if event.kind == Kind::TextDelta && event.text.contains(" / mock\n") {
            providers.push(event.text.lines().next().unwrap().to_owned());
        }
        if event.kind == Kind::ToolResult {
            results += 1;
        }
        if event.kind == Kind::TurnCancelled {
            cancelled += 1;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(prompts, ["plan", "review", "implement", "analyze"]);
    assert_eq!(
        providers,
        [
            "Copilot / mock",
            "Claude / mock",
            "Codex / mock",
            "Amazon Quick / mock"
        ]
    );
    assert_eq!((results, cancelled), (2, 1));
    let last = out
        .stdout
        .windows(4)
        .rposition(|w| w == b"\x1b[2J")
        .unwrap();
    let cells = screen_cells(&out.stdout[last..], 100, 30);
    let view = std::str::from_utf8(&cells).unwrap();
    assert!(view.contains("Amazon Quick / mock"));
    assert!(!view.contains("> Amazon Quick"));
    assert!(!view.contains("MODELS"));
    assert!(!view.contains("SESSIONS"));
    assert!(view.contains("+ Completed"));
}

#[test]
fn linear_mock_preview_uses_full_width_across_scroll_and_model_change() {
    let a = Temp::new();
    let b = Temp::new();
    let script = format!(
        "resize 100 24\nmodel copilot\ninsert Plan the workflow\nsubmit deny\nnew {}\nmodel claude\ninsert Review runtime memory layout\nsubmit allow\ninsert Continue with the next check\nquit\n",
        b.0.display()
    );
    let out = run_editor(&a.0, script.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let last = out
        .stdout
        .windows(4)
        .rposition(|w| w == b"\x1b[2J")
        .unwrap();
    let cells = screen_cells(&out.stdout[last..], 100, 24);
    let rows: Vec<_> = cells
        .as_chunks::<100>()
        .0
        .iter()
        .map(|r| std::str::from_utf8(r).unwrap().trim_end())
        .collect();
    assert!(rows[0].contains("OVVU S2/2"));
    assert!(rows[23].contains("Claude / mock"));
    assert!(!rows.join("\n").contains("MODELS"));
    assert!(rows[0].contains("^S Sessions"));
    assert!(!rows[1..20].join("\n").contains("SESSIONS"));
    assert!(!rows[1..20].join("\n").contains("> 2 ovvu-cli-"));
    assert!(rows.join("\n").contains("Continue with the next check"));
    assert!(!rows.join("\n").contains("Plan the workflow"));
    println!("ACTUAL FRAME (ANSI replay, 100x24):\n{}", rows.join("\n"));

    let c = Temp::new();
    let d = Temp::new();
    let script = format!(
        "resize 89 14\nnew {}\nmodel codex\ninsert long\nsubmit allow\ninsert second\nsubmit allow\ninsert third\nsubmit allow\nquit\n",
        d.0.display()
    );
    let out = run_editor(&c.0, script.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let last = out
        .stdout
        .windows(4)
        .rposition(|w| w == b"\x1b[2J")
        .unwrap();
    let cells = screen_cells(&out.stdout[last..], 89, 14);
    let rows: Vec<_> = cells
        .as_chunks::<89>()
        .0
        .iter()
        .map(|r| std::str::from_utf8(r).unwrap())
        .collect();
    assert!(rows[13].contains("Codex / mock"));
    assert!(!rows[1..10].join("\n").contains("SESSIONS"));
    assert!(rows[1..10].join("\n").contains("+ Completed"));
}

fn run_keys(path: &std::path::Path, input: &[u8]) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("tui-keys")
        .arg(path)
        .args(["100", "24"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn keyboard_palette_and_explicit_permission_use_shared_runtime() {
    let p = Temp::new();
    // Ctrl+P, down from Claude to Codex, Enter. Type, move cursor, submit.
    // Bracketed paste and Enter at the permission surface must not approve.
    // Deny explicitly, then submit another draft and allow.
    let out = run_keys(
        &p.0,
        b"\x10\x1b[B\rhelo\x1b[D l\x1b[D\x7f\r\x1b[200~y\rn\x1b[201~\rnsecond\ry\x10\x07draft\x11",
    );
    assert!(out.status.success(), "{out:?}");
    let mut prompts = Vec::new();
    let mut approvals = 0;
    let mut denials = 0;
    let mut results = 0;
    journal::visit(&p.0, |event| {
        match event.kind {
            Kind::TurnStarted => prompts.push(event.text.to_owned()),
            Kind::ToolApproved => approvals += 1,
            Kind::ToolDenied => denials += 1,
            Kind::ToolResult => results += 1,
            Kind::TextDelta if event.text.contains(" / mock\n") => {
                assert!(event.text.starts_with("Codex / mock"))
            }
            _ => {}
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(prompts, ["hello", "second"]);
    assert_eq!((approvals, denials, results), (1, 1, 1));
    let frame = screen_cells(&out.stdout, 100, 24);
    let rows: Vec<_> = frame
        .as_chunks::<100>()
        .0
        .iter()
        .map(|r| std::str::from_utf8(r).unwrap().trim_end())
        .collect();
    assert!(rows[23].contains("Codex / mock"));
    assert!(rows[20].contains("> draft"));
    assert!(rows[23].contains("Ctrl+P Commands"));
    println!("KEYBOARD FRAME 100x24:\n{}", rows.join("\n"));
}

#[test]
fn keyboard_eof_and_cancel_never_approve_tool() {
    for input in [
        b"first\r\x1b[200~y\x1b[201~".as_slice(),
        b"first\r\x03",
        b"first\r\x11",
    ] {
        let p = Temp::new();
        let out = run_keys(&p.0, input);
        assert!(out.status.success(), "{out:?}");
        let mut kinds = Vec::new();
        journal::visit(&p.0, |event| {
            kinds.push(event.kind);
            Ok(())
        })
        .unwrap();
        assert!(kinds.contains(&Kind::TurnCancelled));
        assert!(!kinds.contains(&Kind::ToolApproved));
        assert!(!kinds.contains(&Kind::ToolResult));
    }
}

#[test]
fn keyboard_new_open_and_tab_navigation_preserve_draft() {
    let a = Temp::new();
    let b = Temp::new();
    let c = Temp::new();
    journal::Journal::create(&c.0).unwrap();
    let script = format!(
        "draft\t\rn\x0e{}\rsecond\rn\x0f{}\r\t\x1b[Z\x11",
        b.0.display(),
        c.0.display()
    );
    let out = run_keys(&a.0, script.as_bytes());
    assert!(out.status.success(), "{out:?}");
    for (p, expected) in [(&a.0, "draft"), (&b.0, "second")] {
        let mut prompts = Vec::new();
        journal::visit(p, |event| {
            if event.kind == Kind::TurnStarted {
                prompts.push(event.text.to_owned());
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(prompts, [expected]);
    }
    assert_eq!(
        journal::visit(&c.0, |_| panic!("unexpected event")).unwrap(),
        0
    );
    let view = screen_cells(&out.stdout, 100, 24);
    assert!(std::str::from_utf8(&view).unwrap().contains("S3/3"));
}

#[test]
fn terminal_mode_refuses_pipes_before_creating_journal() {
    let p = Temp::new();
    let out = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("tui")
        .arg(&p.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!p.0.exists());
}

#[cfg(unix)]
#[test]
#[ignore = "physical PTY qualification; run explicitly in a PTY-enabled environment"]
fn native_terminal_pty_restores_modes_and_displays_frame() {
    use std::{
        io::Read,
        os::fd::{AsRawFd, FromRawFd},
        time::{Duration, Instant},
    };
    let p = Temp::new();
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: valid output pointers and initialized winsize; successful
    // descriptors immediately acquire File ownership.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut size,
            )
        },
        0,
        "{}",
        std::io::Error::last_os_error()
    );
    let mut master = unsafe { fs::File::from_raw_fd(master) };
    let slave = unsafe { fs::File::from_raw_fd(slave) };
    let attributes = |file: &fs::File| {
        let mut t = std::mem::MaybeUninit::<libc::termios>::uninit();
        assert_eq!(
            unsafe { libc::tcgetattr(file.as_raw_fd(), t.as_mut_ptr()) },
            0
        );
        unsafe { t.assume_init() }
    };
    let before = attributes(&slave);
    let mut child = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("tui")
        .arg(&p.0)
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Poll with a finite deadline, waiting for the real entry handshake
    // before sending input (TCSAFLUSH discards earlier bytes).
    let mut wire = Vec::new();
    let mut sent = false;
    let deadline = Instant::now() + Duration::from_secs(8);
    let status = loop {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("PTY timeout");
        }
        let mut fd = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut fd, 1, 50) } > 0 && fd.revents & libc::POLLIN != 0 {
            let mut chunk = [0; 4096];
            let n = master.read(&mut chunk).unwrap();
            wire.extend_from_slice(&chunk[..n]);
        }
        if !sent && wire.windows(8).any(|x| x == b"\x1b[?2004h") {
            master.write_all(b"native prompt\rn\x11").unwrap();
            sent = true;
        }
        if let Some(status) = child.try_wait().unwrap()
            && (wire.windows(8).any(|x| x == b"\x1b[?1049l") || !status.success())
        {
            break status;
        }
    };
    assert!(status.success(), "{status:?}");
    assert!(sent);
    let after = attributes(&slave);
    assert_eq!(
        (
            before.c_iflag,
            before.c_oflag,
            before.c_cflag,
            before.c_lflag,
            before.c_cc
        ),
        (
            after.c_iflag,
            after.c_oflag,
            after.c_cflag,
            after.c_lflag,
            after.c_cc
        )
    );
    assert!(wire.windows(8).any(|x| x == b"\x1b[?1049h"));
    assert!(wire.windows(8).any(|x| x == b"\x1b[?1049l"));
    assert!(wire.windows(8).any(|x| x == b"\x1b[?2004l"));
    drop(slave);
    let mut kinds = Vec::new();
    journal::visit(&p.0, |event| {
        kinds.push(event.kind);
        Ok(())
    })
    .unwrap();
    assert!(kinds.contains(&Kind::ToolDenied));
    assert!(kinds.contains(&Kind::TurnCompleted));
}

#[test]
fn keyboard_palette_search_selects_without_changing_draft() {
    let p = Temp::new();
    let out = run_keys(&p.0, b"keep draft\x10QUICK\r\x10zzzz\r\x07\rn\x11");
    assert!(out.status.success(), "{out:?}");
    let mut prompt = String::new();
    let mut attributed = false;
    journal::visit(&p.0, |event| {
        if event.kind == Kind::TurnStarted {
            prompt.push_str(event.text);
        }
        if event.kind == Kind::TextDelta && event.text.starts_with("Amazon Quick / mock") {
            attributed = true;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(prompt, "keep draft");
    assert!(attributed);
    assert!(String::from_utf8_lossy(&out.stdout).contains("No matching commands"));
    let frame = screen_cells(&out.stdout, 100, 24);
    let view = std::str::from_utf8(&frame).unwrap();
    assert!(view.contains("Amazon Quick / mock"));
}

#[test]
fn malformed_terminal_sequence_never_approves() {
    for suffix in [
        b"\x1b]title;y\r".as_slice(),
        b"\x1b[M y ",
        b"\x1b[",
        b"\x1b[200~y",
        b"\x9by",
    ] {
        let p = Temp::new();
        let mut script = b"check\r".to_vec();
        script.extend_from_slice(suffix);
        let out = run_keys(&p.0, &script);
        assert!(!out.status.success(), "{suffix:?}: {out:?}");
        let mut cancelled = false;
        journal::visit(&p.0, |event| {
            assert!(!matches!(event.kind, Kind::ToolApproved | Kind::ToolResult));
            cancelled |= event.kind == Kind::TurnCancelled;
            Ok(())
        })
        .unwrap();
        assert!(cancelled);
    }
}

#[test]
fn multi_step_agent_requests_separate_approval_and_consumes_results() {
    let p = Temp::new();
    let out = run_keys(&p.0, b"inspect runtime\x10multi-step\ryyy\x11");
    assert!(out.status.success(), "{out:?}");
    let mut trace = Vec::new();
    let mut actions = Vec::new();
    let mut results = Vec::new();
    journal::visit(&p.0, |event| {
        trace.push(event.kind);
        match event.kind {
            Kind::TurnStarted => assert_eq!(event.text, "inspect runtime"),
            Kind::ToolRequested => actions.push(event.text.to_owned()),
            Kind::ToolResult => results.push(event.text.to_owned()),
            _ => {}
        }
        Ok(())
    })
    .unwrap();
    use Kind::*;
    assert_eq!(
        trace,
        [
            TurnStarted,
            TextDelta,
            ToolRequested,
            ToolApproved,
            ToolResult,
            TextDelta,
            ToolRequested,
            ToolApproved,
            ToolResult,
            TextDelta,
            ToolRequested,
            ToolApproved,
            ToolResult,
            TextDelta,
            TurnCompleted
        ]
    );
    assert_eq!(
        actions,
        [
            r#"mock.echo: {"text":"hello"}"#,
            r#"mock.echo: {"text":"verify"}"#,
            r#"mock.echo: {"text":"summary"}"#,
        ]
    );
    assert_eq!(
        results,
        [
            r#"{"content":[{"text":"hello","type":"text"}]}"#,
            r#"{"content":[{"text":"verify","type":"text"}]}"#,
            r#"{"content":[{"text":"summary","type":"text"}]}"#,
        ]
    );
    let frame = screen_cells(&out.stdout, 100, 24);
    let rows: Vec<_> = frame
        .as_chunks::<100>()
        .0
        .iter()
        .map(|r| std::str::from_utf8(r).unwrap().trim_end())
        .collect();
    assert!(
        rows.join("\n")
            .contains("Workflow completed: all three synthetic results received.")
    );
    println!("MULTI-STEP FRAME 100x24:\n{}", rows.join("\n"));
}

#[test]
fn multi_step_denial_cancel_and_missing_permission_stop_future_effects() {
    for (keys, requests, approved, terminal) in [
        (b"n".as_slice(), 1, 0, Kind::TurnCompleted),
        (b"yn", 2, 1, Kind::TurnCompleted),
        (b"yyn", 3, 2, Kind::TurnCompleted),
        (b"yc", 2, 1, Kind::TurnCancelled),
        (b"yy", 3, 2, Kind::TurnCancelled),
    ] {
        let p = Temp::new();
        let mut script = b"check\x10multi-step\r".to_vec();
        script.extend_from_slice(keys);
        let out = run_keys(&p.0, &script);
        assert!(out.status.success(), "{keys:?}: {out:?}");
        let mut kinds = Vec::new();
        journal::visit(&p.0, |event| {
            kinds.push(event.kind);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            kinds.iter().filter(|&&k| k == Kind::ToolRequested).count(),
            requests
        );
        assert_eq!(
            kinds.iter().filter(|&&k| k == Kind::ToolApproved).count(),
            approved
        );
        assert_eq!(
            kinds.iter().filter(|&&k| k == Kind::ToolResult).count(),
            approved
        );
        assert_eq!(kinds.last(), Some(&terminal));
    }
}

#[test]
fn multi_step_script_uses_per_request_choices_and_prevalidates_input() {
    let p = Temp::new();
    let out = run_editor(&p.0, b"insert verify\nagent allow,deny\nquit\n");
    assert!(out.status.success(), "{out:?}");
    let mut requests = 0;
    let mut results = 0;
    journal::visit(&p.0, |event| {
        requests += usize::from(event.kind == Kind::ToolRequested);
        results += usize::from(event.kind == Kind::ToolResult);
        Ok(())
    })
    .unwrap();
    assert_eq!((requests, results), (2, 1));
    let bad = Temp::new();
    let out = run_editor(&bad.0, b"insert verify\nagent allow,invalid\n");
    assert!(!out.status.success());
    assert_eq!(
        journal::visit(&bad.0, |_| panic!("invalid choices submitted")).unwrap(),
        0
    );
}

#[test]
fn multi_step_workflow_shared_by_all_four_models() {
    let p = Temp::new();
    let out=run_editor(&p.0,b"model copilot\ninsert plan\nagent allow,allow,allow\nmodel claude\ninsert review\nagent allow,allow,allow\nmodel codex\ninsert implement\nagent allow,allow,allow\nmodel quick\ninsert analyze\nagent allow,allow,allow\nquit\n");
    assert!(out.status.success(), "{out:?}");
    let mut model_names = Vec::new();
    let mut requested = 0;
    let mut completed = 0;
    let mut results = 0;
    journal::visit(&p.0, |event| {
        match event.kind {
            Kind::TextDelta if event.text.contains(" / mock\n") => {
                model_names.push(event.text.lines().next().unwrap().to_owned())
            }
            Kind::ToolRequested => requested += 1,
            Kind::ToolResult => results += 1,
            Kind::TurnCompleted => completed += 1,
            _ => {}
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        model_names,
        [
            "Copilot / mock",
            "Claude / mock",
            "Codex / mock",
            "Amazon Quick / mock"
        ]
    );
    assert_eq!((requested, results, completed), (12, 12, 4));
}

#[cfg(unix)]
struct PrivateRoot(PathBuf);

#[cfg(unix)]
impl PrivateRoot {
    fn new() -> Self {
        use std::os::unix::fs::DirBuilderExt;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ovvu-delegate-{}-{n}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

#[cfg(unix)]
impl Drop for PrivateRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
#[test]
fn keyboard_delegation_creates_independent_session_and_approved_readback() {
    let root = PrivateRoot::new();
    let parent = root.0.join("parent.bin");
    let child = root.0.join("session-review.bin");
    let out = run_keys(
        &parent,
        b"private earlier prompt\rnReview this brief\x10delegate\rreview\ryy\t\x11",
    );
    assert!(out.status.success(), "{out:?}");
    let mut actions = Vec::new();
    let mut results = Vec::new();
    let mut approvals = 0;
    journal::visit(&parent, |event| {
        match event.kind {
            Kind::ToolRequested if event.text.starts_with("session.") => {
                actions.push(event.text.to_owned())
            }
            Kind::ToolApproved => approvals += 1,
            Kind::ToolResult => results.push(event.text.to_owned()),
            _ => {}
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        actions,
        [
            r#"session.spawn: {"journal":"review","prompt":"Review this brief"}"#,
            r#"session.read: {"journal":"review"}"#,
        ]
    );
    assert_eq!(approvals, 2);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0], "session.spawn: review");
    assert!(results[1].contains("Synthetic child completed."));
    let mut trace = Vec::new();
    journal::visit(&child, |event| {
        trace.push(event.kind);
        assert!(!event.text.contains("private earlier prompt"));
        if event.kind == Kind::TurnStarted {
            assert_eq!(event.text, "Review this brief");
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        trace,
        [
            Kind::Note,
            Kind::TurnStarted,
            Kind::TextDelta,
            Kind::TextDelta,
            Kind::TurnCompleted
        ]
    );
    let frame = screen_cells(&out.stdout, 100, 24);
    let rows: Vec<_> = frame
        .as_chunks::<100>()
        .0
        .iter()
        .map(|r| std::str::from_utf8(r).unwrap().trim_end())
        .collect();
    assert!(rows[1].contains("ovvu"));
    assert!(rows[1].contains("S2/2"));
    assert!(rows.join("\n").contains("Review this brief"));
    assert!(rows.join("\n").contains("Synthetic child completed."));
    assert!(!rows.join("\n").contains("private earlier prompt"));
    println!("CHILD SESSION FRAME 100x24:\n{}", rows.join("\n"));
}

#[cfg(unix)]
#[test]
fn delegation_denial_and_eof_never_create_or_read_without_approval() {
    for (decisions, exists, results, terminal) in [
        (b"n".as_slice(), false, 0, Kind::TurnCompleted),
        (b"c", false, 0, Kind::TurnCancelled),
        (b"yn", true, 1, Kind::TurnCompleted),
        (b"y", true, 1, Kind::TurnCancelled),
    ] {
        let root = PrivateRoot::new();
        let parent = root.0.join("parent.bin");
        let child = root.0.join("session-review.bin");
        let mut input = b"brief\x10delegate\rreview\r".to_vec();
        input.extend_from_slice(decisions);
        let out = run_keys(&parent, &input);
        assert!(out.status.success(), "{decisions:?}: {out:?}");
        assert_eq!(child.exists(), exists);
        let mut last = None;
        let mut count = 0;
        journal::visit(&parent, |event| {
            if event.kind == Kind::ToolResult {
                count += 1;
                assert_eq!(event.text, "session.spawn: review");
            }
            last = Some(event.kind);
            Ok(())
        })
        .unwrap();
        assert_eq!(count, results);
        assert_eq!(last, Some(terminal));
    }
}

#[cfg(unix)]
#[test]
fn delegation_preflight_rejects_collision_and_invalid_name() {
    let root = PrivateRoot::new();
    let existing = root.0.join("session-review.bin");
    fs::write(&existing, b"existing").unwrap();
    for (i, name) in ["review", "../review"].into_iter().enumerate() {
        let parent = root.0.join(format!("parent-{i}.bin"));
        let out = run_editor(
            &parent,
            format!("insert brief\ndelegate {name} allow,allow\n").as_bytes(),
        );
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(
            journal::visit(&parent, |_| panic!("unexpected submit")).unwrap(),
            0
        );
    }
    assert_eq!(fs::read(&existing).unwrap(), b"existing");
    // A long brief cannot be silently truncated on an approval surface.
    let parent = root.0.join("long.bin");
    let input = format!("{}\x10delegate\rnew-child\r\x11", "x".repeat(220));
    let out = run_keys(&parent, input.as_bytes());
    assert!(out.status.success(), "{out:?}");
    assert!(!root.0.join("session-new-child.bin").exists());
    assert_eq!(
        journal::visit(&parent, |_| panic!("unexpected submit")).unwrap(),
        0
    );
}

#[test]
fn utf8_keyboard_graphemes_and_paste_preserve_exact_journal_prompt() {
    let p = Temp::new();
    let input = "Привет e\u{301}\x7fñ \x1b[200~你好 👩\u{200d}💻\x1b[201~\x7f\rn\x11";
    let out = run_keys(&p.0, input.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let mut prompt = String::new();
    journal::visit(&p.0, |event| {
        if event.kind == Kind::TurnStarted {
            prompt.push_str(event.text);
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(prompt, "Привет ñ 你好 ");
    // The historical ASCII frame decoder counts bytes, not Unicode cells.
    let view = std::str::from_utf8(&out.stdout).unwrap();
    assert!(view.contains("Привет"));
    assert!(view.contains('ñ'));
    assert!(!view.contains(r"\u{41f}"));
    assert!(!view.contains(r"\u{f1}"));
}

#[test]
fn unicode_paste_at_permission_does_not_authorize() {
    let p = Temp::new();
    let input = "brief\r\x1b[200~yñ\x1b[201~n\x11";
    let out = run_keys(&p.0, input.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let mut denied = false;
    journal::visit(&p.0, |event| {
        assert!(!matches!(event.kind, Kind::ToolApproved | Kind::ToolResult));
        denied |= event.kind == Kind::ToolDenied;
        Ok(())
    })
    .unwrap();
    assert!(denied);
}

#[cfg(unix)]
#[test]
fn unicode_delegation_never_uses_escaped_text_as_approval() {
    let root = PrivateRoot::new();
    let parent = root.0.join("parent.bin");
    let out = run_keys(&parent, "Проверка\x10delegate\rreview\r\x11".as_bytes());
    assert!(out.status.success(), "{out:?}");
    assert!(!root.0.join("session-review.bin").exists());
    assert_eq!(
        journal::visit(&parent, |_| panic!("unrepresentable approval submitted")).unwrap(),
        0
    );
}

#[cfg(unix)]
#[test]
#[ignore = "explicit release performance baseline; no native PTY"]
fn release_process_baseline() {
    use std::time::Instant;
    fn usage() -> libc::rusage {
        let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
        assert_eq!(
            unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, r.as_mut_ptr()) },
            0
        );
        unsafe { r.assume_init() }
    }
    fn micros(t: libc::timeval) -> i64 {
        (i128::from(t.tv_sec) * 1_000_000 + i128::from(t.tv_usec))
            .try_into()
            .unwrap()
    }
    let exe = env!("CARGO_BIN_EXE_ovvu");
    println!(
        "executable_bytes={} target={}-{}",
        fs::metadata(exe).unwrap().len(),
        std::env::consts::ARCH,
        std::env::consts::OS
    );
    let sample = |mode: &str, path: &std::path::Path| {
        let before = usage();
        let start = Instant::now();
        let out = Command::new(exe)
            .arg(mode)
            .arg(path)
            .arg("allow")
            .output()
            .unwrap();
        let wall = start.elapsed().as_micros();
        let after = usage();
        assert!(out.status.success(), "{out:?}");
        (
            wall,
            micros(after.ru_utime) - micros(before.ru_utime),
            micros(after.ru_stime) - micros(before.ru_stime),
            out.stdout.len(),
        )
    };
    for i in 0..8 {
        let a = Temp::new();
        let b = Temp::new();
        let (x, y) = if i % 2 == 0 {
            (sample("mock", &a.0), sample("tui-mock", &b.0))
        } else {
            let y = sample("tui-mock", &b.0);
            let x = sample("mock", &a.0);
            (x, y)
        };
        assert_eq!(fs::read(&a.0).unwrap(), fs::read(&b.0).unwrap());
        println!("pair={i} plain(wall_us,user_us,sys_us,stdout)={x:?} tui={y:?}");
    }
    let input = format!(
        "{}quit\n",
        "insert benchmark prompt\nsubmit allow\n".repeat(20)
    );
    for i in 0..6 {
        let p = Temp::new();
        let before = usage();
        let start = Instant::now();
        let mut child = Command::new(exe)
            .arg("tui-edit")
            .arg(&p.0)
            .args(["120", "40"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let wall = start.elapsed().as_micros();
        let after = usage();
        assert!(out.status.success(), "{out:?}");
        let mut turns = 0;
        let count = journal::visit(&p.0, |event| {
            turns += usize::from(event.kind == Kind::TurnCompleted);
            Ok(())
        })
        .unwrap();
        assert_eq!((turns, count), (20, 140));
        println!(
            "session={i} wall_us={wall} user_us={} sys_us={} stdout_bytes={} journal_bytes={} child_maxrss_raw={}",
            micros(after.ru_utime) - micros(before.ru_utime),
            micros(after.ru_stime) - micros(before.ru_stime),
            out.stdout.len(),
            fs::metadata(&p.0).unwrap().len(),
            after.ru_maxrss
        );
    }
    println!("all_waited_children_maxrss_raw={}", usage().ru_maxrss);
}

#[test]
fn keyboard_history_pages_preserve_draft_and_journal() {
    let seed = Temp::new();
    let mut journal = journal::Journal::create(&seed.0).unwrap();
    for i in 0..60 {
        journal
            .append(Kind::Note, i, &format!("history row {i:02}"))
            .unwrap();
    }
    drop(journal);
    let original = fs::read(&seed.0).unwrap();
    for (keys, first, last) in [
        ("\x1b[5~", 28, 43),
        ("\x1b[5~\x1b[5~\x1b[5~\x1b[5~", 0, 15),
        ("\x1b[5~\x1b[5~\x1b[5~\x1b[5~\x1b[6~", 16, 31),
        ("\x1b[5~\x1b[1;5F", 44, 59),
    ] {
        let p = Temp::new();
        let input = format!("\x0f{}\rdraft{keys}\x11", seed.0.display());
        let out = run_keys(&p.0, input.as_bytes());
        assert!(out.status.success(), "{out:?}");
        let frame = screen_cells(&out.stdout, 100, 24);
        let rows: Vec<_> = frame
            .as_chunks::<100>()
            .0
            .iter()
            .map(|r| std::str::from_utf8(r).unwrap().trim_end())
            .collect();
        assert!(
            rows[3].starts_with(&format!("  Note: history row {first:02}")),
            "{rows:?}"
        );
        assert!(
            rows[18].starts_with(&format!("  Note: history row {last:02}")),
            "{rows:?}"
        );
        assert!(rows[20].contains("> draft"));
        assert!(rows[1].contains("ovvu"));
        assert!(rows[1].contains("S2/2"));
        assert!(!rows[1..20].join("\n").contains("SESSIONS"));
        assert_eq!(rows[23].contains("History |"), last != 59);
        assert_eq!(fs::read(&seed.0).unwrap(), original);
        assert_eq!(
            journal::visit(&p.0, |_| panic!("navigation submitted")).unwrap(),
            0
        );
        if first == 28 {
            println!("HISTORY FRAME 100x24:\n{}", rows.join("\n"));
        }
    }
}

#[test]
fn history_long_record_and_submit_return_to_tail() {
    let seed = Temp::new();
    let mut j = journal::Journal::create(&seed.0).unwrap();
    let text = (0..60)
        .map(|i| format!("line {i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    j.append(Kind::Assistant, 1, &text).unwrap();
    drop(j);
    let p = Temp::new();
    let script = format!("\x0f{}\r\x1b[5~\x11", seed.0.display());
    let out = run_keys(&p.0, script.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let frame = screen_cells(&out.stdout, 100, 24);
    let rows: Vec<_> = frame
        .as_chunks::<100>()
        .0
        .iter()
        .map(|r| std::str::from_utf8(r).unwrap())
        .collect();
    assert!(rows[3].starts_with("  line 28"));
    assert!(rows[18].starts_with("  line 43"));
    let p = Temp::new();
    let script = format!("\x0f{}\r\x1b[5~new prompt\rn\x11", seed.0.display());
    let out = run_keys(&p.0, script.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let frame = screen_cells(&out.stdout, 100, 24);
    let view = std::str::from_utf8(&frame).unwrap();
    assert!(view.contains("> new prompt"));
    assert!(!view.contains("+ Completed"));
    assert!(!view.contains("History |"));
    let mut turns = 0;
    journal::visit(&seed.0, |event| {
        if event.kind == Kind::TurnStarted {
            assert_eq!(event.text, "new prompt");
            turns += 1;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(turns, 1);
}

#[cfg(unix)]
#[test]
fn compact_shell_named_sessions_details_reopen_and_narrow_layout() {
    let root = PrivateRoot::new();
    let path = root.0.join("architecture.bin");
    let child = root.0.join("session-review.bin");
    let out = run_keys(&path, b"Review the runtime layout\x10multi-step\ryyy\x11");
    assert!(out.status.success(), "{out:?}");
    let original = fs::read(&path).unwrap();
    let frame = screen_cells(&out.stdout, 100, 24);
    let view = std::str::from_utf8(&frame).unwrap();
    assert!(view.contains("architecture"));
    assert!(!view.contains("MODELS"));
    assert!(!view.contains("SESSIONS"));
    assert!(view.contains("mock.echo  allowed  result recorded"));
    assert!(!view.contains(r#"{"content":"#));
    assert!(view.contains("Ctrl+P Commands"));
    assert!(!view.contains("Ctrl+T Details"));
    let reopen = |width: &str, rows: &str, input: &[u8]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ovvu"))
            .arg("tui-keys")
            .arg(&path)
            .args([width, rows, "--open"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.take().unwrap().write_all(input).unwrap();
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        screen_cells(&out.stdout, width.parse().unwrap(), rows.parse().unwrap())
    };
    assert_eq!(frame, reopen("100", "24", b"\x11"));
    let full = reopen("100", "24", b"\x14\x11");
    let v = std::str::from_utf8(&full).unwrap();
    assert!(v.contains("Ctrl+T Compact"));
    assert!(v.contains(r#"{"content":[{"text":"summary","type":"text"}]}"#));
    assert_eq!(frame, reopen("100", "24", b"\x14\x14\x11"));
    let narrow = reopen("40", "12", b"\x11");
    let v = std::str::from_utf8(&narrow).unwrap();
    assert!(!v.contains("MODELS"));
    assert!(v.contains("^P Commands") || v.contains("Ctrl+P Commands"));
    assert!(v.contains("Claude / mock"));
    assert_eq!(fs::read(&path).unwrap(), original);
    // Explicit opening is read-only until submit. Existing create mode must
    // still refuse overwrite rather than silently attaching.
    assert!(!run_keys(&path, b"\x11").status.success());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!child.exists());
    println!(
        "COMPACT FRAME 100x24:\n{}",
        frame
            .as_chunks::<100>()
            .0
            .iter()
            .map(|r| std::str::from_utf8(r).unwrap().trim_end())
            .collect::<Vec<_>>()
            .join("\n")
    );
    println!(
        "NARROW FRAME 40x12:\n{}",
        narrow
            .as_chunks::<40>()
            .0
            .iter()
            .map(|r| std::str::from_utf8(r).unwrap().trim_end())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[cfg(unix)]
#[test]
fn on_demand_model_and_session_drawers_preserve_draft_and_no_effects() {
    let root = PrivateRoot::new();
    let a = root.0.join("architecture.bin");
    let b = root.0.join("review.bin");
    // Open named second session, choose previous from the temporary left
    // drawer, type draft, choose Codex using Ctrl+K, inspect drawer and attempt
    // to select the other session with draft: must refuse without loss.
    let script = format!(
        "\x0e{}\r\x13\x1b[A\rdraft\x0b\x1b[B\r\x13\x1b[B\r\x11",
        b.display()
    );
    let out = run_keys(&a, script.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let frame = screen_cells(&out.stdout, 100, 24);
    let rows = frame.as_chunks::<100>().0;
    let row = |i: usize| std::str::from_utf8(&rows[i]).unwrap();
    assert!(row(1).contains("ovvu"));
    assert!(row(1).contains("S1/2"));
    assert!(row(1).contains("architecture"));
    assert!(!row(1).contains("Codex"));
    assert!(row(20).contains("> draft"));
    // Refusal is explicit, never overwrites or submits the draft.
    assert!(row(23).contains("Clear or submit draft"));
    assert!(!std::str::from_utf8(&frame).unwrap().contains("> 2 review"));
    for p in [&a, &b] {
        assert_eq!(
            journal::visit(p, |_| panic!("navigation must not submit")).unwrap(),
            0
        );
    }
    // Recover intermediate real ANSI frames at SGR reset boundaries.
    let find = |predicate: &dyn Fn(&[u8]) -> bool| {
        out.stdout
            .windows(4)
            .enumerate()
            .filter(|(_, w)| *w == b"\x1b[0m")
            .find_map(|(i, _)| {
                let f = screen_cells(&out.stdout[..i + 4], 100, 24);
                predicate(&f).then_some(f)
            })
            .expect("modal frame")
    };
    let model = find(&|f| {
        let r = f.as_chunks::<100>().0;
        let row = |i: usize| std::str::from_utf8(&r[i]).unwrap().trim_end();
        row(19).contains("Models")
            && row(20) == "    Claude  (current)"
            && row(21) == "  > Codex"
            && row(22) == "    Amazon Quick"
            && row(23) == "  Select model (mock) | Up/Down Enter Esc"
    });
    let drawer = find(&|f| {
        let r = f.as_chunks::<100>().0;
        let row = |i: usize| std::str::from_utf8(&r[i]).unwrap().trim_end();
        row(0).starts_with("  Sessions")
            && row(0).contains("architecture")
            && r[2][..30].starts_with(b"  > 1 architecture")
            && r[3][..30].starts_with(b"    2 review")
            && (0..22).all(|i| r[i][30] == b'|')
            && r[22][2..98].iter().all(|&b| b == b'-')
            && row(23) == "  Up/Down Select  Enter Open  Esc Back"
    });
    for (name, f) in [("MODEL PICKER", model), ("SESSION DRAWER", drawer)] {
        println!(
            "{name} 100x24:\n{}",
            f.as_chunks::<100>()
                .0
                .iter()
                .map(|r| std::str::from_utf8(r).unwrap().trim_end())
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

#[cfg(unix)]
#[test]
fn drawer_close_restores_history_and_selected_model_only_in_footer() {
    let root = PrivateRoot::new();
    let path = root.0.join("architecture.bin");
    let mut j = journal::Journal::create(&path).unwrap();
    for i in 0..60 {
        j.append(
            Kind::Note,
            i,
            &format!("history row {i:02} {}", "x".repeat(75)),
        )
        .unwrap();
    }
    drop(j);
    let original = fs::read(&path).unwrap();
    let run = |script: &[u8]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ovvu"))
            .arg("tui-keys")
            .arg(&path)
            .args(["100", "24", "--open"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.take().unwrap().write_all(script).unwrap();
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        screen_cells(&out.stdout, 100, 24)
    };
    let before = run(b"draft\x1b[5~\x11");
    let after = run(b"draft\x1b[5~\x13\x07\x0b\x07\x11");
    assert_eq!(before, after);
    let chosen = run(b"draft\x0b\x1b[B\r\x11");
    let rows = chosen.as_chunks::<100>().0;
    assert!(!std::str::from_utf8(&rows[0]).unwrap().contains("Codex"));
    assert!(
        std::str::from_utf8(&rows[23])
            .unwrap()
            .starts_with("  Codex / mock")
    );
    assert!(std::str::from_utf8(&rows[20]).unwrap().contains("> draft"));
    assert_eq!(fs::read(&path).unwrap(), original);
    println!(
        "CHAT FRAME 100x24:\n{}",
        rows.iter()
            .map(|r| std::str::from_utf8(r).unwrap().trim_end())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[cfg(unix)]
#[test]
fn visual_stress_footer_actions_fit_with_longest_model() {
    // All keyboard-supported geometries and both detail modes. An actual
    // reopened empty journal keeps inputs and results identical.
    let root = PrivateRoot::new();
    let path = root.0.join("architecture.bin");
    drop(journal::Journal::create(&path).unwrap());
    let original = fs::read(&path).unwrap();
    for (width, rows) in [
        (40, 8),
        (40, 12),
        (59, 12),
        (60, 14),
        (79, 20),
        (80, 20),
        (100, 24),
        (120, 40),
        (240, 80),
    ] {
        for full in [false, true] {
            let input = if full {
                b"\x0b\x1b[A\x1b[A\r\x14\x11".as_slice()
            } else {
                b"\x0b\x1b[A\x1b[A\r\x11".as_slice()
            };
            let mut child = Command::new(env!("CARGO_BIN_EXE_ovvu"))
                .arg("tui-keys")
                .arg(&path)
                .args([width.to_string(), rows.to_string(), "--open".to_owned()])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{width}x{rows}: {out:?}");
            let frame = screen_cells(&out.stdout, width, rows);
            let raw_footer = &frame[(rows - 1) * width..];
            let pad = if width >= 160 {
                6
            } else if width >= 120 {
                4
            } else {
                2
            };
            assert!(raw_footer[..pad].iter().all(|&b| b == b' '));
            assert!(raw_footer[width - pad..].iter().all(|&b| b == b' '));
            if !full && rows >= 24 {
                assert!(frame[..width].iter().all(|&b| b == b' '));
                assert!(frame[width + pad..].starts_with(b"ovvu"));
                assert!(frame[2 * width..3 * width].iter().all(|&b| b == b' '));
            }
            let footer = std::str::from_utf8(raw_footer).unwrap().trim();
            let separator = rows - 5;
            assert!(
                frame[separator * width..separator * width + pad]
                    .iter()
                    .all(|&b| b == b' ')
            );
            assert!(
                frame[separator * width + pad..(separator + 1) * width - pad]
                    .iter()
                    .all(|&b| b == if full { b'-' } else { b' ' })
            );
            assert!(
                frame[(separator + 1) * width - pad..(separator + 1) * width]
                    .iter()
                    .all(|&b| b == b' ')
            );
            assert!(footer.starts_with("Amazon Quick / mock"), "{footer:?}");
            let actions = footer["Amazon Quick / mock".len()..].trim();
            if full {
                assert!(
                    matches!(
                        actions,
                        "^K Model"
                            | "^K Model  Enter"
                            | "^K Model  ^P Cmds  Enter"
                            | "^K Model  ^P Commands  ^T Compact  Enter"
                            | "Ctrl+K Model  Ctrl+P Commands  Ctrl+T Compact  Enter Send"
                    ),
                    "{width}x{rows}: {footer:?}"
                );
            } else {
                assert!(
                    matches!(actions, "Ctrl+P Commands" | "^P Commands" | "^P"),
                    "{width}x{rows}: {footer:?}"
                );
            }
            if !full && [40, 60, 100, 240].contains(&width) {
                println!("{width}x{rows}: {footer}");
            }
        }
    }
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn typography_compact_prose_measure_and_code_whitespace() {
    let root = PrivateRoot::new();
    let path = root.0.join("typography.bin");
    let mut j = journal::Journal::create(&path).unwrap();
    let text = "first second third fourth fifth sixth seventh eighth ninth tenth eleventh twelfth thirteenth fourteenth fifteenth sixteenth seventeenth eighteenth";
    j.append(Kind::Assistant,1,&format!("# Review\n{text}\n- list item\n\x60\x60\x60rust\n    let x = 1;\n\x60\x60\x60\nFinal word")).unwrap();
    drop(j);
    let original = fs::read(&path).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("tui-keys")
        .arg(&path)
        .args(["120", "24", "--open"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"\x11").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let frame = screen_cells(&out.stdout, 120, 24);
    let rows = frame.as_chunks::<120>().0;
    let visible = rows[3..19]
        .iter()
        .map(|r| {
            assert_eq!(&r[..4], b"    ");
            std::str::from_utf8(&r[4..]).unwrap().trim_end()
        })
        .collect::<Vec<_>>();
    assert!(visible.iter().all(|r| r.len() <= 88));
    let prose = visible
        .iter()
        .filter(|r| {
            r.starts_with("first") || r.starts_with("twelfth") || r.starts_with("thirteenth")
        })
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(prose, text);
    assert!(visible.contains(&"  |     let x = 1;"));
    assert!(visible.contains(&"Review"));
    assert!(visible.contains(&"Code | rust"));
    assert!(visible.contains(&"Final word"));
    assert_eq!(fs::read(&path).unwrap(), original);
    println!("TYPOGRAPHY FRAME 120x24:\n{}", visible.join("\n"));
}

#[cfg(unix)]
#[test]
fn markdown_compact_and_full_reopen_preserve_exact_source() {
    let root = PrivateRoot::new();
    let path = root.0.join("markdown.bin");
    let source = "# Design\nUse \x60x + 1\x60 here.\n* item\n12. ordered\n> quote\n\x60\x60\x60rust\n    let n = 1;\n\x60\x60\x60\n";
    let mut j = journal::Journal::create(&path).unwrap();
    j.append(Kind::Assistant, 1, source).unwrap();
    drop(j);
    let original = fs::read(&path).unwrap();
    let run = |input: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ovvu"))
            .arg("tui-keys")
            .arg(&path)
            .args(["100", "24", "--open"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        screen_cells(&out.stdout, 100, 24)
    };
    let compact = run(b"\x11");
    let full = run(b"\x14\x11");
    let rows = |f: &[u8]| {
        f.as_chunks::<100>()
            .0
            .iter()
            .map(|r| std::str::from_utf8(&r[2..]).unwrap().trim_end().to_owned())
            .collect::<Vec<_>>()
    };
    let c = rows(&compact);
    let f = rows(&full);
    assert_eq!(
        &c[3..10],
        [
            "Design",
            "Use x + 1 here.",
            "- item",
            "12. ordered",
            "| quote",
            "Code | rust",
            "  |     let n = 1;"
        ]
    );
    assert_eq!(
        &f[1..9],
        [
            "Agent: # Design",
            "Use \x60x + 1\x60 here.",
            "* item",
            "12. ordered",
            "> quote",
            "\x60\x60\x60rust",
            "    let n = 1;",
            "\x60\x60\x60"
        ]
    );
    assert_eq!(compact, run(b"\x14\x14\x11"));
    assert_eq!(fs::read(&path).unwrap(), original);
    println!("MARKDOWN FRAME 100x24:\n{}", c.join("\n"));
}

#[cfg(unix)]
#[test]
fn padded_panels_keep_preview_and_restore_draft_at_both_widths() {
    let root = PrivateRoot::new();
    let path = root.0.join("layout.bin");
    let mut j = journal::Journal::create(&path).unwrap();
    j.append(Kind::Note, 1, "Visible conversation").unwrap();
    drop(j);
    let original = fs::read(&path).unwrap();
    for width in [40usize, 100] {
        let rows = 12;
        let mut child = Command::new(env!("CARGO_BIN_EXE_ovvu"))
            .arg("tui-keys")
            .arg(&path)
            .args([width.to_string(), rows.to_string(), "--open".to_owned()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"draft\x13\x07\x0b\x07\x10\x07\x11")
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let frame = screen_cells(&out.stdout, width, rows);
        let row = |i: usize| &frame[i * width..(i + 1) * width];
        assert!(row(1).starts_with(b"  Note: Visible conversation"));
        assert!(row(8).starts_with(b"  > draft"));
        assert!(row(7).iter().all(|&b| b == b' '));
        // Inspect complete modal snapshots (footer and all required chrome).
        let find = |predicate: &dyn Fn(&[u8]) -> bool| {
            out.stdout
                .windows(4)
                .enumerate()
                .filter(|(_, w)| *w == b"\x1b[0m")
                .find_map(|(i, _)| {
                    let f = screen_cells(&out.stdout[..i + 4], width, rows);
                    predicate(&f).then_some(f)
                })
                .expect("modal snapshot")
        };
        let drawer = find(&|f| {
            let row = |i: usize| &f[i * width..(i + 1) * width];
            row(0).starts_with(b"  Sessions")
                && row(2).starts_with(b"  > 1 layout")
                && row(10)[2..width - 2].iter().all(|&b| b == b'-')
                && std::str::from_utf8(row(11)).unwrap().trim_end()
                    == "  Up/Down Select  Enter Open  Esc Back"
                && if width == 100 {
                    (0..10).all(|i| row(i)[30] == b'|')
                        && row(1)[34..].starts_with(b"Note: Visible conversation")
                } else {
                    !row(1).contains(&b'|')
                }
        });
        let model = find(&|f| {
            let row = |i: usize| &f[i * width..(i + 1) * width];
            row(7).starts_with(b"  - Models ")
                && row(8).starts_with(b"    Copilot")
                && row(9).starts_with(b"  > Claude")
                && row(10).starts_with(b"    Codex")
                && std::str::from_utf8(row(11)).unwrap().trim_end()
                    == if width == 40 {
                        "  Up/Down Model  Enter  Esc Back"
                    } else {
                        "  Select model (mock) | Up/Down Enter Esc"
                    }
        });
        let palette = find(&|f| {
            let row = |i: usize| &f[i * width..(i + 1) * width];
            row(7).starts_with(b"  - Commands ")
                && row(9).starts_with(b"  > Model: Claude")
                && std::str::from_utf8(row(11)).unwrap().trim_end()
                    == if width == 40 {
                        "  Filter  Up/Down  Enter  Esc Back"
                    } else {
                        "  Type to filter  Up/Down  Enter  Esc Back"
                    }
        });
        for (name, f) in [("DRAWER", drawer), ("MODEL", model), ("COMMANDS", palette)] {
            println!(
                "{name} {width}x{rows}:\n{}",
                f.chunks(width)
                    .map(|r| std::str::from_utf8(r).unwrap().trim_end())
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn cooperative_tui_routes_two_pending_permissions_to_the_selected_session() {
    let a = Temp::new();
    let b = Temp::new();
    // A waits, B waits, return to A, approve A, return to B and deny B.
    // The drawer can be inspected while a permission is pending.
    let script = format!(
        "first\r\x13\x07\x0e{}\rsecond\r\x13\x07\ty\tn\x11",
        b.0.display()
    );
    let out = run_keys(&a.0, script.as_bytes());
    assert!(out.status.success(), "{out:?}");
    for (path, prompt, allow) in [(&a.0, "first", true), (&b.0, "second", false)] {
        let mut trace = Vec::new();
        journal::visit(path, |event| {
            if event.kind == Kind::TurnStarted {
                assert_eq!(event.text, prompt);
            }
            trace.push(event.kind);
            Ok(())
        })
        .unwrap();
        let mut expected = vec![Kind::TurnStarted, Kind::TextDelta, Kind::ToolRequested];
        if allow {
            expected.extend([Kind::ToolApproved, Kind::ToolResult]);
        } else {
            expected.push(Kind::ToolDenied);
        }
        expected.extend([Kind::TextDelta, Kind::TurnCompleted]);
        assert_eq!(trace, expected);
    }
    let frame = screen_cells(&out.stdout, 100, 24);
    let view = std::str::from_utf8(&frame).unwrap();
    assert!(view.contains("ovvu"));
    assert!(view.contains("S2/2"));
    assert!(view.contains("second"));
    assert!(view.contains("denied"));
    let drawer = out
        .stdout
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"\x1b[0m")
        .find_map(|(i, _)| {
            let f = screen_cells(&out.stdout[..i + 4], 100, 24);
            let r = f.as_chunks::<100>().0;
            (r[0].starts_with(b"  Sessions")
                && &r[2][25..28] == b"ask"
                && &r[3][25..28] == b"ask"
                && r[23].starts_with(b"  Up/Down Select"))
            .then_some(f)
        })
        .expect("drawer shows two pending sessions");
    println!(
        "TWO PENDING SESSIONS:\n{}",
        drawer
            .as_chunks::<100>()
            .0
            .iter()
            .map(|r| std::str::from_utf8(r).unwrap().trim_end())
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn cooperative_tui_shutdown_cancels_all_unapproved_sessions() {
    for suffix in ["", "\x11"] {
        let a = Temp::new();
        let b = Temp::new();
        let script = format!("first\r\x0e{}\rsecond\r{suffix}", b.0.display());
        let out = run_keys(&a.0, script.as_bytes());
        assert!(out.status.success(), "{out:?}");
        for path in [&a.0, &b.0] {
            let mut trace = Vec::new();
            journal::visit(path, |event| {
                trace.push(event.kind);
                Ok(())
            })
            .unwrap();
            assert_eq!(
                trace,
                [
                    Kind::TurnStarted,
                    Kind::TextDelta,
                    Kind::ToolRequested,
                    Kind::CancelRequested,
                    Kind::TurnCancelled
                ]
            );
        }
    }
}

#[test]
fn failed_navigation_restores_exact_permission_before_decision() {
    let a = Temp::new();
    let missing = Temp::new();
    let input = format!("check\r\x0f{}\ry\x11", missing.0.display());
    let out = run_keys(&a.0, input.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let mut warning = false;
    let mut restored = false;
    for (i, _) in out
        .stdout
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"\x1b[0m")
    {
        let f = screen_cells(&out.stdout[..i + 4], 100, 24);
        let rows = f.as_chunks::<100>().0;
        if std::str::from_utf8(&rows[23])
            .unwrap()
            .contains("Cannot open or create session")
        {
            warning = true;
        }
        if warning
            && rows[20].starts_with(b"Approve tool once?")
            && rows[21].starts_with(br#"mock.echo: {"text":"hello"}"#)
            && std::str::from_utf8(&rows[23])
                .unwrap()
                .contains("y Allow n Deny")
        {
            restored = true;
        }
    }
    assert!(
        warning && restored,
        "permission must be redrawn after failed navigation"
    );
    let mut approvals = 0;
    let mut results = 0;
    journal::visit(&a.0, |e| {
        approvals += usize::from(e.kind == Kind::ToolApproved);
        results += usize::from(e.kind == Kind::ToolResult);
        Ok(())
    })
    .unwrap();
    assert_eq!((approvals, results), (1, 1));
}

#[test]
fn quit_inside_modal_stops_unapproved_background_sessions() {
    for modal in [b"\x10".as_slice(), b"\x0b", b"\x13", b"\x0e", b"\x0f"] {
        let a = Temp::new();
        let b = Temp::new();
        let mut input = format!("check\r\x0e{}\r", b.0.display()).into_bytes();
        input.extend_from_slice(modal);
        // Any subsequent keys must not be interpreted by the main loop.
        input.extend_from_slice(b"\x11\ty\r");
        let out = run_keys(&a.0, &input);
        assert!(out.status.success(), "{out:?}");
        let mut kinds = Vec::new();
        journal::visit(&a.0, |e| {
            kinds.push(e.kind);
            Ok(())
        })
        .unwrap();
        assert_eq!(kinds.last(), Some(&Kind::TurnCancelled));
        assert!(!kinds.contains(&Kind::ToolApproved));
        assert_eq!(
            journal::visit(&b.0, |_| panic!("unexpected turn")).unwrap(),
            0
        );
    }
}

#[cfg(unix)]
fn run_fixture_keys(path: &std::path::Path, input: &[u8]) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ovvu"))
        .arg("tui-keys-fixture")
        .arg(path)
        .args(["100", "24"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[cfg(unix)]
#[test]
fn physical_fixture_tui_matches_memory_journal_for_all_decisions() {
    for input in [
        b"review\ry\x11".as_slice(),
        b"review\rn\x11",
        b"review\rc\x11",
        b"review\r\x11",
        b"inspect runtime\x10multi-step\ryyy\x11",
        b"inspect runtime\x10multi-step\ryn\x11",
        b"inspect runtime\x10multi-step\ryyc\x11",
        b"first\rysecond\ry\x11",
    ] {
        let a = Temp::new();
        let b = Temp::new();
        let memory = run_keys(&a.0, input);
        let fixture = run_fixture_keys(&b.0, input);
        assert!(memory.status.success(), "{memory:?}");
        assert!(fixture.status.success(), "{fixture:?}");
        assert_eq!(
            fs::read(&a.0).unwrap(),
            fs::read(&b.0).unwrap(),
            "journal mismatch for {input:?}"
        );
        // Frame title contains different journal filenames; compare lifecycle
        // using exact journal rather than incidental ANSI frame count.
    }
}

#[cfg(unix)]
#[test]
fn physical_fixture_tui_preserves_session_permission_routing() {
    let a = Temp::new();
    let b = Temp::new();
    let script = format!("first\r\x0e{}\rsecond\r\ty\tn\x11", b.0.display());
    let out = run_fixture_keys(&a.0, script.as_bytes());
    assert!(out.status.success(), "{out:?}");
    for (path, allowed) in [(&a.0, true), (&b.0, false)] {
        let mut kinds = Vec::new();
        journal::visit(path, |e| {
            kinds.push(e.kind);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            kinds.iter().filter(|&&k| k == Kind::ToolApproved).count(),
            usize::from(allowed)
        );
        assert_eq!(
            kinds.iter().filter(|&&k| k == Kind::ToolResult).count(),
            usize::from(allowed)
        );
        assert_eq!(
            kinds.iter().filter(|&&k| k == Kind::ToolDenied).count(),
            usize::from(!allowed)
        );
        assert_eq!(kinds.last(), Some(&Kind::TurnCompleted));
    }
}

#[cfg(unix)]
#[test]
fn physical_fixture_sequential_sessions_exceed_cache_without_extra_approval() {
    // All sixteen scopes remain open. No implicit retry or additional y.
    let physical = (0..16).map(|_| Temp::new()).collect::<Vec<_>>();
    let memory = (0..16).map(|_| Temp::new()).collect::<Vec<_>>();
    let script = |paths: &[Temp]| {
        let mut s = String::from("check\ry");
        for path in &paths[1..] {
            use std::fmt::Write as _;
            write!(&mut s, "\x0e{}\rcheck\ry", path.0.display()).unwrap();
        }
        s.push('\x11');
        s
    };
    let a = run_fixture_keys(&physical[0].0, script(&physical).as_bytes());
    assert!(a.status.success(), "{a:?}");
    let b = run_keys(&memory[0].0, script(&memory).as_bytes());
    assert!(b.status.success(), "{b:?}");
    for (a, b) in physical.iter().zip(&memory) {
        assert_eq!(fs::read(&a.0).unwrap(), fs::read(&b.0).unwrap());
        let mut approvals = 0;
        let mut results = 0;
        let mut completed = 0;
        journal::visit(&a.0, |event| {
            approvals += usize::from(event.kind == Kind::ToolApproved);
            results += usize::from(event.kind == Kind::ToolResult);
            completed += usize::from(event.kind == Kind::TurnCompleted);
            Ok(())
        })
        .unwrap();
        assert_eq!((approvals, results, completed), (1, 1, 1));
    }
}
