//! Projection and scheduler regressions with actual durable journals.
use super::*;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "ovvu-projection-{}-{}.bin",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn same_frame(a: &mut Screen, b: &mut Screen) {
    a.invalidate();
    b.invalidate();
    let mut x = Vec::new();
    let mut y = Vec::new();
    a.draw(&mut x).unwrap();
    b.draw(&mut y).unwrap();
    assert_eq!(x, y);
}

#[test]
fn incremental_projection_matches_replay_at_each_live_boundary() {
    for (width, rows) in [(40, 8), (100, 24), (121, 40)] {
        for detail in [Detail::Compact, Detail::Full] {
            let path = Temp::new();
            let mut r = Runtime::default();
            let id = r.create(&path.0).unwrap();
            let mut shell = Shell {
                detail,
                ..Default::default()
            };
            shell.remember(id, "projection");
            let mut live = Screen::new(width, rows).unwrap();
            let mut replay = Screen::new(width, rows).unwrap();
            let mut t = Transcript::default();
            let mut projected = Transcript::default();
            editor_replay(&mut live, &mut t, &mut r, id, &shell).unwrap();
            let region = conversation_region(&live, detail);
            let turn = r.submit(id, 1, "review", |_, _| Ok(())).unwrap();
            t.push_offset(&mut live, region, Kind::TurnStarted, "review", detail);
            for (i, text) in [
                "# Head",
                "ing\nwords bet",
                "ween fragments and \x60in",
                "line\x60.\n\x60\x60\x60rust\n    let n",
                " = 1;\n\x60\x60\x60\nlast",
                "word",
            ]
            .into_iter()
            .enumerate()
            {
                r.receive(turn, 2 + i as u64, ProviderEvent::Delta(text))
                    .unwrap();
                t.push_offset(&mut live, region, Kind::TextDelta, text, detail);
                editor_status(&mut live, &r, id).unwrap();
                editor_replay(&mut replay, &mut projected, &mut r, id, &shell).unwrap();
                same_frame(&mut live, &mut replay);
                // Continue from the actual replay state, not just its pixels.
                // Reprojection while a word/fence is incomplete must not flush it.
                std::mem::swap(&mut live, &mut replay);
                std::mem::swap(&mut t, &mut projected);
            }
            r.receive(turn, 20, ProviderEvent::Terminal(Outcome::Completed))
                .unwrap();
            t.push_offset(&mut live, region, Kind::TurnCompleted, "", detail);
            editor_status(&mut live, &r, id).unwrap();
            editor_replay(&mut replay, &mut projected, &mut r, id, &shell).unwrap();
            same_frame(&mut live, &mut replay);
        }
    }
}

#[test]
fn drawer_pumps_selected_and_background_runs_without_permission() {
    let a = Temp::new();
    let b = Temp::new();
    let mut r = Runtime::default();
    let sa = r.create(&a.0).unwrap();
    let sb = r.create(&b.0).unwrap();
    let mut rpc = Rpc::default();
    let c = mock_catalog(&mut rpc).unwrap();
    let mut runs = ActiveRuns::default();
    runs.start(&mut r, sa, Model::Claude, "first", Step::Single, |_, _| {
        Ok(())
    })
    .unwrap();
    runs.sweep(&mut r, &c, &mut rpc, (sa, true), |_, _| Ok(()))
        .unwrap();
    let run = runs.get_mut(sa).unwrap();
    let (call, shown) = run.pending().unwrap();
    run.decide(&mut r, call, shown, Decision::Allow, |_, _| Ok(()))
        .unwrap();
    runs.start(&mut r, sb, Model::Codex, "second", Step::Single, |_, _| {
        Ok(())
    })
    .unwrap();
    let mut shell = Shell {
        detail: Detail::Compact,
        ..Default::default()
    };
    shell.remember(sa, "first");
    shell.remember(sb, "second");
    let mut screen = Screen::new(100, 24).unwrap();
    let mut out = Vec::new();
    let mut scratch = String::new();
    let mut input = io::Cursor::new(b"\x07");
    assert_eq!(
        session_drawer(
            &mut screen,
            &mut r,
            (sa, &shell),
            &mut input,
            &mut out,
            (&mut scratch, InputMode::Keys),
            (&mut runs, &c, &mut rpc)
        )
        .unwrap(),
        sa
    );
    assert_eq!(r.phase(sa).unwrap(), Phase::Idle);
    assert_eq!(r.phase(sb).unwrap(), Phase::AwaitingApproval);
    assert!(runs.get(sa).is_none());
    assert!(runs.get(sb).unwrap().pending().is_some());
    let mut first_results = 0;
    r.visit(sa, |e| {
        first_results += usize::from(e.kind == Kind::ToolResult);
        Ok(())
    })
    .unwrap();
    assert_eq!(first_results, 1);
    r.visit(sb, |e| {
        assert!(!matches!(e.kind, Kind::ToolApproved | Kind::ToolResult));
        Ok(())
    })
    .unwrap();
    runs.stop(&mut r, &c, &mut rpc).unwrap();
}

