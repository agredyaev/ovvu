//! Single-owner turn projection. No transport execution or implicit retries.
use crate::journal::{Event, Journal, Kind};
use std::{borrow::Cow, io, num::NonZeroU64, path::Path};

pub const MAX_OPEN_SESSIONS: usize = 128;
const MAX_CHILD_TEXT: usize = 64 * 1024;

// A transient assignment, never retained in Runtime. Existing journals
// and fixture callers may omit the new fields.
pub(crate) const MAX_ROLE_SKILL: usize = 16 * 1024;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildSpec<'a> {
    pub journal: &'a str,
    #[serde(borrow)]
    pub prompt: Cow<'a, str>,
    #[serde(default, borrow)]
    pub role: Option<Cow<'a, str>>,
    #[serde(default)]
    pub skill: Option<&'a str>,
    #[serde(default)]
    pub tools: bool,
    #[serde(default)]
    pub read_only: bool,
}
impl ChildSpec<'_> {
    pub fn skill(&self) -> Option<&str> {
        self.skill.filter(|s| !s.is_empty())
    }
    fn brief(&self) -> Cow<'_, str> {
        match self.role.as_deref() {
            Some(role) => Cow::Owned(format!("Role: {role}\nAssignment: {}", self.prompt)),
            None => Cow::Borrowed(&self.prompt),
        }
    }
}

/// Validate the portable local child journal name, not a path.
pub fn valid_child_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn spawn_request(action: &str) -> io::Result<ChildSpec<'_>> {
    let json = action
        .strip_prefix("session.spawn: ")
        .ok_or_else(|| invalid("not a session.spawn request"))?;
    let request: ChildSpec<'_> =
        serde_json::from_str(json).map_err(|_| invalid("invalid spawn request"))?;
    if request.read_only && !request.tools
        || !valid_child_name(request.journal)
        || request.prompt.trim().is_empty()
        || request.prompt.len() > MAX_CHILD_TEXT
        || request
            .role
            .as_deref()
            .is_some_and(|s| s.trim().is_empty() || s.len() > 96 || s.chars().any(char::is_control))
        || request
            .skill()
            .is_some_and(|s| !crate::skills::valid_name(s))
    {
        return Err(invalid("invalid child identity or prompt budget"));
    }
    Ok(request)
}

/// Runtime-local handle. Slot generation prevents stale handles after detach/reopen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct SessionId(NonZeroU64);

const SLOT_BITS: u32 = MAX_OPEN_SESSIONS.trailing_zeros();
const SLOT_MASK: u64 = MAX_OPEN_SESSIONS as u64 - 1;
const MAX_GENERATION: u64 = u64::MAX >> SLOT_BITS;
const _: () = assert!(MAX_OPEN_SESSIONS.is_power_of_two());

impl SessionId {
    // Slots are bounded; generation zero is never issued. Exhausted slots
    // are retired, never wrapped. The encoding is runtime-local, not wire.
    fn new(slot: usize, generation: u64) -> Self {
        debug_assert!(slot < MAX_OPEN_SESSIONS && (1..=MAX_GENERATION).contains(&generation));
        Self(NonZeroU64::new((generation << SLOT_BITS) | slot as u64).expect("live generation"))
    }
    fn slot(self) -> usize {
        (self.0.get() & SLOT_MASK) as usize
    }
    fn generation(self) -> u64 {
        self.0.get() >> SLOT_BITS
    }
    /// One-based slot label for local navigation; not an authority token.
    pub fn number(self) -> usize {
        self.slot() + 1
    }
}

/// A turn's durable identity inside its session is the sequence of TurnStarted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TurnId {
    session: SessionId,
    start: u64,
}

impl TurnId {
    pub fn session(self) -> SessionId {
        self.session
    }

    /// The durable start of this turn in its own session journal.
    pub fn start_sequence(self) -> u64 {
        self.start
    }
}

/// A tool call belongs to a turn; its identity is its ToolRequested sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ToolCallId {
    turn: TurnId,
    request: u64,
}

impl ToolCallId {
    pub fn turn(self) -> TurnId {
        self.turn
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Idle,
    Running,
    AwaitingApproval,
    ToolRunning,
    Cancelling,
    Unresolved,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Completed,
    Cancelled,
    Failed,
}

/// Requested effort, not a claim of support. Each adapter owns its wire mapping.
/// Auto leaves provider defaults unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Effort {
    #[default]
    Auto,
    Low,
    Medium,
    High,
    XHigh,
    Max,
}
impl Effort {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::XHigh,
        Self::Max,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }
}

/// Actual provider-reported token counts; missing counts are represented by None.
/// Each adapter owns the interpretation of its provider's accounting.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}
impl Usage {
    pub const ZERO: Self = Self {
        input_tokens: 0,
        output_tokens: 0,
    };
    /// No partial token total when any round is missing or overflows.
    pub fn sum(total: Option<Self>, next: Option<Self>) -> Option<Self> {
        let (a, b) = total.zip(next)?;
        Some(Self {
            input_tokens: a.input_tokens.checked_add(b.input_tokens)?,
            output_tokens: a.output_tokens.checked_add(b.output_tokens)?,
        })
    }
}

