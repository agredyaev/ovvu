use super::*;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "ovvu-live-{}-{}.bin",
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
fn setup(path: &Path) -> (Runtime, SessionId, View) {
    let mut runtime = Runtime::default();
    let session = runtime.create(path).unwrap();
    let mut view = View {
        screen: Screen::new(100, 24).unwrap(),
        transcript: Transcript::default(),
        editor: Editor::default(),
        shell: Shell::with_detail(Detail::Compact),
        failure: None,
        pending: None,
        history: 0,
        cursor: Default::default(),
        model: Some("gpt-6-luna".into()),
        effort: Some(Default::default()),
    };
    view.shell.path(session, path);
    view.replay(&mut runtime, session).unwrap();
    (runtime, session, view)
}
fn idle(_: &mut String, _: bool) -> io::Result<Option<Key>> {
    std::thread::sleep(Duration::from_millis(1));
    Ok(Some(Key::Idle))
}
// An independent prompt-only fixture exercises the production admission
// boundary without credentials, network, or a ChatGPT-specific request.
// RESPONSES is used only for the matched old/new wire-codec experiment.
struct AdmissionFixture<const RESPONSES: bool> {
    model: std::sync::Arc<str>,
    reject: bool,
    lose: bool,
    prepared: usize,
    sent: usize,
    visited: u64,
}

struct FixtureRequest<'a, const RESPONSES: bool> {
    owner: &'a mut AdmissionFixture<RESPONSES>,
    wire: Vec<u8>,
}

impl<'a, const RESPONSES: bool> TextRequest for FixtureRequest<'a, RESPONSES> {
    fn interrupt(&self) -> impl FnMut() + use<'a, RESPONSES> {
        || {}
    }

    fn generate(
        self,
        emit: &mut dyn FnMut(&str) -> io::Result<()>,
    ) -> io::Result<Option<ovvu::runtime::Usage>> {
        self.owner.sent += 1;
        emit("offline answer Ж")?;
        if self.owner.lose {
            return Err(io::Error::other("fixture lost"));
        }
        Ok(Some(ovvu::runtime::Usage {
            input_tokens: 17,
            output_tokens: 4,
        }))
    }
}

