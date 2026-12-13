//! Explicit single-session live ChatGPT text TUI. The core owns the journal;
//! the scoped transport worker owns one request and cannot mutate UI or core.
//! No tools, implicit history import, fallback, detached inference or retries.
use super::*;
use keys::Key;
#[cfg(all(test, unix, feature = "chatgpt-plan"))]
use ovvu::chatgpt_plan::Role;
#[cfg(all(unix, feature = "chatgpt-plan"))]
use ovvu::chatgpt_plan::live::Connection;
#[cfg(all(unix, feature = "chatgpt-plan"))]
use ovvu::{journal::MAX_DELTA_BATCH, runtime::TurnId};
#[cfg(all(unix, feature = "chatgpt-plan"))]
use std::sync::mpsc::{self, TryRecvError};

#[cfg(all(unix, feature = "chatgpt-plan"))]
const BATCH_WAIT_MS: u64 = 2;
#[cfg(all(unix, feature = "chatgpt-plan"))]
const BATCH_SIZE: usize = MAX_DELTA_BATCH;

#[cfg(all(test, unix, feature = "chatgpt-plan"))]
std::thread_local! {
    static COMMIT_GROUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(all(unix, feature = "chatgpt-plan"))]
fn stamp() -> io::Result<u64> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_millis(),
    )
    .map_err(io::Error::other)
}

#[cfg(all(test, unix, feature = "chatgpt-plan"))]
#[path = "history_reference.rs"]
mod history_reference;
#[cfg(all(test, unix, feature = "chatgpt-plan"))]
use history_reference::history_input;

struct View<'a> {
    screen: Screen,
    transcript: Transcript,
    editor: Editor,
    shell: Shell,
    history: u64,
    model: &'a str,
}
impl View<'_> {
    fn replay(&mut self, runtime: &mut Runtime, session: SessionId) -> io::Result<()> {
        if self.history == 0 {
            editor_replay(
                &mut self.screen,
                &mut self.transcript,
                runtime,
                session,
                &self.shell,
            )?;
        } else {
            let first = self.history;
            self.history = editor_history_at(
                &mut self.screen,
                &mut self.transcript,
                runtime,
                session,
                &self.shell,
                |_| first,
            )?;
        }
        Ok(())
    }
    fn scroll(&mut self, runtime: &mut Runtime, session: SessionId, key: Key) -> io::Result<bool> {
        let region = conversation_region(&self.screen, self.shell.detail);
        let page = (region.1 - region.0) as u64;
        let (up, step) = match key {
            Key::PageUp => (true, page),
            Key::PageDown => (false, page),
            Key::WheelUp => (true, 3),
            Key::WheelDown => (false, 3),
            Key::Latest => {
                if self.history == 0 {
                    return Ok(false);
                }
                self.history = 0;
                self.replay(runtime, session)?;
                return Ok(true);
            }
            _ => return Ok(false),
        };
        let anchor = self.history;
        if !up && anchor == 0 {
            return Ok(false);
        }
        if up && anchor == 1 {
            return Ok(false);
        }
        self.history = editor_history_at(
            &mut self.screen,
            &mut self.transcript,
            runtime,
            session,
            &self.shell,
            |latest| {
                let first = if anchor == 0 { latest } else { anchor };
                if up {
                    first.saturating_sub(step)
                } else {
                    first.saturating_add(step)
                }
            },
        )?;
        Ok(true)
    }
    #[cfg(all(unix, feature = "chatgpt-plan"))]
    fn event(&mut self, kind: Kind, text: &str) {
        // Historical rows are anchored to their absolute logical row, not
        // their distance from a growing tail. Commits continue independently.
        if self.history != 0 {
            return;
        }
        let region = conversation_region(&self.screen, self.shell.detail);
        self.transcript
            .push_offset(&mut self.screen, region, kind, text, self.shell.detail);
    }
    fn resize(
        &mut self,
        runtime: &mut Runtime,
        session: SessionId,
        geometry: (usize, usize),
    ) -> io::Result<bool> {
        if self.screen.size() == geometry {
            return Ok(false);
        }
        self.screen.resize(geometry.0, geometry.1)?;
        self.history = 0;
        self.replay(runtime, session)?;
        Ok(true)
    }
    fn draw(&mut self, phase: Phase, notice: Option<&str>, out: &mut impl Write) -> io::Result<()> {
        let quiet = self.shell.detail == Detail::Compact;
        self.editor.paint_mode(&mut self.screen, quiet);
        let (w, h) = self.screen.size();
        let pad = composer::padding(w);
        self.screen.clear_row(h - 1);
        let status = match phase {
            Phase::Idle if self.history != 0 => "History",
            Phase::Idle => "^P Help",
            Phase::Running if self.history != 0 => "History / Esc stop",
            Phase::Running => "Working / Esc stop",
            Phase::Cancelling => "Closing stream locally",
            Phase::Unresolved => "Unresolved / ^Q quit",
            _ => "Unexpected state",
        };
        let status = notice.unwrap_or(status);
        let room = w - 2 * pad;
        let style = if notice.is_some() || phase == Phase::Unresolved {
            Style::Warning
        } else {
            Style::Muted
        };
        let status = &status[..status.len().min(room)];
        let right = w - pad - status.len();
        self.screen.paint(h - 1, right, status, style);
        let plan = if self.model.is_empty() {
            "Offline / no provider"
        } else {
            " / ChatGPT"
        };
        let left_room = right.saturating_sub(pad + 2);
        if left_room > plan.len() {
            let model = &self.model[..self.model.len().min(left_room - plan.len())];
            self.screen.paint(h - 1, pad, model, Style::Heading);
            self.screen
                .paint(h - 1, pad + model.len(), plan, Style::Muted);
        }
        self.screen.draw(out)?;
        Ok(())
    }
}