// Same committed event stream and same final frames for both strategies.
// Time projection only: neither journal append nor ANSI output included.
#[test]
#[ignore = "explicit matched projection benchmark"]
fn projection_ab() {
    let path = Temp::new();
    let mut journal = Journal::create(&path.0).unwrap();
    for i in 0..1000 {
        journal
            .append(Kind::Note, i, "existing durable history note")
            .unwrap();
    }
    drop(journal);
    let mut r = Runtime::default();
    let id = r.open(&path.0).unwrap();
    let mut shell = Shell {
        detail: Detail::Compact,
        ..Default::default()
    };
    shell.remember(id, "benchmark");
    let mut live = Screen::new(120, 40).unwrap();
    let mut full = Screen::new(120, 40).unwrap();
    let mut t = Transcript::default();
    let mut replay = Transcript::default();
    editor_replay(&mut live, &mut t, &mut r, id, &shell).unwrap();
    let region = conversation_region(&live, shell.detail);
    let mut samples = Vec::new();
    for batch in 0..8 {
        let turn = r.submit(id, 1001, "review", |_, _| Ok(())).unwrap();
        t.push_offset(&mut live, region, Kind::TurnStarted, "review", shell.detail);
        editor_replay(&mut full, &mut replay, &mut r, id, &shell).unwrap();
        let mut a = 0;
        let mut b = 0;
        for i in 0..20 {
            let text = "a synthetic sentence with a few words ";
            r.receive(turn, 1002 + i, ProviderEvent::Delta(text))
                .unwrap();
            if (i + batch) % 2 == 0 {
                let start = Instant::now();
                editor_replay(&mut full, &mut replay, &mut r, id, &shell).unwrap();
                a += start.elapsed().as_nanos();
                let start = Instant::now();
                t.push_offset(&mut live, region, Kind::TextDelta, text, shell.detail);
                editor_status(&mut live, &r, id).unwrap();
                b += start.elapsed().as_nanos();
            } else {
                let start = Instant::now();
                t.push_offset(&mut live, region, Kind::TextDelta, text, shell.detail);
                editor_status(&mut live, &r, id).unwrap();
                b += start.elapsed().as_nanos();
                let start = Instant::now();
                editor_replay(&mut full, &mut replay, &mut r, id, &shell).unwrap();
                a += start.elapsed().as_nanos();
            }
            same_frame(&mut live, &mut full);
        }
        r.receive(turn, 1100, ProviderEvent::Terminal(Outcome::Completed))
            .unwrap();
        t.push_offset(&mut live, region, Kind::TurnCompleted, "", shell.detail);
        editor_status(&mut live, &r, id).unwrap();
        editor_replay(&mut full, &mut replay, &mut r, id, &shell).unwrap();
        same_frame(&mut live, &mut full);
        println!("batch={batch} replay_ns={a} incremental_ns={b}");
        if batch > 0 {
            samples.push((a, b));
        }
    }
    let mut a = samples.iter().map(|x| x.0).collect::<Vec<_>>();
    a.sort_unstable();
    let mut b = samples.iter().map(|x| x.1).collect::<Vec<_>>();
    b.sort_unstable();
    println!(
        "median_20_deltas replay_ns={} incremental_ns={}",
        a[3], b[3]
    );
}

