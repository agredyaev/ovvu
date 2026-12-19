//! Foreground conversation loop for native offline and connected terminals.
//!
//! The UI owns projection, routing and key handling. Runtime alone commits
//! journal events. A scoped transport worker owns a request and reports data
//! to the foreground loop; the worker cannot apply decisions or mutate Runtime.
#[cfg(all(unix, feature = "chatgpt-plan", not(feature = "fixtures")))]
mod children;
mod operations;
mod provider;
use self::provider::TextConnection;
#[cfg(unix)]
use self::provider::TextRequest;
use super::tui_view::{
    Shell, conversation_region, editor_footer, editor_header, editor_history_at, editor_replay,
    editor_replay_with,
};
use super::*;
use keys::Key;
use operations::inspect_operations;
#[cfg(all(test, unix, feature = "chatgpt-plan"))]
use operations::{operation_fields, operation_preview, recent_operations};
#[cfg(all(test, unix, feature = "chatgpt-plan"))]
use ovvu::chatgpt_plan::Role;
use ovvu::transcript::HistoryPage;
#[cfg(unix)]
use ovvu::{
    journal::MAX_DELTA_BATCH,
    runtime::{ProviderEvent, TurnId},
};
pub(super) use provider::SelectedConnection;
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
#[path = "../../tests/support/history_reference.rs"]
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
    type Connection = self::provider::ManagedConnection;
    #[cfg(not(any(feature = "chatgpt-plan", feature = "claude-api")))]
    type Connection = self::provider::SelectedConnection;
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

#[cfg(all(unix, not(feature = "fixtures")))]
enum SubmitRoute {
    Ready { text_only: bool },
    Stay,
    Quit,
}

// Both prompts start with Cancel selected. The native picker owns key
// decoding and drawing; route admission checks the geometry after selection.
#[cfg(all(unix, not(feature = "fixtures")))]
fn history_picker(
    screen: &mut Screen,
    out: &mut impl Write,
    scratch: &mut String,
    title: &str,
    labels: [&str; 2],
) -> io::Result<Pick> {
    pick(
        screen,
        out,
        scratch,
        title,
        (2, |i| labels[i]),
        0,
        Key::Open,
    )
}