// Keep short UTF-8 fragments in the existing one-slot handoff. No
// returned-buffer queue, retained pool, or change to durable frame boundaries.
#[cfg(all(unix, feature = "chatgpt-plan"))]
enum Delta {
    Inline { len: u8, bytes: [u8; 22] },
    Heap(Box<str>),
}
#[cfg(all(unix, feature = "chatgpt-plan"))]
impl Delta {
    const EMPTY: Self = Self::Inline {
        len: 0,
        bytes: [0; 22],
    };
    fn new(text: &str) -> Self {
        if text.len() <= 22 {
            let mut bytes = [0; 22];
            bytes[..text.len()].copy_from_slice(text.as_bytes());
            Self::Inline {
                len: text.len() as u8,
                bytes,
            }
        } else {
            Self::Heap(text.into())
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => usize::from(*len),
            Self::Heap(text) => text.len(),
        }
    }
    fn as_str(&self) -> &str {
        match self {
            Self::Inline { len, bytes } => std::str::from_utf8(&bytes[..usize::from(*len)])
                .expect("inline UTF-8 copied from str"),
            Self::Heap(text) => text,
        }
    }
}

// One scoped worker and one bounded handoff. No detached work. The UI
// alone commits deltas, and never claims cancellation from dropping a stream.
#[cfg(all(unix, feature = "chatgpt-plan"))]
fn drive<const BATCH: usize, const WAIT_MS: u64>(
    runtime: &mut Runtime,
    (session, turn): (SessionId, TurnId),
    view: &mut View<'_>,
    out: &mut impl Write,
    (generate, mut interrupt): (
        impl FnOnce(&mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<()> + Send,
        impl FnMut(),
    ),
    mut input: impl FnMut(&mut String, bool) -> io::Result<Option<Key>>,
    mut geometry: impl FnMut() -> io::Result<(usize, usize)>,
) -> io::Result<bool> {
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel::<Delta>(1);
        let worker = std::thread::Builder::new()
            .name("ovvu-text".into())
            .spawn_scoped(scope, move || {
                generate(&mut |text| {
                    if text.is_empty() {
                        return Ok(());
                    }
                    tx.send(Delta::new(text))
                        .map_err(|_| io::Error::other("local stream closed"))
                })
            })?;
        let mut rx = Some(rx);
        let mut quit = false;
        let mut scratch = String::new();
        loop {
            let mut dirty = false;
            let mut disconnected = false;
            let mut saturated = false;
            if let Some(receiver) = rx.as_ref() {
                // The first event must already be available. A short group
                // deadline can collect adjacent arrivals without increasing
                // the one-slot channel. Keep the 16-event pulse budget and
                // stop after 64 KiB (one final whole event may cross it).
                let mut remaining = 16;
                while remaining != 0 {
                    let mut owned: [Delta; BATCH] = std::array::from_fn(|_| Delta::EMPTY);
                    let mut times = [0; BATCH];
                    let (mut n, mut bytes) = (0, 0usize);
                    let mut deadline: Option<std::time::Instant> = None;
                    while n < BATCH.min(remaining) && bytes < 64 * 1024 {
                        let ready = receiver.try_recv().or_else(|e| {
                            if e != TryRecvError::Empty || WAIT_MS == 0 {
                                return Err(e);
                            }
                            let Some(deadline) = deadline else {
                                return Err(e);
                            };
                            receiver
                                .recv_timeout(
                                    deadline.saturating_duration_since(std::time::Instant::now()),
                                )
                                .map_err(|e| match e {
                                    mpsc::RecvTimeoutError::Timeout => TryRecvError::Empty,
                                    mpsc::RecvTimeoutError::Disconnected => {
                                        TryRecvError::Disconnected
                                    }
                                })
                        });
                        match ready {
                            Ok(text) => {
                                if n == 0 && WAIT_MS != 0 {
                                    deadline = Some(
                                        std::time::Instant::now() + Duration::from_millis(WAIT_MS),
                                    );
                                }
                                times[n] = stamp()?;
                                bytes += text.len();
                                owned[n] = text;
                                n += 1;
                            }
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => {
                                disconnected = true;
                                break;
                            }
                        }
                    }
                    if n == 1 {
                        runtime.receive(turn, times[0], ProviderEvent::Delta(owned[0].as_str()))?;
                    } else if n > 1 {
                        let records: [(u64, &str); BATCH] =
                            std::array::from_fn(|i| (times[i], owned[i].as_str()));
                        runtime.receive_deltas(turn, &records[..n])?;
                    }
                    #[cfg(all(test, unix, feature = "chatgpt-plan"))]
                    if n != 0 {
                        COMMIT_GROUPS.with(|g| g.set(g.get() + 1));
                    }
                    for text in &owned[..n] {
                        view.event(Kind::TextDelta, text.as_str());
                    }
                    dirty |= n != 0;
                    remaining -= n;
                    // A producer may refill the channel during sync_data.
                    // Check again after a nonempty commit before waiting for input.
                    if n == 0 || disconnected {
                        break;
                    }
                }
                saturated = remaining == 0;
            } else if worker.is_finished() {
                disconnected = true;
            }
            if disconnected {
                break;
            }
            if dirty && view.history == 0 {
                view.draw(runtime.phase(session)?, None, out)?;
            }
            let key = input(&mut scratch, saturated)?;
            if let Some(key) = key
                && view.scroll(runtime, session, key)?
            {
                view.draw(runtime.phase(session)?, None, out)?;
            }
            if matches!(key, None | Some(Key::Quit | Key::Cancel)) {
                quit |= matches!(key, None | Some(Key::Quit));
                if rx.is_some() {
                    runtime.cancel(turn, stamp()?, |_| {
                        // Journal-first. Stop the handoff and the scoped transport
                        // only after cancellation intent is durable.
                        rx.take();
                        interrupt();
                        Ok(())
                    })?;
                    view.event(Kind::CancelRequested, "");
                    view.draw(Phase::Cancelling, None, out)?;
                }
            }
            if quit {
                // No further input after quit or EOF. The owned worker is
                // joined below; a dropped receiver unblocks its handoff.
                break;
            }
            if view.resize(runtime, session, geometry()?)? {
                view.draw(runtime.phase(session)?, None, out)?;
            }
        }
        let stopped = rx.is_none();
        let completed = worker.join().is_ok_and(|r| r.is_ok());
        if !stopped && completed {
            runtime.receive(turn, stamp()?, ProviderEvent::Terminal(Outcome::Completed))?;
            view.event(Kind::TurnCompleted, "");
            view.draw(Phase::Idle, None, out)?;
        } else {
            runtime.receive(turn, stamp()?, ProviderEvent::Lost)?;
            // Transport closure, HTTP failure and local cancellation are not
            // confirmed remote terminal outcomes. No retry or next request.
            view.replay(runtime, session)?;
            view.draw(Phase::Unresolved, None, out)?;
        }
        Ok(quit)
    })
}

