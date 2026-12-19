//! Parent continuation for explicitly authorized local mock delegation.
//! Only active delegations retain a child name; ordinary MockRun stays small.
use super::{fixture_tui::Decision, mock_run::MockRun};
use ovvu::{
    journal::Kind,
    provider::Model,
    runtime::{Outcome, ProviderEvent, Runtime, SessionId, ToolCallId, TurnId},
};
use std::{io, path::Path};

enum Next {
    Spawn(ToolCallId),
    Wait(TurnId, SessionId),
    ReadReady(TurnId, SessionId),
    Read(ToolCallId, SessionId),
    Summary(TurnId, Outcome, &'static str),
    Terminal(TurnId, Outcome),
    Finished,
}
impl Next {
    fn turn(&self) -> Option<TurnId> {
        match *self {
            Self::Spawn(c) | Self::Read(c, _) => Some(c.turn()),
            Self::Wait(t, _)
            | Self::ReadReady(t, _)
            | Self::Summary(t, _, _)
            | Self::Terminal(t, _) => Some(t),
            Self::Finished => None,
        }
    }
}

pub(super) struct Delegation {
    name: String,
    model: Model,
    stamp: u64,
    next: Next,
}
fn invalid(s: &'static str) -> io::Error {
    io::Error::other(s)
}
fn terminal_kind(outcome: Outcome) -> Kind {
    match outcome {
        Outcome::Completed => Kind::TurnCompleted,
        Outcome::Cancelled => Kind::TurnCancelled,
        Outcome::Failed => Kind::TurnFailed,
    }
}
impl Delegation {
    pub(super) fn begin(
        r: &mut Runtime,
        parent: SessionId,
        input: (Model, &str, String, &str),
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<Self> {
        let (model, prompt, name, spawn) = input;
        let turn = r.submit(parent, 1, prompt, |_, _| Ok(()))?;
        let result = (|| {
            observe(Kind::TurnStarted, prompt)?;
            let delta = "# Delegate\n- Start a separate local synthetic child.";
            r.receive(turn, 2, ProviderEvent::Delta(delta))?;
            observe(Kind::TextDelta, delta)?;
            let call = r
                .receive(turn, 3, ProviderEvent::ToolRequest(spawn))?
                .ok_or_else(|| invalid("missing spawn request"))?;
            observe(Kind::ToolRequested, spawn)?;
            Ok(Self {
                name,
                model,
                stamp: 4,
                next: Next::Spawn(call),
            })
        })();
        if result.is_err() {
            let _ = r.receive(turn, 3, ProviderEvent::Lost);
        }
        result
    }
    pub(super) fn session(&self) -> Option<SessionId> {
        self.next.turn().map(TurnId::session)
    }
    pub(super) fn pending(&self) -> Option<ToolCallId> {
        match self.next {
            Next::Spawn(c) | Next::Read(c, _) => Some(c),
            _ => None,
        }
    }
    pub(super) fn waiting(&self) -> bool {
        matches!(self.next, Next::Wait(..))
    }
    pub(super) fn runnable(&self) -> bool {
        matches!(
            self.next,
            Next::ReadReady(..) | Next::Summary(..) | Next::Terminal(..)
        )
    }
    pub(super) fn finished(&self) -> bool {
        matches!(self.next, Next::Finished)
    }
    fn fail(&mut self, r: &mut Runtime, turn: TurnId) {
        self.next = Next::Finished;
        let _ = r.receive(turn, self.stamp, ProviderEvent::Lost);
    }
    pub(super) fn child_finished(&mut self, child: SessionId, outcome: Outcome) {
        if let Next::Wait(t, id) = self.next
            && id == child
        {
            self.next = if outcome == Outcome::Completed {
                Next::ReadReady(t, id)
            } else {
                Next::Summary(
                    t,
                    Outcome::Failed,
                    "Delegation stopped: child did not complete.",
                )
            };
        }
    }
    pub(super) fn advance(
        &mut self,
        r: &mut Runtime,
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some(turn) = self.next.turn() else {
            return Ok(());
        };
        let result = (|| {
            match self.next {
                Next::ReadReady(t, child) => {
                    let action = format!(r#"session.read: {{"journal":"{}"}}"#, self.name);
                    let call = r
                        .receive(t, self.stamp, ProviderEvent::ToolRequest(&action))?
                        .ok_or_else(|| invalid("missing read request"))?;
                    self.next = Next::Read(call, child);
                    self.stamp += 1;
                    observe(Kind::ToolRequested, &action)?;
                }
                Next::Summary(t, outcome, text) => {
                    r.receive(t, self.stamp, ProviderEvent::Delta(text))?;
                    self.next = Next::Terminal(t, outcome);
                    self.stamp += 1;
                    observe(Kind::TextDelta, text)?;
                }
                Next::Terminal(t, outcome) => {
                    r.receive(t, self.stamp, ProviderEvent::Terminal(outcome))?;
                    self.next = Next::Finished;
                    observe(terminal_kind(outcome), "")?;
                }
                _ => {}
            }
            Ok(())
        })();
        if result.is_err() {
            self.fail(r, turn);
        }
        result
    }

    /// The caller reserves space for the returned child before invoking
    /// spawn. Both exact approval and child receipt commit before adoption.
    pub(super) fn decide(
        &mut self,
        r: &mut Runtime,
        call: ToolCallId,
        shown: &str,
        decision: Decision,
        root: &Path,
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<Option<(SessionId, MockRun)>> {
        if self.pending() != Some(call) {
            return Err(invalid("stale delegation permission"));
        }
        // The displayed bytes must describe the same child this continuation
        // will operate on, even if a damaged/replaced journal was displayed.
        #[derive(serde::Deserialize)]
        struct Target<'a> {
            journal: &'a str,
        }
        let prefix = match self.next {
            Next::Spawn(_) => "session.spawn: ",
            Next::Read(..) => "session.read: ",
            _ => return Err(invalid("not a delegation permission")),
        };
        let target: Target<'_> = serde_json::from_str(
            shown
                .strip_prefix(prefix)
                .ok_or_else(|| invalid("wrong delegation operation"))?,
        )
        .map_err(|_| invalid("invalid delegation target"))?;
        if target.journal != self.name {
            return Err(invalid("wrong delegation child"));
        }
        let turn = call.turn();
        if matches!(decision, Decision::Cancel) {
            self.cancel(r, observe)?;
            return Ok(None);
        }
        let result = (|| {
            if matches!(decision, Decision::Deny) {
                r.deny_tool(call, self.stamp, |_| Ok(()))?;
                self.stamp += 1;
                self.next = Next::Summary(
                    turn,
                    Outcome::Completed,
                    "Delegation stopped: permission denied.",
                );
                observe(Kind::ToolDenied, "")?;
                return Ok(None);
            }
            match self.next {
                Next::Spawn(_) => {
                    let (id, ct, receipt) =
                        r.spawn_child(call, self.stamp, shown, root, |_, _| Ok(()))?;
                    let committed = (|| {
                        r.tool_result(call, self.stamp + 1, &receipt, |_, _| Ok(()))?;
                        observe(Kind::ToolApproved, "")?;
                        observe(Kind::ToolResult, &receipt)
                    })();
                    if let Err(e) = committed {
                        let _ = r.receive(ct, self.stamp + 2, ProviderEvent::Lost);
                        return Err(e);
                    }
                    self.next = Next::Wait(turn, id);
                    let child = MockRun::child(ct, self.model, self.stamp + 2);
                    self.stamp += 5;
                    Ok(Some((id, child)))
                }
                Next::Read(_, child) => {
                    r.approve_tool(call, self.stamp, shown, |_, _| Ok(()))?;
                    let mut result = String::new();
                    if r.read_child(turn.session(), child, &self.name, &mut result)?
                        != Some(Kind::TurnCompleted)
                    {
                        return Err(invalid("child outcome not completed"));
                    }
                    r.tool_result(call, self.stamp + 1, &result, |_, _| Ok(()))?;
                    self.stamp += 5;
                    self.next = Next::Summary(
                        turn,
                        Outcome::Completed,
                        "Delegation completed: child result received.",
                    );
                    observe(Kind::ToolApproved, "")?;
                    observe(Kind::ToolResult, &result)?;
                    Ok(None)
                }
                _ => Err(invalid("not a delegation permission")),
            }
        })();
        if result.is_err() {
            self.fail(r, turn);
        }
        result
    }
    pub(super) fn name(&self) -> &str {
        &self.name
    }
    pub(super) fn cancel(
        &mut self,
        r: &mut Runtime,
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some(turn) = self.next.turn() else {
            return Ok(());
        };
        if matches!(self.next, Next::Terminal(..)) {
            return Ok(());
        }
        let result = (|| {
            r.cancel(turn, self.stamp, |_| Ok(()))?;
            self.next = Next::Terminal(turn, Outcome::Cancelled);
            self.stamp += 1;
            observe(Kind::CancelRequested, "")
        })();
        if result.is_err() {
            self.fail(r, turn);
        }
        result
    }
    pub(super) fn stop(&mut self, r: &mut Runtime) -> io::Result<()> {
        self.cancel(r, |_, _| Ok(()))?;
        self.advance(r, |_, _| Ok(()))
    }
}
