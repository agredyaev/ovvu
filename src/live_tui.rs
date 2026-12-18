//! Explicit single-session live text TUI. The core owns the journal;
//! the scoped transport worker owns one request and cannot mutate UI or core.
//! No tools, implicit history import, fallback, detached inference or retries.
#[cfg(all(unix, feature = "chatgpt-plan", not(feature = "fixtures")))]
#[path = "live_children.rs"]
mod children;
use super::live_provider::TextConnection;
#[cfg(unix)]
use super::live_provider::TextRequest;
use super::*;
use keys::Key;
#[cfg(all(test, unix, feature = "chatgpt-plan"))]
use ovvu::chatgpt_plan::Role;
#[cfg(unix)]
use ovvu::{
    journal::MAX_DELTA_BATCH,
    runtime::{ProviderEvent, TurnId},
};
#[cfg(unix)]
use std::sync::mpsc::{self, TryRecvError};

#[cfg(unix)]
const BATCH_WAIT_MS: u64 = 2;
#[cfg(unix)]
const BATCH_SIZE: usize = MAX_DELTA_BATCH;

#[cfg(all(test, unix, feature = "chatgpt-plan"))]
std::thread_local! {
    static COMMIT_GROUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(unix)]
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

// Presentation only; the journal continues to receive every admitted delta.
// Keep no second answer buffer and no background clock.
#[derive(Clone, Copy)]
struct PendingPresentation {
    turn: ovvu::runtime::TurnId,
    started: std::time::Instant,
}
impl PendingPresentation {
    fn visible(self, event: &journal::Event<'_>) -> bool {
        event.sequence < self.turn.start_sequence() || event.kind != Kind::TextDelta
    }
}

struct View {
    screen: Screen,
    transcript: Transcript,
    editor: Editor,
    shell: Shell,
    history: u64,
    cursor: ovvu::transcript::HistoryCursor,
    model: Option<std::sync::Arc<str>>,
    effort: Option<ovvu::runtime::Effort>,
    failure: Option<String>,
    pending: Option<PendingPresentation>,
}
// Operation-local lower bound, not a row index. A compact TurnStarted
// resets parser state and begins a fresh row. Every later TurnStarted
// advances at least one row. A source LF immediately after printable ASCII
// other than a backtick cannot be an exact closer, even across delta splits.
// Count only these proven advances; never count a potential fence closer.
// Once a complete viewport has been displaced, the omitted prefix is invisible.
#[derive(Default)]
struct Tail {
    start: Option<u64>,
    proven: Option<u64>,
    advances: usize,
}

impl Tail {
    const MIN_BYTES: u64 = 64 * 1024;

    fn visit(
        &self,
        runtime: &mut Runtime,
        session: SessionId,
        visitor: &mut dyn FnMut(journal::Event<'_>) -> io::Result<()>,
    ) -> io::Result<u64> {
        let first = self.proven.unwrap_or(0);
        runtime.visit(session, |event| {
            if event.sequence >= first {
                visitor(event)?;
            }
            Ok(())
        })
    }

    fn observe(&mut self, event: &journal::Event<'_>, height: usize) {
        if event.kind == Kind::TurnStarted {
            if self.start.is_none() || self.advances >= height {
                self.start = Some(event.sequence);
                self.advances = 0;
            } else {
                self.advances += 1;
            }
        }
        if self.start.is_none() {
            return;
        }
        if self.advances >= height {
            self.proven = self.start;
            return;
        }
        if matches!(
            event.kind,
            Kind::TurnStarted | Kind::TextDelta | Kind::User | Kind::Assistant
        ) && event.text.as_bytes().contains(&b'\n')
        {
            self.advances += event
                .text
                .as_bytes()
                .windows(2)
                .filter(|pair| {
                    pair[1] == b'\n' && (b' '..=b'~').contains(&pair[0]) && pair[0] != b'`'
                })
                .take(height - self.advances)
                .count();
        }
        if self.advances >= height {
            self.proven = self.start;
        }
    }
}

// Notices are navigation or progress, not errors. Only explicit failures
// and unresolved turns receive warning styling.
fn footer_status<'a>(
    phase: Phase,
    default: &'a str,
    notice: Option<&'a str>,
    failure: Option<&'a str>,
) -> (&'a str, Style) {
    if let Some(notice) = notice {
        return (notice, Style::Muted);
    }
    if let Some(failure) = failure {
        return (failure, Style::Warning);
    }
    (
        default,
        if phase == Phase::Unresolved {
            Style::Warning
        } else {
            Style::Muted
        },
    )
}

#[cfg(unix)]
fn failure_label(stage: &str, error: &io::Error) -> String {
    // Do not display arbitrary provider bodies, paths, credentials or control
    // bytes. Known adapter messages and numeric HTTP statuses are sufficient
    // for the next recovery step.
    let raw = error.to_string();
    let status = ["Responses HTTP ", "HTTPS HTTP ", "Claude HTTP "]
        .iter()
        .find_map(|prefix| raw.strip_prefix(prefix))
        .and_then(|tail| tail.split(|c: char| !c.is_ascii_digit()).next())
        .filter(|s| s.len() == 3 && s.parse::<u16>().is_ok_and(|n| (100..=599).contains(&n)));
    if let Some(status) = status {
        return format!("{stage}: HTTP {status}");
    }
    let reason = match raw.as_str() {
        "profile is already in use" => "profile in use; close other OVVU",
        "profile not configured" | "profile credentials missing" => {
            "sign-in required; Ctrl+O Providers"
        }
        "unsafe credential file"
        | "credential file must be owner-only"
        | "unsafe profile binding" => "unsafe credential permissions",
        "model not in account catalog" => "model unavailable; Ctrl+K",
        "empty model catalog" => "empty model catalog",
        "invalid model choice catalog" | "invalid Claude model catalog" => "invalid model catalog",
        "OAuth refresh not confirmed; credentials preserved; no automatic retry" => {
            "OAuth refresh failed"
        }
        "HTTPS GET failed" => "HTTPS connection failed",
        "unexpected HTTPS response status" => "HTTPS request rejected",
        "Responses request failed; no automatic retry"
        | "Claude request failed; no automatic retry" => "transport failed; no retry",
        _ => match error.kind() {
            io::ErrorKind::PermissionDenied => "permission denied",
            io::ErrorKind::NotFound => "file not found",
            io::ErrorKind::TimedOut => "timed out",
            io::ErrorKind::ConnectionRefused => "connection refused",
            io::ErrorKind::UnexpectedEof => "unexpected end of stream",
            io::ErrorKind::InvalidData => "invalid data",
            _ => "request or local validation failed",
        },
    };
    format!("{stage}: {reason}")
}

impl View {
    fn hidden(&self, session: SessionId) -> Option<PendingPresentation> {
        self.pending.filter(|p| p.turn.session() == session)
    }

    fn finish_presentation(&mut self, runtime: &mut Runtime, session: SessionId) -> io::Result<()> {
        if self.hidden(session).is_some() {
            self.pending = None;
            self.cursor = Default::default();
            self.replay(runtime, session)?;
        }
        Ok(())
    }

    fn open_history(&mut self, runtime: &mut Runtime, path: &Path) -> io::Result<SessionId> {
        self.open_history_mode::<true>(runtime, path)
    }

    fn open_history_mode<const SUFFIX: bool>(
        &mut self,
        runtime: &mut Runtime,
        path: &Path,
    ) -> io::Result<SessionId> {
        self.cursor = Default::default();
        let region = conversation_region(&self.screen, self.shell.detail);
        // File size is only a performance hint, not an admission or integrity
        // check. Small or full-detail histories keep the original fused path.
        let session = if SUFFIX
            && self.shell.detail == Detail::Compact
            && std::fs::metadata(path).is_ok_and(|m| m.len() >= Tail::MIN_BYTES)
        {
            let mut tail = Tail::default();
            let height = region.1 - region.0;
            let session = runtime.open_projected(path, |event| {
                tail.observe(&event, height);
                Ok(())
            })?;
            if let Err(e) =
                self.transcript
                    .replay(&mut self.screen, region, self.shell.detail, |visitor| {
                        tail.visit(runtime, session, visitor)
                    })
            {
                runtime.close(session)?;
                return Err(e);
            }
            session
        } else {
            self.transcript
                .replay(&mut self.screen, region, self.shell.detail, |visitor| {
                    runtime.open_projected(path, visitor)
                })?
        };
        self.shell.path(session, path);
        editor_header(&mut self.screen, runtime, session, &self.shell);
        if self.shell.detail == Detail::Full {
            composer::divider(&mut self.screen, "");
        }
        self.transcript
            .finish(&mut self.screen, region, self.shell.detail);
        Ok(session)
    }

    fn replay(&mut self, runtime: &mut Runtime, session: SessionId) -> io::Result<()> {
        self.replay_mode::<true>(runtime, session)
    }