/// Prepare the provider for one managed submission. Entry is restricted to
/// Idle. A cancelled or stale confirmation returns before request admission.
/// The caller keeps the draft and owns the later durable submit and dispatch.
#[cfg(all(unix, not(feature = "fixtures")))]
fn prepare_managed_route<C: TextConnection, W: Write>(
    ws: &mut super::launcher::Workspace,
    (runtime, session): (&mut Runtime, SessionId),
    (view, out, scratch): (&mut View, &mut W, &mut String),
    (connection, history_allowed): (&mut Option<C>, &mut bool),
    prompt_start: usize,
    (mut confirm, geometry_now): (
        impl FnMut(&mut Screen, &mut W, &mut String, &str, [&str; 2]) -> io::Result<Pick>,
        impl FnOnce() -> io::Result<(usize, usize)>,
    ),
) -> io::Result<SubmitRoute> {
    let phase = Phase::Idle;
    let auto_task = (prompt_start == 0 && ws.auto_enabled())
        .then(|| super::auto_route::classify(view.editor.text()));
    let mut auto_text = false;
    if let Some(task) = auto_task {
        use super::auto_route::AutoTurn;
        let target = match ws.auto_target(task, view.editor.text(), || {
            ovvu::chatgpt_plan::previous_answer_visible(|v| runtime.visit(session, v))
        }) {
            Ok(AutoTurn::Text) => {
                auto_text = true;
                None
            }
            Ok(AutoTurn::Standard(target)) => target,
            Err(error) => {
                view.failure = Some(
                    match error.to_string().as_str() {
                        "no qualified Auto route for tools" => "Auto: no qualified route for tools",
                        "current Auto account grant unavailable" => {
                            "Auto: current account grant unavailable"
                        }
                        _ => "Auto: configuration unavailable",
                    }
                    .into(),
                );
                view.draw(phase, None, out)?;
                return Ok(SubmitRoute::Stay);
            }
        };
        if let Some(target) = target {
            let old = ws.selection().expect("selected route");
            let crossed = old.provider != target.provider || old.profile != target.profile;
            // Only a nonempty journal needs cross-account confirmation.
            if crossed && runtime.visit(session, |_| Ok(()))? != 0 {
                let destination = format!(
                    "Send history to {} {} / {}",
                    target.provider.label(),
                    target.model,
                    approval_text(target.profile.to_str().expect("validated profile")),
                );
                let width = view
                    .screen
                    .size()
                    .0
                    .saturating_sub(2 * composer::padding(view.screen.size().0) + 4);
                if destination
                    .chars()
                    .map(Screen::display_cells)
                    .sum::<usize>()
                    > width
                {
                    view.draw(
                        phase,
                        Some("Auto: widen terminal to review exact destination"),
                        out,
                    )?;
                    return Ok(SubmitRoute::Stay);
                }
                let geometry = view.screen.size();
                let options = ["Cancel", destination.as_str()];
                match confirm(&mut view.screen, out, scratch, "Auto transfer", options)? {
                    Pick::Select(1) if geometry_now()? == geometry => {}
                    Pick::Quit => return Ok(SubmitRoute::Quit),
                    _ => {
                        view.draw(phase, Some("History transfer not authorized"), out)?;
                        return Ok(SubmitRoute::Stay);
                    }
                }
            }
            // Recheck the account binding and grant after the modal returns.
            if !target.profile_current() || !ws.auto_allowed(&target).unwrap_or(false) {
                view.draw(phase, Some("Auto: account binding or grant changed"), out)?;
                return Ok(SubmitRoute::Stay);
            }
            connection.take();
            let connecting = format!(
                "Auto {} / {} / {}",
                target.provider.name(),
                target.model,
                task.label()
            );
            view.draw(phase, Some(&connecting), out)?;
            match C::restore_managed(target.provider, &target.profile, &target.model) {
                Ok(c) => {
                    view.model = Some(c.model());
                    view.effort = target.requested_effort();
                    ws.select(Some(target))?;
                    *connection = Some(c);
                    if crossed {
                        *history_allowed = true;
                    }
                }
                Err(error) => {
                    view.failure = Some(failure_label("Auto connect", &error));
                    view.draw(phase, None, out)?;
                    return Ok(SubmitRoute::Stay);
                }
            }
        }
    }
    let saved = ws.selection().expect("selected provider");
    if connection.is_none() {
        if !saved.profile_current() {
            view.draw(phase, Some("Profile binding changed; Ctrl+O reselect"), out)?;
            return Ok(SubmitRoute::Stay);
        }
        view.draw(phase, Some("Connecting..."), out)?;
        match C::restore_managed(saved.provider, &saved.profile, &saved.model) {
            Ok(c) => *connection = Some(c),
            Err(error) => {
                view.failure = Some(failure_label("Connect", &error));
                view.draw(phase, None, out)?;
                return Ok(SubmitRoute::Stay);
            }
        }
    }
    if !*history_allowed {
        if runtime.visit(session, |_| Ok(()))? != 0 {
            let title = match saved.provider {
                super::launcher::Provider::ChatGpt => "Send existing history to ChatGPT?",
                super::launcher::Provider::Claude => "Send existing history to Claude (metered)?",
                _ => "Send existing history?",
            };
            let options = ["Cancel", "Authorize configured account for this session"];
            match confirm(&mut view.screen, out, scratch, title, options)? {
                Pick::Select(1) => {}
                Pick::Quit => return Ok(SubmitRoute::Quit),
                _ => {
                    view.draw(phase, Some("History transfer not authorized"), out)?;
                    return Ok(SubmitRoute::Stay);
                }
            }
        }
        *history_allowed = true;
    }
    if let Some(task) = auto_task {
        let route = format!(
            "Auto {} / {} / {}",
            saved.provider.name(),
            saved.model,
            if auto_text { "text" } else { task.label() }
        );
        runtime.record_note(session, stamp()?, &route)?;
        view.draw(phase, Some(&route), out)?;
    }
    Ok(SubmitRoute::Ready {
        text_only: auto_text,
    })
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
        shell: Shell::with_detail(Detail::Compact),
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
                    self::provider::OFFLINE_HINT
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
                let text_only = match workspace.as_mut() {
                    Some(ws) => match prepare_managed_route(
                        ws,
                        (&mut runtime, session),
                        (&mut view, &mut out, &mut scratch),
                        (&mut connection, &mut history_allowed),
                        prompt_start,
                        (history_picker, terminal::Terminal::size),
                    )? {
                        SubmitRoute::Ready { text_only } => text_only,
                        SubmitRoute::Stay => continue,
                        SubmitRoute::Quit => break,
                    },
                    None => false,
                };
                #[cfg(all(unix, not(feature = "fixtures"), not(feature = "chatgpt-plan")))]
                let _ = text_only;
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
                    && !text_only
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
mod tests;

#[cfg(all(test, not(feature = "fixtures")))]
mod startup_test;