pub(super) fn run(path: &Path, selection: Option<(&Path, &str)>, reopen: bool) -> io::Result<()> {
    let (w, h) = terminal::Terminal::size()?;
    #[cfg(all(unix, feature = "chatgpt-plan"))]
    let mut connection = selection
        .map(|(profile, model)| Connection::open(profile, model))
        .transpose()?;
    #[cfg(not(all(unix, feature = "chatgpt-plan")))]
    if selection.is_some() {
        return Err(io::Error::other("ChatGPT provider is not compiled in"));
    }
    let model = selection.map_or("", |(_, model)| model);
    if selection.is_some() {
        eprintln!(
            "Using ChatGPT plan. Completed turns from the selected journal are sent with each prompt. Manage usage: https://chatgpt.com/settings/usage"
        );
    }
    let _terminal = terminal::Terminal::enter()?;
    let mut runtime = Runtime::default();
    let session = if reopen {
        runtime.open(path)?
    } else {
        runtime.create_draft(path)?
    };
    #[cfg(all(unix, feature = "chatgpt-plan"))]
    if reopen && runtime.phase(session)? != Phase::Idle {
        connection.take();
    }
    let mut view = View {
        screen: Screen::new(w, h)?,
        transcript: Transcript::default(),
        editor: Editor::default(),
        shell: Shell {
            detail: Detail::Compact,
            ..Default::default()
        },
        history: 0,
        model,
    };
    view.shell.path(session, path);
    let mut out = terminal::output();
    let mut scratch = String::new();
    view.replay(&mut runtime, session)?;
    view.draw(runtime.phase(session)?, None, &mut out)?;
    loop {
        let key = if terminal::Terminal::wait_idle(view.screen.size(), None)? {
            keys::read_with(&mut terminal::Terminal::read_byte, &mut scratch)?
        } else {
            Some(Key::Idle)
        };
        if matches!(key, None | Some(Key::Quit)) {
            break;
        }
        let resized = view.resize(&mut runtime, session, terminal::Terminal::size()?)?;
        let phase = runtime.phase(session)?;
        let mut notice = None;
        match key.expect("key") {
            Key::Idle | Key::Ignore if !resized => continue,
            Key::Idle | Key::Ignore => {}
            Key::Details => {
                view.shell.detail = if view.shell.detail == Detail::Compact {
                    Detail::Full
                } else {
                    Detail::Compact
                };
                view.history = 0;
                view.replay(&mut runtime, session)?;
            }
            k @ (Key::PageUp | Key::PageDown | Key::WheelUp | Key::WheelDown | Key::Latest) => {
                if !view.scroll(&mut runtime, session, k)? && !resized {
                    continue;
                }
            }
            Key::Palette => {
                let top = composer::top(view.screen.size().1);
                for row in top..view.screen.size().1 - 1 {
                    view.screen.clear_row(row);
                }
                let pad = composer::padding(view.screen.size().0);
                composer::divider(&mut view.screen, "Help");
                for (i, line) in [
                    if selection.is_some() {
                        "Enter send / Ctrl+J newline"
                    } else {
                        "No provider / Ctrl+J newline"
                    },
                    "Wheel/PgUp/PgDn history / Ctrl+End latest",
                    "Ctrl+T details / Esc stop / Ctrl+Q quit",
                ]
                .iter()
                .enumerate()
                {
                    view.screen.paint(top + i, pad, line, Style::Muted);
                }
                editor_footer(&mut view.screen, "Esc back", Style::Muted);
                view.screen.draw(&mut out)?;
                loop {
                    if !terminal::Terminal::wait_idle(view.screen.size(), None)? {
                        break;
                    }
                    match keys::read_with(&mut terminal::Terminal::read_byte, &mut scratch)? {
                        None | Some(Key::Quit) => return runtime.close(session),
                        Some(Key::Cancel | Key::Palette) => break,
                        _ if terminal::Terminal::size()? != view.screen.size() => break,
                        _ => {}
                    }
                }
                view.resize(&mut runtime, session, terminal::Terminal::size()?)?;
            }
            Key::Enter if selection.is_none() => {
                notice = Some("No provider selected; use tui-chatgpt");
            }
            #[cfg(all(unix, feature = "chatgpt-plan"))]
            Key::Enter if phase == Phase::Idle && !view.editor.text().trim().is_empty() => {
                let selected = connection
                    .as_mut()
                    .ok_or_else(|| io::Error::other("connection scope closed"))?;
                let prepared = selected.prepare_history(view.editor.text(), |visitor| {
                    runtime.visit(session, visitor)
                });
                match prepared {
                    Err(_) => notice = Some("Cannot prepare request; check profile/budget"),
                    Ok(request) => {
                        let interrupt = request.interrupt();
                        // The live projection is already current unless
                        // the user is browsing a historical page.
                        if view.history != 0 {
                            view.history = 0;
                            view.replay(&mut runtime, session)?;
                        }
                        // Durable submit precedes thread creation and network send.
                        let turn =
                            runtime.submit(session, stamp()?, view.editor.text(), |_, _| Ok(()))?;
                        let region = conversation_region(&view.screen, view.shell.detail);
                        view.transcript.push_offset(
                            &mut view.screen,
                            region,
                            Kind::TurnStarted,
                            view.editor.text(),
                            view.shell.detail,
                        );
                        view.editor.clear();
                        view.draw(Phase::Running, None, &mut out)?;
                        if drive::<BATCH_SIZE, BATCH_WAIT_MS>(
                            &mut runtime,
                            (session, turn),
                            &mut view,
                            &mut out,
                            (move |emit| request.generate(emit), interrupt),
                            |scratch, saturated| {
                                if saturated {
                                    keys::read_with(
                                        &mut terminal::Terminal::read_ready_stream_byte,
                                        scratch,
                                    )
                                } else {
                                    keys::read_with(
                                        &mut terminal::Terminal::read_stream_byte,
                                        scratch,
                                    )
                                }
                            },
                            terminal::Terminal::size,
                        )? {
                            break;
                        }
                    }
                }
            }
            Key::Text(b) if phase == Phase::Idle => {
                if view
                    .editor
                    .insert(char::from(b).encode_utf8(&mut [0; 4]))
                    .is_err()
                {
                    notice = Some("Draft limit");
                }
            }
            Key::Unicode | Key::Paste if phase == Phase::Idle => {
                if view.editor.insert(&scratch).is_err() {
                    notice = Some("Draft limit");
                }
            }
            k if phase == Phase::Idle => {
                let edit = match k {
                    Key::Newline => "newline",
                    Key::Left => "left",
                    Key::Right => "right",
                    Key::Up => "up",
                    Key::Down => "down",
                    Key::Home => "home",
                    Key::End => "end",
                    Key::Backspace => "backspace",
                    Key::Delete => "delete",
                    Key::Clear => "clear",
                    _ => "",
                };
                if !edit.is_empty() && view.editor.edit(edit).is_err() {
                    notice = Some("Draft limit");
                }
            }
            _ => {}
        }
        let phase = runtime.phase(session)?;
        #[cfg(all(unix, feature = "chatgpt-plan"))]
        if phase == Phase::Unresolved {
            // No further turn is admitted. Worker has joined, so release the
            // scoped Agent, token and profile lock; keep the local journal/UI.
            connection.take();
        }
        view.draw(phase, notice, &mut out)?;
    }
    runtime.close(session)
}