    fn replay_mode<const SUFFIX: bool>(
        &mut self,
        runtime: &mut Runtime,
        session: SessionId,
    ) -> io::Result<()> {
        if let Some(pending) = self.hidden(session) {
            if self.history == 0 {
                editor_replay_with(
                    &mut self.screen,
                    &mut self.transcript,
                    runtime,
                    session,
                    &self.shell,
                    |runtime, visitor| {
                        runtime.visit(session, |event| {
                            if pending.visible(&event) {
                                visitor(event)?;
                            }
                            Ok(())
                        })
                    },
                )?;
            } else {
                let region = conversation_region(&self.screen, self.shell.detail);
                self.screen.clear();
                editor_header(&mut self.screen, runtime, session, &self.shell);
                if self.shell.detail == Detail::Full {
                    composer::divider(&mut self.screen, "");
                }
                let mut projection =
                    HistoryPage::new_region(&mut self.screen, region, self.history);
                runtime.visit(session, |event| {
                    if pending.visible(&event) {
                        projection.push_detail(event.kind, event.text, self.shell.detail);
                    }
                    Ok(())
                })?;
                projection.finish(self.shell.detail);
            }
            return Ok(());
        }
        if self.history == 0
            && SUFFIX
            && self.shell.detail == Detail::Compact
            && runtime.journal_suffix_candidate(session, Tail::MIN_BYTES)
        {
            let region = conversation_region(&self.screen, self.shell.detail);
            let mut tail = Tail::default();
            let height = region.1 - region.0;
            // Keep the first scan usable as a full replay until a nonzero
            // suffix is proven. Bound speculative work; a late or absent
            // proof must not force another full scan or scratch allocation.
            let mut budget = Tail::MIN_BYTES as usize;
            editor_replay_with(
                &mut self.screen,
                &mut self.transcript,
                runtime,
                session,
                &self.shell,
                |runtime, visitor| {
                    runtime.visit(session, |event| {
                        if tail.proven.unwrap_or(0) != 0 {
                            tail.observe(&event, height);
                        } else {
                            let cost = event.text.len().saturating_add(1);
                            if let Some(left) = budget.checked_sub(cost) {
                                budget = left;
                                tail.observe(&event, height);
                            } else {
                                budget = 0;
                            }
                            if tail.proven.unwrap_or(0) == 0 {
                                visitor(event)?;
                            }
                        }
                        Ok(())
                    })
                },
            )?;
            if tail.proven.unwrap_or(0) != 0 {
                editor_replay_with(
                    &mut self.screen,
                    &mut self.transcript,
                    runtime,
                    session,
                    &self.shell,
                    |runtime, visitor| tail.visit(runtime, session, visitor),
                )?;
            }
        } else if self.history == 0 {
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
        self.scroll_mode::<true>(runtime, session, key)
    }

    fn scroll_mode<const CURSOR: bool>(
        &mut self,
        runtime: &mut Runtime,
        session: SessionId,
        key: Key,
    ) -> io::Result<bool> {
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
        let pending = self.hidden(session);
        if CURSOR || pending.is_some() {
            let first = if anchor == 0 {
                // Initial count establishes an absolute anchor. Retain at most
                // two operation-local candidates, spaced by four viewports.
                let mut count = ovvu::transcript::HistoryCount::new(region.3);
                // Reentering history at the same geometry may resume the
                // existing append-only prefix checkpoint. Still validate
                // every physical frame, including the skipped projection.
                let start = self.cursor;
                count.resume(start);
                let mut previous = start;
                let mut current = previous;
                runtime.visit(session, |event| {
                    if event.sequence < start.sequence
                        || pending.is_some_and(|p| !p.visible(&event))
                    {
                        return Ok(());
                    }
                    if count.rows() >= current.row.saturating_add(page * 4) {
                        previous = current;
                        current = count.checkpoint(event.sequence);
                    }
                    count.push_detail(event.kind, event.text, self.shell.detail);
                    Ok(())
                })?;
                count.finish(self.shell.detail);
                let latest = count.rows().saturating_sub(page) + 1;
                let first = latest.saturating_sub(step).max(1);
                if first == latest {
                    self.history = 0;
                    self.replay(runtime, session)?;
                    return Ok(true);
                }
                self.cursor = if current.row < first {
                    current
                } else if previous.row < first {
                    previous
                } else {
                    Default::default()
                };
                first
            } else if up {
                anchor.saturating_sub(step).max(1)
            } else {
                anchor.saturating_add(step)
            };
            // Absolute anchors remain stable across appends. A checkpoint
            // never substitutes for validating the physical journal.
            if self.cursor.row >= first {
                self.cursor = Default::default();
            }
            self.screen.clear();
            editor_header(&mut self.screen, runtime, session, &self.shell);
            if self.shell.detail == Detail::Full {
                composer::divider(&mut self.screen, "");
            }
            let mut projection = HistoryPage::new_region(&mut self.screen, region, first);
            projection.resume(self.cursor);
            let mut next = self.cursor;
            let target = first.saturating_sub(page * 4);
            runtime.visit(session, |event| {
                if event.sequence < self.cursor.sequence
                    || pending.is_some_and(|p| !p.visible(&event))
                {
                    return Ok(());
                }
                // On an upward move, the existing absolute anchor proves
                // that the requested page is before the live tail.
                if up && projection.rows() >= first.saturating_add(page) {
                    return Ok(());
                }
                if projection.rows() > next.row && projection.rows() < target {
                    next = projection.checkpoint(event.sequence);
                }
                projection.push_detail(event.kind, event.text, self.shell.detail);
                Ok(())
            })?;
            projection.finish(self.shell.detail);
            self.cursor = next;
            if !up && first > projection.rows().saturating_sub(page) {
                self.history = 0;
                self.replay(runtime, session)?;
            } else {
                self.history = first;
            }
        } else if anchor != 0 {
            // An absolute pinned anchor already identifies the page.
            // Count while painting; only a return to the tail needs replay.
            let first = if up {
                anchor.saturating_sub(step).max(1)
            } else {
                anchor.saturating_add(step)
            };
            self.screen.clear();
            editor_header(&mut self.screen, runtime, session, &self.shell);
            if self.shell.detail == Detail::Full {
                composer::divider(&mut self.screen, "");
            }
            let mut projection = HistoryPage::new_region(&mut self.screen, region, first);
            runtime.visit(session, |event| {
                projection.push_detail(event.kind, event.text, self.shell.detail);
                Ok(())
            })?;
            projection.finish(self.shell.detail);
            let latest = projection.rows().saturating_sub(page) + 1;
            if first >= latest {
                self.history = 0;
                self.replay(runtime, session)?;
            } else {
                self.history = first;
            }
        } else {
            self.history = editor_history_at(
                &mut self.screen,
                &mut self.transcript,
                runtime,
                session,
                &self.shell,
                |latest| latest.saturating_sub(step),
            )?;
        }
        Ok(true)
    }
    #[cfg(unix)]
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
        self.cursor = Default::default();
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
        let room = w - 2 * pad;
        let label = self.model.as_deref().unwrap_or("Offline");
        let effort = self.effort.map(ovvu::runtime::Effort::label).unwrap_or("");
        let wanted = label.len()
            + if self.effort.is_some() {
                3 + effort.len()
            } else {
                0
            }
            + 2;
        let controls = if self.model.is_some() {
            (if self.effort.is_some() {
                [
                    "Ctrl+K Model  Ctrl+E Effort  Ctrl+P Help",
                    "^K Model  ^E Effort  Ctrl+P Help",
                    "Ctrl+P Help",
                    "^P Help",
                ]
            } else {
                [
                    "Ctrl+K Model  Ctrl+P Help",
                    "^K Model  Ctrl+P Help",
                    "Ctrl+P Help",
                    "^P Help",
                ]
            })
            .into_iter()
            .find(|s| s.len() + wanted <= room)
            .unwrap_or("^P")
        } else {
            "Ctrl+P Help"
        };
        let mut clock = [0u8; 64];
        let timer = self.pending.filter(|_| phase == Phase::Running).map(|p| {
            let mut writer = std::io::Cursor::new(&mut clock[..]);
            write!(
                &mut writer,
                "Working {}s / Esc stop",
                p.started.elapsed().as_secs()
            )
            .expect("bounded timer");
            writer.position() as usize
        });
        let status = match phase {
            Phase::Idle if self.history != 0 => "History / Ctrl+End",
            Phase::Idle => controls,
            Phase::Running if self.history != 0 => "History / Esc stop",
            Phase::Running => timer.map_or("Working / Esc stop", |n| {
                std::str::from_utf8(&clock[..n]).expect("ASCII timer")
            }),
            Phase::Cancelling => "Closing stream locally",
            Phase::Unresolved => "Unresolved / Ctrl+N new",
            _ => "Unexpected state",
        };
        let (status, style) = footer_status(phase, status, notice, self.failure.as_deref());
        let status = &status[..status.len().min(room)];
        let right = w - pad - status.len();
        self.screen.paint(h - 1, right, status, style);
        let left_room = right.saturating_sub(pad + 2);
        let show_effort = self.effort.is_some() && left_room > 3 + effort.len();
        let model_room = left_room.saturating_sub(if show_effort { 3 + effort.len() } else { 0 });
        let model = &label[..label.len().min(model_room)];
        self.screen.paint(h - 1, pad, model, Style::Heading);
        if show_effort {
            self.screen
                .paint(h - 1, pad + model.len(), " / ", Style::Muted);
            self.screen
                .paint(h - 1, pad + model.len() + 3, effort, Style::Muted);
        }
        self.present(out)
    }

    // Text projection owns only the conversation region. Chrome remains
    // valid until an input, phase, history or geometry change repaints it.
    fn present(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.screen.draw(out)?;
        Ok(())
    }
}

// Keep short UTF-8 fragments in the existing one-slot handoff. No
// returned-buffer queue, retained pool, or change to durable frame boundaries.
#[cfg(unix)]
enum Delta {
    Inline { len: u8, bytes: [u8; 22] },
    Heap(Box<str>),
}
#[cfg(unix)]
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

#[cfg(unix)]
enum Receipt {
    #[cfg(all(test, feature = "chatgpt-plan"))]
    Legacy,
    Measured(Option<ovvu::runtime::Usage>),
    #[cfg(all(feature = "chatgpt-plan", not(feature = "fixtures")))]
    MemoryCall(ovvu::chatgpt_memory::ToolCall, Option<ovvu::runtime::Usage>),
    #[cfg(all(feature = "chatgpt-plan", not(feature = "fixtures")))]
    MemoryAnswer(journal::TurnStats),
}
#[cfg(unix)]
enum DriveExit {
    Finished(bool),
    #[cfg(all(feature = "chatgpt-plan", not(feature = "fixtures")))]
    MemoryCall(ovvu::chatgpt_memory::ToolCall, Option<ovvu::runtime::Usage>),
}