/// Borrowed normalized provider input. Approval and tool results are deliberately
/// absent: they arrive only through trusted local operations.
pub enum ProviderEvent<'a> {
    Delta(&'a str),
    ToolRequest(&'a str),
    Terminal(Outcome),
    Lost,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

// One transition table for admission and replay. No external effects.
pub(crate) fn transition(phase: Phase, kind: Kind, text: &str) -> io::Result<Phase> {
    use Phase::*;
    if kind == Kind::TurnCompleted {
        crate::journal::TurnStats::decode(text)?;
    }
    if matches!(
        kind,
        Kind::CancelRequested
            | Kind::TurnCancelled
            | Kind::TurnFailed
            | Kind::TurnAbandoned
            | Kind::ToolApproved
            | Kind::ToolDenied
    ) && !text.is_empty()
    {
        return Err(invalid("unexpected lifecycle payload"));
    }
    if kind == Kind::ToolRequested && text.is_empty() {
        return Err(invalid("empty tool request"));
    }
    match (phase, kind) {
        (Idle, Kind::User | Kind::Assistant | Kind::Note) => Ok(Idle),
        (Idle, Kind::TurnStarted) => Ok(Running),
        (Running | Cancelling, Kind::TextDelta) => Ok(phase),
        (Running, Kind::ToolRequested) => Ok(AwaitingApproval),
        (AwaitingApproval, Kind::ToolApproved) => Ok(ToolRunning),
        (AwaitingApproval, Kind::ToolDenied) => Ok(Running),
        (ToolRunning, Kind::ToolResult) => Ok(Running),
        (Running | AwaitingApproval, Kind::CancelRequested) => Ok(Cancelling),
        (
            Running | Cancelling | AwaitingApproval,
            Kind::TurnCompleted | Kind::TurnCancelled | Kind::TurnFailed,
        ) => Ok(Idle),
        (
            Running | Cancelling | AwaitingApproval | ToolRunning | Unresolved,
            Kind::TurnAbandoned,
        ) => Ok(Idle),
        _ => Err(invalid("invalid turn transition")),
    }
}

/// Columns share the same slot index. History and prompts remain in the journal.
/// Closed slots retain only small scalar metadata and may be reused.
#[derive(Default)]
pub struct Runtime {
    journals: Vec<Option<Journal>>,
    generations: Vec<u64>,
    phases: Vec<Phase>,
    starts: Vec<u64>,
}

impl Runtime {
    fn available_slot(&mut self) -> io::Result<usize> {
        if let Some(i) = self
            .journals
            .iter()
            .enumerate()
            .position(|(i, j)| j.is_none() && self.generations[i] < MAX_GENERATION)
        {
            return Ok(i);
        }
        let i = self.journals.len();
        if i >= MAX_OPEN_SESSIONS {
            return Err(invalid("session slot budget exhausted"));
        }
        // Reserve all columns before changing any length.
        self.journals.try_reserve(1).map_err(io::Error::other)?;
        self.generations.try_reserve(1).map_err(io::Error::other)?;
        self.phases.try_reserve(1).map_err(io::Error::other)?;
        self.starts.try_reserve(1).map_err(io::Error::other)?;
        self.journals.push(None);
        self.generations.push(0);
        self.phases.push(Phase::Idle);
        self.starts.push(0);
        Ok(i)
    }

    fn install(&mut self, slot: usize, journal: Journal, phase: Phase, start: u64) -> SessionId {
        self.generations[slot] += 1;
        self.journals[slot] = Some(journal);
        self.phases[slot] = phase;
        self.starts[slot] = start;
        SessionId::new(slot, self.generations[slot])
    }

    pub fn create(&mut self, path: &Path) -> io::Result<SessionId> {
        let slot = self.available_slot()?;
        let journal = Journal::create(path)?;
        Ok(self.install(slot, journal, Phase::Idle, 0))
    }

    /// Reserve an empty interactive draft; no submitted turn or external
    /// effect is admitted until the journal's first full sync succeeds.
    pub fn create_draft(&mut self, path: &Path) -> io::Result<SessionId> {
        let slot = self.available_slot()?;
        let journal = Journal::create_draft(path)?;
        Ok(self.install(slot, journal, Phase::Idle, 0))
    }

    pub fn open(&mut self, path: &Path) -> io::Result<SessionId> {
        self.open_projected(path, |_| Ok(()))
    }

    /// Project validated events during reopen; publish only after success.
    pub fn open_projected(
        &mut self,
        path: &Path,
        mut project: impl FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<SessionId> {
        let slot = self.available_slot()?;
        let mut phase = Phase::Idle;
        let mut start = 0;
        // Semantic projection is fused with physical journal validation.
        let journal = Journal::open_with(path, false, |event| {
            phase = transition(phase, event.kind, event.text)?;
            if event.kind == Kind::TurnStarted {
                start = event.sequence;
            }
            project(event)
        })?;
        // Never assume an unfinished remote request did not execute.
        if phase != Phase::Idle {
            phase = Phase::Unresolved;
        }
        Ok(self.install(slot, journal, phase, start))
    }

    fn slot(&self, id: SessionId) -> io::Result<usize> {
        let i = id.slot();
        if self.generations.get(i) != Some(&id.generation())
            || !self.journals.get(i).is_some_and(Option::is_some)
        {
            return Err(invalid("stale session handle"));
        }
        Ok(i)
    }

    fn turn_slot(&self, id: TurnId) -> io::Result<usize> {
        let i = self.slot(id.session)?;
        self.ensure_healthy(i)?;
        if self.phases[i] == Phase::Idle || self.starts[i] != id.start {
            return Err(invalid("stale turn handle"));
        }
        Ok(i)
    }

    fn ensure_healthy(&self, i: usize) -> io::Result<()> {
        if !self.journals[i]
            .as_ref()
            .expect("validated slot")
            .is_healthy()
        {
            return Err(invalid("writer poisoned; reopen and inspect"));
        }
        Ok(())
    }

    pub fn phase(&self, session: SessionId) -> io::Result<Phase> {
        let i = self.slot(session)?;
        // Derive the conservative state from the canonical writer health.
        // No second flag or extra SoA column.
        Ok(if self.ensure_healthy(i).is_ok() {
            self.phases[i]
        } else {
            Phase::Unresolved
        })
    }

    /// Project live handles directly from the existing SoA columns.
    /// No snapshot allocation; the borrow prevents slot changes during iteration.
    pub fn sessions(&self) -> impl Iterator<Item = SessionId> + '_ {
        self.journals
            .iter()
            .enumerate()
            .filter_map(|(slot, journal)| {
                journal
                    .as_ref()
                    .map(|_| SessionId::new(slot, self.generations[slot]))
            })
    }

    /// A size/sequence hint for a turn-aligned suffix projection.
    /// With no TurnStarted after sequence zero there is no prefix that
    /// such a projection could omit. Neither condition validates the file.
    pub fn journal_suffix_candidate(&self, session: SessionId, min_bytes: u64) -> bool {
        self.slot(session).is_ok_and(|i| {
            self.starts[i] != 0
                && self.journals[i]
                    .as_ref()
                    .expect("validated slot")
                    .byte_len()
                    .is_ok_and(|n| n >= min_bytes)
        })
    }

    /// Borrow committed events from exactly one open local session. No retained
    /// history, new file handle, or cross-provider context transmission.
    /// Consumer chooses its own filtering and output budget.
    pub fn visit(
        &mut self,
        session: SessionId,
        visitor: impl FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<u64> {
        let i = self.slot(session)?;
        self.journals[i]
            .as_mut()
            .expect("validated slot")
            .visit(visitor)
    }

    pub fn close(&mut self, session: SessionId) -> io::Result<()> {
        let i = self.slot(session)?;
        if !matches!(self.phase(session)?, Phase::Idle | Phase::Unresolved) {
            return Err(invalid("live turn must be resolved before closing"));
        }
        self.journals[i]
            .as_mut()
            .expect("validated slot")
            .seal_empty()?;
        self.journals[i] = None;
        Ok(())
    }

    fn commit(&mut self, i: usize, kind: Kind, timestamp_ms: u64, text: &str) -> io::Result<u64> {
        self.ensure_healthy(i)?;
        let phase = transition(self.phases[i], kind, text)?;
        let seq =
            self.journals[i]
                .as_mut()
                .expect("validated slot")
                .append(kind, timestamp_ms, text)?;
        // Project only after durable append succeeds.
        self.phases[i] = phase;
        if kind == Kind::TurnStarted {
            self.starts[i] = seq;
        }
        Ok(seq)
    }

    /// Append local session metadata at an idle boundary.
    pub fn record_note(
        &mut self,
        session: SessionId,
        timestamp_ms: u64,
        text: &str,
    ) -> io::Result<()> {
        let i = self.slot(session)?;
        self.commit(i, Kind::Note, timestamp_ms, text).map(|_| ())
    }

    /// Persist the turn before crossing the provider boundary. The callback
    /// submits work, not the response; a later delta/finish drives the turn.
    /// No client process, credentials, or network protocol belongs here.
    /// A failed submission may already have reached the provider.
    pub fn submit(
        &mut self,
        session: SessionId,
        timestamp_ms: u64,
        prompt: &str,
        send: impl FnOnce(TurnId, &str) -> io::Result<()>,
    ) -> io::Result<TurnId> {
        let i = self.slot(session)?;
        let start = self.commit(i, Kind::TurnStarted, timestamp_ms, prompt)?;
        let turn = TurnId { session, start };
        // Conservative even if a callback panics and its caller catches it.
        self.phases[i] = Phase::Unresolved;
        send(turn, prompt)?;
        self.phases[i] = Phase::Running;
        Ok(turn)
    }

    /// Apply one input without retaining a queue or copying the payload.
    /// The adapter owns scheduling, decoding and the borrowed input lifetime.
    pub fn receive(
        &mut self,
        turn: TurnId,
        timestamp_ms: u64,
        event: ProviderEvent<'_>,
    ) -> io::Result<Option<ToolCallId>> {
        match event {
            ProviderEvent::Delta(text) => self.delta(turn, timestamp_ms, text)?,
            ProviderEvent::ToolRequest(action) => {
                return self.request_tool(turn, timestamp_ms, action).map(Some);
            }
            ProviderEvent::Terminal(outcome) => self.finish(turn, timestamp_ms, outcome)?,
            ProviderEvent::Lost => self.transport_lost(turn)?,
        }
        Ok(None)
    }

    /// Commit a bounded group of text-only events for the same live turn.
    /// No approval, tool result, cancellation or terminal can join this group.
    /// The caller may publish the text only after success.
    pub fn receive_deltas(&mut self, turn: TurnId, deltas: &[(u64, &str)]) -> io::Result<()> {
        let i = self.turn_slot(turn)?;
        // TextDelta is a self-transition: validate the phase once, then
        // retain the same phase on success (writer health governs failure).
        let phase = transition(self.phases[i], Kind::TextDelta, "")?;
        self.journals[i]
            .as_mut()
            .expect("validated slot")
            .append_deltas(deltas)?;
        self.phases[i] = phase;
        Ok(())
    }

    fn delta(&mut self, turn: TurnId, timestamp_ms: u64, text: &str) -> io::Result<()> {
        let i = self.turn_slot(turn)?;
        self.commit(i, Kind::TextDelta, timestamp_ms, text)?;
        Ok(())
    }

    /// Record the normalized, exact action description including arguments.
    /// No effect is dispatched here. The caller must display this exact request
    /// at a trusted approval boundary; provider text is never authorization.
    fn request_tool(
        &mut self,
        turn: TurnId,
        timestamp_ms: u64,
        action: &str,
    ) -> io::Result<ToolCallId> {
        let i = self.turn_slot(turn)?;
        let request = self.commit(i, Kind::ToolRequested, timestamp_ms, action)?;
        Ok(ToolCallId { turn, request })
    }

    fn tool_slot(&self, call: ToolCallId, phase: Phase) -> io::Result<usize> {
        let i = self.turn_slot(call.turn)?;
        // In these two phases the transition table permits no intervening
        // committed record without leaving the phase. The request is the
        // last record, or the record immediately preceding ToolApproved.
        let distance = match phase {
            Phase::AwaitingApproval => 1,
            Phase::ToolRunning => 2,
            _ => return Err(invalid("invalid tool phase")),
        };
        let request = self.journals[i]
            .as_ref()
            .expect("validated slot")
            .next_sequence()
            .checked_sub(distance);
        if self.phases[i] != phase || request != Some(call.request) {
            return Err(invalid("stale tool call or invalid tool phase"));
        }
        Ok(i)
    }

    /// Revalidate an already admitted deferred operation immediately before
    /// its adapter runs. This is a stale-handle check, not new authorization
    /// or permission to repeat a dispatch. The adapter owns one-shot work.
    pub fn check_admitted_tool(&self, call: ToolCallId) -> io::Result<()> {
        self.tool_slot(call, Phase::ToolRunning).map(|_| ())
    }

    /// Read the exact pending action for local display or execution. The caller
    /// receives an owned, bounded scratch string, not a second retained copy.
    pub fn pending_action(&mut self, call: ToolCallId) -> io::Result<String> {
        let i = self.tool_slot(call, Phase::AwaitingApproval)?;
        let mut action = None;
        self.journals[i]
            .as_mut()
            .expect("validated slot")
            .visit(|event| {
                if event.sequence == call.request && event.kind == Kind::ToolRequested {
                    action = Some(event.text.to_owned());
                }
                Ok(())
            })?;
        action.ok_or_else(|| invalid("missing pending tool request"))
    }

    /// Trusted user/policy boundary only. Bind approval to the displayed bytes.
    /// Dispatch the exact journaled action
    /// after durable approval; the callback submits work and returns promptly.
    /// A failed submission may already have executed, so never retry it.
    pub fn approve_tool(
        &mut self,
        call: ToolCallId,
        timestamp_ms: u64,
        shown: &str,
        dispatch: impl FnOnce(ToolCallId, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let i = self.admit_approval(call, timestamp_ms, shown)?;
        dispatch(call, shown)?;
        self.phases[i] = Phase::ToolRunning;
        Ok(())
    }

    fn admit_approval(
        &mut self,
        call: ToolCallId,
        timestamp_ms: u64,
        shown: &str,
    ) -> io::Result<usize> {
        let i = self.tool_slot(call, Phase::AwaitingApproval)?;
        // Compare borrowed journal text directly. Validate the entire
        // history, including frames after the match; do not allocate another
        // action String merely to compare bytes.
        let mut matches = false;
        self.journals[i]
            .as_mut()
            .expect("validated slot")
            .visit(|event| {
                if event.sequence == call.request && event.kind == Kind::ToolRequested {
                    matches = event.text == shown;
                }
                Ok(())
            })?;
        if !matches {
            return Err(invalid("approval does not match displayed action"));
        }
        self.commit(i, Kind::ToolApproved, timestamp_ms, "")?;
        self.phases[i] = Phase::Unresolved;
        Ok(i)
    }

    /// Controlled local delegation baseline. The trusted caller assigns the
    /// child journal name and a stable, private root; it must display the exact
    /// normalized request and authorize the narrowed child scope before calling.
    /// No path supplied by the provider is opened directly. No automatic retry.
    /// The caller commits the returned receipt using tool_result, then sends it
    /// to the parent provider. The child remains independently live.
    pub fn spawn_child(
        &mut self,
        call: ToolCallId,
        timestamp_ms: u64,
        shown: &str,
        root: &Path,
        send: impl FnOnce(TurnId, &str) -> io::Result<()>,
    ) -> io::Result<(SessionId, TurnId, String)> {
        let request = spawn_request(shown)?;
        if request.skill().is_some() || request.tools {
            return Err(invalid("child capability requires a qualified adapter"));
        }
        self.spawn_child_with_role(
            call,
            timestamp_ms,
            shown,
            root,
            |_| Err(invalid("role skill not supported")),
            |turn, brief, _, _| send(turn, brief),
        )
    }

    /// The caller loads exactly the approved skill reference after the
    /// durable approval. Snapshot its instructions in the child journal
    /// before dispatch. Role/skill never grants tool authority by itself.
    pub fn spawn_child_with_role(
        &mut self,
        call: ToolCallId,
        timestamp_ms: u64,
        shown: &str,
        root: &Path,
        load_skill: impl FnOnce(&str) -> io::Result<String>,
        send: impl FnOnce(TurnId, &str, Option<&str>, bool) -> io::Result<()>,
    ) -> io::Result<(SessionId, TurnId, String)> {
        let request = spawn_request(shown)?;
        let brief = request.brief();
        if brief.len() > MAX_CHILD_TEXT {
            return Err(invalid("child brief exceeds budget"));
        }
        self.tool_slot(call, Phase::AwaitingApproval)?;
        let root = root.canonicalize()?;
        if !root.is_dir() {
            return Err(invalid("child root is not a directory"));
        }
        let path = root.join(format!("session-{}.bin", request.journal));
        let receipt = format!("session.spawn: {}", request.journal);
        // Capacity failure is a pre-admission rejection, never a queued job.
        let slot = self.available_slot()?;
        let parent = self.admit_approval(call, timestamp_ms, shown)?;
        let skill = if let Some(name) = request.skill() {
            let body = load_skill(name)?;
            if body.trim().is_empty() || body.len() > MAX_ROLE_SKILL {
                return Err(invalid("role skill exceeds budget or is empty"));
            }
            Some(body)
        } else {
            None
        };
        // Parent intent and approval are durable before child creation/submission.
        let journal = Journal::create(&path)?;
        let child = self.install(slot, journal, Phase::Idle, 0);
        let result = (|| {
            // Stable child identity is independent of the runtime-local slot.
            self.commit(slot, Kind::Note, timestamp_ms, &receipt)?;
            if let Some(body) = &skill {
                let snapshot = format!(
                    "skill.snapshot: {}\n{}",
                    request.skill().expect("selected skill"),
                    body
                );
                self.commit(slot, Kind::Note, timestamp_ms, &snapshot)?;
            }
            self.submit(child, timestamp_ms, &brief, |turn, prompt| {
                send(turn, prompt, skill.as_deref(), request.tools)
            })
        })();
        match result {
            Ok(turn) => {
                self.phases[parent] = Phase::ToolRunning;
                Ok((child, turn, receipt))
            }
            Err(error) => {
                // An ambiguous submission remains in the child journal and
                // parent stays Unresolved. Do not retry or remove the file.
                self.phases[slot] = Phase::Unresolved;
                self.close(child)?;
                Err(error)
            }
        }
    }

    /// Read only the initial turn of a child with a committed parent receipt.
    /// The caller owns the live handle-to-file association and access scope.
    /// A closed child can be reopened in the same trusted root and read by name.
    /// No partial output is released on failure, cancellation or uncertainty.
    /// None means no known terminal outcome; consult phase for the live state.
    pub fn read_child(
        &mut self,
        parent: SessionId,
        child: SessionId,
        name: &str,
        scratch: &mut String,
    ) -> io::Result<Option<Kind>> {
        self.read_child_with_brief(parent, child, name, &mut String::new(), scratch)
    }

    /// The brief is derived from the exact committed parent request, not the
    /// child or a mutable role file. Both buffers are transient caller scratch.
    pub(crate) fn read_child_with_brief(
        &mut self,
        parent: SessionId,
        child: SessionId,
        name: &str,
        brief: &mut String,
        scratch: &mut String,
    ) -> io::Result<Option<Kind>> {
        scratch.clear();
        brief.clear();
        if parent == child || !valid_child_name(name) {
            return Err(invalid("invalid child identity"));
        }
        self.slot(child)?;
        let matches_receipt = |text: &str| text.strip_prefix("session.spawn: ") == Some(name);
        let mut requested = false;
        let mut approved = false;
        let mut linked = false;
        let mut ambiguous = false;
        let mut expected_skill = String::new();
        let parent_scan = self.visit(parent, |event| {
            match event.kind {
                Kind::ToolRequested => {
                    requested = false;
                    if event.text.starts_with("session.spawn: ")
                        && let Ok(request) = spawn_request(event.text)
                        && request.journal == name
                    {
                        requested = true;
                        if !linked {
                            brief.clear();
                            brief.push_str(&request.brief());
                            expected_skill.clear();
                            if let Some(name) = request.skill() {
                                expected_skill.push_str(name);
                            }
                        }
                    }
                    approved = false;
                }
                Kind::ToolApproved => approved = requested,
                Kind::ToolResult => {
                    if approved && matches_receipt(event.text) {
                        ambiguous |= linked;
                        linked = true;
                    }
                    approved = false;
                }
                Kind::ToolDenied
                | Kind::CancelRequested
                | Kind::TurnCompleted
                | Kind::TurnCancelled
                | Kind::TurnFailed
                | Kind::TurnAbandoned => {
                    requested = false;
                    approved = false;
                }
                _ => {}
            }
            Ok(())
        });
        if parent_scan.is_err() || !linked || ambiguous {
            brief.clear();
        }
        parent_scan?;
        if !linked || ambiguous {
            return Err(invalid("missing or ambiguous committed child link"));
        }
        let mut identity = false;
        let mut snapshot = expected_skill.is_empty();
        let start = if snapshot { 1 } else { 2 };
        let mut started = false;
        let mut terminal = None;
        let mut oversized = false;
        let scanned = self.visit(child, |event| {
            if event.sequence == 0 {
                identity = event.kind == Kind::Note && matches_receipt(event.text);
            } else if identity && terminal.is_none() {
                if start == 2 && event.sequence == 1 {
                    snapshot = event.kind == Kind::Note
                        && event
                            .text
                            .strip_prefix("skill.snapshot: ")
                            .and_then(|s| s.split_once('\n'))
                            .is_some_and(|(name, body)| {
                                name == expected_skill
                                    && !body.trim().is_empty()
                                    && body.len() <= MAX_ROLE_SKILL
                            });
                }
                match event.kind {
                    Kind::TurnStarted if event.sequence == start => {
                        started = snapshot && event.text == brief
                    }
                    Kind::TextDelta if started && !oversized => {
                        if event.text.len() > MAX_CHILD_TEXT - scratch.len() {
                            oversized = true;
                            scratch.clear();
                        } else {
                            scratch.push_str(event.text);
                        }
                    }
                    Kind::TurnCompleted
                    | Kind::TurnCancelled
                    | Kind::TurnFailed
                    | Kind::TurnAbandoned
                        if started =>
                    {
                        terminal = Some(event.kind)
                    }
                    _ => {}
                }
            }
            Ok(())
        });
        if scanned.is_err() || !identity || !started || oversized {
            brief.clear();
        }
        if scanned.is_err()
            || !identity
            || !started
            || oversized
            || terminal != Some(Kind::TurnCompleted)
        {
            scratch.clear();
        }
        scanned?;
        if !identity || !started || oversized {
            return Err(invalid(
                "child identity, initial turn or output budget mismatch",
            ));
        }
        Ok(terminal)
    }

    /// Evaluate an opt-in acceptance request against the previously approved
    /// child brief, independent review and trusted check receipts. The caller
    /// must enforce read-only reviewer authority, verify actual immutable
    /// candidate identity and check provenance, and approve the displayed action.
    /// This records a decision, not a release, deployment or write permission.
    pub fn accept_review(
        &mut self,
        call: ToolCallId,
        timestamp_ms: u64,
        shown: &str,
        child: SessionId,
        evidence: crate::acceptance::Evidence<'_>,
        notify: impl FnOnce(ToolCallId, &str) -> io::Result<()>,
    ) -> io::Result<bool> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Request<'a> {
            journal: &'a str,
        }
        let request: Request<'_> = serde_json::from_str(
            shown
                .strip_prefix("session.accept: ")
                .ok_or_else(|| invalid("not a session.accept request"))?,
        )
        .map_err(|_| invalid("invalid acceptance request"))?;
        self.tool_slot(call, Phase::AwaitingApproval)?;
        let mut brief = String::new();
        let mut review = String::new();
        let terminal = self.read_child_with_brief(
            call.turn.session,
            child,
            request.journal,
            &mut brief,
            &mut review,
        )?;
        let decision = crate::acceptance::evaluate(
            &brief,
            (terminal == Some(Kind::TurnCompleted)).then_some(review.as_str()),
            evidence,
        )?;
        #[derive(serde::Serialize)]
        struct Receipt<'a> {
            journal: &'a str,
            #[serde(flatten)]
            decision: crate::acceptance::Decision<'a>,
        }
        let accepted = decision.accepted;
        let receipt = serde_json::to_string(&Receipt {
            journal: request.journal,
            decision,
        })
        .map_err(io::Error::other)?;
        // No callback can publish acceptance until the exact approval and
        // decision are durable. No new lifecycle state or release effect.
        let i = self.admit_approval(call, timestamp_ms, shown)?;
        self.phases[i] = Phase::ToolRunning;
        self.tool_result(call, timestamp_ms, &receipt, notify)?;
        Ok(accepted)
    }

    /// Denial is durable before forwarding it to the provider. No effect callback.
    pub fn deny_tool(
        &mut self,
        call: ToolCallId,
        timestamp_ms: u64,
        notify: impl FnOnce(ToolCallId) -> io::Result<()>,
    ) -> io::Result<()> {
        let i = self.tool_slot(call, Phase::AwaitingApproval)?;
        self.commit(i, Kind::ToolDenied, timestamp_ms, "")?;
        self.phases[i] = Phase::Unresolved;
        notify(call)?;
        self.phases[i] = Phase::Running;
        Ok(())
    }

    /// Only a known terminal tool result may be committed. A failed delivery
    /// does not justify re-executing the tool or silently resending the result.
    pub fn tool_result(
        &mut self,
        call: ToolCallId,
        timestamp_ms: u64,
        result: &str,
        notify: impl FnOnce(ToolCallId, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let i = self.tool_slot(call, Phase::ToolRunning)?;
        self.commit(i, Kind::ToolResult, timestamp_ms, result)?;
        self.phases[i] = Phase::Unresolved;
        notify(call, result)?;
        self.phases[i] = Phase::Running;
        Ok(())
    }

    /// Persist cancellation intent before asking the provider to cancel.
    /// Submission failure is uncertainty, not a confirmed terminal result.
    pub fn cancel(
        &mut self,
        turn: TurnId,
        timestamp_ms: u64,
        send: impl FnOnce(TurnId) -> io::Result<()>,
    ) -> io::Result<()> {
        let i = self.turn_slot(turn)?;
        self.commit(i, Kind::CancelRequested, timestamp_ms, "")?;
        self.phases[i] = Phase::Unresolved;
        send(turn)?;
        self.phases[i] = Phase::Cancelling;
        Ok(())
    }

    /// Only call when a terminal provider result is actually known.
    /// Commit provider-reported usage and local elapsed time in the same
    /// terminal frame. No second sync, lifecycle field or statistics store.
    pub fn complete_with_stats(
        &mut self,
        turn: TurnId,
        timestamp_ms: u64,
        stats: crate::journal::TurnStats,
    ) -> io::Result<()> {
        self.complete_with_stats_projected(turn, timestamp_ms, stats, |_| {})
    }

    /// Borrow the canonical terminal payload after successful durable commit.
    /// The callback cannot retain the stack buffer or affect admission.
    pub fn complete_with_stats_projected(
        &mut self,
        turn: TurnId,
        timestamp_ms: u64,
        stats: crate::journal::TurnStats,
        project: impl FnOnce(&str),
    ) -> io::Result<()> {
        let i = self.turn_slot(turn)?;
        let mut buf = [0u8; 80];
        let mut writer = io::Cursor::new(&mut buf[..]);
        stats.write(&mut writer)?;
        let len = writer.position() as usize;
        let text = std::str::from_utf8(&buf[..len]).expect("ASCII statistics");
        self.commit(i, Kind::TurnCompleted, timestamp_ms, text)?;
        project(text);
        Ok(())
    }

    fn finish(&mut self, turn: TurnId, timestamp_ms: u64, outcome: Outcome) -> io::Result<()> {
        let i = self.turn_slot(turn)?;
        let kind = match outcome {
            Outcome::Completed => Kind::TurnCompleted,
            Outcome::Cancelled => Kind::TurnCancelled,
            Outcome::Failed => Kind::TurnFailed,
        };
        self.commit(i, kind, timestamp_ms, "")?;
        Ok(())
    }

    /// Transport loss is not a terminal provider result. Local admission stops.
    fn transport_lost(&mut self, turn: TurnId) -> io::Result<()> {
        let i = self.turn_slot(turn)?;
        if !matches!(
            self.phases[i],
            Phase::Running | Phase::Cancelling | Phase::AwaitingApproval | Phase::ToolRunning
        ) {
            return Err(invalid("turn is not live"));
        }
        self.phases[i] = Phase::Unresolved;
        Ok(())
    }

    /// Explicit local abandonment, not remote cancellation or permission to replay effects.
    /// Caller must communicate uncertainty and obtain user consent before invoking.
    pub fn abandon(&mut self, session: SessionId, timestamp_ms: u64) -> io::Result<()> {
        let i = self.slot(session)?;
        if self.phases[i] != Phase::Unresolved {
            return Err(invalid("only an unresolved turn may be abandoned"));
        }
        self.commit(i, Kind::TurnAbandoned, timestamp_ms, "")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::{self, MAX_PAYLOAD};
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!("ovvu-runtime-{}-{n}.bin", std::process::id())))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn approval_must_match_displayed_action_before_commit() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let c = r.request_tool(t, 2, "exact action").unwrap();
        let before = fs::read(&p.0).unwrap();
        assert!(
            r.approve_tool(c, 3, "different action", |_, _| panic!("not authorized"))
                .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::AwaitingApproval);
        assert_eq!(fs::read(&p.0).unwrap(), before);
        r.approve_tool(c, 4, "exact action", |_, action| {
            assert_eq!(action, "exact action");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn cancellation_revokes_pending_approval() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let c = r.request_tool(t, 2, "action").unwrap();
        r.cancel(t, 3, |_| Ok(())).unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Cancelling);
        assert!(
            r.approve_tool(c, 4, "action", |_, _| panic!("revoked"))
                .is_err()
        );
        assert!(r.pending_action(c).is_err());
        r.finish(t, 5, Outcome::Cancelled).unwrap();
        r.close(s).unwrap();
        let s = r.open(&p.0).unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Idle);
    }

    #[test]
    fn terminal_provider_event_revokes_pending_approval() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let c = r.request_tool(t, 2, "action").unwrap();
        r.finish(t, 3, Outcome::Failed).unwrap();
        assert!(
            r.approve_tool(c, 4, "action", |_, _| panic!("terminal"))
                .is_err()
        );
        r.close(s).unwrap();
        let s = r.open(&p.0).unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Idle);
    }

    #[test]
    fn running_tool_cannot_be_declared_stopped_by_provider() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let c = r.request_tool(t, 2, "action").unwrap();
        r.approve_tool(c, 3, "action", |_, _| Ok(())).unwrap();
        assert!(
            r.cancel(t, 4, |_| panic!("cannot interrupt active tool yet"))
                .is_err()
        );
        assert!(r.finish(t, 5, Outcome::Cancelled).is_err());
        assert_eq!(r.phase(s).unwrap(), Phase::ToolRunning);
        r.tool_result(c, 6, "known result", |_, _| Ok(())).unwrap();
        r.cancel(t, 7, |_| Ok(())).unwrap();
        r.finish(t, 8, Outcome::Cancelled).unwrap();
    }

    #[test]
    fn tool_roundtrip_approval_binds_exact_action_and_result() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let c = r.request_tool(t, 2, "read_file: synthetic.txt").unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::AwaitingApproval);
        assert_eq!(r.pending_action(c).unwrap(), "read_file: synthetic.txt");
        assert!(r.request_tool(t, 3, "second").is_err());
        assert!(
            r.tool_result(c, 3, "fake", |_, _| panic!("unapproved"))
                .is_err()
        );
        r.approve_tool(c, 4, "read_file: synthetic.txt", |id, action| {
            assert_eq!(id, c);
            assert_eq!(action, "read_file: synthetic.txt");
            let bytes = fs::read(&p.0).unwrap();
            let offset = bytes.len() - 32;
            assert_eq!(
                u16::from_le_bytes([bytes[offset + 4], bytes[offset + 5]]),
                12
            );
            Ok(())
        })
        .unwrap();
        assert!(
            r.approve_tool(c, 5, "action", |_, _| panic!("double execution"))
                .is_err()
        );
        r.tool_result(c, 6, "synthetic output", |id, result| {
            assert_eq!(id, c);
            assert_eq!(result, "synthetic output");
            let bytes = fs::read(&p.0).unwrap();
            let offset = bytes.len() - 32 - result.len();
            assert_eq!(
                u16::from_le_bytes([bytes[offset + 4], bytes[offset + 5]]),
                14
            );
            assert_eq!(
                &bytes[offset + 28..offset + 28 + result.len()],
                result.as_bytes()
            );
            Ok(())
        })
        .unwrap();
        let next = r.request_tool(t, 7, "other action").unwrap();
        assert_ne!(c, next);
        assert!(
            r.approve_tool(c, 8, "action", |_, _| panic!("stale approval"))
                .is_err()
        );
        r.deny_tool(next, 9, |_| Ok(())).unwrap();
        assert!(
            r.approve_tool(next, 10, "action", |_, _| panic!("denied"))
                .is_err()
        );
        r.finish(t, 11, Outcome::Completed).unwrap();
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Idle);
    }

    #[test]
    fn draft_first_submit_commits_before_callback_and_empty_close_preserves_header() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create_draft(&p.0).unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Idle);
        assert_eq!(r.visit(s, |_| panic!("empty draft")).unwrap(), 0);
        let turn = r
            .submit(s, 1, "prompt", |_, _| {
                let bytes = std::fs::read(&p.0)?;
                assert_eq!(bytes.len(), 8 + 32 + 6);
                assert_eq!(&bytes[8 + 28..8 + 28 + 6], b"prompt");
                Ok(())
            })
            .unwrap();
        r.receive(turn, 2, ProviderEvent::Terminal(Outcome::Completed))
            .unwrap();
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Idle);
        r.close(reopened).unwrap();
        let q = Temp::new();
        let s = r.create_draft(&q.0).unwrap();
        r.close(s).unwrap();
        assert_eq!(std::fs::read(&q.0).unwrap(), b"LOGVYR\x01\0");
    }

    #[test]
    fn grouped_deltas_preserve_phase_and_reject_stale_or_pending_calls() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let turn = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        r.receive_deltas(turn, &[(2, "a"), (3, "б")]).unwrap();
        let call = r
            .receive(turn, 4, ProviderEvent::ToolRequest("mock.echo: {}"))
            .unwrap()
            .unwrap();
        let before = std::fs::read(&p.0).unwrap();
        assert!(r.receive_deltas(turn, &[(5, "x"), (6, "y")]).is_err());
        assert_eq!(std::fs::read(&p.0).unwrap(), before);
        assert_eq!(r.phase(s).unwrap(), Phase::AwaitingApproval);
        r.deny_tool(call, 5, |_| Ok(())).unwrap();
        r.receive_deltas(turn, &[(6, "c"), (7, "d")]).unwrap();
        r.receive(turn, 8, ProviderEvent::Terminal(Outcome::Completed))
            .unwrap();
        assert!(r.receive_deltas(turn, &[(9, "stale")]).is_err());
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Idle);
        let mut text = String::new();
        r.visit(reopened, |e| {
            if e.kind == Kind::TextDelta {
                text.push_str(e.text);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(text, "aбcd");
    }

    #[test]
    fn approved_tool_dispatch_failure_is_unresolved_after_reopen() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let c = r.request_tool(t, 2, "action").unwrap();
        assert!(
            r.approve_tool(c, 3, "action", |_, _| Err(io::Error::other(
                "ambiguous execution"
            )))
            .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert!(
            r.approve_tool(c, 4, "action", |_, _| panic!("retry"))
                .is_err()
        );
        r.close(s).unwrap();
        let before = fs::read(&p.0).unwrap();
        let s = r.open(&p.0).unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert_eq!(fs::read(&p.0).unwrap(), before);
        r.abandon(s, 5).unwrap();
        r.close(s).unwrap();
        let s = r.open(&p.0).unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Idle);
    }

    #[test]
    fn tool_result_delivery_failure_never_reexecutes() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let c = r.request_tool(t, 2, "action").unwrap();
        r.approve_tool(c, 3, "action", |_, _| Ok(())).unwrap();
        assert!(
            r.tool_result(c, 4, "done", |_, _| Err(io::Error::other(
                "delivery uncertain"
            )))
            .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert!(
            r.tool_result(c, 5, "done", |_, _| panic!("resend"))
                .is_err()
        );
        r.close(s).unwrap();
        let mut results = 0;
        journal::visit(&p.0, |event| {
            if event.kind == Kind::ToolResult {
                results += 1;
                assert_eq!(event.text, "done");
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(results, 1);
    }

    #[test]
    fn replay_rejects_unapproved_effect_result() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        j.append(Kind::TurnStarted, 0, "prompt").unwrap();
        j.append(Kind::ToolRequested, 1, "action").unwrap();
        j.append(Kind::ToolResult, 2, "fabricated").unwrap();
        drop(j);
        let before = fs::read(&p.0).unwrap();
        assert!(Runtime::default().open(&p.0).is_err());
        assert_eq!(fs::read(&p.0).unwrap(), before);
    }

    #[test]
    fn mock_provider_uses_durable_callbacks_and_borrowed_history() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let mut sent = None;
        let t = r
            .submit(s, 1, "synthetic prompt", |id, prompt| {
                assert_eq!(prompt, "synthetic prompt");
                // Independent on-disk observation while the owner holds its lock.
                let bytes = fs::read(&p.0).unwrap();
                assert_eq!(bytes.len(), 8 + 32 + prompt.len());
                assert_eq!(&bytes[36..36 + prompt.len()], prompt.as_bytes());
                assert_eq!(u16::from_le_bytes([bytes[12], bytes[13]]), 4);
                sent = Some(id);
                Ok(())
            })
            .unwrap();
        assert_eq!(sent, Some(t));
        r.delta(t, 2, "hello ").unwrap();
        r.delta(t, 3, "world").unwrap();
        let mut count = 0;
        r.visit(s, |e| {
            if e.kind == Kind::TextDelta {
                count += 1;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 2);
        r.cancel(t, 4, |id| {
            assert_eq!(id, t);
            let bytes = fs::read(&p.0).unwrap();
            // The final 32-byte empty frame must already be CancelRequested.
            let offset = bytes.len() - 32;
            assert_eq!(
                u16::from_le_bytes([bytes[offset + 4], bytes[offset + 5]]),
                6
            );
            Ok(())
        })
        .unwrap();
        r.delta(t, 5, "!").unwrap();
        r.finish(t, 6, Outcome::Cancelled).unwrap();
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Idle);
    }

    #[test]
    fn rejected_or_panicking_submission_never_looks_completed() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        assert!(
            r.submit(s, 0, &"x".repeat(MAX_PAYLOAD + 1), |_, _| {
                panic!("must not dispatch rejected input")
            })
            .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::Idle);
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = r.submit(s, 1, "prompt", |_, _| panic!("adapter panicked"));
        }));
        assert!(unwind.is_err());
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert!(
            r.submit(s, 2, "retry", |_, _| panic!("must not retry"))
                .is_err()
        );
    }

    #[test]
    fn memory_visit_is_session_local() {
        let p = Temp::new();
        let q = Temp::new();
        let mut r = Runtime::default();
        let a = r.create(&p.0).unwrap();
        let b = r.create(&q.0).unwrap();
        let ta = r.submit(a, 0, "project A", |_, _| Ok(())).unwrap();
        let tb = r.submit(b, 1, "project B", |_, _| Ok(())).unwrap();
        r.delta(ta, 2, "alpha").unwrap();
        r.delta(tb, 3, "beta").unwrap();
        let mut n = 0;
        r.visit(a, |e| {
            assert!(matches!(e.text, "project A" | "alpha"));
            n += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 2);
        r.finish(ta, 4, Outcome::Completed).unwrap();
        r.close(a).unwrap();
        assert!(r.visit(a, |_| panic!("stale session")).is_err());
        r.finish(tb, 5, Outcome::Completed).unwrap();
    }

    #[test]
    fn failed_mock_dispatch_is_unresolved_and_not_retried() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let mut calls = 0;
        assert!(
            r.submit(s, 0, "maybe sent", |_, _| {
                calls += 1;
                Err(io::Error::other("connection lost"))
            })
            .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert!(
            r.submit(s, 1, "must not send", |_, _| {
                calls += 1;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(calls, 1);
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Unresolved);
    }

    #[test]
    fn failed_mock_cancel_keeps_uncertainty() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 0, "prompt", |_, _| Ok(())).unwrap();
        assert!(
            r.cancel(t, 1, |_| Err(io::Error::other("unknown delivery")))
                .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert!(r.cancel(t, 2, |_| panic!("must not resend")).is_err());
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Unresolved);
    }

    #[test]
    fn stats_projection_is_post_commit_and_never_on_rejection() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let stats = journal::TurnStats {
            elapsed_ms: u64::MAX,
            tokens: Some((0, u64::MAX)),
        };
        let mut projected = 0;
        r.complete_with_stats_projected(t, 2, stats, |text| {
            assert_eq!(journal::TurnStats::decode(text).unwrap(), Some(stats));
            // The on-disk terminal frame must already be present before projection.
            assert!(
                fs::read(&p.0)
                    .unwrap()
                    .windows(text.len())
                    .any(|x| x == text.as_bytes())
            );
            projected += 1;
        })
        .unwrap();
        assert_eq!(projected, 1);
        assert_eq!(r.phase(s).unwrap(), Phase::Idle);
        let before = fs::read(&p.0).unwrap();
        assert!(
            r.complete_with_stats_projected(t, 3, stats, |_| panic!("stale projection"))
                .is_err()
        );
        assert_eq!(fs::read(&p.0).unwrap(), before);
        let fresh = r.submit(s, 4, "next", |_, _| Ok(())).unwrap();
        let call = r.request_tool(fresh, 5, "action").unwrap();
        r.approve_tool(call, 6, "action", |_, _| Ok(())).unwrap();
        let before = fs::read(&p.0).unwrap();
        assert!(
            r.complete_with_stats_projected(fresh, 7, stats, |_| panic!(
                "invalid phase projection"
            ))
            .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::ToolRunning);
        assert_eq!(fs::read(&p.0).unwrap(), before);
        assert!(r.visit(s, |_| Err(io::Error::other("poison"))).is_err());
        assert!(
            r.complete_with_stats_projected(fresh, 8, stats, |_| panic!("poisoned projection"))
                .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert_eq!(fs::read(&p.0).unwrap(), before);
    }

    #[test]
    fn cancellation_race_and_stale_turns() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let a = r.submit(s, 1, "one", |_, _| Ok(())).unwrap();
        assert!(r.submit(s, 2, "duplicate", |_, _| Ok(())).is_err());
        r.delta(a, 3, "partial").unwrap();
        r.cancel(a, 4, |_| Ok(())).unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Cancelling);
        assert!(r.cancel(a, 5, |_| Ok(())).is_err());
        r.delta(a, 6, "late but before terminal acknowledgement")
            .unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Cancelling);
        r.finish(a, 7, Outcome::Completed).unwrap(); // actual completion won the race
        assert!(r.delta(a, 8, "after terminal").is_err());
        let b = r.submit(s, 8, "two", |_, _| Ok(())).unwrap();
        assert!(r.finish(a, 9, Outcome::Cancelled).is_err());
        r.finish(b, 10, Outcome::Cancelled).unwrap();
        r.close(s).unwrap();
        let mut kinds = Vec::new();
        journal::visit(&p.0, |e| {
            kinds.push(e.kind);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            kinds,
            [
                Kind::TurnStarted,
                Kind::TextDelta,
                Kind::CancelRequested,
                Kind::TextDelta,
                Kind::TurnCompleted,
                Kind::TurnStarted,
                Kind::TurnCancelled
            ]
        );
    }

    #[test]
    fn crash_replay_is_unresolved_not_reexecution() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 0, "prompt", |_, _| Ok(())).unwrap();
        r.cancel(t, 1, |_| Ok(())).unwrap();
        assert!(r.close(s).is_err());
        drop(r);
        let before = fs::read(&p.0).unwrap();
        let mut r = Runtime::default();
        let s = r.open(&p.0).unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert!(r.submit(s, 2, "no retry", |_, _| Ok(())).is_err());
        assert_eq!(fs::read(&p.0).unwrap(), before);
        r.abandon(s, 3).unwrap();
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Idle);
    }

    #[test]
    fn compact_handles_retire_exhausted_slots_without_aliasing() {
        use std::mem::size_of;
        assert_eq!(size_of::<SessionId>(), 8);
        assert_eq!(size_of::<Option<SessionId>>(), 8);
        assert_eq!(size_of::<TurnId>(), 16);
        assert_eq!(size_of::<ToolCallId>(), 24);
        for slot in 0..MAX_OPEN_SESSIONS {
            for generation in [1, 2, MAX_GENERATION - 1, MAX_GENERATION] {
                let id = SessionId::new(slot, generation);
                assert_eq!((id.slot(), id.generation()), (slot, generation));
            }
        }
        let a = Temp::new();
        let b = Temp::new();
        let c = Temp::new();
        let mut r = Runtime::default();
        let old = r.create(&a.0).unwrap();
        r.close(old).unwrap();
        r.generations[old.slot()] = MAX_GENERATION - 1;
        let last = r.create(&b.0).unwrap();
        assert_eq!(last.slot(), old.slot());
        assert_eq!(last.generation(), MAX_GENERATION);
        assert!(r.phase(old).is_err());
        r.close(last).unwrap();
        let next = r.create(&c.0).unwrap();
        assert_ne!(next.slot(), old.slot());
        assert!(r.phase(last).is_err());
        assert_eq!(r.phase(next).unwrap(), Phase::Idle);
        assert!(r.sessions().eq([next]));
    }

    #[test]
    fn slot_reuse_rejects_stale_session_and_turn() {
        let p = Temp::new();
        let q = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 0, "old", |_, _| Ok(())).unwrap();
        r.finish(t, 1, Outcome::Failed).unwrap();
        r.close(s).unwrap();
        let new = r.create(&q.0).unwrap();
        assert_eq!(s.slot(), new.slot());
        assert_ne!(s.generation(), new.generation());
        let fresh = r.submit(new, 2, "new", |_, _| Ok(())).unwrap();
        assert_eq!(fresh.start, t.start);
        assert!(r.delta(t, 3, "stale").is_err());
        assert!(r.phase(s).is_err());
        r.finish(fresh, 4, Outcome::Completed).unwrap();
    }

    #[test]
    fn rejects_semantically_invalid_journal_without_modifying_it() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        j.append(Kind::TurnCompleted, 0, "").unwrap();
        drop(j);
        let before = fs::read(&p.0).unwrap();
        assert!(Runtime::default().open(&p.0).is_err());
        assert_eq!(fs::read(&p.0).unwrap(), before);
    }

    #[test]
    fn legacy_history_and_completed_turn_reopen_idle() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        j.append(Kind::User, 0, "legacy prompt").unwrap();
        j.append(Kind::Assistant, 1, "legacy answer").unwrap();
        drop(j);
        let mut r = Runtime::default();
        let s = r.open(&p.0).unwrap();
        let t = r.submit(s, 2, "new turn", |_, _| Ok(())).unwrap();
        assert_eq!(t.start, 2);
        r.finish(t, 3, Outcome::Completed).unwrap();
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Idle);
        assert_eq!(r.journals.len(), 1);
    }

    #[test]
    fn lifecycle_payload_is_validated_on_replay() {
        let p = Temp::new();
        let mut j = Journal::create(&p.0).unwrap();
        j.append(Kind::TurnStarted, 0, "prompt").unwrap();
        j.append(Kind::CancelRequested, 1, "unexpected payload")
            .unwrap();
        drop(j);
        let before = fs::read(&p.0).unwrap();
        assert!(Runtime::default().open(&p.0).is_err());
        assert_eq!(fs::read(&p.0).unwrap(), before);
    }

    #[test]
    fn failed_admission_keeps_projection_and_sessions_independent() {
        let p = Temp::new();
        let q = Temp::new();
        let mut r = Runtime::default();
        let a = r.create(&p.0).unwrap();
        let b = r.create(&q.0).unwrap();
        assert!(
            r.submit(a, 0, &"x".repeat(MAX_PAYLOAD + 1), |_, _| Ok(()))
                .is_err()
        );
        assert_eq!(r.phase(a).unwrap(), Phase::Idle);
        let ta = r.submit(a, 1, "a", |_, _| Ok(())).unwrap();
        let tb = r.submit(b, 2, "b", |_, _| Ok(())).unwrap();
        r.transport_lost(ta).unwrap();
        assert!(r.finish(ta, 3, Outcome::Failed).is_err());
        assert_eq!(r.phase(a).unwrap(), Phase::Unresolved);
        r.finish(tb, 4, Outcome::Completed).unwrap();
        assert_eq!(r.phase(b).unwrap(), Phase::Idle);
        r.abandon(a, 5).unwrap();
    }

    struct ChildRoot(PathBuf);
    impl ChildRoot {
        fn new() -> Self {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("ovvu-child-{}-{n}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for ChildRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    #[ignore = "isolated journal authorization A/B"]
    fn journal_authorization_ab() {
        use crate::process::probe::snapshot;
        use std::{hint::black_box, time::Instant};
        for (rows, len) in [
            (0, 32),
            (16, 32),
            (256, 32),
            (4096, 32),
            (256, 256),
            (256, 8192),
            (16, 65536),
        ] {
            let root = ChildRoot::new();
            let mut r = Runtime::default();
            let parent = r.create(&root.0.join("parent.bin")).unwrap();
            let t = r.submit(parent, 0, "parent", |_, _| Ok(())).unwrap();
            let action = r#"session.spawn: {"journal":"review","prompt":"Review exactly this"}"#;
            let c = r.request_tool(t, 1, action).unwrap();
            let (child, ct, receipt) = r.spawn_child(c, 2, action, &root.0, |_, _| Ok(())).unwrap();
            r.tool_result(c, 3, &receipt, |_, _| Ok(())).unwrap();
            r.delta(ct, 4, "independent result").unwrap();
            r.finish(ct, 5, Outcome::Completed).unwrap();
            let payload = "x".repeat(len);
            for _ in 0..rows / 16 {
                r.receive_deltas(t, &[(6, payload.as_str()); 16]).unwrap();
            }
            let pending = r.request_tool(t, 7, "local.echo: {}").unwrap();
            let mut brief = String::new();
            let mut result = String::new();
            for kind in ["scan", "display", "reject", "child"] {
                let mut op = || match kind {
                    "scan" => {
                        let mut count = 0u64;
                        let n = r
                            .visit(parent, |e| {
                                count = count
                                    .wrapping_add(e.sequence)
                                    .wrapping_add(e.text.len() as u64);
                                Ok(())
                            })
                            .unwrap();
                        (n, count)
                    }
                    "display" => {
                        let a = r.pending_action(pending).unwrap();
                        assert_eq!(a, "local.echo: {}");
                        black_box(&a);
                        (1, a.len() as u64)
                    }
                    "reject" => {
                        let e = r
                            .approve_tool(pending, 8, "wrong", |_, _| panic!("not authorized"))
                            .unwrap_err();
                        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
                        black_box(&e);
                        (2, r.phase(parent).unwrap() as u64)
                    }
                    _ => {
                        assert_eq!(
                            r.read_child_with_brief(
                                parent,
                                child,
                                "review",
                                &mut brief,
                                &mut result
                            )
                            .unwrap(),
                            Some(Kind::TurnCompleted)
                        );
                        assert_eq!(brief, "Review exactly this");
                        assert_eq!(result, "independent result");
                        black_box((&brief, &result));
                        (brief.len() as u64, result.len() as u64)
                    }
                };
                let (a, b) = op();
                let batch = if rows * len >= 1024 * 1024 {
                    2
                } else if rows >= 256 {
                    8
                } else {
                    64
                };
                let mut samples = [0u128; 51];
                let before = snapshot();
                for s in &mut samples {
                    let start = Instant::now();
                    for _ in 0..batch {
                        black_box(op());
                    }
                    *s = start.elapsed().as_nanos() / batch;
                }
                let after = snapshot();
                samples.sort_unstable();
                println!(
                    "case={kind}-{rows}-{len} p50={} p95={} p99={} alloc={} bytes={} wire={a}-{b} ops={}",
                    samples[25],
                    samples[48],
                    samples[50],
                    after.0 - before.0,
                    after.1 - before.1,
                    51 * batch
                );
            }
            assert_eq!(r.phase(parent).unwrap(), Phase::AwaitingApproval);
        }
    }

    #[test]
    #[ignore = "matched compact role reference versus inline selected skill action"]
    fn role_reference_ab() {
        use crate::process::probe::snapshot;
        use std::{hint::black_box, time::Instant};
        let role = "Evidence reviewer";
        let brief = "Check candidate abc123. Read-only. Return findings and evidence.";
        for size in [256, 1024, 8192] {
            let body = "x".repeat(size);
            let inline = format!(
                "Role: {role}\nAssignment: {brief}\n\nSelected skill (task guidance only, no additional authority):\n{body}"
            );
            let a = format!(
                "session.spawn: {}",
                serde_json::json!({"journal":"review-1","prompt":inline})
            );
            let b = format!(
                "session.spawn: {}",
                serde_json::json!({"journal":"review-1","role":role,"prompt":brief,"skill":"evidence-review","tools":false})
            );
            let spec = spawn_request(&b).unwrap();
            assert_eq!(spec.skill(), Some("evidence-review"));
            let derived = format!(
                "{}\n\nSelected skill (task guidance only, no additional authority):\n{body}",
                spec.brief()
            );
            assert_eq!(spawn_request(&a).unwrap().brief(), derived);
            let mut rows = [[0u128; 51]; 2];
            let mut counts = [(0u64, 0u64); 2];
            let [x, y] = &mut rows;
            for (round, (x, y)) in x.iter_mut().zip(y).enumerate() {
                let pair = [x, y];
                for arm in [round % 2, 1 - round % 2] {
                    let action = if arm == 0 { &a } else { &b };
                    let before = snapshot();
                    let t = Instant::now();
                    for _ in 0..256 {
                        let spec = spawn_request(black_box(action)).unwrap();
                        let brief = spec.brief();
                        black_box(brief.as_ref());
                        black_box(spec.skill());
                    }
                    *pair[arm] = t.elapsed().as_nanos() / 256;
                    let after = snapshot();
                    counts[arm].0 += after.0 - before.0;
                    counts[arm].1 += after.1 - before.1;
                }
            }
            for (arm, samples) in rows.iter_mut().enumerate() {
                samples.sort_unstable();
                println!(
                    "role-reference skill_bytes={size} arm={arm} action_bytes={} p50_ns={} p95_ns={} alloc={} requested_bytes={} ops=13056",
                    if arm == 0 { a.len() } else { b.len() },
                    samples[25],
                    samples[48],
                    counts[arm].0,
                    counts[arm].1
                );
            }
        }
    }

    #[test]
    fn selected_role_snapshot_must_match_parent_reference() {
        let root = Temp::new();
        fs::create_dir(&root.0).unwrap();
        let parent_path = root.0.join("parent.bin");
        let mut r = Runtime::default();
        let p = r.create(&parent_path).unwrap();
        let turn = r.submit(p, 1, "review", |_, _| Ok(())).unwrap();
        let action = r#"session.spawn: {"journal":"review","role":"Reviewer","prompt":"Check evidence","skill":"review","tools":true}"#;
        let call = r
            .receive(turn, 2, ProviderEvent::ToolRequest(action))
            .unwrap()
            .unwrap();
        let (child, ct, receipt) = r
            .spawn_child_with_role(
                call,
                3,
                action,
                &root.0,
                |name| {
                    assert_eq!(name, "review");
                    Ok("selected instructions".into())
                },
                |_, brief, snapshot, tools| {
                    assert_eq!(brief, "Role: Reviewer\nAssignment: Check evidence");
                    assert_eq!(snapshot, Some("selected instructions"));
                    assert!(tools);
                    Ok(())
                },
            )
            .unwrap();
        r.tool_result(call, 4, &receipt, |_, _| Ok(())).unwrap();
        r.receive(ct, 5, ProviderEvent::Delta("real result"))
            .unwrap();
        r.receive(ct, 6, ProviderEvent::Terminal(Outcome::Completed))
            .unwrap();
        let mut scratch = String::new();
        assert_eq!(
            r.read_child(p, child, "review", &mut scratch).unwrap(),
            Some(Kind::TurnCompleted)
        );
        assert_eq!(scratch, "real result");
        let fake_path = root.0.join("fake.bin");
        let mut fake = Journal::create(&fake_path).unwrap();
        fake.append(Kind::Note, 1, &receipt).unwrap();
        fake.append(
            Kind::Note,
            2,
            "skill.snapshot: unrelated\nwrong instructions",
        )
        .unwrap();
        fake.append(
            Kind::TurnStarted,
            3,
            "Role: Reviewer\nAssignment: Check evidence",
        )
        .unwrap();
        fake.append(Kind::TextDelta, 4, "fake result").unwrap();
        fake.append(Kind::TurnCompleted, 5, "").unwrap();
        drop(fake);
        let fake = r.open(&fake_path).unwrap();
        assert!(r.read_child(p, fake, "review", &mut scratch).is_err());
        assert!(scratch.is_empty());
        r.close(fake).unwrap();
        r.close(child).unwrap();
        r.receive(turn, 7, ProviderEvent::Terminal(Outcome::Completed))
            .unwrap();
        r.close(p).unwrap();
        fs::remove_dir_all(&root.0).unwrap();
    }

    #[test]
    fn delegated_child_has_independent_lifecycle_and_durable_link() {
        let root = ChildRoot::new();
        let parent_path = root.0.join("parent.bin");
        let child_path = root.0.join("session-review.bin");
        let mut r = Runtime::default();
        let parent = r.create(&parent_path).unwrap();
        let pt = r
            .submit(parent, 1, "parent-private history", |_, _| Ok(()))
            .unwrap();
        let action = r#"session.spawn: {"journal":"review","prompt":"Review only this brief"}"#;
        let call = r.request_tool(pt, 2, action).unwrap();
        let (child, ct, receipt) = r
            .spawn_child(call, 3, action, &root.0, |_, prompt| {
                assert_eq!(prompt, "Review only this brief");
                // Verify persisted approval independently from the Runtime phase.
                let bytes = fs::read(&parent_path).unwrap();
                assert_eq!(
                    u16::from_le_bytes(
                        bytes[bytes.len() - 28..bytes.len() - 26]
                            .try_into()
                            .unwrap()
                    ),
                    Kind::ToolApproved as u16
                );
                let bytes = fs::read(&child_path).unwrap();
                let start = bytes.len() - 32 - prompt.len();
                assert_eq!(
                    u16::from_le_bytes(bytes[start + 4..start + 6].try_into().unwrap()),
                    Kind::TurnStarted as u16
                );
                assert_eq!(
                    &bytes[start + 28..start + 28 + prompt.len()],
                    prompt.as_bytes()
                );
                Ok(())
            })
            .unwrap();
        assert_eq!(r.phase(parent).unwrap(), Phase::ToolRunning);
        assert_eq!(r.phase(child).unwrap(), Phase::Running);
        let mut scratch = String::new();
        assert!(r.read_child(parent, child, "review", &mut scratch).is_err());
        r.tool_result(call, 4, &receipt, |_, _| Ok(())).unwrap();
        assert_eq!(r.phase(parent).unwrap(), Phase::Running);
        r.delta(pt, 5, "parent continues").unwrap();
        r.delta(ct, 6, "independent ").unwrap();
        assert_eq!(
            r.read_child(parent, child, "review", &mut scratch).unwrap(),
            None
        );
        assert!(scratch.is_empty());
        r.delta(ct, 7, "result").unwrap();
        r.finish(ct, 8, Outcome::Completed).unwrap();
        assert_eq!(
            r.read_child(parent, child, "review", &mut scratch).unwrap(),
            Some(Kind::TurnCompleted)
        );
        assert_eq!(scratch, "independent result");
        let unrelated = r.create(&root.0.join("unrelated.bin")).unwrap();
        assert!(
            r.read_child(unrelated, child, "review", &mut scratch)
                .is_err()
        );
        assert!(scratch.is_empty());
        assert!(
            r.read_child(parent, unrelated, "review", &mut scratch)
                .is_err()
        );
        r.finish(pt, 9, Outcome::Completed).unwrap();
        r.close(parent).unwrap();
        r.close(child).unwrap();
        r.close(unrelated).unwrap();
        let parent = r.open(&parent_path).unwrap();
        let child = r.open(&child_path).unwrap();
        assert_eq!(
            r.read_child(parent, child, "review", &mut scratch).unwrap(),
            Some(Kind::TurnCompleted)
        );
        assert_eq!(scratch, "independent result");
    }

    #[test]
    fn spawn_rejects_malformed_and_unapproved_requests_without_creating_child() {
        let root = ChildRoot::new();
        let mut r = Runtime::default();
        let s = r.create(&root.0.join("parent.bin")).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let action = r#"session.spawn: {"journal":"review","prompt":"brief"}"#;
        let c = r.request_tool(t, 2, action).unwrap();
        for bad in [
            r#"session.spawn: {"journal":"../escape","prompt":"brief"}"#,
            r#"session.spawn: {"journal":"review","journal":"other","prompt":"brief"}"#,
            r#"session.spawn: {"journal":"review","prompt":"brief","role":"admin"}"#,
            r#"session.spawn: {"journal":"review","prompt":"different"}"#,
        ] {
            assert!(
                r.spawn_child(c, 3, bad, &root.0, |_, _| panic!("unapproved"))
                    .is_err()
            );
        }
        assert_eq!(r.phase(s).unwrap(), Phase::AwaitingApproval);
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        r.deny_tool(c, 4, |_| Ok(())).unwrap();
        assert!(
            r.spawn_child(c, 5, action, &root.0, |_, _| panic!("revoked"))
                .is_err()
        );
    }

    #[test]
    fn ambiguous_child_dispatch_is_not_retried_or_disclosed() {
        let root = ChildRoot::new();
        let path = root.0.join("parent.bin");
        let mut r = Runtime::default();
        let s = r.create(&path).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let action = r#"session.spawn: {"journal":"lost","prompt":"brief"}"#;
        let c = r.request_tool(t, 2, action).unwrap();
        assert!(
            r.spawn_child(c, 3, action, &root.0, |_, _| Err(io::Error::other(
                "lost submission"
            )))
            .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert!(
            r.spawn_child(c, 4, action, &root.0, |_, _| panic!("retry"))
                .is_err()
        );
        let child = r.open(&root.0.join("session-lost.bin")).unwrap();
        assert_eq!(r.phase(child).unwrap(), Phase::Unresolved);
        let mut scratch = String::from("stale");
        assert!(r.read_child(s, child, "lost", &mut scratch).is_err());
        assert!(scratch.is_empty());
    }

    #[test]
    fn child_collision_does_not_replace_existing_journal() {
        let root = ChildRoot::new();
        let existing = root.0.join("session-existing.bin");
        fs::write(&existing, b"preserve").unwrap();
        let mut r = Runtime::default();
        let s = r.create(&root.0.join("parent.bin")).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let action = r#"session.spawn: {"journal":"existing","prompt":"brief"}"#;
        let c = r.request_tool(t, 2, action).unwrap();
        assert!(
            r.spawn_child(c, 3, action, &root.0, |_, _| panic!("collision"))
                .is_err()
        );
        assert_eq!(fs::read(existing).unwrap(), b"preserve");
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
    }

    #[test]
    fn child_read_is_bounded_and_cannot_return_cancelled_output() {
        let root = ChildRoot::new();
        let mut r = Runtime::default();
        let s = r.create(&root.0.join("parent.bin")).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        for (name, outcome) in [
            ("cancelled", Outcome::Cancelled),
            ("large", Outcome::Completed),
        ] {
            let action = format!(r#"session.spawn: {{"journal":"{name}","prompt":"brief"}}"#);
            let c = r.request_tool(t, 2, &action).unwrap();
            let (child, ct, receipt) = r
                .spawn_child(c, 3, &action, &root.0, |_, _| Ok(()))
                .unwrap();
            r.tool_result(c, 4, &receipt, |_, _| Ok(())).unwrap();
            let text = if outcome == Outcome::Completed {
                "x".repeat(MAX_CHILD_TEXT + 1)
            } else {
                "partial".into()
            };
            r.delta(ct, 5, &text).unwrap();
            r.finish(ct, 6, outcome).unwrap();
            let mut scratch = String::from("stale");
            let result = r.read_child(s, child, name, &mut scratch);
            if outcome == Outcome::Completed {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), Some(Kind::TurnCancelled));
            }
            assert!(scratch.is_empty());
        }
    }

    #[test]
    fn child_capacity_rejects_before_approval_without_queue() {
        let root = ChildRoot::new();
        let parent_path = root.0.join("parent.bin");
        let mut r = Runtime::default();
        let parent = r.create(&parent_path).unwrap();
        for i in 1..MAX_OPEN_SESSIONS {
            r.create(&root.0.join(format!("occupied-{i}.bin"))).unwrap();
        }
        let turn = r.submit(parent, 1, "prompt", |_, _| Ok(())).unwrap();
        let action = r#"session.spawn: {"journal":"overflow","prompt":"brief"}"#;
        let call = r.request_tool(turn, 2, action).unwrap();
        let before = fs::read(&parent_path).unwrap();
        assert!(
            r.spawn_child(call, 3, action, &root.0, |_, _| panic!("over capacity"))
                .is_err()
        );
        assert_eq!(r.phase(parent).unwrap(), Phase::AwaitingApproval);
        assert_eq!(fs::read(parent_path).unwrap(), before);
        assert!(!root.0.join("session-overflow.bin").exists());
    }

    #[test]
    fn restart_between_child_submission_and_parent_receipt_does_not_retry() {
        let root = ChildRoot::new();
        let path = root.0.join("parent.bin");
        let child_path = root.0.join("session-interrupted.bin");
        let mut r = Runtime::default();
        let parent = r.create(&path).unwrap();
        let turn = r.submit(parent, 1, "prompt", |_, _| Ok(())).unwrap();
        let action = r#"session.spawn: {"journal":"interrupted","prompt":"brief"}"#;
        let call = r.request_tool(turn, 2, action).unwrap();
        r.spawn_child(call, 3, action, &root.0, |_, _| Ok(()))
            .unwrap();
        // Simulate process loss before the parent tool result is committed.
        drop(r);
        let before_parent = fs::read(&path).unwrap();
        let before_child = fs::read(&child_path).unwrap();
        let mut r = Runtime::default();
        let parent = r.open(&path).unwrap();
        let child = r.open(&child_path).unwrap();
        assert_eq!(r.phase(parent).unwrap(), Phase::Unresolved);
        assert_eq!(r.phase(child).unwrap(), Phase::Unresolved);
        let mut scratch = String::new();
        assert!(
            r.read_child(parent, child, "interrupted", &mut scratch)
                .is_err()
        );
        assert!(scratch.is_empty());
        assert_eq!(fs::read(path).unwrap(), before_parent);
        assert_eq!(fs::read(child_path).unwrap(), before_child);
    }

    #[test]
    fn acceptance_records_exact_candidate_and_actual_checks_before_notification() {
        use crate::acceptance::{CheckReceipt, Evidence};
        let root = ChildRoot::new();
        let parent_path = root.0.join("parent.bin");
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let plan = serde_json::json!({"candidate":a,"checks":["tests"],"brief":"Independent read-only review"}).to_string();
        let action = format!(
            "session.spawn: {}",
            serde_json::json!({"journal":"review","prompt":plan})
        );
        let mut r = Runtime::default();
        let parent = r.create(&parent_path).unwrap();
        let pt = r
            .submit(parent, 1, "implementation", |_, _| Ok(()))
            .unwrap();
        let call = r.request_tool(pt, 2, &action).unwrap();
        let (child, ct, receipt) = r
            .spawn_child(call, 3, &action, &root.0, |_, prompt| {
                assert_eq!(prompt, plan);
                Ok(())
            })
            .unwrap();
        r.tool_result(call, 4, &receipt, |_, _| Ok(())).unwrap();

        let accept = r#"session.accept: {"journal":"review"}"#;
        let checks = [CheckReceipt {
            candidate: &a,
            check: "tests",
            exit_code: Some(0),
        }];
        // Running review is never sufficient even with successful checks.
        let c = r.request_tool(pt, 5, accept).unwrap();
        assert!(
            !r.accept_review(
                c,
                6,
                accept,
                child,
                Evidence {
                    current_candidate: &a,
                    checks: &checks
                },
                |_, receipt| {
                    assert_eq!(
                        serde_json::from_str::<serde_json::Value>(receipt).unwrap()["accepted"],
                        false
                    );
                    Ok(())
                }
            )
            .unwrap()
        );
        r.delta(ct, 7, &serde_json::json!({"candidate":a,"verdict":"PASS","blockers":[],"evidence":"Independent findings"}).to_string()).unwrap();
        r.finish(ct, 8, Outcome::Completed).unwrap();

        for (current, expected) in [(&b, false), (&a, true)] {
            let c = r.request_tool(pt, 9, accept).unwrap();
            assert!(
                r.accept_review(
                    c,
                    10,
                    r#"session.accept: {"journal":"wrong"}"#,
                    child,
                    Evidence {
                        current_candidate: current,
                        checks: &checks
                    },
                    |_, _| panic!("unapproved")
                )
                .is_err()
            );
            assert_eq!(r.phase(parent).unwrap(), Phase::AwaitingApproval);
            let accepted = r
                .accept_review(
                    c,
                    10,
                    accept,
                    child,
                    Evidence {
                        current_candidate: current,
                        checks: &checks,
                    },
                    |_, receipt| {
                        let v: serde_json::Value = serde_json::from_str(receipt).unwrap();
                        assert_eq!(v["accepted"], expected);
                        assert_eq!(v["candidate"], a);
                        assert_eq!(v["current_candidate"], *current);
                        assert_eq!(v["checks"][0]["exit_code"], 0);
                        assert_eq!(v["journal"], "review");
                        let bytes = fs::read(&parent_path).unwrap();
                        let start = bytes.len() - 32 - receipt.len();
                        assert_eq!(
                            u16::from_le_bytes(bytes[start + 4..start + 6].try_into().unwrap()),
                            Kind::ToolResult as u16
                        );
                        assert_eq!(
                            &bytes[start + 28..start + 28 + receipt.len()],
                            receipt.as_bytes()
                        );
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(accepted, expected);
        }
        r.finish(pt, 11, Outcome::Completed).unwrap();
        drop(r);
        let mut decisions = Vec::new();
        journal::visit(&parent_path, |event| {
            if event.kind == Kind::ToolResult
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(event.text)
            {
                decisions.push(v["accepted"].as_bool().unwrap());
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(decisions, [false, false, true]);
    }

    #[test]
    fn child_link_requires_exact_receipt_and_ignores_unrelated_requests() {
        for receipt_text in [
            "session.spawn: review",
            "session.spawn: review-extra",
            "session.spawn: revie",
            "session.spawn:  review",
            "session.spawn: review ",
            "session.spawn: review\n",
            "session.spawn:review",
            "session.spawnx: review",
            "review",
        ] {
            let root = ChildRoot::new();
            let mut r = Runtime::default();
            let parent = r.create(&root.0.join("parent.bin")).unwrap();
            let t = r.submit(parent, 1, "parent", |_, _| Ok(())).unwrap();
            let action = r#"session.spawn: {"journal":"review","prompt":"original brief"}"#;
            let c = r.request_tool(t, 2, action).unwrap();
            let (child, ct, _) = r.spawn_child(c, 3, action, &root.0, |_, _| Ok(())).unwrap();
            r.tool_result(c, 4, receipt_text, |_, _| Ok(())).unwrap();
            r.delta(ct, 5, "result").unwrap();
            r.finish(ct, 6, Outcome::Completed).unwrap();

            for unrelated in [
                "local.echo: {}",
                "session.spawnx: {}",
                "session.spawn: {bad",
            ] {
                let c = r.request_tool(t, 7, unrelated).unwrap();
                r.deny_tool(c, 8, |_| Ok(())).unwrap();
            }
            let mut brief = String::new();
            let mut scratch = String::new();
            let actual = r.read_child_with_brief(parent, child, "review", &mut brief, &mut scratch);
            if receipt_text == "session.spawn: review" {
                assert_eq!(actual.unwrap(), Some(Kind::TurnCompleted));
                assert_eq!(brief, "original brief");
                assert_eq!(scratch, "result");

                let forged_path = root.0.join("forged.bin");
                let mut forged = Journal::create(&forged_path).unwrap();
                forged
                    .append(Kind::Note, 1, "session.spawn: review-extra")
                    .unwrap();
                forged
                    .append(Kind::TurnStarted, 2, "original brief")
                    .unwrap();
                forged.append(Kind::TextDelta, 3, "false verdict").unwrap();
                forged.append(Kind::TurnCompleted, 4, "").unwrap();
                drop(forged);
                let forged = r.open(&forged_path).unwrap();
                assert!(
                    r.read_child_with_brief(parent, forged, "review", &mut brief, &mut scratch)
                        .is_err()
                );
            } else {
                assert!(actual.is_err(), "{receipt_text:?}");
            }
            assert!(brief.is_empty());
            assert!(scratch.is_empty());
        }
    }

    #[test]
    fn matching_child_name_alone_cannot_replace_approved_brief() {
        let root = ChildRoot::new();
        let mut r = Runtime::default();
        let parent = r.create(&root.0.join("parent.bin")).unwrap();
        let t = r.submit(parent, 1, "prompt", |_, _| Ok(())).unwrap();
        let action = r#"session.spawn: {"journal":"review","prompt":"original brief"}"#;
        let c = r.request_tool(t, 2, action).unwrap();
        let (child, ct, receipt) = r.spawn_child(c, 3, action, &root.0, |_, _| Ok(())).unwrap();
        r.tool_result(c, 4, &receipt, |_, _| Ok(())).unwrap();
        r.finish(ct, 5, Outcome::Completed).unwrap();
        r.close(child).unwrap();
        let forged_path = root.0.join("forged.bin");
        let mut forged = Journal::create(&forged_path).unwrap();
        forged.append(Kind::Note, 1, &receipt).unwrap();
        forged
            .append(Kind::TurnStarted, 2, "substitute brief")
            .unwrap();
        forged.append(Kind::TextDelta, 3, "false verdict").unwrap();
        forged.append(Kind::TurnCompleted, 4, "").unwrap();
        drop(forged);
        let forged = r.open(&forged_path).unwrap();
        let mut scratch = String::new();
        assert!(
            r.read_child(parent, forged, "review", &mut scratch)
                .is_err()
        );
        assert!(scratch.is_empty());
    }

    #[test]
    fn poisoned_writer_projects_unresolved_and_blocks_effects_until_reopened() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let c = r.request_tool(t, 2, "action").unwrap();
        let before = fs::read(&p.0).unwrap();
        assert!(
            r.visit(s, |_| Err(io::Error::other("failed view")))
                .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert!(
            r.approve_tool(c, 3, "action", |_, _| panic!("must not dispatch"))
                .is_err()
        );
        assert!(r.abandon(s, 4).is_err());
        assert_eq!(fs::read(&p.0).unwrap(), before);
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Unresolved);
        r.abandon(reopened, 5).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Idle);
    }

    #[test]
    fn panicking_visit_cannot_leave_idle_session_admissible() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        r.finish(t, 2, Outcome::Completed).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = r.visit(s, |_| panic!("visitor interrupted"));
        }));
        assert!(result.is_err());
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert!(
            r.submit(s, 3, "new", |_, _| panic!("must not submit"))
                .is_err()
        );
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Idle);
    }

    #[test]
    fn session_navigation_is_a_live_slot_projection() {
        let a = Temp::new();
        let b = Temp::new();
        let c = Temp::new();
        let mut r = Runtime::default();
        assert_eq!(r.sessions().count(), 0);
        let one = r.create(&a.0).unwrap();
        let two = r.create(&b.0).unwrap();
        assert_eq!(one.number(), 1);
        assert_eq!(two.number(), 2);
        assert!(r.sessions().eq([one, two]));
        r.close(one).unwrap();
        assert!(r.sessions().eq([two]));
        let replacement = r.create(&c.0).unwrap();
        assert_eq!(replacement.number(), 1);
        assert_ne!(replacement, one);
        assert!(r.phase(one).is_err());
        assert!(r.sessions().eq([replacement, two]));
    }

    #[test]
    fn request_identity_derives_from_durable_sequence_and_phase() {
        let p = Temp::new();
        let mut r = Runtime::default();
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<Runtime>(), 96);
        let s = r.create(&p.0).unwrap();
        let t = r.submit(s, 1, "prompt", |_, _| Ok(())).unwrap();
        let a = r.request_tool(t, 2, "first").unwrap();
        assert_eq!(r.tool_slot(a, Phase::AwaitingApproval).unwrap(), s.slot());
        assert!(r.delta(t, 3, "not admissible").is_err());
        assert_eq!(r.pending_action(a).unwrap(), "first");
        r.deny_tool(a, 4, |_| Ok(())).unwrap();
        r.delta(t, 5, "intervening").unwrap();
        let b = r.request_tool(t, 6, "second").unwrap();
        assert_ne!(a, b);
        assert!(r.pending_action(a).is_err());
        assert!(
            r.approve_tool(a, 7, "first", |_, _| panic!("stale approval"))
                .is_err()
        );
        r.approve_tool(b, 8, "second", |_, _| Ok(())).unwrap();
        assert_eq!(r.tool_slot(b, Phase::ToolRunning).unwrap(), s.slot());
        assert!(
            r.tool_result(a, 9, "stale", |_, _| panic!("stale result"))
                .is_err()
        );
        assert!(r.delta(t, 10, "not admissible").is_err());
        r.tool_result(b, 11, "known", |_, _| Ok(())).unwrap();
        let c = r.request_tool(t, 12, "third").unwrap();
        assert!(r.pending_action(b).is_err());
        assert_eq!(r.pending_action(c).unwrap(), "third");
        r.transport_lost(t).unwrap();
        r.close(s).unwrap();
        let reopened = r.open(&p.0).unwrap();
        assert_eq!(r.phase(reopened).unwrap(), Phase::Unresolved);
        assert!(r.pending_action(c).is_err());
    }
    #[test]
    fn approval_still_rejects_corruption_in_old_history() {
        let p = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&p.0).unwrap();
        let first = r.submit(s, 1, "prior prompt", |_, _| Ok(())).unwrap();
        r.finish(first, 2, Outcome::Completed).unwrap();
        let t = r.submit(s, 3, "current", |_, _| Ok(())).unwrap();
        let c = r.request_tool(t, 4, "action").unwrap();
        let shown = r.pending_action(c).unwrap();
        // Deliberately violate exclusive cooperative ownership in a test.
        let mut bytes = fs::read(&p.0).unwrap();
        let offset = bytes
            .windows(b"prior prompt".len())
            .position(|w| w == b"prior prompt")
            .unwrap();
        bytes[offset] ^= 1;
        fs::write(&p.0, &bytes).unwrap();
        assert!(
            r.approve_tool(c, 5, &shown, |_, _| panic!(
                "corrupt history must not dispatch"
            ))
            .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert_eq!(fs::read(&p.0).unwrap(), bytes);
    }
}