#[cfg(all(test, unix, feature = "chatgpt-plan"))]
mod tests {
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
    fn setup(path: &Path) -> (Runtime, SessionId, View<'static>) {
        let mut runtime = Runtime::default();
        let session = runtime.create(path).unwrap();
        let mut view = View {
            screen: Screen::new(100, 24).unwrap(),
            transcript: Transcript::default(),
            editor: Editor::default(),
            shell: Shell {
                detail: Detail::Compact,
                ..Default::default()
            },
            history: 0,
            model: "gpt-6-luna",
        };
        view.shell.path(session, path);
        view.replay(&mut runtime, session).unwrap();
        (runtime, session, view)
    }
    fn idle(_: &mut String, _: bool) -> io::Result<Option<Key>> {
        std::thread::sleep(Duration::from_millis(1));
        Ok(Some(Key::Idle))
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

    fn paced_text_round<const BATCH: usize, const WAIT_MS: u64>(
        cases: &[(u64, u64)],
        round: usize,
    ) {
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
            let micros =
                |t: libc::timeval| i128::from(t.tv_sec) * 1_000_000 + i128::from(t.tv_usec);
            micros(r.ru_utime) + micros(r.ru_stime)
        }
        let mut sse = b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"word \"}\n\n"
            .repeat(DELTAS);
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
                        emit(", world!")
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
                    emit("not a confirmed remote cancellation")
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
}

#[cfg(all(test, not(feature = "fixtures")))]
#[test]
fn offline_startup_frame_matches_native_key_oracle() {
    let path = std::env::temp_dir().join(format!("ovvu-offline-startup-{}", std::process::id()));
    let mut runtime = Runtime::default();
    let session = runtime.create_draft(&path).unwrap();
    let mut view = View {
        screen: Screen::new(120, 40).unwrap(),
        transcript: Transcript::default(),
        editor: Editor::default(),
        shell: Shell {
            detail: Detail::Compact,
            ..Default::default()
        },
        history: 0,
        model: "",
    };
    view.shell.path(session, &path);
    view.replay(&mut runtime, session).unwrap();
    let mut wire = Vec::new();
    view.draw(Phase::Idle, None, &mut wire).unwrap();
    assert!(wire.windows(b"^P Help".len()).any(|x| x == b"^P Help"));
    view.editor.insert("z").unwrap();
    view.draw(Phase::Idle, None, &mut wire).unwrap();
    let marker = b"\x1b[37;7H\x1b[0;90mz";
    assert!(wire.windows(marker.len()).any(|x| x == marker));
    runtime.close(session).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"LOGVYR\x01\0");
    std::fs::remove_file(path).unwrap();
}