// One scoped worker and one bounded handoff. No detached work. The UI
// alone commits deltas, and never claims cancellation from dropping a stream.
#[cfg(unix)]
fn drive<const BATCH: usize, const WAIT_MS: u64>(
    runtime: &mut Runtime,
    (session, turn): (SessionId, TurnId),
    view: &mut View,
    out: &mut impl Write,
    (generate, interrupt): (
        impl FnOnce(&mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Receipt> + Send,
        impl FnMut(),
    ),
    input: impl FnMut(&mut String, bool) -> io::Result<Option<Key>>,
    geometry: impl FnMut() -> io::Result<(usize, usize)>,
) -> io::Result<bool> {
    match drive_round::<BATCH, WAIT_MS>(
        runtime,
        (session, turn),
        view,
        out,
        (generate, interrupt, |_| Ok(())),
        input,
        geometry,
    )? {
        DriveExit::Finished(quit) => Ok(quit),
        #[cfg(all(feature = "chatgpt-plan", not(feature = "fixtures")))]
        DriveExit::MemoryCall(..) => Err(io::Error::other(
            "unexpected tool receipt in text-only turn",
        )),
    }
}
#[cfg(unix)]
fn drive_round<const BATCH: usize, const WAIT_MS: u64>(
    runtime: &mut Runtime,
    (session, turn): (SessionId, TurnId),
    view: &mut View,
    out: &mut impl Write,
    (generate, mut interrupt, mut pulse): (
        impl FnOnce(&mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Receipt> + Send,
        impl FnMut(),
        impl FnMut(&mut Runtime) -> io::Result<()>,
    ),
    mut input: impl FnMut(&mut String, bool) -> io::Result<Option<Key>>,
    mut geometry: impl FnMut() -> io::Result<(usize, usize)>,
) -> io::Result<DriveExit> {
    // Establish the running chrome before any delta-only presentation.
    let result = (|| {
        view.draw(runtime.phase(session)?, None, out)?;
        let started = std::time::Instant::now();
        let deferred = view.hidden(session).is_some();
        let mut tick = view.pending.map_or(0, |p| p.started.elapsed().as_secs());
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
            let pump =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> io::Result<()> {
                    loop {
                        pulse(runtime)?;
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
                                let mut owned: [Delta; BATCH] =
                                    std::array::from_fn(|_| Delta::EMPTY);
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
                                            .recv_timeout(deadline.saturating_duration_since(
                                                std::time::Instant::now(),
                                            ))
                                            .map_err(|e| match e {
                                                mpsc::RecvTimeoutError::Timeout => {
                                                    TryRecvError::Empty
                                                }
                                                mpsc::RecvTimeoutError::Disconnected => {
                                                    TryRecvError::Disconnected
                                                }
                                            })
                                    });
                                    match ready {
                                        Ok(text) => {
                                            if n == 0 && WAIT_MS != 0 {
                                                deadline = Some(
                                                    std::time::Instant::now()
                                                        + Duration::from_millis(WAIT_MS),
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
                                    runtime.receive(
                                        turn,
                                        times[0],
                                        ProviderEvent::Delta(owned[0].as_str()),
                                    )?;
                                } else if n > 1 {
                                    let records: [(u64, &str); BATCH] =
                                        std::array::from_fn(|i| (times[i], owned[i].as_str()));
                                    runtime.receive_deltas(turn, &records[..n])?;
                                }
                                #[cfg(all(test, unix, feature = "chatgpt-plan"))]
                                if n != 0 {
                                    COMMIT_GROUPS.with(|g| g.set(g.get() + 1));
                                }
                                if n != 0 && view.history == 0 && !deferred {
                                    let region =
                                        conversation_region(&view.screen, view.shell.detail);
                                    view.transcript.push_deltas(
                                        &mut view.screen,
                                        region,
                                        view.shell.detail,
                                        owned[..n].iter().map(Delta::as_str),
                                    );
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
                        if deferred {
                            if let Some(pending) = view.hidden(session) {
                                let elapsed = pending.started.elapsed().as_secs();
                                if elapsed != tick {
                                    tick = elapsed;
                                    view.draw(runtime.phase(session)?, None, out)?;
                                }
                            }
                        } else if dirty && view.history == 0 {
                            view.present(out)?;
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
                    Ok(())
                }));
            // Every fatal local exit must shut down the transport before the
            // scoped join, even if the worker is blocked before its next delta.
            // Do not fabricate a user cancellation or a remote terminal event.
            if !matches!(&pump, Ok(Ok(()))) && rx.take().is_some() {
                interrupt();
            }
            let stopped = rx.is_none();
            let completed = worker
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("provider worker panicked")));
            match pump {
                Ok(result) => result?,
                Err(payload) => {
                    let _ = runtime.receive(turn, 0, ProviderEvent::Lost);
                    std::panic::resume_unwind(payload);
                }
            }
            let completed = match completed {
                Ok(receipt) if !stopped => Some(receipt),
                Err(error) if !stopped => {
                    view.failure = Some(failure_label("Response", &error));
                    None
                }
                _ => None,
            };
            if let Some(receipt) = completed {
                match receipt {
                    #[cfg(all(feature = "chatgpt-plan", not(feature = "fixtures")))]
                    Receipt::MemoryCall(call, usage) => {
                        return Ok(DriveExit::MemoryCall(call, usage));
                    }
                    #[cfg(all(feature = "chatgpt-plan", not(feature = "fixtures")))]
                    Receipt::MemoryAnswer(stats) => {
                        runtime.complete_with_stats_projected(turn, stamp()?, stats, |text| {
                            if !deferred {
                                view.event(Kind::TurnCompleted, text);
                            }
                        })?;
                    }
                    #[cfg(all(test, feature = "chatgpt-plan"))]
                    Receipt::Legacy => {
                        runtime.receive(
                            turn,
                            stamp()?,
                            ProviderEvent::Terminal(Outcome::Completed),
                        )?;
                        view.event(Kind::TurnCompleted, "");
                    }
                    Receipt::Measured(usage) => {
                        let stats = journal::TurnStats {
                            elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                            tokens: usage.map(|u| (u.input_tokens, u.output_tokens)),
                        };
                        runtime.complete_with_stats_projected(turn, stamp()?, stats, |text| {
                            if !deferred {
                                view.event(Kind::TurnCompleted, text);
                            }
                        })?;
                    }
                }
                view.finish_presentation(runtime, session)?;
                view.draw(Phase::Idle, None, out)?;
            } else {
                runtime.receive(turn, stamp()?, ProviderEvent::Lost)?;
                // Transport closure, HTTP failure and local cancellation are not
                // confirmed remote terminal outcomes. No retry or next request.
                view.pending = None;
                view.cursor = Default::default();
                view.replay(runtime, session)?;
                view.draw(Phase::Unresolved, None, out)?;
            }
            Ok(DriveExit::Finished(quit))
        })
    })();
    if result.is_err() {
        // A poisoned writer already projects Unresolved. A known committed
        // terminal must remain terminal if only its final redraw failed.
        let _ = runtime.receive(turn, 0, ProviderEvent::Lost);
        view.pending = None;
        view.cursor = Default::default();
    }
    result
}

// Display the complete action, scope and destination in ordered pages.
// Escape non-ASCII/control characters reversibly; approve only on the final
// page. A pasted or Enter key cannot authorize an operation.
fn approval_text(s: &str) -> String {
    // Preserve visible native Unicode. Escape invisible characters and
    // literal backslashes so the projection cannot hide extra content.
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c != '\\' && Screen::display_cells(c) != 0 {
            out.push(c);
        } else {
            out.extend(c.escape_default());
        }
    }
    out
}

fn approval_lines<'a>(text: &'a str, room: usize, style: Style, out: &mut Vec<(&'a str, Style)>) {
    let mut start = 0;
    let mut used = 0;
    for (i, c) in text.char_indices() {
        let cells = Screen::display_cells(c);
        debug_assert!(cells > 0);
        if used + cells > room {
            out.push((&text[start..i], style));
            start = i;
            used = 0;
        }
        used += cells;
    }
    out.push((&text[start..], style));
}

fn approval_action(action: &str) -> Vec<(String, String)> {
    #[cfg(all(unix, feature = "chatgpt-plan"))]
    if action.starts_with("project_apply: ")
        && let Some(preview) = ovvu::agent_tools::edit_preview(action)
    {
        return preview;
    }
    // Display parsed role fields rather than a JSON string full of quotes.
    // The original immutable action, not the presentation, is admitted.
    if action.starts_with("session.spawn: ")
        && let Ok(spec) = ovvu::runtime::spawn_request(action)
    {
        vec![
            ("Operation".into(), "Start independent agent".into()),
            ("Journal".into(), spec.journal.into()),
            (
                "Role".into(),
                spec.role.as_deref().unwrap_or("(generated brief)").into(),
            ),
            ("Assignment".into(), spec.prompt.into_owned()),
            ("Skill".into(), spec.skill.unwrap_or("").to_owned()),
            (
                "Tools".into(),
                if spec.read_only {
                    "Project read and search only; individual approval"
                } else if spec.tools {
                    "Local tools; scoped permissions"
                } else {
                    "Text only"
                }
                .into(),
            ),
        ]
    } else {
        vec![("Exact action".into(), action.to_owned())]
    }
}

#[cfg(all(unix, feature = "chatgpt-plan", not(feature = "fixtures")))]
fn memory_permission(
    view: &mut View,
    out: &mut impl Write,
    scratch: &mut String,
    action: &str,
    target: &str,
    (profile, grant): (&Path, Option<&str>),
) -> io::Result<Pick> {
    let (w, h) = view.screen.size();
    let pad = composer::padding(w);
    let room = w.saturating_sub(2 * pad);
    let Some(profile) = profile.to_str() else {
        return Ok(Pick::Back);
    };
    if room < 32
        || h < 6
        || [action, target, profile]
            .iter()
            .any(|s| s.is_empty() || s.len() > 16 * 1024)
    {
        return Ok(Pick::Back);
    }
    let mut fields = vec![
        ("Scope".to_owned(), target.to_owned()),
        ("Account".to_owned(), profile.to_owned()),
    ];
    fields.extend(approval_action(action));
    if let Some(grant) = grant {
        fields.push(("A: allow for this workflow".into(), grant.into()));
    }
    let fields = fields
        .into_iter()
        .map(|(label, value)| (label, approval_text(&value)))
        .collect::<Vec<_>>();
    let mut lines = Vec::new();
    for (label, value) in &fields {
        approval_lines(label, room, Style::Muted, &mut lines);
        approval_lines(value, room, Style::Normal, &mut lines);
    }
    let per_page = h - 3;
    let pages = lines.len().div_ceil(per_page);
    let mut page = 0;
    loop {
        view.screen.clear();
        view.screen
            .paint(0, pad, "Allow operation and transfer?", Style::Heading);
        let title = format!("Approval {}/{}", page + 1, pages);
        view.screen.paint(1, pad, &title, Style::Muted);
        for (i, (line, style)) in lines
            .iter()
            .skip(page * per_page)
            .take(per_page)
            .enumerate()
        {
            view.screen.paint_exact(i + 2, pad, line, *style)?;
        }
        let last = page + 1 == pages;
        editor_footer(
            &mut view.screen,
            if last && grant.is_some() {
                "Y once / A workflow / N deny"
            } else if last {
                "Y allow / N deny / PgUp back"
            } else {
                "PgDn next / N deny"
            },
            Style::Muted,
        );
        view.screen.draw(out)?;
        if terminal::Terminal::size()? != (w, h) || !terminal::Terminal::wait_idle((w, h), None)? {
            return Ok(Pick::Back);
        }
        let key = keys::read_with(&mut terminal::Terminal::read_byte, scratch)?;
        if terminal::Terminal::size()? != (w, h) {
            return Ok(Pick::Back);
        }
        match key {
            Some(Key::Text(b'y' | b'Y')) if last => return Ok(Pick::Select(1)),
            Some(Key::Text(b'a' | b'A')) if last && grant.is_some() => return Ok(Pick::Select(2)),
            Some(Key::PageDown | Key::Down) if !last => page += 1,
            Some(Key::PageUp | Key::Up) if page > 0 => page -= 1,
            Some(Key::Text(b'n' | b'N') | Key::Cancel) => return Ok(Pick::Back),
            None | Some(Key::Quit) => return Ok(Pick::Quit),
            _ => {}
        }
    }
}