impl<const RESPONSES: bool> TextConnection for AdmissionFixture<RESPONSES> {
    const NOTICE: &'static str = "offline fixture";
    fn valid_model(model: &str) -> bool {
        matches!(model, "fixture-a" | "fixture-b")
    }
    type Prepared<'a> = FixtureRequest<'a, RESPONSES>;
    fn open(profile: &Path, model: &str) -> io::Result<Self> {
        if profile == Path::new("fail") || !Self::valid_model(model) {
            return Err(io::Error::other("fixture open rejected"));
        }
        Ok(Self {
            model: model.into(),
            reject: false,
            lose: false,
            prepared: 0,
            sent: 0,
            visited: 0,
        })
    }
    #[cfg(not(feature = "fixtures"))]
    fn restore_managed(
        _: crate::launcher::Provider,
        profile: &Path,
        model: &str,
    ) -> io::Result<Self> {
        Self::open(profile, model)
    }
    fn open_picker(
        profile: &Path,
        model: &str,
        choose: impl FnOnce(&ovvu::provider_wire::ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self> {
        let mut c = Self::open(profile, model)?;
        c.choose_model(choose)?;
        Ok(c)
    }
    fn choose_model(
        &mut self,
        choose: impl FnOnce(&ovvu::provider_wire::ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<()> {
        let mut choices = ovvu::provider_wire::ModelChoices::default();
        choices.push("fixture-a")?;
        choices.push("fixture-b")?;
        let current = usize::from(self.model.as_ref() == "fixture-b");
        if let Some(i) = choose(&choices, current)? {
            self.model = choices
                .get(i)
                .ok_or_else(|| io::Error::other("fixture choice rejected"))?
                .into();
        }
        Ok(())
    }
    fn model(&self) -> std::sync::Arc<str> {
        self.model.clone()
    }
    fn prepare<'a>(
        &'a mut self,
        prompt: &str,
        effort: ovvu::runtime::Effort,
        mut visit: impl FnMut(&mut dyn FnMut(journal::Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    ) -> io::Result<Self::Prepared<'a>> {
        self.prepared += 1;
        if self.reject {
            return Err(io::Error::other("fixture preparation rejected"));
        }
        let mut wire = Vec::new();
        if RESPONSES {
            ovvu::chatgpt_plan::encode_history_effort(
                &self.model,
                prompt,
                effort,
                &mut wire,
                visit,
            )?;
        } else {
            // Validate the selected local history, but this fixture sends
            // only the explicit prompt. Do not invent a remote protocol.
            self.visited = visit(&mut |event| {
                assert!(!event.text.contains("other-session-private"));
                Ok(())
            })?;
            wire.extend_from_slice(prompt.as_bytes());
        }
        Ok(FixtureRequest { owner: self, wire })
    }
}

// Run each case in its own process so launcher profile resolution reads
// an isolated root without modifying the parent process environment.
#[cfg(all(feature = "claude-api", not(feature = "fixtures")))]
#[test]
fn managed_route_offline_ab() {
    for case in ["same", "approve", "deny", "resize"] {
        let home = Temp::new();
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&home.0).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "live_tui::tests::managed_route_child",
                "--nocapture",
            ])
            .env("OVVU_HOME", home.0.join("workspace"))
            .env("OVVU_ROUTE_FIXTURE", case)
            .output()
            .unwrap();
        let cleanup = fs::remove_dir_all(&home.0);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{case}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        cleanup.unwrap();
        let mut rows = stdout.lines().filter(|row| row.starts_with("route-ab "));
        println!("{}", rows.next().expect("one matched observation"));
        assert!(rows.next().is_none());
    }
}

#[cfg(all(feature = "claude-api", not(feature = "fixtures")))]
#[test]
#[ignore = "spawned with an isolated workspace by managed_route_offline_ab"]
fn managed_route_child() -> io::Result<()> {
    // Manual ignored-test runs must not open the user's workspace.
    let Ok(case) = std::env::var("OVVU_ROUTE_FIXTURE") else {
        return Ok(());
    };
    let root = PathBuf::from(std::env::var_os("OVVU_HOME").expect("fixture root"));
    let parent = root.parent().expect("private fixture directory");
    assert!(!root.exists() && root.file_name().unwrap() == "workspace");
    assert_eq!(parent.parent(), Some(std::env::temp_dir().as_path()));
    assert!(
        parent
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("ovvu-live-")
    );
    assert!(matches!(
        case.as_str(),
        "same" | "approve" | "deny" | "resize"
    ));

    use crate::launcher::{Provider, Workspace};
    let native = std::env::var_os("OVVU_ROUTE_PTY").is_some();
    let crossed = case != "same";
    assert!(
        !native || crossed,
        "the native fixture exercises the transfer menu"
    );
    let send = matches!(case.as_str(), "same" | "approve");
    let mut ws = Workspace::route_fixture(crossed)?;
    let old = ws.selection().unwrap().clone();
    let path = ws.path();
    let (mut runtime, session, mut view) = setup(&path);
    let (width, height) = if native {
        terminal::Terminal::size()?
    } else {
        (240, 24)
    };
    view.screen = Screen::new(width, height)?;
    view.model = Some("fixture-a".into());
    let seed = runtime.submit(session, 1, "old question", |_, _| Ok(()))?;
    runtime.receive(seed, 2, ProviderEvent::Delta("old answer"))?;
    runtime.receive(seed, 3, ProviderEvent::Terminal(Outcome::Completed))?;
    view.replay(&mut runtime, session)?;
    const PROMPT: &str = "Explain why these approaches differ.";
    view.editor.insert(PROMPT)?;
    let before = fs::read(&path)?;
    let geometry = view.screen.size();
    let target_path = root.join("profiles/chatgpt");
    let mut connection = Some(AdmissionFixture::<true>::open(&old.profile, &old.model)?);
    let mut history_allowed = !crossed;
    let mut confirmations = 0;
    let mut geometry_checks = 0;
    let mut wire = Vec::new();
    // Use the real native picker with an isolated account and fixture
    // transport. The guard must restore the tty before the JSON receipt.
    let terminal_guard = native.then(terminal::Terminal::enter).transpose()?;
    let mut output = terminal::output();
    let outcome = prepare_managed_route(
        &mut ws,
        (&mut runtime, session),
        (&mut view, &mut output, &mut String::new()),
        (&mut connection, &mut history_allowed),
        0,
        (
            |screen, out, scratch, title, labels| {
                confirmations += 1;
                assert_eq!(title, "Auto transfer");
                assert_eq!(
                    labels,
                    [
                        "Cancel",
                        &format!(
                            "Send history to ChatGPT plan fixture-b / {}",
                            target_path.display()
                        )
                    ]
                );
                if native {
                    return history_picker(screen, out, scratch, title, labels);
                }
                // The modal outcome stands in for user input, independently
                // from the geometry read that can invalidate its selection.
                Ok(if case == "deny" {
                    Pick::Back
                } else {
                    Pick::Select(1)
                })
            },
            || {
                geometry_checks += 1;
                if native {
                    return terminal::Terminal::size();
                }
                Ok(if case == "resize" {
                    (geometry.0 - 1, geometry.1)
                } else {
                    geometry
                })
            },
        ),
    )?;
    output.flush()?;
    drop(output);
    drop(terminal_guard);
    assert_eq!(confirmations, usize::from(crossed));
    if native && case == "resize" {
        // Either the picker wakes on resize or the final geometry check
        // rejects Enter. Both must leave the journal and draft intact.
        assert!(geometry_checks <= 1);
    } else {
        assert_eq!(
            geometry_checks,
            usize::from(matches!(case.as_str(), "approve" | "resize"))
        );
    }
    let connection = connection.as_mut().unwrap();

    let read_events = |runtime: &mut Runtime| -> io::Result<Vec<(u64, u16, String)>> {
        let mut events = Vec::new();
        runtime.visit(session, |e| {
            events.push((e.sequence, e.kind as u16, e.text.to_owned()));
            Ok(())
        })?;
        Ok(events)
    };
    let mut expected = vec![
        (0, Kind::TurnStarted as u16, "old question".into()),
        (1, Kind::TextDelta as u16, "old answer".into()),
        (2, Kind::TurnCompleted as u16, String::new()),
    ];
    if send {
        assert!(matches!(outcome, SubmitRoute::Ready { text_only: false }));
        let selected = ws.selection().unwrap();
        assert_eq!(selected.profile, target_path);
        assert_eq!(selected.provider, Provider::ChatGpt);
        assert_eq!(selected.model, "fixture-b");
        assert!(history_allowed);
        let (turn, request) =
            prepare_admitted(connection, &mut runtime, session, &mut view, 0, || Ok(5))?.unwrap();
        expected.push((
            3,
            Kind::Note as u16,
            "Auto chatgpt / fixture-b / analysis".into(),
        ));
        expected.push((4, Kind::TurnStarted as u16, PROMPT.into()));
        // The provider observes the new turn only after durable admission.
        assert_eq!(read_events(&mut runtime)?, expected);
        wire = request.wire.clone();
        assert_eq!(wire, br#"{"model":"fixture-b","input":[{"role":"user","content":"old question"},{"role":"assistant","content":"old answer"},{"role":"user","content":"Explain why these approaches differ."}],"store":false,"stream":true}"#);
        request.generate(&mut |text| {
            runtime
                .receive(turn, 6, ProviderEvent::Delta(text))
                .map(|_| ())
        })?;
        runtime.receive(turn, 7, ProviderEvent::Terminal(Outcome::Completed))?;
        expected.push((5, Kind::TextDelta as u16, "offline answer Ж".into()));
        expected.push((6, Kind::TurnCompleted as u16, String::new()));
        assert!(view.editor.text().is_empty());
    } else {
        assert!(matches!(outcome, SubmitRoute::Stay));
        assert_eq!(ws.selection(), Some(&old));
        assert!(!history_allowed);
        assert_eq!(connection.model.as_ref(), "fixture-a");
        assert_eq!(view.editor.text(), PROMPT);
        assert_eq!(fs::read(&path)?, before);
    }
    assert_eq!(
        (connection.prepared, connection.sent),
        (usize::from(send), usize::from(send))
    );
    let events = read_events(&mut runtime)?;
    assert_eq!(events, expected);
    println!(
        "\nroute-ab {}",
        serde_json::json!({
            "case": case, "confirmations": confirmations, "geometry_checks": geometry_checks,
            "sent": connection.sent, "wire": String::from_utf8(wire).unwrap(), "events": events,
        })
    );
    runtime.close(session)
}

#[cfg(not(feature = "fixtures"))]
#[test]
fn approval_unicode_role_fields_and_grant_boundaries() {
    let action = r#"session.spawn: {"journal":"review","role":"Аналитик","prompt":"Проверь код и риски","skill":"","tools":true}"#;
    let fields = approval_action(action);
    assert!(
        fields
            .iter()
            .any(|(label, value)| label == "Role" && value == "Аналитик")
    );
    assert!(
        fields
            .iter()
            .any(|(label, value)| label == "Assignment" && value == "Проверь код и риски")
    );
    let projected = approval_text("Привет\\\n\x1b\u{202e}");
    assert_eq!(projected, r"Привет\\\n\u{1b}\u{202e}");
    let mut lines = Vec::new();
    approval_lines(&projected, 10, Style::Normal, &mut lines);
    assert_eq!(lines.iter().map(|(s, _)| *s).collect::<String>(), projected);
    let mut screen = Screen::new(40, 12).unwrap();
    screen.paint_exact(1, 2, "Аналитик", Style::Normal).unwrap();
    let mut out = Vec::new();
    screen.draw(&mut out).unwrap();
    assert!(
        out.windows("Аналитик".len())
            .any(|x| x == "Аналитик".as_bytes())
    );
    assert!(screen.paint_exact(1, 2, "\x1b", Style::Normal).is_err());
    for action in [
        "session.spawn: {}",
        "session.read: {}",
        "skills_list: {}",
        "skills_load: {}",
    ] {
        assert!(workflow_grantable(action));
    }
    for action in [
        "project_read: {}",
        "project_search: {}",
        "project_apply: {}",
        "project_test: {}",
        "mcp_tool_call: {}",
        "mcp_tools_list: {}",
        "sessions_list: {}",
        "sessions_read: {}",
        "session.spawn_other: {}",
    ] {
        assert!(!workflow_grantable(action));
    }
}

#[cfg(not(feature = "fixtures"))]
#[test]
#[ignore = "matched exact Unicode approval projection vs old ASCII escaping"]
fn approval_projection_ab() {
    use std::{hint::black_box, time::Instant};
    let action = r#"session.spawn: {"journal":"review","role":"Аналитик архитектуры","prompt":"Проверь архитектуру, компоненты и риски проекта. Дай короткий отчёт с доказательствами.","skill":"","tools":true}"#;
    let mut timings = [[0u128; 51]; 2];
    let mut sizes = [0; 2];
    let [a, b] = &mut timings;
    for (i, (a, b)) in a.iter_mut().zip(b).enumerate() {
        let pair = [a, b];
        for arm in [i % 2, 1 - i % 2] {
            let t = Instant::now();
            for _ in 0..256 {
                let projected = if arm == 0 {
                    action
                        .chars()
                        .flat_map(char::escape_default)
                        .collect::<String>()
                } else {
                    approval_text(action)
                };
                sizes[arm] = projected.len();
                black_box(projected);
            }
            *pair[arm] = t.elapsed().as_nanos() / 256;
        }
    }
    for (arm, rows) in timings.iter_mut().enumerate() {
        rows.sort_unstable();
        println!(
            "approval-projection arm={arm} p50_ns={} p95_ns={} bytes={}",
            rows[25], rows[48], sizes[arm]
        );
    }
}

#[test]
fn operation_inspector_is_bounded_and_read_only() {
    let tmp = Temp::new();
    let (mut r, id, mut v) = setup(&tmp.0);
    let turn = r.submit(id, 1, "Русский вопрос", |_, _| Ok(())).unwrap();
    for n in 0..84 {
        let action = if n == 83 {
            r#"session.spawn: {"journal":"review","role":"Аналитик","prompt":"Проверь код","skill":"","tools":true}"#.into()
        } else {
            format!("mcp_tools_list: {{\"fixture\":{n}}}")
        };
        let call = r
            .receive(turn, 2, ProviderEvent::ToolRequest(&action))
            .unwrap()
            .unwrap();
        if n == 82 {
            r.deny_tool(call, 3, |_| Ok(())).unwrap();
        } else {
            r.approve_tool(call, 3, &action, |_, _| Ok(())).unwrap();
            r.tool_result(
                call,
                4,
                if n == 83 {
                    "Результат проверки"
                } else {
                    "fixture"
                },
                |_, _| Ok(()),
            )
            .unwrap();
        }
    }
    r.receive(
        turn,
        5,
        ProviderEvent::Terminal(ovvu::runtime::Outcome::Completed),
    )
    .unwrap();
    let before = fs::read(&tmp.0).unwrap();
    let rows = recent_operations(&mut r, id).unwrap();
    assert_eq!(rows.len(), 80);
    let op = rows.back().unwrap();
    assert_eq!(op.label, "Agent review");
    assert_eq!(op.status, "Result recorded");
    assert_eq!(rows[78].status, "Denied");
    let fields = operation_fields(&mut r, id, op).unwrap();
    assert!(
        fields
            .iter()
            .any(|(label, value)| label == "Role" && value == "Аналитик")
    );
    assert!(
        fields
            .iter()
            .any(|(label, value)| label == "Assignment" && value == "Проверь код")
    );
    assert!(
        fields
            .iter()
            .any(|(label, value)| label == "Recorded result" && value == "Результат проверки")
    );
    assert!(!fields.iter().any(|(_, value)| value == "fixture"));
    assert_eq!(fs::read(&tmp.0).unwrap(), before);
    v.replay(&mut r, id).unwrap();
    assert!(v.shell.detail == Detail::Compact);
    let mut out = Vec::new();
    v.draw(Phase::Idle, None, &mut out).unwrap();
    assert!(!String::from_utf8_lossy(&out).contains("\\u{"));
    assert_eq!(
        operation_preview(&"Я".repeat(9000)).chars().next(),
        Some('Я')
    );
    assert!(
        operation_preview(&"Я".repeat(9000))
            .ends_with("[Preview truncated; full record in Journal]")
    );
    r.close(id).unwrap();
}

#[test]
fn exact_local_login_and_model_commands_never_require_a_remote_turn() {
    assert_eq!(local_command("/login"), Some(Key::Open));
    assert_eq!(local_command("/auth"), Some(Key::Open));
    assert_eq!(local_command("/model"), Some(Key::ModelPicker));
    for text in [
        "Explain /login",
        "/login now",
        "/agent /login",
        "/memory /model",
        "/text /login",
    ] {
        assert_eq!(local_command(text), None);
    }
    assert_eq!(text_prompt("/text"), Some(""));
    assert_eq!(text_prompt("/text "), Some(""));
    assert_eq!(text_prompt("/text  русский"), Some(" русский"));
    assert_eq!(text_prompt("/text /agent explain"), Some("/agent explain"));
    assert_eq!(text_prompt("/textual"), None);
    assert_eq!(text_prompt("Explain /text"), None);
}

#[test]
fn neutral_help_and_progress_are_not_warnings() {
    for notice in [
        "Ctrl+S Sessions / Ctrl+O Provider",
        "Loading models...",
        "Connecting...",
    ] {
        let (text, style) = footer_status(Phase::Idle, "default", Some(notice), None);
        assert_eq!(text, notice);
        assert!(matches!(style, Style::Muted));
        let tmp = Temp::new();
        let (mut r, id, mut v) = setup(&tmp.0);
        let mut out = Vec::new();
        v.draw(Phase::Idle, Some(notice), &mut out).unwrap();
        assert!(out.windows(notice.len()).any(|x| x == notice.as_bytes()));
        assert!(!out.windows(7).any(|x| x == b"\x1b[0;33m"));
        r.close(id).unwrap();
    }
    let (_, style) = footer_status(Phase::Idle, "default", None, Some("Connect: HTTP 401"));
    assert!(matches!(style, Style::Warning));
    let (_, style) = footer_status(Phase::Unresolved, "Unresolved", None, None);
    assert!(matches!(style, Style::Warning));
    assert_eq!(
        failure_label(
            "Connect",
            &io::Error::other("Responses HTTP 401; token=secret")
        ),
        "Connect: HTTP 401"
    );
    assert_eq!(
        failure_label("Connect", &io::Error::other("profile is already in use")),
        "Connect: profile in use; close other OVVU"
    );
    assert!(
        !failure_label("Connect", &io::Error::other("untrusted secret \x1b[31m"))
            .contains("secret")
    );
}

#[test]
#[ignore = "matched footer style projection A/B"]
fn neutral_footer_ab() {
    use std::{hint::black_box, time::Instant};
    let notice = "Ctrl+S Sessions / Ctrl+O Provider";
    let mut rows = [[0u128; 51]; 2];
    let [a, b] = &mut rows;
    for (i, (a, b)) in a.iter_mut().zip(b).enumerate() {
        let pair = [a, b];
        for arm in [i % 2, 1 - i % 2] {
            let tmp = Temp::new();
            let (mut r, id, mut view) = setup(&tmp.0);
            let mut out = Vec::new();
            if arm == 0 {
                view.failure = Some(notice.into());
            }
            let t = Instant::now();
            for _ in 0..256 {
                view.screen.invalidate();
                out.clear();
                if arm == 0 {
                    view.draw(Phase::Idle, None, &mut out).unwrap();
                } else {
                    view.draw(Phase::Idle, Some(notice), &mut out).unwrap();
                }
                black_box(&out);
            }
            *pair[arm] = t.elapsed().as_nanos() / 256;
            r.close(id).unwrap();
        }
    }
    for (arm, rows) in rows.iter_mut().enumerate() {
        rows.sort_unstable();
        println!(
            "neutral footer arm={arm} p50_ns={} p95_ns={}",
            rows[25], rows[48]
        );
    }
}

#[test]
fn common_admission_independent_adapter_and_rejections() {
    let tmp = Temp::new();
    let other = Temp::new();
    let (mut runtime, session, mut view) = setup(&tmp.0);
    let other_id = runtime.create(&other.0).unwrap();
    let other_turn = runtime
        .submit(other_id, 1, "other-session-private", |_, _| Ok(()))
        .unwrap();
    runtime
        .receive(other_turn, 2, ProviderEvent::Terminal(Outcome::Completed))
        .unwrap();
    view.model = Some("fixture-a".into());
    let draft = "/text prompt русский";
    view.editor.insert(draft).unwrap();
    let prompt_start = draft.len() - text_prompt(draft).unwrap().len();
    let before = fs::read(&tmp.0).unwrap();
    let mut connection: Option<AdmissionFixture<false>> = None;
    assert!(ensure_connection(&mut connection, Path::new("fail"), &mut view).is_err());
    assert!(connection.is_none());
    assert_eq!(view.model.as_deref(), Some("fixture-a"));
    assert!(
        choose_connection(&mut connection, Path::new("ok"), "fixture-a", |_, _| Ok(
            Some(99)
        ))
        .is_err()
    );
    assert!(connection.is_none());
    choose_connection(
        &mut connection,
        Path::new("ok"),
        "fixture-a",
        |_, current| {
            assert_eq!(current, 0);
            Ok(Some(1))
        },
    )
    .unwrap();
    let c = ensure_connection(&mut connection, Path::new("fail"), &mut view).unwrap();
    assert_eq!(c.model.as_ref(), "fixture-b"); // warm owner reused, no open
    c.reject = true;
    assert!(
        prepare_admitted(
            c,
            &mut runtime,
            session,
            &mut view,
            prompt_start,
            || panic!("no commit")
        )
        .unwrap()
        .is_none()
    );
    assert_eq!(fs::read(&tmp.0).unwrap(), before);
    assert_eq!(view.editor.text(), draft);
    assert_eq!(runtime.phase(session).unwrap(), Phase::Idle);
    c.reject = false;
    assert!(
        prepare_admitted(c, &mut runtime, session, &mut view, prompt_start, || Err(
            io::Error::other("clock")
        ))
        .is_err()
    );
    assert_eq!(fs::read(&tmp.0).unwrap(), before);
    assert_eq!(view.editor.text(), draft);
    assert_eq!(c.sent, 0);
    let (turn, request) =
        prepare_admitted(c, &mut runtime, session, &mut view, prompt_start, || Ok(3))
            .unwrap()
            .unwrap();
    assert_eq!(runtime.phase(session).unwrap(), Phase::Running);
    assert_eq!(request.wire, "prompt русский".as_bytes());
    assert!(view.editor.text().is_empty());
    assert!(!fs::read(&tmp.0).unwrap().windows(6).any(|x| x == b"/text "));
    assert!(
        fs::read(&tmp.0)
            .unwrap()
            .windows("prompt русский".len())
            .any(|x| x == "prompt русский".as_bytes())
    );
    let mut ansi = Vec::new();
    let interrupt = request.interrupt();
    drive::<BATCH_SIZE, BATCH_WAIT_MS>(
        &mut runtime,
        (session, turn),
        &mut view,
        &mut ansi,
        (
            move |emit| request.generate(emit).map(Receipt::Measured),
            interrupt,
        ),
        idle,
        || Ok((100, 24)),
    )
    .unwrap();
    assert_eq!(runtime.phase(session).unwrap(), Phase::Idle);
    assert_eq!(c.sent, 1);
    assert_eq!(c.visited, 0);
    let mut terminal = None;
    runtime
        .visit(session, |event| {
            if event.kind == Kind::TurnCompleted {
                terminal = journal::TurnStats::decode(event.text)?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(terminal.unwrap().tokens, Some((17, 4)));
    c.lose = true;
    view.editor.insert("second prompt").unwrap();
    let (turn, request) = prepare_admitted(c, &mut runtime, session, &mut view, 0, || Ok(4))
        .unwrap()
        .unwrap();
    assert!(request.owner.visited >= 3);
    let interrupt = request.interrupt();
    drive::<BATCH_SIZE, BATCH_WAIT_MS>(
        &mut runtime,
        (session, turn),
        &mut view,
        &mut ansi,
        (
            move |emit| request.generate(emit).map(Receipt::Measured),
            interrupt,
        ),
        idle,
        || Ok((100, 24)),
    )
    .unwrap();
    assert_eq!(runtime.phase(session).unwrap(), Phase::Unresolved);
    assert_eq!(c.sent, 2);
    runtime.close(session).unwrap();
    runtime.close(other_id).unwrap();
}

// Exact frozen ordering from the old inline Enter arm. Both benchmark
// branches use the same real Responses history encoder via the fixture.
fn admission_reference<'a>(
    c: &'a mut AdmissionFixture<true>,
    r: &mut Runtime,
    s: SessionId,
    v: &mut View,
    ts: u64,
) -> (TurnId, FixtureRequest<'a, true>) {
    let request = c
        .prepare(v.editor.text(), v.effort.unwrap_or_default(), |visitor| {
            r.visit(s, visitor)
        })
        .unwrap();
    let _ = std::hint::black_box(request.interrupt());
    if v.history != 0 {
        v.history = 0;
        v.replay(r, s).unwrap();
    }
    let turn = r.submit(s, ts, v.editor.text(), |_, _| Ok(())).unwrap();
    let region = conversation_region(&v.screen, v.shell.detail);
    v.transcript.push_offset(
        &mut v.screen,
        region,
        Kind::TurnStarted,
        v.editor.text(),
        v.shell.detail,
    );
    v.editor.clear();
    (turn, request)
}

fn admission_seed(path: &Path, case: usize) {
    let mut r = Runtime::default();
    let s = r.create(path).unwrap();
    let (n, text) = match case {
        0 => (0, String::new()),
        1 => (4, "short answer".into()),
        2 => (24, "ordinary English response.\n".repeat(300)),
        3 => (24, "ответ русский café —.\n".repeat(300)),
        _ => (16, "\\ \" x \n".repeat(400)),
    };
    for i in 0..n {
        let turn = r
            .submit(s, i * 4, "previous prompt", |_, _| Ok(()))
            .unwrap();
        r.receive(turn, i * 4 + 1, ProviderEvent::Delta(&text))
            .unwrap();
        r.receive(
            turn,
            i * 4 + 2,
            ProviderEvent::Terminal(if case == 4 && i % 4 == 0 {
                Outcome::Failed
            } else {
                Outcome::Completed
            }),
        )
        .unwrap();
    }
    r.close(s).unwrap();
}

type AdmissionEvidence = (Vec<Vec<u8>>, Vec<u8>, Vec<u8>);
fn admission_arm<const COMMON: bool>(
    seed: &Path,
    case: usize,
    n: usize,
) -> (u128, u64, AdmissionEvidence) {
    let tmp = Temp::new();
    fs::copy(seed, &tmp.0).unwrap();
    let (mut r, s, mut v) = navigation_view(&tmp.0, Detail::Compact, (120, 40));
    v.shell.path(s, Path::new("admission-fixture.bin"));
    v.model = Some("fixture-a".into());
    v.effort = Some(ovvu::runtime::Effort::High);
    v.replay(&mut r, s).unwrap();
    let mut connection: Option<AdmissionFixture<true>> = None;
    let mut ansi = Vec::with_capacity(256 * 1024);
    let mut requests = Vec::with_capacity(n);
    let mut wall = 0;
    let mut cpu = 0;
    fn cpu_ns() -> u64 {
        let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
        assert_eq!(
            unsafe { libc::getrusage(libc::RUSAGE_SELF, r.as_mut_ptr()) },
            0
        );
        let r = unsafe { r.assume_init() };
        let ns = |t: libc::timeval| t.tv_sec as u64 * 1_000_000_000 + t.tv_usec as u64 * 1000;
        ns(r.ru_utime) + ns(r.ru_stime)
    }
    for i in 0..n {
        v.editor.insert("new draft русский").unwrap();
        if case >= 2 {
            v.scroll(&mut r, s, Key::PageUp).unwrap();
            assert_ne!(v.history, 0);
        }
        v.draw(Phase::Idle, None, &mut ansi).unwrap();
        let ts = 1000 + i as u64 * 4;
        let c0 = cpu_ns();
        let t0 = std::time::Instant::now();
        let (turn, request) = if COMMON {
            let c = ensure_connection(&mut connection, Path::new("ok"), &mut v).unwrap();
            let (turn, request) = prepare_admitted(c, &mut r, s, &mut v, 0, || Ok(ts))
                .unwrap()
                .unwrap();
            let _ = std::hint::black_box(request.interrupt());
            (turn, request)
        } else {
            if connection.is_none() {
                let c =
                    AdmissionFixture::<true>::open(Path::new("ok"), v.model.as_deref().unwrap())
                        .unwrap();
                v.model = Some(c.model());
                connection = Some(c);
            }
            admission_reference(connection.as_mut().unwrap(), &mut r, s, &mut v, ts)
        };
        v.draw(Phase::Running, None, &mut ansi).unwrap();
        wall += t0.elapsed().as_nanos();
        cpu += cpu_ns() - c0;
        assert_eq!(v.history, 0);
        assert!(v.editor.text().is_empty());
        requests.push(request.wire);
        assert_eq!(r.phase(s).unwrap(), Phase::Running);
        r.receive(turn, ts + 1, ProviderEvent::Delta("fixture response"))
            .unwrap();
        v.event(Kind::TextDelta, "fixture response");
        r.complete_with_stats_projected(
            turn,
            ts + 2,
            journal::TurnStats {
                elapsed_ms: 1320,
                tokens: Some((17, 4)),
            },
            |text| v.event(Kind::TurnCompleted, text),
        )
        .unwrap();
        v.draw(Phase::Idle, None, &mut ansi).unwrap();
    }
    assert_eq!(connection.unwrap().sent, 0);
    r.close(s).unwrap();
    (wall, cpu, (requests, fs::read(&tmp.0).unwrap(), ansi))
}

fn assert_admission_evidence(a: &AdmissionEvidence, b: &AdmissionEvidence) {
    assert!(a.0 == b.0, "wire request mismatch");
    assert!(a.1 == b.1, "journal mismatch");
    assert!(
        a.2 == b.2,
        "ANSI mismatch at {:?}, lengths {} {}",
        a.2.iter().zip(&b.2).position(|(x, y)| x != y),
        a.2.len(),
        b.2.len()
    );
}

#[test]
fn common_admission_exact_wire_journal_and_ansi() {
    for case in 0..5 {
        let seed = Temp::new();
        admission_seed(&seed.0, case);
        assert_admission_evidence(
            &admission_arm::<false>(&seed.0, case, 2).2,
            &admission_arm::<true>(&seed.0, case, 2).2,
        );
    }
}

#[test]
#[ignore = "matched offline admission with real Responses encoder and durable submit"]
fn common_admission_ab() {
    for case in 0..5 {
        let seed = Temp::new();
        admission_seed(&seed.0, case);
        for round in 0..13 {
            let mut reference = None;
            for arm in [round % 2, 1 - round % 2] {
                let (wall, cpu, evidence) = if arm == 0 {
                    admission_arm::<false>(&seed.0, case, 8)
                } else {
                    admission_arm::<true>(&seed.0, case, 8)
                };
                if let Some(expected) = reference.take() {
                    assert_admission_evidence(&expected, &evidence);
                } else {
                    reference = Some(evidence);
                }
                println!(
                    "admission-ab case={case} round={round} arm={arm} count=8 wall_ns={wall} cpu_ns={cpu}"
                );
            }
        }
    }
}

fn reopen_projection(path: &Path, fused: bool, detail: Detail, size: (usize, usize)) -> Vec<u8> {
    let mut runtime = Runtime::default();
    let mut view = View {
        screen: Screen::new(size.0, size.1).unwrap(),
        transcript: Transcript::default(),
        editor: Editor::default(),
        shell: Shell::with_detail(detail),
        failure: None,
        pending: None,
        history: 0,
        cursor: Default::default(),
        model: Some("gpt-6-luna".into()),
        effort: Some(ovvu::runtime::Effort::High),
    };
    let session = if fused {
        view.open_history_mode::<false>(&mut runtime, path).unwrap()
    } else {
        let session = runtime.open(path).unwrap();
        view.shell.path(session, path);
        view.replay(&mut runtime, session).unwrap();
        session
    };
    let mut output = Vec::new();
    view.draw(runtime.phase(session).unwrap(), None, &mut output)
        .unwrap();
    runtime.close(session).unwrap();
    output
}

fn tail_projection<const SUFFIX: bool>(
    path: &Path,
    size: (usize, usize),
    detail: Detail,
) -> (Vec<u8>, Vec<u8>) {
    let mut runtime = Runtime::default();
    let mut view = View {
        screen: Screen::new(size.0, size.1).unwrap(),
        transcript: Transcript::default(),
        editor: Editor::default(),
        shell: Shell::with_detail(detail),
        failure: None,
        pending: None,
        history: 0,
        cursor: Default::default(),
        model: Some("gpt-6-luna".into()),
        effort: Some(Default::default()),
    };
    let session = view
        .open_history_mode::<SUFFIX>(&mut runtime, path)
        .unwrap();
    let phase = runtime.phase(session).unwrap();
    let mut wire = Vec::new();
    view.draw(phase, None, &mut wire).unwrap();
    // Compare continuation on the same logical projection, without
    // mutating the fixture or pretending a recovered turn is live.
    let mut next = Vec::new();
    let region = conversation_region(&view.screen, detail);
    for (kind, text) in [
        (Kind::TurnStarted, "new prompt"),
        (Kind::TextDelta, "continued русский text"),
        (Kind::TurnCompleted, "stats/1 1234 100 200"),
    ] {
        view.transcript
            .push_offset(&mut view.screen, region, kind, text, detail);
    }
    view.draw(phase, None, &mut next).unwrap();
    runtime.close(session).unwrap();
    (wire, next)
}

fn tail_fixture(path: &Path, case: usize, turns: usize, repeats: usize, pending: bool) {
    let mut runtime = Runtime::default();
    let session = runtime.create(path).unwrap();
    let line = match case {
        0 => "History ordinary English words and some `code`.\n",
        1 => "History English русский ñ and some `code`.\n",
        2 => "Русский текст с обычными словами, кириллица и код.\n",
        3 => "```rust\nlet a = 1;\n```\n\n",
        4 => "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
        _ => "x\n",
    }
    .repeat(repeats);
    for i in 0..turns {
        let turn = runtime
            .submit(session, i as u64 * 3, "synthetic prompt", |_, _| Ok(()))
            .unwrap();
        runtime
            .receive_deltas(turn, &[(i as u64 * 3 + 1, line.as_str()); 16])
            .unwrap();
        runtime
            .complete_with_stats(
                turn,
                i as u64 * 3 + 2,
                journal::TurnStats {
                    elapsed_ms: 1320,
                    tokens: Some((1200, 134)),
                },
            )
            .unwrap();
    }
    if pending {
        let t = runtime
            .submit(session, 100000, "pending prompt", |_, _| Ok(()))
            .unwrap();
        runtime
            .receive(t, 100001, ProviderEvent::Delta("pending ```\nunfinished"))
            .unwrap();
        runtime.receive(t, 100002, ProviderEvent::Lost).unwrap();
    }
    runtime.close(session).unwrap();
}

#[test]
fn bounded_tail_matches_full_projection() {
    for case in 0..6 {
        for pending in [false, true] {
            let tmp = Temp::new();
            tail_fixture(
                &tmp.0,
                case,
                if case == 5 { 80 } else { 12 },
                if case == 5 { 1 } else { 80 },
                pending,
            );
            for size in [(40, 8), (100, 24), (120, 40), (240, 80)] {
                for detail in [Detail::Compact, Detail::Full] {
                    assert_eq!(
                        tail_projection::<false>(&tmp.0, size, detail),
                        tail_projection::<true>(&tmp.0, size, detail),
                        "case={case} pending={pending} size={size:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn bounded_tail_fallback_split_fences_and_corruption() {
    // A large single turn without explicit row evidence must take the
    // full fallback, rather than guess from bytes or the frame count.
    let tmp = Temp::new();
    tail_fixture(&tmp.0, 4, 1, 100, false);
    assert!(fs::metadata(&tmp.0).unwrap().len() >= 64 * 1024);
    assert_eq!(
        tail_projection::<false>(&tmp.0, (120, 40), Detail::Compact),
        tail_projection::<true>(&tmp.0, (120, 40), Detail::Compact)
    );

    // Closing fences can cross frame boundaries. Include a large old
    // prefix, a short latest turn and many fragmented fence transitions.
    let tmp = Temp::new();
    let mut r = Runtime::default();
    let id = r.create(&tmp.0).unwrap();
    for i in 0..24 {
        let t = r.submit(id, i * 3, "prompt", |_, _| Ok(())).unwrap();
        let text = "old line.\n".repeat(300);
        r.receive_deltas(t, &[(i * 3 + 1, text.as_str()); 4])
            .unwrap();
        r.complete_with_stats(
            t,
            i * 3 + 2,
            journal::TurnStats {
                elapsed_ms: 0,
                tokens: None,
            },
        )
        .unwrap();
    }
    let t = r.submit(id, 1000, "short final", |_, _| Ok(())).unwrap();
    for _ in 0..50 {
        r.receive_deltas(
            t,
            &[
                (1001, "```rust\n"),
                (1001, "x"),
                (1001, ".\n"),
                (1001, "`"),
                (1001, "``"),
                (1001, "\n"),
                (1001, "next.\n"),
            ],
        )
        .unwrap();
    }
    r.receive(t, 1002, ProviderEvent::Terminal(Outcome::Completed))
        .unwrap();
    r.close(id).unwrap();
    for size in [(40, 8), (120, 40), (240, 80)] {
        assert_eq!(
            tail_projection::<false>(&tmp.0, size, Detail::Compact),
            tail_projection::<true>(&tmp.0, size, Detail::Compact)
        );
    }
    // Corruption of the invisible prefix is still fatal during reopen.
    let mut bytes = fs::read(&tmp.0).unwrap();
    bytes[64] ^= 1;
    fs::write(&tmp.0, &bytes).unwrap();
    let mut view = View {
        screen: Screen::new(120, 40).unwrap(),
        transcript: Transcript::default(),
        editor: Editor::default(),
        shell: Shell::with_detail(Detail::Compact),
        failure: None,
        pending: None,
        history: 0,
        cursor: Default::default(),
        model: None,
        effort: Default::default(),
    };
    let mut r = Runtime::default();
    assert!(view.open_history_mode::<true>(&mut r, &tmp.0).is_err());
    assert_eq!(r.sessions().count(), 0);
}

#[test]
#[ignore = "matched full projection versus bounded tail after full validation"]
fn bounded_tail_ab() {
    use std::time::Instant;
    for case in 0..5 {
        for turns in [1, 128] {
            let tmp = Temp::new();
            tail_fixture(&tmp.0, case, turns, 12, false);
            let bytes = fs::metadata(&tmp.0).unwrap().len();
            assert_eq!(
                tail_projection::<false>(&tmp.0, (120, 40), Detail::Compact),
                tail_projection::<true>(&tmp.0, (120, 40), Detail::Compact)
            );
            for round in 0..12 {
                for arm in [round % 2, 1 - round % 2] {
                    let start = Instant::now();
                    let result = if arm == 0 {
                        tail_projection::<false>(&tmp.0, (120, 40), Detail::Compact)
                    } else {
                        tail_projection::<true>(&tmp.0, (120, 40), Detail::Compact)
                    };
                    let elapsed = start.elapsed().as_nanos();
                    println!(
                        "tail-ab case={case} turns={turns} bytes={bytes} round={round} arm={arm} ns={elapsed} ansi={}",
                        std::hint::black_box(result.0.len() + result.1.len())
                    );
                }
            }
        }
    }
}

// Exercise the real key/resize paths against the previous full replay,
// including an actual Running turn and delta continuation after replay.
fn live_tail_sequence<const SUFFIX: bool>(
    path: &Path,
    detail: Detail,
    size: (usize, usize),
) -> (Vec<u8>, Vec<u64>) {
    let (mut r, id, mut v) = navigation_view(path, detail, size);
    let mut frames = Vec::new();
    let mut anchors = Vec::new();
    let mut capture = |r: &Runtime, v: &mut View| {
        anchors.push(v.history);
        v.draw(r.phase(id).unwrap(), None, &mut frames).unwrap();
    };
    v.editor.insert("draft русский").unwrap();
    capture(&r, &mut v);
    let t = r.submit(id, 1000000, "live prompt", |_, _| Ok(())).unwrap();
    v.event(Kind::TurnStarted, "live prompt");
    for (i, text) in [
        "```rust\n",
        "let x = 1;\n",
        "`",
        "``",
        "\n",
        "visible line.\n",
        "pend",
    ]
    .into_iter()
    .enumerate()
    {
        r.receive(t, 1000001 + i as u64, ProviderEvent::Delta(text))
            .unwrap();
        v.event(Kind::TextDelta, text);
    }
    capture(&r, &mut v);
    v.scroll(&mut r, id, Key::PageUp).unwrap();
    capture(&r, &mut v);
    // Append while pinned. Absolute anchors must not move.
    let anchor = v.history;
    r.receive(t, 1000010, ProviderEvent::Delta("ing русский"))
        .unwrap();
    v.event(Kind::TextDelta, "ing русский");
    assert_eq!(v.history, anchor);
    capture(&r, &mut v);
    if SUFFIX {
        v.scroll(&mut r, id, Key::Latest).unwrap();
    } else if v.history != 0 {
        v.history = 0;
        v.replay_mode::<false>(&mut r, id).unwrap();
    }
    capture(&r, &mut v);
    for (i, text) in [" word", "\n", "another pending"].into_iter().enumerate() {
        r.receive(t, 1000011 + i as u64, ProviderEvent::Delta(text))
            .unwrap();
        v.event(Kind::TextDelta, text);
    }
    capture(&r, &mut v);
    if !SUFFIX {
        v.cursor = Default::default();
    }
    v.scroll(&mut r, id, Key::PageUp).unwrap();
    capture(&r, &mut v);
    let geometry = if size == (80, 24) {
        (120, 40)
    } else {
        (80, 24)
    };
    if SUFFIX {
        assert!(v.resize(&mut r, id, geometry).unwrap());
    } else {
        v.screen.resize(geometry.0, geometry.1).unwrap();
        v.cursor = Default::default();
        v.history = 0;
        v.replay_mode::<false>(&mut r, id).unwrap();
    }
    capture(&r, &mut v);
    r.receive(t, 1000020, ProviderEvent::Delta(" continuation\n"))
        .unwrap();
    v.event(Kind::TextDelta, " continuation\n");
    capture(&r, &mut v);
    r.receive(t, 1000021, ProviderEvent::Terminal(Outcome::Completed))
        .unwrap();
    v.event(Kind::TurnCompleted, "");
    capture(&r, &mut v);
    v.scroll(&mut r, id, Key::PageUp).unwrap();
    capture(&r, &mut v);
    v.scroll(&mut r, id, Key::PageDown).unwrap();
    capture(&r, &mut v);
    assert_eq!(v.editor.text(), "draft русский");
    r.close(id).unwrap();
    (frames, anchors)
}

#[test]
fn live_suffix_replay_matches_full_and_continuation() {
    for case in 0..7 {
        let seed = Temp::new();
        let work = Temp::new();
        let (kind, turns, repeats) = if case == 6 {
            (4, 1, 100)
        } else {
            (case, 12, 80)
        };
        tail_fixture(&seed.0, kind, turns, repeats, false);
        for detail in [Detail::Compact, Detail::Full] {
            for size in [(40, 8), (120, 40), (240, 80)] {
                fs::copy(&seed.0, &work.0).unwrap();
                let a = live_tail_sequence::<false>(&work.0, detail, size);
                let journal = fs::read(&work.0).unwrap();
                fs::copy(&seed.0, &work.0).unwrap();
                let b = live_tail_sequence::<true>(&work.0, detail, size);
                assert_eq!(
                    a,
                    b,
                    "case={case} compact={} size={size:?}",
                    detail == Detail::Compact
                );
                assert_eq!(journal, fs::read(&work.0).unwrap());
            }
        }
    }
}

#[test]
fn history_reentry_validates_skipped_prefix() {
    let tmp = Temp::new();
    tail_fixture(&tmp.0, 0, 12, 12, false);
    let (mut r, id, mut v) = navigation_view(&tmp.0, Detail::Compact, (120, 40));
    v.scroll(&mut r, id, Key::PageUp).unwrap();
    assert!(v.cursor.sequence > 0);
    v.scroll(&mut r, id, Key::Latest).unwrap();
    assert_eq!(v.history, 0);
    assert!(v.cursor.sequence > 0);
    let mut bytes = fs::read(&tmp.0).unwrap();
    bytes[64] ^= 1;
    fs::write(&tmp.0, bytes).unwrap();
    assert!(v.scroll(&mut r, id, Key::PageUp).is_err());
    assert!(r.visit(id, |_| Ok(())).is_err());
}

#[test]
fn history_reentry_matches_fresh_count_after_resize() {
    let tmp = Temp::new();
    tail_fixture(&tmp.0, 1, 12, 12, false);
    let (mut r, id, mut v) = navigation_view(&tmp.0, Detail::Compact, (120, 40));
    v.scroll(&mut r, id, Key::PageUp).unwrap();
    assert!(v.cursor.sequence > 0);
    v.scroll(&mut r, id, Key::Latest).unwrap();
    assert!(v.resize(&mut r, id, (80, 24)).unwrap());
    assert_eq!(v.cursor.sequence, 0);
    let mut a = Vec::new();
    v.screen.invalidate();
    v.scroll(&mut r, id, Key::PageUp).unwrap();
    v.draw(r.phase(id).unwrap(), None, &mut a).unwrap();
    let anchor = v.history;
    v.scroll(&mut r, id, Key::Latest).unwrap();
    v.cursor = Default::default();
    v.screen.invalidate();
    let mut b = Vec::new();
    v.scroll_mode::<false>(&mut r, id, Key::PageUp).unwrap();
    v.draw(r.phase(id).unwrap(), None, &mut b).unwrap();
    assert_eq!(anchor, v.history);
    assert_eq!(a, b);
    r.close(id).unwrap();
}

#[test]
fn live_suffix_replay_validates_invisible_prefix() {
    let tmp = Temp::new();
    tail_fixture(&tmp.0, 0, 12, 80, false);
    let (mut r, id, mut v) = navigation_view(&tmp.0, Detail::Compact, (120, 40));
    v.scroll(&mut r, id, Key::PageUp).unwrap();
    assert_ne!(v.history, 0);
    let mut bytes = fs::read(&tmp.0).unwrap();
    bytes[64] ^= 1;
    fs::write(&tmp.0, bytes).unwrap();
    assert!(v.scroll(&mut r, id, Key::Latest).is_err());
    assert!(r.visit(id, |_| Ok(())).is_err());
}

fn repaint_fixture(size: (usize, usize), detail: Detail, draft: &str) -> View {
    let mut view = View {
        screen: Screen::new(size.0, size.1).unwrap(),
        transcript: Transcript::default(),
        editor: Editor::default(),
        shell: Shell::with_detail(detail),
        failure: None,
        pending: None,
        history: 0,
        cursor: Default::default(),
        model: Some("gpt-6-luna".into()),
        effort: Some(ovvu::runtime::Effort::High),
    };
    view.editor.insert(draft).unwrap();
    view.event(Kind::TurnStarted, "fixture");
    view
}

fn chrome_delta(case: usize, frame: usize) -> &'static str {
    match case {
        0 => "word ",
        1 => "русский ñ word ",
        2 => [
            "# Heading\n",
            "ordinary word ",
            "`code`\n",
            "```rust\n",
            "let x = 1;\n",
            "```\n",
        ][frame % 6],
        _ => "\n",
    }
}

#[test]
fn delta_only_repaint_matches_full_chrome() {
    for size in [(12, 4), (39, 7), (100, 24), (120, 40), (240, 80)] {
        for detail in [Detail::Compact, Detail::Full] {
            for draft in ["", "draft with words\nsecond line", "русский draft ñ"] {
                let mut a = repaint_fixture(size, detail, draft);
                let mut b = repaint_fixture(size, detail, draft);
                let (mut x, mut y) = (Vec::new(), Vec::new());
                a.draw(Phase::Running, None, &mut x).unwrap();
                b.draw(Phase::Running, None, &mut y).unwrap();
                assert_eq!(x, y);
                for i in 0..96 {
                    x.clear();
                    y.clear();
                    let text = chrome_delta(i % 4, i);
                    a.event(Kind::TextDelta, text);
                    b.event(Kind::TextDelta, text);
                    if i == 42 {
                        a.screen.invalidate();
                        b.screen.invalidate();
                    }
                    a.draw(Phase::Running, None, &mut x).unwrap();
                    b.present(&mut y).unwrap();
                    assert_eq!(x, y, "size={size:?} frame={i}");
                }
                for (kind, phase, text) in [
                    (Kind::CancelRequested, Phase::Cancelling, ""),
                    (Kind::TurnCompleted, Phase::Idle, "stats/1 1000 2 3"),
                ] {
                    x.clear();
                    y.clear();
                    a.event(kind, text);
                    b.event(kind, text);
                    a.draw(phase, None, &mut x).unwrap();
                    b.draw(phase, None, &mut y).unwrap();
                    assert_eq!(x, y);
                }
            }
        }
    }
}

#[test]
#[ignore = "matched full chrome versus delta-only presentation, same projection and ANSI"]
fn event_repaint_ab() {
    use std::time::Instant;
    fn arm<const SKIP: bool>(
        size: (usize, usize),
        case: usize,
        detail: Detail,
    ) -> (u128, u128, usize) {
        let mut view = repaint_fixture(size, detail, "");
        let mut wire = Vec::with_capacity(size.0 * size.1 * 16 + 1024);
        view.draw(Phase::Running, None, &mut wire).unwrap();
        let cap = wire.capacity();
        let mut total = 0;
        let mut present = 0;
        let mut bytes = 0;
        for i in 0..2048 {
            wire.clear();
            let start = Instant::now();
            view.event(Kind::TextDelta, chrome_delta(case, i));
            let painted = Instant::now();
            if SKIP {
                view.present(&mut wire).unwrap();
            } else {
                view.draw(Phase::Running, None, &mut wire).unwrap();
            }
            let end = Instant::now();
            total += (end - start).as_nanos();
            present += (end - painted).as_nanos();
            bytes += std::hint::black_box(wire.len());
        }
        assert_eq!(wire.capacity(), cap);
        (total, present, bytes)
    }
    for size in [(100, 24), (120, 40), (240, 80)] {
        for case in 0..4 {
            for detail in [Detail::Compact, Detail::Full] {
                for round in 0..10 {
                    let mut expected = None;
                    for variant in [round % 2, 1 - round % 2] {
                        let (total, present, bytes) = if variant == 0 {
                            arm::<false>(size, case, detail)
                        } else {
                            arm::<true>(size, case, detail)
                        };
                        if let Some(b) = expected {
                            assert_eq!(bytes, b);
                        } else {
                            expected = Some(bytes);
                        }
                        println!(
                            "chrome-ab w={} h={} case={case} compact={} round={round} arm={variant} frames=2048 total_ns={total} present_ns={present} ansi={bytes}",
                            size.0,
                            size.1,
                            detail == Detail::Compact
                        );
                    }
                }
            }
        }
    }
}

// Baseline performs the same second encode as the old measured drive path.
fn stats_completion<const PROJECTED: bool>(
    runtime: &mut Runtime,
    turn: TurnId,
    timestamp: u64,
    view: &mut View,
    stats: journal::TurnStats,
) -> io::Result<()> {
    if PROJECTED {
        runtime.complete_with_stats_projected(turn, timestamp, stats, |text| {
            view.event(Kind::TurnCompleted, text);
        })
    } else {
        runtime.complete_with_stats(turn, timestamp, stats)?;
        let mut buf = [0u8; 80];
        let mut writer = io::Cursor::new(&mut buf[..]);
        stats.write(&mut writer)?;
        let len = writer.position() as usize;
        view.event(
            Kind::TurnCompleted,
            std::str::from_utf8(&buf[..len]).unwrap(),
        );
        Ok(())
    }
}

fn stats_completion_arm<const PROJECTED: bool>(
    detail: Detail,
    size: (usize, usize),
    count: usize,
    pinned: bool,
) -> (u128, u64, Vec<u8>, Vec<u8>) {
    let tmp = Temp::new();
    let (mut runtime, session, mut view) = setup(&tmp.0);
    // Temporary physical filenames differ between A/B arms. Keep
    // their displayed session identity identical for exact ANSI.
    view.shell.path(session, Path::new("stats-fixture.bin"));
    view.shell.detail = detail;
    view.resize(&mut runtime, session, size).unwrap();
    view.replay(&mut runtime, session).unwrap();
    view.editor.insert("draft русский").unwrap();
    let mut ansi = Vec::with_capacity(256 * 1024);
    let mut wall = 0;
    let mut cpu = 0;
    fn cpu_ns() -> u64 {
        let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
        assert_eq!(
            unsafe { libc::getrusage(libc::RUSAGE_SELF, r.as_mut_ptr()) },
            0
        );
        let r = unsafe { r.assume_init() };
        let ns = |t: libc::timeval| t.tv_sec as u64 * 1_000_000_000 + t.tv_usec as u64 * 1000;
        ns(r.ru_utime) + ns(r.ru_stime)
    }
    for i in 0..count {
        let ts = i as u64 * 4;
        if view.history != 0 {
            view.scroll(&mut runtime, session, Key::Latest).unwrap();
        }
        let turn = runtime
            .submit(session, ts, "prompt", |_, _| Ok(()))
            .unwrap();
        view.event(Kind::TurnStarted, "prompt");
        let text = if pinned {
            "line\n".repeat(160) + "pending"
        } else {
            "pending русский".into()
        };
        runtime
            .receive(turn, ts + 1, ProviderEvent::Delta(&text))
            .unwrap();
        view.event(Kind::TextDelta, &text);
        if pinned {
            view.scroll(&mut runtime, session, Key::PageUp).unwrap();
            assert_ne!(view.history, 0);
        }
        view.draw(Phase::Running, None, &mut ansi).unwrap();
        let stats = match i % 4 {
            0 => journal::TurnStats {
                elapsed_ms: 0,
                tokens: None,
            },
            1 => journal::TurnStats {
                elapsed_ms: 1320,
                tokens: Some((0, 0)),
            },
            2 => journal::TurnStats {
                elapsed_ms: u64::MAX,
                tokens: Some((u64::MAX, u64::MAX)),
            },
            _ => journal::TurnStats {
                elapsed_ms: 12345,
                tokens: Some((1234, 567)),
            },
        };
        let c = cpu_ns();
        let start = std::time::Instant::now();
        stats_completion::<PROJECTED>(&mut runtime, turn, ts + 2, &mut view, stats).unwrap();
        view.draw(Phase::Idle, None, &mut ansi).unwrap();
        wall += start.elapsed().as_nanos();
        cpu += cpu_ns() - c;
        assert_eq!(runtime.phase(session).unwrap(), Phase::Idle);
    }
    if view.history != 0 {
        view.scroll(&mut runtime, session, Key::Latest).unwrap();
    }
    view.draw(Phase::Idle, None, &mut ansi).unwrap();
    assert_eq!(view.editor.text(), "draft русский");
    runtime.close(session).unwrap();
    let bytes = fs::read(&tmp.0).unwrap();
    (wall, cpu, bytes, ansi)
}

#[test]
fn projected_stats_completion_matches_old_bytes_and_ansi() {
    for detail in [Detail::Compact, Detail::Full] {
        for size in [(40, 8), (100, 24), (240, 80)] {
            for pinned in [false, true] {
                let a = stats_completion_arm::<false>(detail, size, 4, pinned);
                let b = stats_completion_arm::<true>(detail, size, 4, pinned);
                assert_eq!((a.2, a.3), (b.2, b.3));
            }
        }
    }
}

#[test]
#[ignore = "matched durable stats commit and projection, no network or PTY"]
fn stats_completion_ab() {
    for detail in [Detail::Compact, Detail::Full] {
        for round in 0..13 {
            let mut reference = None;
            for arm in [round % 2, 1 - round % 2] {
                let (wall, cpu, bytes, ansi) = if arm == 0 {
                    stats_completion_arm::<false>(detail, (100, 24), 32, false)
                } else {
                    stats_completion_arm::<true>(detail, (100, 24), 32, false)
                };
                if let Some(expected) = reference.take() {
                    assert_eq!((bytes, ansi), expected);
                } else {
                    reference = Some((bytes, ansi));
                }
                println!(
                    "stats-ab compact={} round={round} arm={arm} count=32 wall_ns={wall} cpu_ns={cpu}",
                    detail == Detail::Compact
                );
            }
        }
    }
}

#[test]
fn deferred_reply_hides_fragments_until_completion_even_after_resize() {
    use std::{
        cell::RefCell,
        rc::Rc,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    struct Capture(Rc<RefCell<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let tmp = Temp::new();
    let (mut r, id, mut v) = setup(&tmp.0);
    let turn = r.submit(id, 1, "question", |_, _| Ok(())).unwrap();
    v.event(Kind::TurnStarted, "question");
    v.pending = Some(PendingPresentation {
        turn,
        started: std::time::Instant::now() - Duration::from_secs(2),
    });
    let data = Rc::new(RefCell::new(Vec::new()));
    let mut out = Capture(data.clone());
    let release = Arc::new(AtomicBool::new(false));
    let wait = release.clone();
    let mut calls = 0;
    drive::<BATCH_SIZE, BATCH_WAIT_MS>(
        &mut r,
        (id, turn),
        &mut v,
        &mut out,
        (
            move |emit| {
                emit("SECRETFRAGMENT")?;
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while !wait.load(Ordering::Acquire) {
                    if std::time::Instant::now() >= deadline {
                        return Err(io::Error::other("test timed out"));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                emit(" END")?;
                Ok(Receipt::Measured(Some(ovvu::runtime::Usage {
                    input_tokens: 7,
                    output_tokens: 2,
                })))
            },
            || {},
        ),
        |_, _| {
            calls += 1;
            let wire = data.borrow();
            assert!(!String::from_utf8_lossy(&wire).contains("SECRETFRAGMENT"));
            if calls >= 8 {
                release.store(true, Ordering::Release);
            }
            std::thread::sleep(Duration::from_millis(1));
            Ok(Some(Key::Idle))
        },
        || Ok((101, 24)),
    )
    .unwrap();
    assert_eq!(r.phase(id).unwrap(), Phase::Idle);
    assert!(v.pending.is_none());
    let wire = data.borrow();
    let wire = String::from_utf8_lossy(&wire);
    assert!(wire.contains("Working 2s"));
    assert!(wire.contains("SECRETFRAGMENT"), "{wire:?}");
    assert!(wire.contains("END"), "{wire:?}");
    // A diff frame can skip unchanged spaces and split adjacent
    // characters across cursor moves. Check the full final projection.
    let mut frame = Vec::new();
    v.screen.invalidate();
    v.draw(Phase::Idle, None, &mut frame).unwrap();
    let frame = String::from_utf8_lossy(&frame);
    assert!(frame.contains("SECRETFRAGMENT END"), "{frame:?}");
    assert!(frame.contains("↑7"), "{frame:?}");
    assert!(frame.contains("↓2"), "{frame:?}");
    let mut text = String::new();
    r.visit(id, |event| {
        if event.kind == Kind::TextDelta {
            text.push_str(event.text);
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(text, "SECRETFRAGMENT END");
    r.close(id).unwrap();
}

#[test]
#[ignore = "matched streaming versus completed reply projection; synthetic transport"]
fn deferred_reply_ab() {
    for i in 0..11 {
        for deferred in [i % 2 == 1, i % 2 == 0] {
            let tmp = Temp::new();
            let (mut r, id, mut v) = setup(&tmp.0);
            let turn = r.submit(id, 1, "question", |_, _| Ok(())).unwrap();
            v.event(Kind::TurnStarted, "question");
            if deferred {
                v.pending = Some(PendingPresentation {
                    turn,
                    started: std::time::Instant::now(),
                });
            }
            let mut out = Vec::new();
            let start = std::time::Instant::now();
            drive::<BATCH_SIZE, BATCH_WAIT_MS>(
                &mut r,
                (id, turn),
                &mut v,
                &mut out,
                (
                    |emit| {
                        for _ in 0..128 {
                            emit("synthetic response fragment ")?;
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        Ok(Receipt::Measured(None))
                    },
                    || {},
                ),
                idle,
                || Ok((100, 24)),
            )
            .unwrap();
            let elapsed = start.elapsed().as_micros();
            assert_eq!(r.phase(id).unwrap(), Phase::Idle);
            let mut text = String::new();
            r.visit(id, |event| {
                if event.kind == Kind::TextDelta {
                    text.push_str(event.text);
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(text, "synthetic response fragment ".repeat(128));
            println!(
                "deferred-ab round={i} deferred={deferred} elapsed_us={elapsed} ansi_bytes={}",
                out.len()
            );
            r.close(id).unwrap();
        }
    }
}

#[test]
fn measured_completion_replays_and_keeps_context_clean() {
    use ovvu::runtime::{Effort, Usage};
    let tmp = Temp::new();
    let (mut runtime, session, mut view) = setup(&tmp.0);
    let turn = runtime.submit(session, 1, "hello", |_, _| Ok(())).unwrap();
    view.event(Kind::TurnStarted, "hello");
    let mut ansi = Vec::new();
    drive::<BATCH_SIZE, BATCH_WAIT_MS>(
        &mut runtime,
        (session, turn),
        &mut view,
        &mut ansi,
        (
            |emit| {
                emit("world")?;
                Ok(Receipt::Measured(Some(Usage {
                    input_tokens: 1234,
                    output_tokens: 567,
                })))
            },
            || panic!("unexpected cancellation"),
        ),
        idle,
        || Ok((100, 24)),
    )
    .unwrap();
    let mut found = None;
    runtime
        .visit(session, |event| {
            if event.kind == Kind::TurnCompleted {
                found = journal::TurnStats::decode(event.text)?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(found.unwrap().tokens, Some((1234, 567)));
    assert!(ansi.windows(b"1234".len()).any(|x| x == b"1234"));
    assert!(ansi.windows(b"567".len()).any(|x| x == b"567"));
    assert_eq!(runtime.phase(session).unwrap(), Phase::Idle);
    let mut request = Vec::new();
    ovvu::chatgpt_plan::encode_history_effort(
        "fixture",
        "next",
        Effort::High,
        &mut request,
        |visitor| runtime.visit(session, visitor),
    )
    .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&request).unwrap();
    assert_eq!(v["input"][1]["content"], "world");
    assert_eq!(v["input"][2]["content"], "next");
    assert!(!String::from_utf8_lossy(&request).contains("stats/1"));
    runtime.close(session).unwrap();
    let before = reopen_projection(&tmp.0, false, Detail::Compact, (100, 24));
    let after = reopen_projection(&tmp.0, true, Detail::Compact, (100, 24));
    assert_eq!(before, after);
    assert!(after.windows(b"1234".len()).any(|x| x == b"1234"));
}

#[test]
fn fused_reopen_matches_two_pass_and_reports_matched_wall_time() {
    use std::time::Instant;
    let tmp = Temp::new();
    let mut runtime = Runtime::default();
    let session = runtime.create(&tmp.0).unwrap();
    let text = "History **fixture** ñ русский text with markdown.\n".repeat(12);
    for i in 0..64 {
        let turn = runtime
            .submit(session, i * 3, "synthetic history", |_, _| Ok(()))
            .unwrap();
        let deltas = [(i * 3 + 1, text.as_str()); 16];
        runtime.receive_deltas(turn, &deltas).unwrap();
        runtime
            .complete_with_stats(
                turn,
                i * 3 + 2,
                journal::TurnStats {
                    elapsed_ms: 1320,
                    tokens: Some((1200, 134)),
                },
            )
            .unwrap();
    }
    runtime.close(session).unwrap();
    let original = fs::read(&tmp.0).unwrap();
    for detail in [Detail::Compact, Detail::Full] {
        for size in [(100, 24), (40, 8)] {
            assert_eq!(
                reopen_projection(&tmp.0, false, detail, size),
                reopen_projection(&tmp.0, true, detail, size)
            );
        }
    }
    let mut times = [Vec::new(), Vec::new()];
    for i in 0..15 {
        for arm in [i % 2, 1 - i % 2] {
            let start = Instant::now();
            std::hint::black_box(reopen_projection(
                &tmp.0,
                arm == 1,
                Detail::Compact,
                (100, 24),
            ));
            times[arm].push(start.elapsed().as_micros());
        }
    }
    for t in &mut times {
        t.sort_unstable();
    }
    eprintln!(
        "reopen bytes={} pairs=15 baseline_p50_us={} fused_p50_us={} baseline_p95_us={} fused_p95_us={}",
        original.len(),
        times[0][7],
        times[1][7],
        times[0][14],
        times[1][14]
    );
    assert_eq!(fs::read(&tmp.0).unwrap(), original);
}

fn navigation_view(
    path: &Path,
    detail: Detail,
    size: (usize, usize),
) -> (Runtime, SessionId, View) {
    let mut r = Runtime::default();
    let mut v = View {
        screen: Screen::new(size.0, size.1).unwrap(),
        transcript: Transcript::default(),
        editor: Editor::default(),
        shell: Shell::with_detail(detail),
        failure: None,
        pending: None,
        history: 0,
        cursor: Default::default(),
        model: Some("gpt-6-luna".into()),
        effort: Some(Default::default()),
    };
    let id = v.open_history(&mut r, path).unwrap();
    (r, id, v)
}

type NavigationFrames = Vec<(bool, u64, Vec<u8>)>;

fn navigation_run<const CURSOR: bool>(
    path: &Path,
    detail: Detail,
    size: (usize, usize),
    keys: &[Key],
) -> (NavigationFrames, Vec<u128>) {
    let (mut r, id, mut v) = navigation_view(path, detail, size);
    let phase = r.phase(id).unwrap();
    let mut wire = Vec::new();
    v.draw(phase, None, &mut wire).unwrap();
    let mut results = Vec::new();
    let mut times = Vec::new();
    for &key in keys {
        wire.clear();
        let start = std::time::Instant::now();
        let moved = v.scroll_mode::<CURSOR>(&mut r, id, key).unwrap();
        v.draw(phase, None, &mut wire).unwrap();
        times.push(start.elapsed().as_nanos());
        results.push((moved, v.history, wire.clone()));
    }
    r.close(id).unwrap();
    (results, times)
}

#[cfg(not(feature = "fixtures"))]
#[test]
fn switch_keeps_old_journal_on_lock_or_corruption_and_matches_fresh_projection() {
    let old = Temp::new();
    let target = Temp::new();
    let bad = Temp::new();
    tail_fixture(&old.0, 0, 1, 1, false);
    tail_fixture(&target.0, 1, 12, 8, false);
    fs::write(&bad.0, b"not a journal").unwrap();
    let (mut r, id, mut v) = navigation_view(&old.0, Detail::Compact, (100, 24));
    v.editor.insert("my draft").unwrap();
    let locked = Journal::open(&target.0, false).unwrap();
    assert!(switch_journal(&mut r, id, &mut v, &target.0, true).is_err());
    assert!(switch_journal(&mut r, id, &mut v, &bad.0, true).is_err());
    assert_eq!(r.sessions().collect::<Vec<_>>(), vec![id]);
    assert_eq!(v.editor.text(), "my draft");
    drop(locked);
    let before = fs::read(&target.0).unwrap();
    let next = switch_journal(&mut r, id, &mut v, &target.0, true).unwrap();
    assert_ne!(id, next);
    assert!(r.phase(id).is_err());
    assert_eq!(r.sessions().collect::<Vec<_>>(), vec![next]);
    assert_eq!(v.editor.text(), "my draft");
    v.editor.clear();
    v.screen.invalidate();
    let mut actual = Vec::new();
    v.draw(r.phase(next).unwrap(), None, &mut actual).unwrap();
    r.close(next).unwrap();
    let (mut fresh, fresh_id, mut fv) = navigation_view(&target.0, Detail::Compact, (100, 24));
    let mut expected = Vec::new();
    fv.draw(fresh.phase(fresh_id).unwrap(), None, &mut expected)
        .unwrap();
    fresh.close(fresh_id).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(fs::read(&target.0).unwrap(), before);
}

#[cfg(not(feature = "fixtures"))]
#[test]
#[ignore = "matched session-switch versus fresh native view reopen, local projection"]
fn session_switch_ab() {
    use std::{hint::black_box, time::Instant};
    let old = Temp::new();
    tail_fixture(&old.0, 0, 1, 1, false);
    for turns in [1, 16, 128] {
        let target = Temp::new();
        tail_fixture(&target.0, 1, turns, 8, false);
        let original = fs::read(&target.0).unwrap();
        let mut rows = [[0u128; 21]; 2];
        let [a, b] = &mut rows;
        for (round, (a, b)) in a.iter_mut().zip(b).enumerate() {
            let pair = [a, b];
            let mut evidence = [Vec::new(), Vec::new()];
            for arm in [round % 2, 1 - round % 2] {
                let (mut r, id, mut v) = navigation_view(&old.0, Detail::Compact, (100, 24));
                let start = Instant::now();
                let next = if arm == 0 {
                    r.close(id).unwrap();
                    drop(r);
                    drop(v);
                    (r, v) = (
                        Runtime::default(),
                        View {
                            screen: Screen::new(100, 24).unwrap(),
                            transcript: Transcript::default(),
                            editor: Editor::default(),
                            shell: Shell::with_detail(Detail::Compact),
                            failure: None,
                            pending: None,
                            history: 0,
                            cursor: Default::default(),
                            model: Some("gpt-6-luna".into()),
                            effort: Some(Default::default()),
                        },
                    );
                    v.open_history(&mut r, black_box(&target.0)).unwrap()
                } else {
                    switch_journal(&mut r, id, &mut v, black_box(&target.0), true).unwrap()
                };
                v.screen.invalidate();
                v.draw(r.phase(next).unwrap(), None, &mut evidence[arm])
                    .unwrap();
                *pair[arm] = start.elapsed().as_nanos();
                r.close(next).unwrap();
            }
            assert_eq!(evidence[0], evidence[1]);
        }
        assert_eq!(fs::read(&target.0).unwrap(), original);
        for (arm, samples) in rows.iter_mut().enumerate() {
            samples.sort_unstable();
            println!(
                "B2-switch turns={turns} bytes={} arm={arm} p50_ns={} p95_ns={} pairs=21",
                original.len(),
                samples[10],
                samples[19]
            );
        }
    }
}

#[test]
fn cursor_navigation_matches_absolute_projection() {
    for case in 0..6 {
        let tmp = Temp::new();
        tail_fixture(&tmp.0, case, 12, 8, false);
        let mut keys = vec![Key::PageUp; 12];
        keys.extend([
            Key::WheelDown,
            Key::WheelUp,
            Key::PageDown,
            Key::Latest,
            Key::PageUp,
        ]);
        keys.extend([Key::PageDown; 4]);
        for detail in [Detail::Compact, Detail::Full] {
            for size in [(40, 8), (120, 40), (240, 80)] {
                assert_eq!(
                    navigation_run::<false>(&tmp.0, detail, size, &keys).0,
                    navigation_run::<true>(&tmp.0, detail, size, &keys).0,
                    "case={case},size={size:?}"
                );
            }
        }
    }
    // Exercise boundary crossing with small turns and reaching the top.
    let tmp = Temp::new();
    tail_fixture(&tmp.0, 5, 4, 1, false);
    let mut keys = vec![Key::PageUp; 100];
    keys.extend([Key::PageDown; 100]);
    assert_eq!(
        navigation_run::<false>(&tmp.0, Detail::Compact, (80, 24), &keys).0,
        navigation_run::<true>(&tmp.0, Detail::Compact, (80, 24), &keys).0
    );
}

#[test]
#[ignore = "matched absolute history navigation, one reusable parser cursor"]
fn history_cursor_ab() {
    let keys = [
        Key::PageUp,
        Key::PageUp,
        Key::PageUp,
        Key::WheelUp,
        Key::WheelDown,
        Key::PageDown,
        Key::PageUp,
        Key::Latest,
    ];
    for case in [0, 1, 2, 3, 4] {
        let tmp = Temp::new();
        tail_fixture(&tmp.0, case, 128, 12, false);
        let bytes = fs::metadata(&tmp.0).unwrap().len();
        for round in 0..10 {
            let mut reference = None;
            for arm in [round % 2, 1 - round % 2] {
                let (result, times) = if arm == 0 {
                    navigation_run::<false>(&tmp.0, Detail::Compact, (120, 40), &keys)
                } else {
                    navigation_run::<true>(&tmp.0, Detail::Compact, (120, 40), &keys)
                };
                if let Some(a) = reference.take() {
                    assert_eq!(a, result)
                } else {
                    reference = Some(result);
                }
                println!(
                    "cursor-ab case={case} bytes={bytes} round={round} arm={arm} first_ns={} pinned_ns={} latest_ns={} total_ns={}",
                    times[0],
                    times[1..7].iter().sum::<u128>(),
                    times[7],
                    times.iter().sum::<u128>()
                );
            }
        }
    }
}

#[test]
fn history_anchor_survives_new_deltas_and_returns_to_tail() {
    let tmp = Temp::new();
    let (mut runtime, session, mut view) = setup(&tmp.0);
    let turn = runtime
        .submit(session, 1, "scroll test", |_, _| Ok(()))
        .unwrap();
    view.event(Kind::TurnStarted, "scroll test");
    let text = (0..80).map(|i| format!("row {i:03}\n")).collect::<String>();
    runtime
        .receive(turn, 2, ProviderEvent::Delta(&text))
        .unwrap();
    view.event(Kind::TextDelta, &text);
    assert!(view.scroll(&mut runtime, session, Key::WheelUp).unwrap());
    let anchor = view.history;
    assert!(anchor > 3);
    let mut wire = Vec::new();
    view.draw(Phase::Running, None, &mut wire).unwrap();
    assert!(
        wire.windows(b"History / Esc stop".len())
            .any(|x| x == b"History / Esc stop")
    );
    let tail = "new tail\n".repeat(30);
    runtime
        .receive(turn, 3, ProviderEvent::Delta(&tail))
        .unwrap();
    view.event(Kind::TextDelta, &tail);
    assert_eq!(view.history, anchor);
    wire.clear();
    view.draw(Phase::Running, None, &mut wire).unwrap();
    assert!(
        wire.is_empty(),
        "new deltas must not repaint a pinned history page"
    );
    view.scroll(&mut runtime, session, Key::WheelUp).unwrap();
    assert_eq!(view.history, anchor - 3);
    view.scroll(&mut runtime, session, Key::WheelDown).unwrap();
    assert_eq!(view.history, anchor);
    view.scroll(&mut runtime, session, Key::PageUp).unwrap();
    assert!(view.history < anchor);
    view.scroll(&mut runtime, session, Key::Latest).unwrap();
    assert_eq!(view.history, 0);
    wire.clear();
    view.screen.invalidate();
    view.draw(Phase::Running, None, &mut wire).unwrap();
    assert!(wire.windows(b"new tail".len()).any(|x| x == b"new tail"));
    runtime
        .receive(turn, 4, ProviderEvent::Terminal(Outcome::Completed))
        .unwrap();
    view.event(Kind::TurnCompleted, "");
    runtime.close(session).unwrap();
}

#[test]
#[ignore = "paced offline SSE-to-journal-to-renderer benchmark; no network or PTY"]
fn paced_text_stream_resources() {
    paced_text_cases::<4, 2>(&[(30, 10), (60, 10), (1000, 10)]);
}

#[test]
#[ignore = "isolate input wait from unchanged durable SSE pipeline"]
fn stream_input_wait_ab() {
    paced_text_cases::<4, 2>(&[(1000, 10), (1000, 1)]);
}

#[test]
#[ignore = "isolate durable Runtime delta commits without pacing, handoff or rendering"]
fn durable_delta_commit_probe() {
    for round in 0..4 {
        let tmp = Temp::new();
        let (mut runtime, session, _) = setup(&tmp.0);
        let turn = runtime.submit(session, 1, "paced", |_, _| Ok(())).unwrap();
        let start = std::time::Instant::now();
        for _ in 0..128 {
            runtime
                .receive(turn, stamp().unwrap(), ProviderEvent::Delta("word "))
                .unwrap();
        }
        runtime
            .receive(
                turn,
                stamp().unwrap(),
                ProviderEvent::Terminal(Outcome::Completed),
            )
            .unwrap();
        let elapsed = start.elapsed();
        let expected = "word ".repeat(128);
        let messages = history_input(&mut runtime, session, "next").unwrap();
        assert!(
            matches!(messages.as_slice(),[(Role::User,a),(Role::Assistant,b),(Role::User,c)] if a=="paced" && b==&expected && c=="next")
        );
        println!(
            "durable round={round} deltas=128 elapsed_us={} journal_bytes={}",
            elapsed.as_micros(),
            fs::metadata(&tmp.0).unwrap().len()
        );
    }
}

#[test]
#[ignore = "matched single versus grouped durable commits, same channel and wait"]
fn stream_batch_ab() {
    for round in 0..4 {
        if round % 2 == 0 {
            paced_text_round::<1, 0>(&[(60, 10), (1000, 10)], round);
            paced_text_round::<4, 2>(&[(60, 10), (1000, 10)], round);
        } else {
            paced_text_round::<4, 2>(&[(60, 10), (1000, 10)], round);
            paced_text_round::<1, 0>(&[(60, 10), (1000, 10)], round);
        }
    }
}

fn paced_text_cases<const BATCH: usize, const WAIT_MS: u64>(cases: &[(u64, u64)]) {
    for round in 0..4 {
        paced_text_round::<BATCH, WAIT_MS>(cases, round);
    }
}

fn paced_text_round<const BATCH: usize, const WAIT_MS: u64>(cases: &[(u64, u64)], round: usize) {
    paced_text_n::<BATCH, WAIT_MS, 128, false>(cases, round);
}

#[test]
#[ignore = "longer sustained and unpaced streaming capacity sweep"]
fn stream_capacity_ab() {
    for round in 0..4 {
        let cases = &[(1000, 10), (0, 10)];
        if round % 2 == 0 {
            paced_text_n::<4, 2, 2048, false>(cases, round);
            paced_text_n::<8, 2, 2048, false>(cases, round);
            paced_text_n::<MAX_DELTA_BATCH, 2, 2048, false>(cases, round);
        } else {
            paced_text_n::<MAX_DELTA_BATCH, 2, 2048, false>(cases, round);
            paced_text_n::<8, 2, 2048, false>(cases, round);
            paced_text_n::<4, 2, 2048, false>(cases, round);
        }
    }
}

#[test]
#[ignore = "matched saturated-pulse wait versus immediate input readiness check"]
fn stream_busy_ab() {
    for round in 0..4 {
        let cases = &[(1000, 10), (0, 10)];
        if round % 2 == 0 {
            paced_text_n::<16, 2, 2048, false>(cases, round);
            paced_text_n::<16, 2, 2048, true>(cases, round);
        } else {
            paced_text_n::<16, 2, 2048, true>(cases, round);
            paced_text_n::<16, 2, 2048, false>(cases, round);
        }
    }
}

#[test]
#[ignore = "macOS comparison: paced text-fragment CPU at five rates"]
fn stream_rate_sweep() {
    for round in 0..4 {
        paced_text_n::<16, 2, 128, true>(
            &[
                (30, 10),
                (60, 10),
                (120, 10),
                (250, 10),
                (1000, 10),
                (0, 10),
            ],
            round,
        );
    }
}

fn paced_text_n<
    const BATCH: usize,
    const WAIT_MS: u64,
    const DELTAS: usize,
    const BUSY_POLL: bool,
>(
    cases: &[(u64, u64)],
    round: usize,
) {
    use std::{io::Cursor, time::Instant};
    struct Count(usize);
    impl Write for Count {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0 += data.len();
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    fn cpu_us() -> i128 {
        let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
        assert_eq!(
            unsafe { libc::getrusage(libc::RUSAGE_SELF, r.as_mut_ptr()) },
            0
        );
        let r = unsafe { r.assume_init() };
        let micros = |t: libc::timeval| i128::from(t.tv_sec) * 1_000_000 + i128::from(t.tv_usec);
        micros(r.ru_utime) + micros(r.ru_stime)
    }
    let mut sse =
        b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"word \"}\n\n".repeat(DELTAS);
    sse.extend_from_slice(b"data: {\"type\":\"response.completed\"}\n\n");
    let expected = "word ".repeat(DELTAS);
    {
        for &(rate, poll_ms) in cases
            .iter()
            .cycle()
            .skip(round % cases.len())
            .take(cases.len())
        {
            let tmp = Temp::new();
            let (mut runtime, session, mut view) = setup(&tmp.0);
            let turn = runtime.submit(session, 1, "paced", |_, _| Ok(())).unwrap();
            view.event(Kind::TurnStarted, "paced");
            let mut out = Count(0);
            view.draw(Phase::Running, None, &mut out).unwrap();
            out.0 = 0;
            let start = Instant::now();
            let before = cpu_us();
            let wire = &sse;
            let mut polls = 0u64;
            COMMIT_GROUPS.with(|g| g.set(0));
            assert!(
                !drive::<BATCH, WAIT_MS>(
                    &mut runtime,
                    (session, turn),
                    &mut view,
                    &mut out,
                    (
                        move |emit| {
                            let epoch = Instant::now();
                            let mut n = 0u64;
                            ovvu::chatgpt_plan::stream(Cursor::new(wire), |delta| {
                                n += 1;
                                if let Some(ns) = (n * 1_000_000_000).checked_div(rate) {
                                    let due = epoch + Duration::from_nanos(ns);
                                    std::thread::sleep(
                                        due.saturating_duration_since(Instant::now()),
                                    );
                                }
                                emit(delta)
                            })
                            .map(|_| Receipt::Legacy)
                        },
                        || panic!("unexpected cancellation")
                    ),
                    |_, saturated| {
                        polls += 1;
                        if !BUSY_POLL || !saturated {
                            std::thread::sleep(Duration::from_millis(poll_ms));
                        }
                        Ok(Some(Key::Idle))
                    },
                    || Ok((100, 24))
                )
                .unwrap()
            );
            let elapsed = start.elapsed();
            let cpu = cpu_us() - before;
            assert_eq!(runtime.phase(session).unwrap(), Phase::Idle);
            let mut count = 0;
            runtime
                .visit(session, |e| {
                    count += usize::from(e.kind == Kind::TextDelta);
                    Ok(())
                })
                .unwrap();
            assert_eq!(count, DELTAS);
            let messages = history_input(&mut runtime, session, "next").unwrap();
            assert!(
                matches!(messages.as_slice(),[(Role::User,a),(Role::Assistant,b),(Role::User,c)] if a=="paced" && b==&expected && c=="next")
            );
            println!(
                "paced round={round} batch={BATCH} wait_ms={WAIT_MS} busy_poll={BUSY_POLL} target_deltas_s={rate} poll_ms={poll_ms} deltas={DELTAS} elapsed_us={} cpu_us={cpu} input_polls={polls} commits={} ansi_bytes={} journal_bytes={}",
                elapsed.as_micros(),
                COMMIT_GROUPS.with(std::cell::Cell::get),
                out.0,
                fs::metadata(&tmp.0).unwrap().len()
            );
        }
    }
}

#[test]
fn inline_delta_roundtrips_exact_utf8_at_capacity_boundary() {
    assert!(std::mem::size_of::<Delta>() <= std::mem::size_of::<String>());
    for text in [
        "",
        "abc",
        "0123456789012345678901",
        "01234567890123456789012",
        "012345678901234567890123",
        "Привет 👋",
        "界界界界界界界界",
    ] {
        let d = Delta::new(text);
        assert_eq!(d.as_str(), text);
        assert_eq!(matches!(d, Delta::Inline { .. }), text.len() <= 22);
    }
}

#[test]
fn live_stream_commits_ordered_text_and_reuses_only_completed_context() {
    let tmp = Temp::new();
    let (mut runtime, session, mut view) = setup(&tmp.0);
    let turn = runtime.submit(session, 1, "first", |_, _| Ok(())).unwrap();
    view.event(Kind::TurnStarted, "first");
    let mut wire = Vec::new();
    assert!(
        !drive::<BATCH_SIZE, BATCH_WAIT_MS>(
            &mut runtime,
            (session, turn),
            &mut view,
            &mut wire,
            (
                |emit| {
                    emit("Hello")?;
                    emit(", world!").map(|_| Receipt::Legacy)
                },
                || panic!("unexpected cancellation")
            ),
            idle,
            || Ok((100, 24))
        )
        .unwrap()
    );
    assert_eq!(runtime.phase(session).unwrap(), Phase::Idle);
    let mut events = Vec::new();
    runtime
        .visit(session, |e| {
            events.push((e.kind, e.text.to_owned()));
            Ok(())
        })
        .unwrap();
    assert_eq!(
        events,
        vec![
            (Kind::TurnStarted, "first".into()),
            (Kind::TextDelta, "Hello".into()),
            (Kind::TextDelta, ", world!".into()),
            (Kind::TurnCompleted, "".into())
        ]
    );
    let messages = history_input(&mut runtime, session, "next").unwrap();
    assert!(
        matches!(messages.as_slice(),[(Role::User,a),(Role::Assistant,b),(Role::User,c)] if a=="first" && b=="Hello, world!" && c=="next")
    );
    assert!(!wire.is_empty());
    // A second completed turn on the same connection uses only its own journal.
    let other = Temp::new();
    let (mut second, id, _) = setup(&other.0);
    assert!(
        matches!(history_input(&mut second,id,"other").unwrap().as_slice(),[(Role::User,a)] if a=="other")
    );
}
#[test]
fn live_stream_loss_does_not_claim_terminal_or_permit_next_turn() {
    let tmp = Temp::new();
    let (mut runtime, session, mut view) = setup(&tmp.0);
    let turn = runtime.submit(session, 1, "first", |_, _| Ok(())).unwrap();
    view.event(Kind::TurnStarted, "first");
    drive::<BATCH_SIZE, BATCH_WAIT_MS>(
        &mut runtime,
        (session, turn),
        &mut view,
        &mut Vec::new(),
        (
            |emit| {
                emit("partial")?;
                Err(io::Error::other("fixture disconnected"))
            },
            || panic!("unexpected cancellation"),
        ),
        idle,
        || Ok((100, 24)),
    )
    .unwrap();
    assert_eq!(runtime.phase(session).unwrap(), Phase::Unresolved);
    assert!(
        runtime
            .submit(session, 2, "next", |_, _| panic!("must not dispatch"))
            .is_err()
    );
    let mut kinds = Vec::new();
    runtime
        .visit(session, |e| {
            kinds.push(e.kind);
            Ok(())
        })
        .unwrap();
    assert_eq!(kinds, [Kind::TurnStarted, Kind::TextDelta]);
    runtime.close(session).unwrap();
    let reopened = runtime.open(&tmp.0).unwrap();
    assert_eq!(runtime.phase(reopened).unwrap(), Phase::Unresolved);
}
#[test]
fn fatal_local_stream_errors_interrupt_and_join_before_return() {
    // The worker is blocked independently of the delta channel. Dropping
    // just the receiver cannot release it. Timeout is a bounded test
    // failure oracle, not the cleanup mechanism.
    for fault in 0..5 {
        let tmp = Temp::new();
        let (mut runtime, session, mut view) = setup(&tmp.0);
        let turn = runtime.submit(session, 1, "first", |_, _| Ok(())).unwrap();
        view.event(Kind::TurnStarted, "first");
        let (release, blocked) = mpsc::sync_channel::<()>(1);
        let (ready, entered) = mpsc::sync_channel::<()>(1);
        let interrupted = std::cell::Cell::new(0);
        let joined = std::sync::atomic::AtomicBool::new(false);
        let fail_output = std::cell::Cell::new(false);
        struct Output<'a>(&'a std::cell::Cell<bool>);
        impl Write for Output<'_> {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                if self.0.get() {
                    return Err(io::Error::other("ANSI fault"));
                }
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut first = true;
        let done = &joined;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drive::<BATCH_SIZE, BATCH_WAIT_MS>(
                &mut runtime,
                (session, turn),
                &mut view,
                &mut Output(&fail_output),
                (
                    move |emit| {
                        ready.send(()).unwrap();
                        if fault == 3 {
                            emit(&"x".repeat(MAX_PAYLOAD + 1))?;
                        }
                        let released = blocked.recv_timeout(Duration::from_secs(2)).is_ok();
                        done.store(released, Ordering::SeqCst);
                        Ok(Receipt::Legacy)
                    },
                    || {
                        interrupted.set(interrupted.get() + 1);
                        release.try_send(()).unwrap();
                    },
                ),
                |_, _| {
                    if std::mem::take(&mut first) {
                        entered.recv_timeout(Duration::from_secs(2)).unwrap();
                        match fault {
                            0 => return Err(io::Error::other("input fault")),
                            1 => panic!("input panic"),
                            2 => {
                                fail_output.set(true);
                                return Ok(Some(Key::PageUp));
                            }
                            _ => {}
                        }
                    }
                    idle(&mut String::new(), false)
                },
                || {
                    if fault == 4 {
                        Err(io::Error::other("geometry fault"))
                    } else if fault == 2 {
                        Ok((99, 24))
                    } else {
                        Ok((100, 24))
                    }
                },
            )
        }));
        if fault == 1 {
            assert!(result.is_err());
        } else {
            let err = result.unwrap().unwrap_err();
            match fault {
                0 => assert_eq!(err.to_string(), "input fault"),
                2 => assert_eq!(err.to_string(), "ANSI fault"),
                4 => assert_eq!(err.to_string(), "geometry fault"),
                _ => {}
            }
        }
        assert_eq!(interrupted.get(), 1, "fault {fault}");
        assert!(joined.load(Ordering::SeqCst), "fault {fault}");
        assert_eq!(runtime.phase(session).unwrap(), Phase::Unresolved);
        let mut kinds = Vec::new();
        runtime
            .visit(session, |e| {
                kinds.push(e.kind);
                Ok(())
            })
            .unwrap();
        assert_eq!(kinds, [Kind::TurnStarted]);
        runtime.close(session).unwrap();
        let reopened = runtime.open(&tmp.0).unwrap();
        assert_eq!(runtime.phase(reopened).unwrap(), Phase::Unresolved);
    }
}

#[test]
fn live_local_cancel_is_durable_and_not_remote_confirmation() {
    let tmp = Temp::new();
    let (mut runtime, session, mut view) = setup(&tmp.0);
    let turn = runtime.submit(session, 1, "first", |_, _| Ok(())).unwrap();
    view.event(Kind::TurnStarted, "first");
    let before_cancel = fs::metadata(&tmp.0).unwrap().len() as usize;
    let (release, blocked) = mpsc::sync_channel::<()>(1);
    let mut first = true;
    drive::<BATCH_SIZE, BATCH_WAIT_MS>(
        &mut runtime,
        (session, turn),
        &mut view,
        &mut Vec::new(),
        (
            move |emit| {
                blocked
                    .recv_timeout(Duration::from_secs(2))
                    .map_err(io::Error::other)?;
                emit("not a confirmed remote cancellation").map(|_| Receipt::Legacy)
            },
            || {
                // Check the persisted file before releasing the blocked worker.
                // Runtime owns the exclusive lock. Inspect only the raw
                // final V1 empty frame here; validate CRC/replay below.
                let bytes = fs::read(&tmp.0).unwrap();
                let frame = &bytes[before_cancel..];
                assert_eq!(frame.len(), 32);
                assert_eq!(frame[..4], [0; 4]);
                assert_eq!(frame[4..6], (Kind::CancelRequested as u16).to_le_bytes());
                release.try_send(()).unwrap();
            },
        ),
        |_, _| {
            if std::mem::take(&mut first) {
                Ok(Some(Key::Cancel))
            } else {
                idle(&mut String::new(), false)
            }
        },
        || Ok((100, 24)),
    )
    .unwrap();
    assert_eq!(runtime.phase(session).unwrap(), Phase::Unresolved);
    let mut kinds = Vec::new();
    runtime
        .visit(session, |e| {
            kinds.push(e.kind);
            Ok(())
        })
        .unwrap();
    assert_eq!(kinds, [Kind::TurnStarted, Kind::CancelRequested]);
    runtime.close(session).unwrap();
    let reopened = runtime.open(&tmp.0).unwrap();
    assert_eq!(runtime.phase(reopened).unwrap(), Phase::Unresolved);
}
#[test]
fn history_excludes_failed_turn_and_refuses_unrelated_or_oversize_input() {
    let tmp = Temp::new();
    let (mut runtime, session, _) = setup(&tmp.0);
    let turn = runtime.submit(session, 1, "failed", |_, _| Ok(())).unwrap();
    runtime
        .receive(turn, 2, ProviderEvent::Delta("partial"))
        .unwrap();
    runtime
        .receive(turn, 3, ProviderEvent::Terminal(Outcome::Failed))
        .unwrap();
    assert!(
        matches!(history_input(&mut runtime,session,"next").unwrap().as_slice(),[(Role::User,a)] if a=="next")
    );
    assert!(history_input(&mut runtime, session, &"x".repeat(MAX_PAYLOAD + 1)).is_err());
}

#[cfg(not(feature = "fixtures"))]
#[test]
fn ordinary_project_prompt_does_not_require_mode_prefix() {
    assert_eq!(tool_prompt("  Run pwd  ", "/agent "), "  Run pwd  ");
    assert_eq!(tool_prompt("/agent Run pwd  ", "/agent "), "Run pwd");
    assert_eq!(tool_prompt("/memory recall  ", "/memory "), "recall");
}