#[cfg(unix)]
#[test]
fn delegated_child_is_scheduled_and_parent_reads_only_after_completion() {
    use std::os::unix::fs::DirBuilderExt;
    for cancel in [false, true] {
        let root = Temp::new();
        fs::DirBuilder::new().mode(0o700).create(&root.0).unwrap();
        struct CleanDir(PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = CleanDir(root.0.clone());
        let mut r = Runtime::default();
        let parent = r.create(&root.0.join("parent.bin")).unwrap();
        let other = r.create(&root.0.join("other.bin")).unwrap();
        let mut rpc = Rpc::default();
        let catalog = mock_catalog(&mut rpc).unwrap();
        let mut runs = ActiveRuns::default();
        let mut shell = Shell::default();
        let spawn = r#"session.spawn: {"journal":"review","prompt":"review this"}"#;
        runs.start_delegation(
            &mut r,
            parent,
            (Model::Claude, "review this", "review".into(), spawn),
            |_, _| Ok(()),
        )
        .unwrap();
        let call = runs.pending(parent).unwrap();
        assert_eq!(r.phase(parent).unwrap(), Phase::AwaitingApproval);
        assert!(!root.0.join("session-review.bin").exists());
        runs.decide_parent(
            &mut r,
            parent,
            (call, spawn),
            Decision::Allow,
            (&root.0, &mut shell),
            |_, _| Ok(()),
        )
        .unwrap();
        let child = r
            .sessions()
            .find(|id| *id != parent && *id != other)
            .unwrap();
        assert!(runs.waiting_child(parent));
        assert_eq!(r.phase(child).unwrap(), Phase::Running);
        assert!(runs.pending(parent).is_none());
        let mut count = 0;
        r.visit(child, |_| {
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 2); // identity + initial turn only, no eager execution
        runs.start(
            &mut r,
            other,
            Model::Codex,
            "independent",
            Step::Single,
            |_, _| Ok(()),
        )
        .unwrap();
        for _ in 0..2 {
            runs.sweep(&mut r, &catalog, &mut rpc, (parent, false), |_, _| Ok(()))
                .unwrap();
            assert!(runs.waiting_child(parent));
            assert!(runs.pending(parent).is_none());
        }
        assert_eq!(r.phase(other).unwrap(), Phase::AwaitingApproval);
        // Cancel before the second child pulse in a separate branch? At this
        // point the known terminal is already scheduled, so cancellation is
        // deliberately tested before the first pulse below in another test.
        runs.sweep(&mut r, &catalog, &mut rpc, (parent, false), |_, _| Ok(()))
            .unwrap();
        assert_eq!(r.phase(child).unwrap(), Phase::Idle);
        let read = runs.pending(parent).unwrap();
        let shown = r.pending_action(read).unwrap();
        assert_eq!(shown, r#"session.read: {"journal":"review"}"#);
        if cancel {
            runs.parent_mut(parent)
                .unwrap()
                .cancel(&mut r, |_, _| Ok(()))
                .unwrap();
        } else {
            runs.decide_parent(
                &mut r,
                parent,
                (read, &shown),
                Decision::Allow,
                (&root.0, &mut shell),
                |_, _| Ok(()),
            )
            .unwrap();
        }
        runs.sweep(&mut r, &catalog, &mut rpc, (parent, true), |_, _| Ok(()))
            .unwrap();
        assert_eq!(r.phase(parent).unwrap(), Phase::Idle);
        let mut results = 0;
        r.visit(parent, |e| {
            if e.kind == Kind::ToolResult {
                results += 1;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(results, if cancel { 1 } else { 2 });
        runs.stop(&mut r, &catalog, &mut rpc).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn child_cancel_does_not_expose_partial_output_or_request_read() {
    use std::os::unix::fs::DirBuilderExt;
    let root = Temp::new();
    fs::DirBuilder::new().mode(0o700).create(&root.0).unwrap();
    struct CleanDir(PathBuf);
    impl Drop for CleanDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = CleanDir(root.0.clone());
    let mut r = Runtime::default();
    let parent = r.create(&root.0.join("parent.bin")).unwrap();
    let mut rpc = Rpc::default();
    let catalog = mock_catalog(&mut rpc).unwrap();
    let mut runs = ActiveRuns::default();
    let mut shell = Shell::default();
    let spawn = r#"session.spawn: {"journal":"review","prompt":"review this"}"#;
    runs.start_delegation(
        &mut r,
        parent,
        (Model::Claude, "review this", "review".into(), spawn),
        |_, _| Ok(()),
    )
    .unwrap();
    let call = runs.pending(parent).unwrap();
    runs.decide_parent(
        &mut r,
        parent,
        (call, spawn),
        Decision::Allow,
        (&root.0, &mut shell),
        |_, _| Ok(()),
    )
    .unwrap();
    let child = r.sessions().find(|id| *id != parent).unwrap();
    runs.sweep(&mut r, &catalog, &mut rpc, (child, false), |_, _| Ok(()))
        .unwrap();
    runs.get_mut(child)
        .unwrap()
        .cancel(&mut r, |_, _| Ok(()))
        .unwrap();
    runs.sweep(&mut r, &catalog, &mut rpc, (parent, true), |_, _| Ok(()))
        .unwrap();
    assert_eq!(r.phase(parent).unwrap(), Phase::Idle);
    let mut kinds = Vec::new();
    r.visit(parent, |e| {
        kinds.push(e.kind);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        kinds.iter().filter(|&&k| k == Kind::ToolRequested).count(),
        1
    );
    assert_eq!(kinds.iter().filter(|&&k| k == Kind::ToolResult).count(), 1);
    assert_eq!(kinds.last(), Some(&Kind::TurnFailed));
    let mut result = String::new();
    assert_eq!(
        r.read_child(parent, child, "review", &mut result).unwrap(),
        Some(Kind::TurnCancelled)
    );
    assert!(result.is_empty());
    assert_eq!(std::mem::size_of::<mock_run::MockRun>(), 56);
    println!(
        "Delegation inline bytes={}",
        std::mem::size_of::<delegation::Delegation>()
    );
}

#[test]
fn bottom_modals_pump_the_shared_scheduler_without_approving_pending_work() {
    // Use real controlled key input, one native-style sweep per modal frame.
    for modal in ["path", "palette", "model"] {
        let a = Temp::new();
        let b = Temp::new();
        let c = Temp::new();
        let mut r = Runtime::default();
        let selected = r.create(&a.0).unwrap();
        let approved = r.create(&b.0).unwrap();
        let waiting = r.create(&c.0).unwrap();
        let mut rpc = Rpc::default();
        let catalog = mock_catalog(&mut rpc).unwrap();
        let mut runs = ActiveRuns::default();
        runs.start(
            &mut r,
            approved,
            Model::Codex,
            "approved",
            Step::Single,
            |_, _| Ok(()),
        )
        .unwrap();
        runs.sweep(&mut r, &catalog, &mut rpc, (selected, true), |_, _| Ok(()))
            .unwrap();
        let run = runs.get_mut(approved).unwrap();
        let (call, shown) = run.pending().unwrap();
        run.decide(&mut r, call, shown, Decision::Allow, |_, _| Ok(()))
            .unwrap();
        runs.start(
            &mut r,
            waiting,
            Model::Claude,
            "waiting",
            Step::Single,
            |_, _| Ok(()),
        )
        .unwrap();
        let mut screen = Screen::new(100, 24).unwrap();
        let mut transcript = Transcript::default();
        let shell = Shell {
            detail: Detail::Compact,
            ..Default::default()
        };
        editor_replay(&mut screen, &mut transcript, &mut r, selected, &shell).unwrap();
        let mut scratch = String::new();
        let mut out = Vec::new();
        let mut ticks = 0;
        let mut pump = |screen: &mut Screen| {
            ticks += 1;
            runs.project(
                &mut r,
                (&catalog, &mut rpc),
                (selected, false, Detail::Compact),
                screen,
                &mut transcript,
            )?;
            Ok(())
        };
        match modal {
            "path" => {
                let mut input = io::Cursor::new(b"yn\r");
                path_entry(
                    &mut screen,
                    &mut input,
                    &mut out,
                    &mut scratch,
                    "new ",
                    (InputMode::Keys, &mut pump),
                )
                .unwrap();
                assert_eq!(scratch, "new yn");
            }
            "palette" => {
                // Nested journal picker must pump the same scheduler.
                let mut input = io::Cursor::new(b"new session\ryn\r");
                palette(
                    &mut screen,
                    &mut input,
                    &mut out,
                    &mut scratch,
                    Model::Claude,
                    (InputMode::Keys, &mut pump),
                )
                .unwrap();
                assert_eq!(scratch, "new yn");
            }
            "model" => {
                let mut input = io::Cursor::new(b"\x1b[B\x1b[A\r");
                assert_eq!(
                    model_picker(
                        &mut screen,
                        &mut input,
                        &mut out,
                        &mut scratch,
                        (InputMode::Keys, &mut pump),
                        Model::Claude
                    )
                    .unwrap(),
                    Model::Claude
                );
            }
            _ => unreachable!(),
        }
        assert!(ticks >= 3);
        assert_eq!(r.phase(approved).unwrap(), Phase::Idle);
        assert_eq!(r.phase(waiting).unwrap(), Phase::AwaitingApproval);
        assert!(runs.pending(waiting).is_some());
        assert_eq!(
            r.visit(selected, |_| panic!("modal must not submit"))
                .unwrap(),
            0
        );
        r.visit(waiting, |e| {
            assert!(!matches!(e.kind, Kind::ToolApproved | Kind::ToolResult));
            Ok(())
        })
        .unwrap();
        runs.stop(&mut r, &catalog, &mut rpc).unwrap();
    }
}

#[test]
fn selected_progress_inside_path_modal_matches_replay() {
    let path = Temp::new();
    let mut r = Runtime::default();
    let selected = r.create(&path.0).unwrap();
    let mut rpc = Rpc::default();
    let catalog = mock_catalog(&mut rpc).unwrap();
    let mut runs = ActiveRuns::default();
    let mut screen = Screen::new(40, 8).unwrap();
    let mut transcript = Transcript::default();
    let shell = Shell {
        detail: Detail::Compact,
        ..Default::default()
    };
    editor_replay(&mut screen, &mut transcript, &mut r, selected, &shell).unwrap();
    let region = conversation_region(&screen, shell.detail);
    runs.start(
        &mut r,
        selected,
        Model::Claude,
        "check",
        Step::Single,
        |kind, text| {
            transcript.push_offset(&mut screen, region, kind, text, shell.detail);
            Ok(())
        },
    )
    .unwrap();
    let mut scratch = String::new();
    let mut out = Vec::new();
    let mut input = io::Cursor::new(b"yn\x07");
    path_entry(
        &mut screen,
        &mut input,
        &mut out,
        &mut scratch,
        "new ",
        (InputMode::Keys, &mut |screen| {
            runs.project(
                &mut r,
                (&catalog, &mut rpc),
                (selected, false, shell.detail),
                screen,
                &mut transcript,
            )?;
            Ok(())
        }),
    )
    .unwrap();
    assert!(scratch.is_empty());
    assert_eq!(r.phase(selected).unwrap(), Phase::AwaitingApproval);
    let editor = Editor::default();
    key_footer(
        &mut screen,
        &r,
        selected,
        InputMode::Keys,
        shell.detail,
        Model::Claude,
        0,
    )
    .unwrap();
    editor.paint(&mut screen);
    let permission = pending_surface(&mut screen, &mut r, &runs, selected, &editor).unwrap();
    let mut full = Screen::new(40, 8).unwrap();
    editor_replay(
        &mut full,
        &mut Transcript::default(),
        &mut r,
        selected,
        &shell,
    )
    .unwrap();
    key_footer(
        &mut full,
        &r,
        selected,
        InputMode::Keys,
        shell.detail,
        Model::Claude,
        0,
    )
    .unwrap();
    editor.paint(&mut full);
    assert_eq!(
        permission,
        pending_surface(&mut full, &mut r, &runs, selected, &editor).unwrap()
    );
    same_frame(&mut screen, &mut full);
    runs.stop(&mut r, &catalog, &mut rpc).unwrap();
}

#[cfg(unix)]
#[test]
fn pending_process_io_does_not_block_mock_scheduler_or_modal_input() {
    use ovvu::process::EndpointSlots;
    use std::process::Command;
    let a = Temp::new();
    let b = Temp::new();
    let mut r = Runtime::default();
    let selected = r.create(&a.0).unwrap();
    let remote = r.create(&b.0).unwrap();
    let mut rpc = Rpc::default();
    let catalog = mock_catalog(&mut rpc).unwrap();
    let mut runs = ActiveRuns::default();
    let mut endpoints = EndpointSlots::default();
    let mut screen = Screen::new(100, 24).unwrap();
    let mut transcript = Transcript::default();
    let shell = Shell {
        detail: Detail::Compact,
        ..Default::default()
    };
    editor_replay(&mut screen, &mut transcript, &mut r, selected, &shell).unwrap();
    let region = conversation_region(&screen, shell.detail);
    runs.start(
        &mut r,
        selected,
        Model::Claude,
        "review",
        Step::Single,
        |kind, text| {
            transcript.push_offset(&mut screen, region, kind, text, shell.detail);
            Ok(())
        },
    )
    .unwrap();
    runs.project(
        &mut r,
        (&catalog, &mut rpc),
        (selected, true, shell.detail),
        &mut screen,
        &mut transcript,
    )
    .unwrap();
    let run = runs.get_mut(selected).unwrap();
    let (call, shown) = run.pending().unwrap();
    run.decide(&mut r, call, shown, Decision::Allow, |kind, text| {
        transcript.push_offset(&mut screen, region, kind, text, shell.detail);
        Ok(())
    })
    .unwrap();
    let turn = r.submit(remote, 1, "fixture", |_, _| Ok(())).unwrap();
    let action = r#"mock.echo: {"text":"hello"}"#;
    let pending = r
        .receive(turn, 2, ProviderEvent::ToolRequest(action))
        .unwrap()
        .unwrap();
    // Controlled fixture waits for another line and never emits a response.
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "IFS= read -r line; IFS= read -r hold"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    endpoints
        .launch(
            &mut r,
            (pending, 3, action),
            (&catalog, &mut rpc, "mock"),
            deadline,
            &mut cmd,
        )
        .unwrap();
    let mut input = io::Cursor::new(b"yn\x07");
    let mut out = Vec::new();
    let mut scratch = String::new();
    let mut ticks = 0;
    path_entry(
        &mut screen,
        &mut input,
        &mut out,
        &mut scratch,
        "new ",
        (InputMode::Keys, &mut |screen| {
            endpoints.sweep(
                &mut r,
                &mut rpc,
                (Instant::now(), 4),
                |_, _| panic!("fixture did not respond"),
                |id, kind, e| panic!("{id:?} {kind:?}: {e}"),
            );
            runs.project(
                &mut r,
                (&catalog, &mut rpc),
                (selected, false, shell.detail),
                screen,
                &mut transcript,
            )?;
            ticks += 1;
            Ok(())
        }),
    )
    .unwrap();
    assert_eq!(ticks, 3);
    assert!(scratch.is_empty());
    assert_eq!(r.phase(selected).unwrap(), Phase::Idle);
    assert_eq!(r.phase(remote).unwrap(), Phase::ToolRunning);
    assert_eq!(endpoints.len(), 1);
    endpoints.stop_all(&mut r, 5, |id, e| panic!("{id:?}: {e}"));
    while !endpoints.is_empty() {
        endpoints.sweep(
            &mut r,
            &mut rpc,
            (Instant::now(), 6),
            |_, _| panic!("cancelled fixture dispatched"),
            |id, kind, e| panic!("{id:?} {kind:?}: {e}"),
        );
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(r.phase(remote).unwrap(), Phase::Unresolved);
    assert_eq!(r.phase(selected).unwrap(), Phase::Idle);
}

#[cfg(unix)]
#[test]
fn external_continuation_failure_or_cancel_never_advances_workflow() {
    use std::process::Command;
    for cancel in [false, true] {
        let path = Temp::new();
        let other_path = Temp::new();
        let mut r = Runtime::default();
        let id = r.create(&path.0).unwrap();
        let other = r.create(&other_path.0).unwrap();
        let mut rpc = Rpc::default();
        let catalog = mock_catalog(&mut rpc).unwrap();
        let mut runs = ActiveRuns::default();
        runs.enable_fixture();
        runs.start(
            &mut r,
            id,
            Model::Claude,
            "review",
            Step::Collect,
            |_, _| Ok(()),
        )
        .unwrap();
        runs.sweep(&mut r, &catalog, &mut rpc, (id, true), |_, _| Ok(()))
            .unwrap();
        let (call, shown) = runs.get(id).unwrap().pending().unwrap();
        let before = fs::read(&path.0).unwrap();
        // Preflight failure must preserve the permission and its journal.
        let run = runs.get_mut(id).unwrap();
        assert!(
            run.admit_external(
                &mut r,
                call,
                shown,
                |_, _| Err(io::Error::other("capacity")),
                |_, _| panic!("rejected")
            )
            .is_err()
        );
        assert_eq!(run.pending(), Some((call, shown)));
        assert_eq!(fs::read(&path.0).unwrap(), before);
        // Fixed test fixture: no user text is passed to the executable.
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c",if cancel{
            "IFS= read -r line; IFS= read -r hold"
        }else{
            r#"IFS= read -r line; printf '%s\n' '{"jsonrpc":"2.0","id":999,"result":{"content":[]}}'; IFS= read -r hold"#
        }]);
        let deadline = Instant::now() + Duration::from_secs(5);
        let run = runs.0.iter_mut().find(|r| r.session() == Some(id)).unwrap();
        let endpoints = runs.2.as_mut().unwrap();
        run.admit_external(
            &mut r,
            call,
            shown,
            |r, stamp| {
                endpoints.launch(
                    r,
                    (call, stamp, shown),
                    (&catalog, &mut rpc, "mock"),
                    deadline,
                    &mut cmd,
                )
            },
            |_, _| Ok(()),
        )
        .unwrap();
        assert!(run.external().is_some());
        assert!(!run.runnable());
        assert!(run.pending().is_none());
        assert_eq!(r.phase(id).unwrap(), Phase::ToolRunning);
        // Independent, ordinary continuation can still reach permission.
        runs.start(
            &mut r,
            other,
            Model::Codex,
            "other",
            Step::Single,
            |_, _| Ok(()),
        )
        .unwrap();
        if cancel {
            runs.sweep(&mut r, &catalog, &mut rpc, (id, false), |_, _| Ok(()))
                .unwrap();
            runs.cancel_mock(&mut r, id, |_, _| Ok(())).unwrap();
        }
        while runs.get(id).is_some() || runs.pending(other).is_none() {
            runs.sweep(&mut r, &catalog, &mut rpc, (id, false), |kind, _| {
                assert!(!matches!(
                    kind,
                    Kind::ToolResult | Kind::TurnCompleted | Kind::TurnFailed
                ));
                Ok(())
            })
            .unwrap();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(r.phase(id).unwrap(), Phase::Unresolved);
        assert_eq!(r.phase(other).unwrap(), Phase::AwaitingApproval);
        let mut trace = Vec::new();
        r.visit(id, |e| {
            trace.push(e.kind);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            trace,
            [
                Kind::TurnStarted,
                Kind::TextDelta,
                Kind::ToolRequested,
                Kind::ToolApproved
            ]
        );
        runs.stop(&mut r, &catalog, &mut rpc).unwrap();
        assert!(runs.2.as_ref().unwrap().is_empty());
        assert_eq!(r.phase(other).unwrap(), Phase::Idle);
    }
    println!(
        "MockRun={} ActiveRuns={}",
        std::mem::size_of::<mock_run::MockRun>(),
        std::mem::size_of::<ActiveRuns>()
    );
}