#[cfg(all(unix, feature = "chatgpt-plan", not(feature = "fixtures")))]
fn workflow_grantable(action: &str) -> bool {
    // Only the already validated internal operations, never arbitrary MCP
    // calls, historical memory, shell commands or external writes.
    matches!(
        action.split_once(": ").map(|(name, _)| name),
        Some("session.spawn" | "session.read" | "skills_list" | "skills_load")
    )
}
#[cfg(all(unix, feature = "chatgpt-plan", not(feature = "fixtures")))]
fn workflow_scope(local: &ovvu::agent_tools::LocalTools, root: &Path) -> String {
    format!(
        "This turn only: up to {} outstanding children (4 running), briefs and linked results in {}; Skills metadata and selected instructions from {} may be sent to this account. No blanket MCP or historical memory access.",
        children::MAX_CHILDREN,
        root.display(),
        local.role_root().display()
    )
}
#[cfg(all(unix, feature = "chatgpt-plan", not(feature = "fixtures")))]
fn tool_prompt<'a>(text: &'a str, mode: &str) -> &'a str {
    text.strip_prefix(mode).map(str::trim).unwrap_or(text)
}

#[cfg(unix)]
fn text_prompt(draft: &str) -> Option<&str> {
    if draft == "/text" {
        Some("")
    } else {
        draft.strip_prefix("/text ")
    }
}

#[cfg(all(test, unix, feature = "chatgpt-plan", not(feature = "fixtures")))]
#[test]
fn ordinary_project_prompt_does_not_require_mode_prefix() {
    assert_eq!(tool_prompt("  Run pwd  ", "/agent "), "  Run pwd  ");
    assert_eq!(tool_prompt("/agent Run pwd  ", "/agent "), "Run pwd");
    assert_eq!(tool_prompt("/memory recall  ", "/memory "), "recall");
}
#[cfg(all(unix, feature = "chatgpt-plan", not(feature = "fixtures")))]
fn memory_turn(
    connection: &mut ovvu::chatgpt_plan::live::Connection,
    runtime: &mut Runtime,
    session: SessionId,
    view: &mut View,
    out: &mut impl Write,
    (root, profile, mut local): (&Path, &Path, Option<ovvu::agent_tools::LocalTools>),
) -> io::Result<bool> {
    use ovvu::chatgpt_memory::{Exchange, Round};
    let started = std::time::Instant::now();
    let mut usage = Some(ovvu::runtime::Usage::ZERO);
    let scope = ovvu::memory::Scope::open(root)?;
    let mode = if local.is_some() {
        "/agent "
    } else {
        "/memory "
    };
    let prompt = tool_prompt(view.editor.text(), mode);
    let mut exchange = if local.is_some() {
        Exchange::from_agent_history(
            &connection.model(),
            prompt,
            view.effort.unwrap_or_default(),
            |v| runtime.visit(session, v),
        )?
    } else {
        Exchange::from_history(
            &connection.model(),
            prompt,
            view.effort.unwrap_or_default(),
            |v| runtime.visit(session, v),
        )?
    };
    if view.history != 0 {
        view.history = 0;
        view.replay(runtime, session)?;
    }
    let prompt = tool_prompt(view.editor.text(), mode);
    let turn = runtime.submit(session, stamp()?, prompt, |_, _| Ok(()))?;
    // The local mode marker is not part of the actual user prompt.
    view.editor.clear();
    view.pending = Some(PendingPresentation { turn, started });
    let mut children = children::Runs::default();
    let result = (|| -> io::Result<bool> {
        view.replay(runtime, session)?;
        loop {
            children.pulse(runtime)?;
            if children.service_pending(runtime, session, view, out, profile)? {
                runtime.receive(turn, 0, ProviderEvent::Lost)?;
                return Ok(true);
            }
            let interrupt = connection.memory_interrupt();
            let wire = &exchange;
            let worker = &mut *connection;
            match drive_round::<BATCH_SIZE, BATCH_WAIT_MS>(
                runtime,
                (session, turn),
                view,
                out,
                (
                    move |emit| {
                        worker
                            .memory_round_quiet(wire, emit)
                            .map(|(round, reported)| match round {
                                Round::Answer => Receipt::MemoryAnswer(journal::TurnStats {
                                    elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128)
                                        as u64,
                                    tokens: ovvu::runtime::Usage::sum(usage, reported)
                                        .map(|u| (u.input_tokens, u.output_tokens)),
                                }),
                                Round::Call(call) => Receipt::MemoryCall(call, reported),
                            })
                    },
                    interrupt,
                    |r| children.pulse(r).map(|_| ()),
                ),
                |scratch, saturated| {
                    if saturated {
                        keys::read_with(&mut terminal::Terminal::read_ready_stream_byte, scratch)
                    } else {
                        keys::read_with(&mut terminal::Terminal::read_stream_byte, scratch)
                    }
                },
                terminal::Terminal::size,
            )? {
                DriveExit::Finished(quit) => {
                    if !quit && runtime.phase(session)? == Phase::Idle && children.any_active() {
                        return children.wait(runtime, session, view, out, (root, profile), None);
                    }
                    return Ok(quit);
                }
                DriveExit::MemoryCall(call, reported) => {
                    usage = ovvu::runtime::Usage::sum(usage, reported);
                    let id = exchange.admit_call(runtime, turn, stamp()?, &call)?;
                    let pending_test = if call.action().starts_with("project_test: ") {
                        match local
                            .as_ref()
                            .expect("agent mode")
                            .prepare_test(call.action())
                        {
                            Ok(test) => Some(test),
                            Err(_) => {
                                exchange.reject_project_test(runtime, id, stamp()?, &call)?;
                                view.replay(runtime, session)?;
                                view.screen.invalidate();
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    let pending_edit = if call.action().starts_with("project_apply: ") {
                        match local
                            .as_ref()
                            .expect("agent mode")
                            .prepare_edit(call.action())
                        {
                            Ok(edit) => Some(edit),
                            Err(_) => {
                                exchange.reject_project_edit(runtime, id, stamp()?, &call)?;
                                view.replay(runtime, session)?;
                                view.screen.invalidate();
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    let mut scratch = String::new();
                    let target = if let Some(test) = &pending_test {
                        test.scope()
                    } else if call.is_memory() {
                        root.to_str().unwrap_or("").to_owned()
                    } else if call.child_action().is_some() {
                        if call.child_action() == Some("session.spawn") {
                            let spec = ovvu::runtime::spawn_request(call.action())?;
                            let mut target = format!(
                                "Child journal; same account; {} ; {}",
                                if spec.read_only {
                                    "project read and search only; individual approval"
                                } else if spec.tools {
                                    "local tools individually approved"
                                } else {
                                    "text only"
                                },
                                root.display()
                            );
                            if let Some(name) = spec.skill() {
                                let skills = local.as_ref().expect("agent mode").role_root();
                                use std::fmt::Write as _;
                                write!(
                                    &mut target,
                                    "; load and send selected skill {}",
                                    skills.join(name).join("SKILL.md").display()
                                )
                                .map_err(io::Error::other)?;
                            }
                            target
                        } else {
                            format!("Read linked child result; {}", root.display())
                        }
                    } else {
                        local
                            .as_ref()
                            .ok_or_else(|| io::Error::other("local tools not admitted"))?
                            .target(call.action())?
                    };
                    let grantable = local.is_some() && workflow_grantable(call.action());
                    let decision = if grantable && children.grant {
                        Pick::Select(1)
                    } else {
                        let grant = if grantable {
                            local.as_ref().map(|l| workflow_scope(l, root))
                        } else {
                            None
                        };
                        memory_permission(
                            view,
                            out,
                            &mut scratch,
                            call.action(),
                            &target,
                            (profile, grant.as_deref()),
                        )?
                    };
                    if matches!(decision, Pick::Select(2)) {
                        children.grant = true;
                    }
                    if matches!(decision, Pick::Quit) {
                        runtime.cancel(turn, stamp()?, |_| Ok(()))?;
                        runtime.receive(turn, stamp()?, ProviderEvent::Lost)?;
                        return Ok(true);
                    }
                    let allowed = matches!(decision, Pick::Select(1 | 2));
                    if call.is_memory() {
                        exchange.resolve_call(runtime, &scope, id, stamp()?, &call, allowed)?;
                    } else if let Some(action) = call.child_action() {
                        if !allowed
                            || (action == "session.spawn"
                                && !children.can_spawn(root, call.action())?)
                        {
                            exchange.resolve_local(runtime, id, stamp()?, &call, false, |_| {
                                Err(io::Error::other("denied child"))
                            })?;
                        } else if action == "session.spawn" {
                            let receipt = children.spawn(
                                runtime,
                                id,
                                call.action(),
                                root,
                                (
                                    connection,
                                    view.effort.unwrap_or_default(),
                                    local.as_ref().expect("agent mode"),
                                ),
                            )?;
                            exchange.finish_child_call(runtime, id, stamp()?, &call, &receipt)?;
                        } else {
                            runtime.approve_tool(id, stamp()?, call.action(), |_, _| Ok(()))?;
                            let name = children::Runs::target(call.action())?;
                            if children.wait(
                                runtime,
                                session,
                                view,
                                out,
                                (root, profile),
                                Some(name),
                            )? {
                                runtime.receive(turn, 0, ProviderEvent::Lost)?;
                                return Ok(true);
                            }
                            let result = children
                                .read(runtime, session, root, name)
                                .unwrap_or_else(|_| {
                                    r#"{"error":"child unavailable or not linked to parent"}"#
                                        .into()
                                });
                            exchange.finish_child_call(runtime, id, stamp()?, &call, &result)?;
                        }
                    } else if let Some(test) = pending_test {
                        let mut quit = false;
                        if allowed {
                            view.draw(
                                runtime.phase(session)?,
                                Some("Isolated test · Ctrl+G cancel / Ctrl+Q exit"),
                                out,
                            )?;
                        }
                        exchange.resolve_local(runtime, id, stamp()?, &call, allowed, |_| {
                            test.run(|| {
                                use keys::{Byte, Wait};
                                match terminal::Terminal::read_ready_stream_byte(Wait::Initial)? {
                                    Byte::Data(0x07) => Ok(true),
                                    Byte::Data(0x11) | Byte::Eof => {
                                        quit = true;
                                        Ok(true)
                                    }
                                    _ => Ok(false),
                                }
                            })
                        })?;
                        if quit {
                            runtime.cancel(turn, stamp()?, |_| Ok(()))?;
                            runtime.receive(
                                turn,
                                stamp()?,
                                ProviderEvent::Terminal(ovvu::runtime::Outcome::Cancelled),
                            )?;
                            return Ok(true);
                        }
                    } else if let Some(apply) = pending_edit {
                        exchange
                            .resolve_local(runtime, id, stamp()?, &call, allowed, |_| apply())?;
                    } else {
                        exchange.resolve_local(
                            runtime,
                            id,
                            stamp()?,
                            &call,
                            allowed,
                            |action| {
                                local
                                    .as_mut()
                                    .expect("local tools admitted")
                                    .execute(action)
                            },
                        )?;
                    }
                    view.history = 0;
                    view.resize(runtime, session, terminal::Terminal::size()?)?;
                    view.replay(runtime, session)?;
                    view.screen.invalidate();
                }
            }
        }
    })();
    if result.is_err() {
        let _ = runtime.receive(turn, 0, ProviderEvent::Lost);
    }
    let cleanup = children.cleanup(runtime);
    view.pending = None;
    view.cursor = Default::default();
    match result {
        Err(e) => Err(e),
        Ok(quit) => {
            cleanup?;
            Ok(quit)
        }
    }
}

enum Pick {
    Select(usize),
    Back,
    Quit,
}

// An on-demand, bounded view of the existing Journal. Nothing is indexed
// or allocated during ordinary conversation rendering.
const RECENT_OPERATIONS: usize = 80;
struct Operation {
    sequence: u64,
    label: String,
    status: &'static str,
}

fn recent_operations(
    runtime: &mut Runtime,
    session: SessionId,
) -> io::Result<std::collections::VecDeque<Operation>> {
    let mut rows = std::collections::VecDeque::<Operation>::new();
    runtime.visit(session, |event| {
        match event.kind {
            Kind::ToolRequested => {
                if rows.len() == RECENT_OPERATIONS {
                    rows.pop_front();
                }
                let name = event.text.split_once(": ").map_or("", |(name, _)| name);
                let name = if !name.is_empty()
                    && name.len() <= 48
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                {
                    name
                } else {
                    "Tool"
                };
                let label = match ovvu::runtime::spawn_request(event.text) {
                    Ok(spec) => format!("Agent {}", spec.journal),
                    Err(_) => name.to_owned(),
                };
                rows.push_back(Operation {
                    sequence: event.sequence,
                    label,
                    status: "Requested",
                });
            }
            Kind::ToolApproved => {
                if let Some(row) = rows.back_mut() {
                    row.status = "Approved";
                }
            }
            Kind::ToolDenied => {
                if let Some(row) = rows.back_mut() {
                    row.status = "Denied";
                }
            }
            Kind::ToolResult => {
                if let Some(row) = rows.back_mut() {
                    row.status = "Result recorded";
                }
            }
            Kind::TurnAbandoned | Kind::TurnFailed | Kind::TurnCancelled | Kind::TurnCompleted => {
                if let Some(row) = rows.back_mut()
                    && matches!(row.status, "Requested" | "Approved")
                {
                    row.status = "Unresolved";
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(rows)
}

fn operation_preview(text: &str) -> String {
    const LIMIT: usize = 16 * 1024;
    if text.len() <= LIMIT {
        return text.to_owned();
    }
    let mut end = LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[Preview truncated; full record in Journal]",
        &text[..end]
    )
}

fn operation_fields(
    runtime: &mut Runtime,
    session: SessionId,
    op: &Operation,
) -> io::Result<Vec<(String, String)>> {
    let mut fields = vec![("Status".into(), op.status.into())];
    let mut selected = false;
    runtime.visit(session, |event| {
        if event.kind == Kind::ToolRequested {
            selected = event.sequence == op.sequence;
            if selected {
                if event.text.len() <= 16 * 1024 {
                    fields.extend(approval_action(event.text));
                } else {
                    fields.push(("Action preview".into(), operation_preview(event.text)));
                }
            }
        } else if selected && event.kind == Kind::ToolResult {
            fields.push(("Recorded result".into(), operation_preview(event.text)));
            selected = false;
        } else if selected
            && matches!(
                event.kind,
                Kind::ToolDenied
                    | Kind::TurnAbandoned
                    | Kind::TurnFailed
                    | Kind::TurnCancelled
                    | Kind::TurnCompleted
            )
        {
            selected = false;
        }
        Ok(())
    })?;
    Ok(fields)
}

fn inspect_operation(
    screen: &mut Screen,
    out: &mut impl Write,
    scratch: &mut String,
    fields: &[(String, String)],
) -> io::Result<Pick> {
    let (w, h) = screen.size();
    let pad = composer::padding(w);
    let room = w.saturating_sub(2 * pad);
    if room < 8 || h < 5 {
        return Ok(Pick::Back);
    }
    let values = fields
        .iter()
        .map(|(_, value)| value.split('\n').map(approval_text).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let mut lines = Vec::new();
    for ((label, _), value) in fields.iter().zip(&values) {
        approval_lines(label, room, Style::Muted, &mut lines);
        for part in value {
            approval_lines(part, room, Style::Normal, &mut lines);
        }
    }
    let per_page = h - 3;
    let pages = lines.len().div_ceil(per_page);
    let mut page = 0;
    loop {
        screen.clear();
        screen.paint(0, pad, "Operation details (read only)", Style::Heading);
        screen.paint(1, pad, &format!("{}/{}", page + 1, pages), Style::Muted);
        for (i, (line, style)) in lines
            .iter()
            .skip(page * per_page)
            .take(per_page)
            .enumerate()
        {
            screen.paint_exact(i + 2, pad, line, *style)?;
        }
        editor_footer(screen, "PgUp/PgDn pages / Esc back", Style::Muted);
        screen.draw(out)?;
        if !terminal::Terminal::wait_idle((w, h), None)? {
            return Ok(Pick::Back);
        }
        match keys::read_with(&mut terminal::Terminal::read_byte, scratch)? {
            None | Some(Key::Quit) => return Ok(Pick::Quit),
            Some(Key::Cancel | Key::Details) => return Ok(Pick::Back),
            Some(Key::PageDown | Key::Down) if page + 1 < pages => page += 1,
            Some(Key::PageUp | Key::Up) if page > 0 => page -= 1,
            _ if terminal::Terminal::size()? != (w, h) => return Ok(Pick::Back),
            _ => {}
        }
    }
}

fn inspect_operations(
    runtime: &mut Runtime,
    session: SessionId,
    screen: &mut Screen,
    out: &mut impl Write,
    scratch: &mut String,
) -> io::Result<Pick> {
    let rows = recent_operations(runtime, session)?;
    if rows.is_empty() {
        return Ok(Pick::Select(0));
    }
    let labels = rows
        .iter()
        .rev()
        .map(|row| format!("{}  -  {}", row.label, row.status))
        .collect::<Vec<_>>();
    let mut selected = 0;
    loop {
        screen.clear();
        match pick(
            screen,
            out,
            scratch,
            "Recent operations (read only)",
            (labels.len(), |i| labels[i].as_str()),
            selected,
            Key::Details,
        )? {
            Pick::Select(i) => {
                selected = i;
                let fields = operation_fields(runtime, session, &rows[rows.len() - 1 - i])?;
                if matches!(
                    inspect_operation(screen, out, scratch, &fields)?,
                    Pick::Quit
                ) {
                    return Ok(Pick::Quit);
                }
                if terminal::Terminal::size()? != screen.size() {
                    return Ok(Pick::Back);
                }
            }
            other => return Ok(other),
        }
    }
}

fn pick<'a>(
    screen: &mut Screen,
    out: &mut impl Write,
    scratch: &mut String,
    title: &str,
    (len, label): (usize, impl Fn(usize) -> &'a str),
    current: usize,
    toggle: Key,
) -> io::Result<Pick> {
    let mut selected = current;
    loop {
        let (w, h) = screen.size();
        let top = composer::top(h);
        let pad = composer::padding(w);
        let count = (h - 1 - top).min(len);
        let first = selected.saturating_sub(count / 2).min(len - count);
        for row in top..h - 1 {
            screen.clear_row(row);
        }
        composer::divider(screen, title);
        for i in 0..count {
            let active = first + i == selected;
            screen.paint(top + i, pad, if active { "> " } else { "  " }, Style::Muted);
            screen.paint(
                top + i,
                pad + 2,
                label(first + i),
                if active { Style::Heading } else { Style::Muted },
            );
        }
        editor_footer(screen, "Up/Down  Enter Select  Esc Back", Style::Muted);
        screen.draw(out)?;
        if !terminal::Terminal::wait_idle(screen.size(), None)? {
            return Ok(Pick::Back);
        }
        match keys::read_with(&mut terminal::Terminal::read_byte, scratch)? {
            None | Some(Key::Quit) => return Ok(Pick::Quit),
            Some(Key::Cancel) => return Ok(Pick::Back),
            Some(k) if k == toggle => return Ok(Pick::Back),
            Some(Key::Up) => selected = (selected + len - 1) % len,
            Some(Key::Down) => selected = (selected + 1) % len,
            Some(Key::Enter) => return Ok(Pick::Select(selected)),
            _ if terminal::Terminal::size()? != screen.size() => return Ok(Pick::Back),
            _ => {}
        }
    }
}

// Cold connection acquisition is independent of request admission; a failed
// open leaves both the selected model and the optional owner unchanged.
#[cfg(unix)]
fn ensure_connection<'a, C: TextConnection>(
    connection: &'a mut Option<C>,
    profile: &Path,
    view: &mut View,
) -> io::Result<&'a mut C> {
    if connection.is_none() {
        let c = C::open(profile, view.model.as_deref().expect("selected model"))?;
        view.model = Some(c.model());
        *connection = Some(c);
    }
    Ok(connection.as_mut().expect("opened connection"))
}

#[cfg(unix)]
fn choose_connection<C: TextConnection>(
    connection: &mut Option<C>,
    profile: &Path,
    model: &str,
    choose: impl FnOnce(&ovvu::provider_wire::ModelChoices, usize) -> io::Result<Option<usize>>,
) -> io::Result<()> {
    if let Some(c) = connection.as_mut() {
        c.choose_model(choose)
    } else {
        C::open_picker(profile, model, choose).map(|c| {
            *connection = Some(c);
        })
    }
}

// Called only for a selected provider, nonblank draft and idle session.
// Provider preparation cannot submit inference. Preserve the existing
// ordering: prepare scoped history -> replay pinned view -> durable submit
// -> project -> clear draft; only the caller may launch the scoped worker.
#[cfg(unix)]
fn prepare_admitted<'a, C: TextConnection>(
    connection: &'a mut C,
    runtime: &mut Runtime,
    session: SessionId,
    view: &mut View,
    prompt_start: usize,
    timestamp: impl FnOnce() -> io::Result<u64>,
) -> io::Result<Option<(TurnId, C::Prepared<'a>)>> {
    let request = match connection.prepare(
        &view.editor.text()[prompt_start..],
        view.effort.unwrap_or_default(),
        |visitor| runtime.visit(session, visitor),
    ) {
        Ok(request) => request,
        Err(error) => {
            view.failure = Some(failure_label("Prepare", &error));
            return Ok(None);
        }
    };
    if view.history != 0 {
        view.history = 0;
        view.replay(runtime, session)?;
    }
    let prompt = &view.editor.text()[prompt_start..];
    let turn = runtime.submit(session, timestamp()?, prompt, |_, _| Ok(()))?;
    let region = conversation_region(&view.screen, view.shell.detail);
    view.transcript.push_offset(
        &mut view.screen,
        region,
        Kind::TurnStarted,
        prompt,
        view.shell.detail,
    );
    view.editor.clear();
    Ok(Some((turn, request)))
}

#[cfg(all(unix, not(feature = "fixtures")))]
fn switch_journal(
    runtime: &mut Runtime,
    old: SessionId,
    view: &mut View,
    path: &Path,
    reopen: bool,
) -> io::Result<SessionId> {
    view.history = 0;
    view.cursor = Default::default();
    let next = if reopen {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o077 != 0
        {
            return Err(io::Error::other("unsafe session journal"));
        }
        view.open_history(runtime, path)?
    } else {
        let next = runtime.create_draft(path)?;
        if let Err(e) = view.replay(runtime, next) {
            runtime.close(next)?;
            return Err(e);
        }
        next
    };
    if let Err(e) = runtime.close(old) {
        runtime.close(next)?;
        return Err(e);
    }
    view.shell.path(next, path);
    editor_header(&mut view.screen, runtime, next, &view.shell);
    Ok(next)
}

pub(super) fn run<C: TextConnection>(
    path: &Path,
    selection: Option<(&Path, &str)>,
    reopen: bool,
) -> io::Result<()> {
    run_inner::<C>(
        path,
        selection,
        reopen,
        false,
        #[cfg(all(unix, not(feature = "fixtures")))]
        None,
    )
}

#[cfg(all(unix, not(feature = "fixtures")))]
pub(super) fn run_managed(workspace: super::launcher::Workspace) -> io::Result<()> {
    #[cfg(any(feature = "chatgpt-plan", feature = "claude-api"))]
    type Connection = super::live_provider::ManagedConnection;
    #[cfg(not(any(feature = "chatgpt-plan", feature = "claude-api")))]
    type Connection = super::live_provider::SelectedConnection;
    let path = workspace.path();
    let reopen = workspace.reopen()?;
    run_inner::<Connection>(&path, None, reopen, true, Some(workspace))
}

// Exact local commands are handled before admission. A normal prompt
// containing these words, or a command with additional text, stays a prompt.
fn local_command(text: &str) -> Option<Key> {
    match text {
        "/login" | "/auth" => Some(Key::Open),
        "/model" => Some(Key::ModelPicker),
        _ => None,
    }
}

fn run_inner<C: TextConnection>(
    path: &Path,
    selection: Option<(&Path, &str)>,
    reopen: bool,
    managed: bool,
    #[cfg(all(unix, not(feature = "fixtures")))] mut workspace: Option<super::launcher::Workspace>,
) -> io::Result<()> {
    #[cfg(unix)]
    let mut connection: Option<C> = None;
    let (w, h) = terminal::Terminal::size()?;
    if selection.is_some_and(|(_, model)| !C::valid_model(model)) {
        return Err(io::Error::other("invalid model identifier"));
    }
    let model = selection.map(|(_, model)| model.into());
    if selection.is_some() {
        eprintln!("{}", C::NOTICE);
    }
    #[allow(unused_mut)]
    let mut _terminal_guard = terminal::Terminal::enter()?;
    let mut runtime = Runtime::default();
    let mut view = View {
        screen: Screen::new(w, h)?,
        transcript: Transcript::default(),
        editor: Editor::default(),
        shell: Shell {
            detail: Detail::Compact,
            ..Default::default()
        },
        failure: None,
        pending: None,
        history: 0,
        cursor: Default::default(),
        model,
        effort: (selection.is_some() && C::SUPPORTS_EFFORT).then_some(Default::default()),
    };
    #[allow(unused_mut)]
    let mut session = if reopen {
        view.open_history(&mut runtime, path)?
    } else {
        let session = runtime.create_draft(path)?;
        view.shell.path(session, path);
        view.replay(&mut runtime, session)?;
        session
    };
    #[cfg(unix)]
    if reopen && runtime.phase(session)? != Phase::Idle {
        connection.take();
    }
    #[cfg(all(unix, not(feature = "fixtures")))]
    let mut history_allowed = !reopen;
    #[cfg(all(unix, not(feature = "fixtures")))]
    if let Some(ws) = &workspace {
        if let Some(saved) = ws.selection() {
            view.model = Some(saved.model.as_str().into());
            view.effort = saved.requested_effort();
        }
        if !reopen {
            ws.save()?;
        }
    }
    let mut out = terminal::output();
    let mut scratch = String::new();
    view.draw(
        runtime.phase(session)?,
        managed.then_some("Ctrl+O Providers / Ctrl+P Help"),
        &mut out,
    )?;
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
        #[cfg(all(unix, not(feature = "fixtures")))]
        if phase == Phase::Idle
            && key == Some(Key::Enter)
            && let Some(ws) = &mut workspace
            && let command @ ("/auto" | "/manual") = view.editor.text()
        {
            let enabled = command == "/auto";
            view.editor.clear();
            view.failure = None;
            let notice = match ws.set_auto(enabled) {
                Ok(()) if enabled => "Auto routing on",
                Ok(()) => "Manual routing on",
                Err(error) => {
                    let reason = error.to_string();
                    view.failure = Some(
                        match reason.as_str() {
                            "select a provider and model first" => {
                                "Select a provider and model first"
                            }
                            "enable the selected account with ovvu auto allow" => {
                                "Enable this account with ovvu auto allow"
                            }
                            _ => "Auto configuration unavailable",
                        }
                        .into(),
                    );
                    view.draw(phase, None, &mut out)?;
                    continue;
                }
            };
            view.draw(phase, Some(notice), &mut out)?;
            continue;
        }
        let key = if managed
            && phase == Phase::Idle
            && key == Some(Key::Enter)
            && let Some(local) = local_command(view.editor.text())
        {
            view.editor.clear();
            Some(local)
        } else {
            key
        };
        let mut notice = None;
        if matches!(key, Some(Key::Open | Key::ModelPicker | Key::Enter)) && phase == Phase::Idle {
            view.failure = None;
        }
        match key.expect("key") {
            Key::Idle | Key::Ignore if !resized => continue,
            Key::Idle | Key::Ignore => {}
            Key::Details => {
                match inspect_operations(
                    &mut runtime,
                    session,
                    &mut view.screen,
                    &mut out,
                    &mut scratch,
                )? {
                    Pick::Quit => break,
                    Pick::Select(_) => notice = Some("No recorded tool operations"),
                    Pick::Back => {
                        view.screen.invalidate();
                        if !view.resize(&mut runtime, session, terminal::Terminal::size()?)? {
                            view.replay(&mut runtime, session)?;
                        }
                    }
                }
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
                    if view.model.is_some() {
                        if view.effort.is_some() {
                            "Ctrl+K model / Ctrl+E effort / Enter send"
                        } else {
                            "Ctrl+K model / Enter send"
                        }
                    } else if managed {
                        "Ctrl+O or /login sign in / Ctrl+K model"
                    } else {
                        "No provider / Ctrl+J newline"
                    },
                    if managed {
                        "Ctrl+S sessions / Ctrl+N new / /text no tools"
                    } else {
                        "Wheel/PgUp/PgDn history / Ctrl+End latest"
                    },
                    "Ctrl+J newline / Ctrl+T operations / Esc stop / Ctrl+Q quit",
                ]
                .iter()
                .enumerate()
                {
                    if top + i < view.screen.size().1 - 1 {
                        view.screen.paint(top + i, pad, line, Style::Muted);
                    }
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
            #[cfg(all(unix, not(feature = "fixtures")))]
            Key::Sessions | Key::New
                if managed && matches!(phase, Phase::Idle | Phase::Unresolved) =>
            {
                let ws = workspace.as_mut().expect("managed workspace");
                let target = if key == Some(Key::New) {
                    Some((ws.new_name()?, false))
                } else {
                    let names = ws.sessions()?;
                    match pick(
                        &mut view.screen,
                        &mut out,
                        &mut scratch,
                        "Sessions",
                        (names.len() + 2, |i| match i {
                            0 => ws.name(),
                            1 => "New session",
                            _ => &names[i - 2],
                        }),
                        0,
                        Key::Sessions,
                    )? {
                        Pick::Quit => break,
                        Pick::Back | Pick::Select(0) => None,
                        Pick::Select(1) => Some((ws.new_name()?, false)),
                        Pick::Select(i) => Some((names[i - 2].clone(), true)),
                    }
                };
                if let Some((name, existing)) = target {
                    if !ws.can_switch(&view.editor, &name) {
                        notice = Some("Draft capacity reached; finish or clear a draft");
                    } else {
                        let target = ws.path_for(&name);
                        let previous_history = view.history;
                        let previous_cursor = view.cursor;
                        match switch_journal(&mut runtime, session, &mut view, &target, existing) {
                            Ok(next) => {
                                session = next;
                                view.failure = None;
                                ws.switched(name, &mut view.editor)?;
                                history_allowed = !existing;
                            }
                            Err(_) => {
                                view.history = previous_history;
                                view.cursor = previous_cursor;
                                view.shell.path(session, &ws.path());
                                view.replay(&mut runtime, session)?;
                                notice =
                                    Some("Cannot open session; check lock or journal integrity");
                            }
                        }
                    }
                }
                view.resize(&mut runtime, session, terminal::Terminal::size()?)?;
            }
            #[cfg(all(unix, not(feature = "fixtures")))]
            Key::Open | Key::ModelPicker
                if managed
                    && phase == Phase::Idle
                    && (key == Some(Key::Open) || view.model.is_none()) =>
            {
                use super::launcher::{self, Provider, Selection, selected_profile};
                let ws = workspace.as_mut().expect("managed workspace");
                let labels = std::iter::once("Offline".to_owned())
                    .chain(
                        Provider::ALL
                            .into_iter()
                            .map(|p| format!("{}  -  {}", p.label(), launcher::provider_status(p))),
                    )
                    .collect::<Vec<_>>();
                let current = ws
                    .selection()
                    .and_then(|s| Provider::ALL.iter().position(|&x| x == s.provider))
                    .map_or(0, |i| i + 1);
                match pick(
                    &mut view.screen,
                    &mut out,
                    &mut scratch,
                    "Providers",
                    (labels.len(), |i| labels[i].as_str()),
                    current,
                    Key::Open,
                )? {
                    Pick::Quit => break,
                    Pick::Back => {}
                    Pick::Select(0) => {
                        ws.set_auto(false)?;
                        ws.select(None)?;
                        history_allowed = false;
                        connection.take();
                        view.model = None;
                        view.effort = None;
                    }
                    Pick::Select(i) => {
                        let provider = Provider::ALL[i - 1];
                        let mut profile_result = selected_profile(provider);
                        if let Some(reason) = provider.blocked() {
                            view.failure = Some(format!("{}: {}", provider.label(), reason));
                        } else {
                            // No auth side effects until the user selects an explicit action.
                            let saved = profile_result.is_ok();
                            let previous = !saved && launcher::previous_sign_in(provider);
                            let action_labels = if saved {
                                if provider == Provider::ChatGpt {
                                    ["Use saved sign-in", "Sign in again", "Back"]
                                } else {
                                    ["Use saved sign-in", "Back", ""]
                                }
                            } else if previous {
                                [
                                    "Use previous sign-in (~/.logvyr-chatgpt-test)",
                                    "Sign in with browser",
                                    "Back",
                                ]
                            } else if provider == Provider::Claude {
                                ["Enter workspace API key (metered API)", "Back", ""]
                            } else {
                                ["Sign in with browser", "Back", ""]
                            };
                            let count = if previous || (saved && provider == Provider::ChatGpt) {
                                3
                            } else {
                                2
                            };
                            let choice = pick(
                                &mut view.screen,
                                &mut out,
                                &mut scratch,
                                provider.label(),
                                (count, |i| action_labels[i]),
                                0,
                                Key::Open,
                            )?;
                            match choice {
                                Pick::Quit => break,
                                Pick::Back => {}
                                Pick::Select(n) if n == count - 1 => {}
                                Pick::Select(n) => {
                                    let login = if saved { n == 1 } else { !previous || n == 1 };
                                    let reuse = previous && n == 0;
                                    let mut proceed = true;
                                    if login {
                                        // Browser/API key setup runs in normal terminal mode,
                                        // without closing the session or losing the draft.
                                        // Reauthentication must release the same profile lock.
                                        if current == i {
                                            connection.take();
                                            history_allowed = false;
                                        }
                                        drop(_terminal_guard);
                                        let result = launcher::sign_in(provider, None);
                                        _terminal_guard = terminal::Terminal::enter()?;
                                        view.screen.invalidate();
                                        view.resize(
                                            &mut runtime,
                                            session,
                                            terminal::Terminal::size()?,
                                        )?;
                                        if let Err(error) = result {
                                            view.failure = Some(failure_label("Sign in", &error));
                                            proceed = false;
                                        }
                                    } else if reuse
                                        && let Err(error) = launcher::reuse_previous(provider)
                                    {
                                        view.failure = Some(failure_label("Sign in", &error));
                                        proceed = false;
                                    }
                                    if proceed {
                                        profile_result = selected_profile(provider);
                                        if current == i
                                            && connection.is_some()
                                            && ws
                                                .selection()
                                                .is_some_and(Selection::profile_current)
                                        {
                                            notice = Some("Already selected / Ctrl+K Model");
                                        } else if let Ok(profile) = &profile_result {
                                            // Even within a fresh shell, any existing record has
                                            // unknown durable provenance. Require explicit consent
                                            // before changing the destination of completed context.
                                            let existing = runtime.visit(session, |_| Ok(()))? != 0;
                                            let confirmed = if existing
                                                || provider == Provider::Claude
                                            {
                                                let prompt = if existing {
                                                    format!(
                                                        "Send history to {} / {:?}?",
                                                        provider.label(),
                                                        profile
                                                    )
                                                } else {
                                                    "Claude uses metered API credits".to_owned()
                                                };
                                                let options = [
                                                    "Cancel",
                                                    if existing && provider == Provider::Claude {
                                                        "Authorize history transfer and metered API"
                                                    } else if existing {
                                                        "Authorize history transfer"
                                                    } else {
                                                        "Authorize metered API"
                                                    },
                                                ];
                                                match pick(
                                                    &mut view.screen,
                                                    &mut out,
                                                    &mut scratch,
                                                    &prompt,
                                                    (options.len(), |i| options[i]),
                                                    0,
                                                    Key::Open,
                                                )? {
                                                    Pick::Select(1) => true,
                                                    Pick::Quit => break,
                                                    _ => false,
                                                }
                                            } else {
                                                true
                                            };
                                            if confirmed {
                                                view.draw(
                                                    phase,
                                                    Some("Loading models..."),
                                                    &mut out,
                                                )?;
                                                let mut quit = false;
                                                let result =
                                                    C::open_managed(provider, profile, |choices| {
                                                        match pick(
                                                            &mut view.screen,
                                                            &mut out,
                                                            &mut scratch,
                                                            "Model",
                                                            (choices.len(), |i| {
                                                                choices
                                                                    .get(i)
                                                                    .expect("catalog index")
                                                            }),
                                                            0,
                                                            Key::ModelPicker,
                                                        )? {
                                                            Pick::Select(i) => Ok(Some(i)),
                                                            Pick::Back => Ok(None),
                                                            Pick::Quit => {
                                                                quit = true;
                                                                Ok(None)
                                                            }
                                                        }
                                                    });
                                                if quit {
                                                    break;
                                                }
                                                match result {
                                                    Ok(Some(c)) => {
                                                        let model = c.model();
                                                        let effort = c
                                                            .supports_effort()
                                                            .then_some(ovvu::runtime::Effort::Auto);
                                                        ws.set_auto(false)?;
                                                        ws.select(Some(Selection {
                                                            provider,
                                                            profile: profile.clone(),
                                                            model: model.to_string(),
                                                            effort: effort
                                                                .map(|e| e.label().to_owned()),
                                                        }))?;
                                                        view.model = Some(model);
                                                        view.effort = effort;
                                                        connection = Some(c);
                                                        history_allowed = true;
                                                    }
                                                    Ok(None) => {}
                                                    Err(error) => {
                                                        view.failure =
                                                            Some(failure_label("Connect", &error))
                                                    }
                                                }
                                            }
                                        } else {
                                            view.failure = Some(failure_label(
                                                "Profile",
                                                profile_result.as_ref().unwrap_err(),
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                view.resize(&mut runtime, session, terminal::Terminal::size()?)?;
            }
            #[cfg(unix)]
            Key::ModelPicker if view.model.is_some() && phase == Phase::Idle => {
                view.draw(phase, Some("Loading models..."), &mut out)?;
                let mut quit = false;
                let mut picked = false;
                #[allow(unused_mut)]
                let mut choose = |choices: &ovvu::provider_wire::ModelChoices, current| match pick(
                    &mut view.screen,
                    &mut out,
                    &mut scratch,
                    "Model",
                    (choices.len(), |i| choices.get(i).expect("picker index")),
                    current,
                    Key::ModelPicker,
                )? {
                    Pick::Select(i) => {
                        picked = true;
                        Ok(Some(i))
                    }
                    Pick::Back => Ok(None),
                    Pick::Quit => {
                        quit = true;
                        Ok(None)
                    }
                };
                let result = if let Some(c) = connection.as_mut() {
                    c.choose_model(choose)
                } else {
                    #[cfg(all(unix, not(feature = "fixtures")))]
                    if let Some(ws) = &workspace {
                        let saved = ws.selection().expect("saved selection");
                        if !saved.profile_current() {
                            Err(io::Error::other("profile binding changed"))
                        } else {
                            C::open_managed(saved.provider, &saved.profile, |choices| {
                                let current =
                                    choices.iter().position(|m| m == saved.model).unwrap_or(0);
                                choose(choices, current)
                            })
                            .map(|selected| {
                                if let Some(c) = selected {
                                    connection = Some(c);
                                }
                            })
                        }
                    } else {
                        let (profile, _) = selection.expect("explicit selected provider");
                        choose_connection(
                            &mut connection,
                            profile,
                            view.model.as_deref().expect("selected model"),
                            choose,
                        )
                    }
                    #[cfg(not(all(unix, not(feature = "fixtures"))))]
                    {
                        let (profile, _) = selection.expect("explicit selected provider");
                        choose_connection(
                            &mut connection,
                            profile,
                            view.model.as_deref().expect("selected model"),
                            choose,
                        )
                    }
                };
                #[cfg(any(not(unix), feature = "fixtures"))]
                let _ = picked;
                if quit {
                    break;
                }
                if let Err(error) = result {
                    view.failure = Some(failure_label("Catalog", &error));
                }
                if let Some(c) = connection.as_ref() {
                    let model = c.model();
                    if view.model.as_deref() != Some(model.as_ref()) && c.supports_effort() {
                        view.effort = Some(Default::default());
                    }
                    view.model = Some(model);
                    #[cfg(all(unix, not(feature = "fixtures")))]
                    if let Some(ws) = &mut workspace {
                        if picked {
                            ws.set_auto(false)?;
                        }
                        let mut saved = ws.selection().expect("selected provider").clone();
                        saved.model = view.model.as_deref().expect("selected model").to_owned();
                        saved.effort = view.effort.map(|e| e.label().to_owned());
                        ws.select(Some(saved))?;
                    }
                }
                view.resize(&mut runtime, session, terminal::Terminal::size()?)?;
            }
            Key::EffortPicker if view.effort.is_some() && phase == Phase::Idle => {
                use ovvu::runtime::Effort;
                let choices = Effort::ALL.map(Effort::label);
                match pick(
                    &mut view.screen,
                    &mut out,
                    &mut scratch,
                    "Requested effort",
                    (choices.len(), |i| choices[i]),
                    view.effort.unwrap_or_default() as usize,
                    Key::EffortPicker,
                )? {
                    Pick::Select(i) => {
                        view.effort = Some(Effort::ALL[i]);
                        #[cfg(all(unix, not(feature = "fixtures")))]
                        if let Some(ws) = &mut workspace {
                            let mut saved = ws.selection().expect("selected provider").clone();
                            saved.effort = Some(Effort::ALL[i].label().to_owned());
                            ws.select(Some(saved))?;
                        }
                    }
                    Pick::Back => {}
                    Pick::Quit => break,
                }
                view.resize(&mut runtime, session, terminal::Terminal::size()?)?;
            }
            Key::Enter if view.model.is_none() => {
                notice = Some(if managed {
                    "Ctrl+O select provider / ovvu auth list"
                } else {
                    super::live_provider::OFFLINE_HINT
                });
            }
            #[cfg(unix)]
            Key::Enter if phase == Phase::Idle && !view.editor.text().trim().is_empty() => {
                let draft = view.editor.text();
                let explicit_text = managed.then(|| text_prompt(draft)).flatten();
                if explicit_text.is_some_and(|prompt| prompt.trim().is_empty()) {
                    view.draw(phase, Some("Enter a request after /text"), &mut out)?;
                    continue;
                }
                let prompt_start = explicit_text.map_or(0, |prompt| draft.len() - prompt.len());
                #[cfg(all(unix, not(feature = "fixtures")))]
                let auto_task = workspace
                    .as_ref()
                    .filter(|ws| prompt_start == 0 && ws.auto_enabled())
                    .map(|_| super::auto_route::classify(view.editor.text()));
                #[cfg(all(unix, not(feature = "fixtures")))]
                let mut auto_text = false;
                #[cfg(all(unix, not(feature = "fixtures")))]
                if let Some(ws) = &mut workspace {
                    if let Some(task) = auto_task {
                        use super::auto_route::AutoTurn;
                        let target = match ws.auto_target(task, view.editor.text(), || {
                            ovvu::chatgpt_plan::previous_answer_visible(|v| {
                                runtime.visit(session, v)
                            })
                        }) {
                            Ok(AutoTurn::Text) => {
                                auto_text = true;
                                None
                            }
                            Ok(AutoTurn::Standard(target)) => target,
                            Err(error) => {
                                view.failure = Some(
                                    match error.to_string().as_str() {
                                        "no qualified Auto route for tools" => {
                                            "Auto: no qualified route for tools"
                                        }
                                        "current Auto account grant unavailable" => {
                                            "Auto: current account grant unavailable"
                                        }
                                        _ => "Auto: configuration unavailable",
                                    }
                                    .into(),
                                );
                                view.draw(phase, None, &mut out)?;
                                continue;
                            }
                        };
                        if let Some(target) = target {
                            let old = ws.selection().expect("selected route");
                            let crossed =
                                old.provider != target.provider || old.profile != target.profile;
                            if crossed && runtime.visit(session, |_| Ok(()))? != 0 {
                                let destination = format!(
                                    "Send history to {} {} / {}",
                                    target.provider.label(),
                                    target.model,
                                    approval_text(
                                        target.profile.to_str().expect("validated profile")
                                    ),
                                );
                                let width = view.screen.size().0.saturating_sub(
                                    2 * composer::padding(view.screen.size().0) + 4,
                                );
                                if destination
                                    .chars()
                                    .map(Screen::display_cells)
                                    .sum::<usize>()
                                    > width
                                {
                                    view.draw(
                                        phase,
                                        Some("Auto: widen terminal to review exact destination"),
                                        &mut out,
                                    )?;
                                    continue;
                                }
                                let geometry = view.screen.size();
                                let options = ["Cancel", destination.as_str()];
                                match pick(
                                    &mut view.screen,
                                    &mut out,
                                    &mut scratch,
                                    "Auto transfer",
                                    (options.len(), |i| options[i]),
                                    0,
                                    Key::Open,
                                )? {
                                    Pick::Select(1) if terminal::Terminal::size()? == geometry => {}
                                    Pick::Quit => break,
                                    _ => {
                                        view.draw(
                                            phase,
                                            Some("History transfer not authorized"),
                                            &mut out,
                                        )?;
                                        continue;
                                    }
                                }
                            }
                            if !target.profile_current()
                                || !ws.auto_allowed(&target).unwrap_or(false)
                            {
                                view.draw(
                                    phase,
                                    Some("Auto: account binding or grant changed"),
                                    &mut out,
                                )?;
                                continue;
                            }
                            connection.take();
                            let connecting = format!(
                                "Auto {} / {} / {}",
                                target.provider.name(),
                                target.model,
                                task.label()
                            );
                            view.draw(phase, Some(&connecting), &mut out)?;
                            match C::restore_managed(
                                target.provider,
                                &target.profile,
                                &target.model,
                            ) {
                                Ok(c) => {
                                    view.model = Some(c.model());
                                    view.effort = target.requested_effort();
                                    ws.select(Some(target))?;
                                    connection = Some(c);
                                    if crossed {
                                        history_allowed = true;
                                    }
                                }
                                Err(error) => {
                                    view.failure = Some(failure_label("Auto connect", &error));
                                    view.draw(phase, None, &mut out)?;
                                    continue;
                                }
                            }
                        }
                    }
                    let saved = ws.selection().expect("selected provider");
                    if connection.is_none() {
                        if !saved.profile_current() {
                            view.draw(
                                phase,
                                Some("Profile binding changed; Ctrl+O reselect"),
                                &mut out,
                            )?;
                            continue;
                        }
                        view.draw(phase, Some("Connecting..."), &mut out)?;
                        match C::restore_managed(saved.provider, &saved.profile, &saved.model) {
                            Ok(c) => connection = Some(c),
                            Err(error) => {
                                view.failure = Some(failure_label("Connect", &error));
                                view.draw(phase, None, &mut out)?;
                                continue;
                            }
                        }
                    }
                    if !history_allowed {
                        if runtime.visit(session, |_| Ok(()))? != 0 {
                            let title = match saved.provider {
                                super::launcher::Provider::ChatGpt => {
                                    "Send existing history to ChatGPT?"
                                }
                                super::launcher::Provider::Claude => {
                                    "Send existing history to Claude (metered)?"
                                }
                                _ => "Send existing history?",
                            };
                            let options =
                                ["Cancel", "Authorize configured account for this session"];
                            match pick(
                                &mut view.screen,
                                &mut out,
                                &mut scratch,
                                title,
                                (options.len(), |i| options[i]),
                                0,
                                Key::Open,
                            )? {
                                Pick::Select(1) => {}
                                Pick::Quit => break,
                                _ => {
                                    view.draw(
                                        phase,
                                        Some("History transfer not authorized"),
                                        &mut out,
                                    )?;
                                    continue;
                                }
                            }
                        }
                        history_allowed = true;
                    }
                    if let Some(task) = auto_task {
                        let route = format!(
                            "Auto {} / {} / {}",
                            saved.provider.name(),
                            saved.model,
                            if auto_text { "text" } else { task.label() }
                        );
                        runtime.record_note(session, stamp()?, &route)?;
                        view.draw(phase, Some(&route), &mut out)?;
                    }
                }
                let selected = match if let Some(c) = connection.as_mut() {
                    Ok(c)
                } else {
                    let (profile, _) = selection.expect("explicit selected provider");
                    ensure_connection(&mut connection, profile, &mut view)
                } {
                    Ok(c) => c,
                    Err(error) => {
                        view.failure = Some(failure_label("Connect", &error));
                        view.draw(phase, None, &mut out)?;
                        continue;
                    }
                };
                #[cfg(all(feature = "chatgpt-plan", not(feature = "fixtures")))]
                if prompt_start == 0
                    && !auto_text
                    && (view.editor.text().starts_with("/memory ")
                        || view.editor.text().starts_with("/agent ")
                        || (workspace.is_some() && selected.memory_connection().is_some()))
                {
                    let Some(ws) = &workspace else {
                        view.draw(phase, Some("Memory requires managed workspace"), &mut out)?;
                        continue;
                    };
                    let Some(c) = selected.memory_connection() else {
                        view.draw(
                            phase,
                            Some("Memory tools currently require ChatGPT"),
                            &mut out,
                        )?;
                        continue;
                    };
                    let root = ws.sessions_root();
                    let profile = &ws.selection().expect("selected profile").profile;
                    let local = if !view.editor.text().starts_with("/memory ") {
                        match ws.local_tools() {
                            Ok(tools) => Some(tools),
                            Err(_) => {
                                view.draw(
                                    phase,
                                    Some("Invalid local tool configuration"),
                                    &mut out,
                                )?;
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    match memory_turn(
                        c,
                        &mut runtime,
                        session,
                        &mut view,
                        &mut out,
                        (&root, profile, local),
                    ) {
                        Ok(true) => break,
                        Ok(false) => {}
                        Err(error) => {
                            view.failure = Some(failure_label("Agent", &error));
                            view.replay(&mut runtime, session)?;
                            view.draw(runtime.phase(session)?, None, &mut out)?;
                        }
                    }
                    if runtime.phase(session)? == Phase::Unresolved {
                        connection.take();
                        history_allowed = false;
                    }
                    continue;
                }
                match prepare_admitted(
                    selected,
                    &mut runtime,
                    session,
                    &mut view,
                    prompt_start,
                    stamp,
                )? {
                    None => {}
                    Some((turn, request)) => {
                        let interrupt = request.interrupt();
                        view.pending = Some(PendingPresentation {
                            turn,
                            started: std::time::Instant::now(),
                        });
                        if drive::<BATCH_SIZE, BATCH_WAIT_MS>(
                            &mut runtime,
                            (session, turn),
                            &mut view,
                            &mut out,
                            (
                                move |emit| request.generate(emit).map(Receipt::Measured),
                                interrupt,
                            ),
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
        #[cfg(unix)]
        if phase == Phase::Unresolved {
            // No further turn is admitted. Worker has joined, so release the
            // scoped Agent, token and profile lock; keep the local journal/UI.
            connection.take();
            #[cfg(all(unix, not(feature = "fixtures")))]
            {
                history_allowed = false;
            }
        }
        view.draw(
            phase,
            notice.or_else(|| {
                (managed && view.model.is_none() && view.failure.is_none())
                    .then_some("Ctrl+S Sessions / Ctrl+O Provider")
            }),
            &mut out,
        )?;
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
    fn setup(path: &Path) -> (Runtime, SessionId, View) {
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
            mut visit: impl FnMut(
                &mut dyn FnMut(journal::Event<'_>) -> io::Result<()>,
            ) -> io::Result<u64>,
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
                    let c = AdmissionFixture::<true>::open(
                        Path::new("ok"),
                        v.model.as_deref().unwrap(),
                    )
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

    fn reopen_projection(
        path: &Path,
        fused: bool,
        detail: Detail,
        size: (usize, usize),
    ) -> Vec<u8> {
        let mut runtime = Runtime::default();
        let mut view = View {
            screen: Screen::new(size.0, size.1).unwrap(),
            transcript: Transcript::default(),
            editor: Editor::default(),
            shell: Shell {
                detail,
                ..Default::default()
            },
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
            shell: Shell {
                detail,
                ..Default::default()
            },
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
            shell: Shell {
                detail: Detail::Compact,
                ..Default::default()
            },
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
            shell: Shell {
                detail,
                ..Default::default()
            },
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
            shell: Shell {
                detail,
                ..Default::default()
            },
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
                                shell: Shell {
                                    detail: Detail::Compact,
                                    ..Default::default()
                                },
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
        failure: None,
        pending: None,
        history: 0,
        cursor: Default::default(),
        model: None,
        effort: Default::default(),
    };
    view.shell.path(session, &path);
    view.replay(&mut runtime, session).unwrap();
    let mut wire = Vec::new();
    view.draw(Phase::Idle, None, &mut wire).unwrap();
    assert!(
        wire.windows(b"Ctrl+P Help".len())
            .any(|x| x == b"Ctrl+P Help")
    );
    view.editor.insert("z").unwrap();
    view.draw(Phase::Idle, None, &mut wire).unwrap();
    let marker = b"\x1b[37;7H\x1b[0;90mz";
    assert!(wire.windows(marker.len()).any(|x| x == marker));
    runtime.close(session).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"LOGVYR\x01\0");
    std::fs::remove_file(path).unwrap();
}
