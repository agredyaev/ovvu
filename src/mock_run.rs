//! Cooperative synthetic execution. A pulse commits at most one lifecycle
//! event. The caller owns scheduling and Runtime; no thread or transport.
use super::fixture_tui::Decision;
use ovvu::{
    catalog::Catalog,
    journal::Kind,
    mcp::Rpc,
    provider::{Model, Step},
    runtime::{Outcome, ProviderEvent, Runtime, SessionId, ToolCallId, TurnId},
};
use std::io;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Pulse {
    Advanced,
    Permission(ToolCallId),
    Finished(Outcome),
}

// A single discriminant carries related continuation state; no retained
// prompt, action/result strings, phase booleans, or per-run RPC buffer.
enum Next {
    ChildIntro(TurnId),
    ChildSummary(TurnId),
    Intro(TurnId, Step),
    Plan(TurnId, Step),
    Request(TurnId, Step),
    Awaiting(Step, ToolCallId),
    Dispatch(Step, ToolCallId),
    #[cfg(unix)]
    External(Step, ToolCallId),
    Terminal(TurnId, Outcome),
    Finished(Outcome),
    Invalid,
}

impl Next {
    fn turn(&self) -> Option<TurnId> {
        match *self {
            Self::ChildIntro(t)
            | Self::ChildSummary(t)
            | Self::Intro(t, _)
            | Self::Plan(t, _)
            | Self::Request(t, _)
            | Self::Terminal(t, _) => Some(t),
            Self::Awaiting(_, call) | Self::Dispatch(_, call) => Some(call.turn()),
            #[cfg(unix)]
            Self::External(_, call) => Some(call.turn()),
            Self::Finished(_) | Self::Invalid => None,
        }
    }
}

pub(super) struct MockRun {
    stamp: u64,
    model: Model,
    next: Next,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::other(message)
}

impl MockRun {
    // Adopt the already committed child turn; never submit it again.
    pub(super) fn child(turn: TurnId, model: Model, stamp: u64) -> Self {
        Self {
            stamp,
            model,
            next: Next::ChildIntro(turn),
        }
    }
    pub(super) fn session(&self) -> Option<SessionId> {
        self.next.turn().map(TurnId::session)
    }
    pub(super) fn pending(&self) -> Option<(ToolCallId, &'static str)> {
        match self.next {
            Next::Awaiting(step, call) => step.action().map(|action| (call, action)),
            _ => None,
        }
    }
    pub(super) fn runnable(&self) -> bool {
        #[cfg(unix)]
        if matches!(self.next, Next::External(..)) {
            return false;
        }
        !matches!(
            self.next,
            Next::Awaiting(..) | Next::Finished(_) | Next::Invalid
        )
    }
    pub(super) fn can_cancel(&self) -> bool {
        matches!(
            self.next,
            Next::ChildIntro(..)
                | Next::ChildSummary(..)
                | Next::Intro(..)
                | Next::Plan(..)
                | Next::Request(..)
                | Next::Awaiting(..)
        )
    }
    pub(super) fn stop(
        &mut self,
        runtime: &mut Runtime,
        rpc: (&Catalog, &mut Rpc),
    ) -> io::Result<()> {
        if self.can_cancel() {
            self.cancel(runtime, |_, _| Ok(()))?;
        }
        if matches!(self.next, Next::Terminal(..)) {
            self.advance(
                runtime,
                rpc,
                |_, _| Err(invalid("shutdown must not dispatch")),
                |_, _| Ok(()),
            )?;
        } else if matches!(self.next, Next::Dispatch(..)) {
            let turn = self.next.turn();
            self.fail(runtime, turn);
        }
        Ok(())
    }
    pub(super) fn begin(
        runtime: &mut Runtime,
        session: SessionId,
        model: Model,
        prompt: &str,
        step: Step,
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<Self> {
        let turn = runtime.submit(session, 1, prompt, |_, _| Ok(()))?;
        if let Err(error) = observe(Kind::TurnStarted, prompt) {
            let _ = runtime.receive(turn, 2, ProviderEvent::Lost);
            return Err(error);
        }
        Ok(Self {
            stamp: 2,
            model,
            next: Next::Intro(turn, step),
        })
    }

    fn fail(&mut self, runtime: &mut Runtime, turn: Option<TurnId>) {
        self.next = Next::Invalid;
        // A failed observation or exchange must never replay a committed
        // effect. Idle terminal records remain terminal.
        if let Some(turn) = turn {
            let _ = runtime.receive(turn, self.stamp, ProviderEvent::Lost);
        }
    }

    /// The caller can poll any other run while this run waits for permission.
    /// No progress or I/O is performed by repeatedly polling Awaiting/Finished.
    pub(super) fn advance(
        &mut self,
        runtime: &mut Runtime,
        rpc: (&Catalog, &mut Rpc),
        exchange: impl FnMut(&[u8], &mut Vec<u8>) -> io::Result<()>,
        observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<Pulse> {
        #[cfg(unix)]
        if matches!(self.next, Next::External(..)) {
            return Err(invalid("external result pending"));
        }
        let turn = self.next.turn();
        let result = self.advance_inner(runtime, rpc, exchange, observe);
        if result.is_err() {
            self.fail(runtime, turn);
        }
        result
    }

    fn advance_inner(
        &mut self,
        runtime: &mut Runtime,
        (catalog, rpc): (&Catalog, &mut Rpc),
        exchange: impl FnMut(&[u8], &mut Vec<u8>) -> io::Result<()>,
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<Pulse> {
        let next = std::mem::replace(&mut self.next, Next::Invalid);
        let (kind, text, continuation) = match next {
            Next::ChildIntro(turn) => {
                let text = self.model.first_delta();
                runtime.receive(turn, self.stamp, ProviderEvent::Delta(text))?;
                (Kind::TextDelta, text, Next::ChildSummary(turn))
            }
            Next::ChildSummary(turn) => {
                let text = "\nSynthetic child completed. No external files inspected.";
                runtime.receive(turn, self.stamp, ProviderEvent::Delta(text))?;
                (
                    Kind::TextDelta,
                    text,
                    Next::Terminal(turn, Outcome::Completed),
                )
            }
            Next::Intro(turn, step) => {
                let text = self.model.first_delta();
                runtime.receive(turn, self.stamp, ProviderEvent::Delta(text))?;
                (Kind::TextDelta, text, Next::Plan(turn, step))
            }
            Next::Plan(turn, step) => {
                if let Some(text) = step.delta() {
                    runtime.receive(turn, self.stamp, ProviderEvent::Delta(text))?;
                    (Kind::TextDelta, text, Next::Request(turn, step))
                } else if step.action().is_some() {
                    return self.request(runtime, turn, step, observe);
                } else {
                    let outcome = if step == Step::Failed {
                        Outcome::Failed
                    } else {
                        Outcome::Completed
                    };
                    let text = step.terminal(self.model);
                    runtime.receive(turn, self.stamp, ProviderEvent::Delta(text))?;
                    (Kind::TextDelta, text, Next::Terminal(turn, outcome))
                }
            }
            Next::Request(turn, step) => return self.request(runtime, turn, step, observe),
            Next::Awaiting(step, call) => {
                self.next = Next::Awaiting(step, call);
                return Ok(Pulse::Permission(call));
            }
            Next::Dispatch(step, call) => {
                // The in-memory synthetic job was admitted only after the
                // exact displayed bytes were committed. Do not copy the
                // immutable fixture action or borrow across pulses.
                let action = step
                    .action()
                    .ok_or_else(|| invalid("missing admitted mock action"))?;
                runtime.check_admitted_tool(call)?;
                let result = rpc.call(catalog, "mock", action, exchange)?;
                let mut after = Step::Failed;
                runtime.tool_result(call, self.stamp, result, |_, committed| {
                    after = step.result(committed);
                    Ok(())
                })?;
                (Kind::ToolResult, result, Next::Plan(call.turn(), after))
            }
            Next::Terminal(turn, outcome) => {
                runtime.receive(turn, self.stamp, ProviderEvent::Terminal(outcome))?;
                let kind = match outcome {
                    Outcome::Completed => Kind::TurnCompleted,
                    Outcome::Cancelled => Kind::TurnCancelled,
                    Outcome::Failed => Kind::TurnFailed,
                };
                self.next = Next::Finished(outcome);
                self.stamp += 1;
                observe(kind, "")?;
                return Ok(Pulse::Finished(outcome));
            }
            Next::Finished(outcome) => {
                self.next = Next::Finished(outcome);
                return Ok(Pulse::Finished(outcome));
            }
            #[cfg(unix)]
            Next::External(..) => {
                self.next = next;
                return Err(invalid("external result pending"));
            }
            Next::Invalid => return Err(invalid("mock continuation is invalid")),
        };
        self.next = continuation;
        self.stamp += 1;
        observe(kind, text)?;
        Ok(Pulse::Advanced)
    }

    fn request(
        &mut self,
        runtime: &mut Runtime,
        turn: TurnId,
        step: Step,
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<Pulse> {
        let action = step
            .action()
            .ok_or_else(|| invalid("missing mock request"))?;
        let call = runtime
            .receive(turn, self.stamp, ProviderEvent::ToolRequest(action))?
            .ok_or_else(|| invalid("missing mock call"))?;
        self.next = Next::Awaiting(step, call);
        self.stamp += 1;
        observe(Kind::ToolRequested, action)?;
        Ok(Pulse::Permission(call))
    }

    pub(super) fn decide(
        &mut self,
        runtime: &mut Runtime,
        call: ToolCallId,
        shown: &str,
        decision: Decision,
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let Next::Awaiting(step, expected) = self.next else {
            return Err(invalid("no pending mock permission"));
        };
        if call != expected || step.action() != Some(shown) {
            return Err(invalid("mock permission does not match pending action"));
        }
        if matches!(decision, Decision::Cancel) {
            return self.cancel(runtime, observe);
        }
        let result = (|| {
            match decision {
                Decision::Allow => {
                    // Only admit the local synthetic job here. No RPC call
                    // until a later pulse; journal approval precedes it.
                    runtime.approve_tool(call, self.stamp, shown, |_, _| Ok(()))?;
                    self.next = Next::Dispatch(step, call);
                    self.stamp += 1;
                    observe(Kind::ToolApproved, "")?;
                }
                Decision::Deny => {
                    let mut after = Step::Failed;
                    runtime.deny_tool(call, self.stamp, |_| {
                        after = step.denied();
                        Ok(())
                    })?;
                    self.next = Next::Plan(call.turn(), after);
                    self.stamp += 2; // Preserve historical synthetic timestamp gap.
                    observe(Kind::ToolDenied, "")?;
                }
                Decision::Cancel => unreachable!(),
            }
            Ok(())
        })();
        if result.is_err() {
            self.fail(runtime, Some(call.turn()));
        }
        result
    }

    #[cfg(unix)]
    pub(super) fn external(&self) -> Option<(ToolCallId, u64)> {
        match self.next {
            Next::External(_, call) => Some((call, self.stamp)),
            _ => None,
        }
    }

    #[cfg(unix)]
    pub(super) fn admit_external(
        &mut self,
        runtime: &mut Runtime,
        call: ToolCallId,
        shown: &str,
        admit: impl FnOnce(&mut Runtime, u64) -> io::Result<()>,
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let Next::Awaiting(step, expected) = self.next else {
            return Err(invalid("no pending mock permission"));
        };
        if expected != call || step.action() != Some(shown) {
            return Err(invalid("mock permission mismatch"));
        }
        if let Err(e) = admit(runtime, self.stamp) {
            if !matches!(
                runtime.phase(call.turn().session()),
                Ok(ovvu::runtime::Phase::AwaitingApproval)
            ) {
                self.fail(runtime, Some(call.turn()));
            }
            return Err(e);
        }
        self.next = Next::External(step, call);
        self.stamp += 1;
        if let Err(e) = observe(Kind::ToolApproved, "") {
            self.fail(runtime, Some(call.turn()));
            return Err(e);
        }
        Ok(())
    }

    // Only the transport's post-commit notification may advance this state.
    #[cfg(unix)]
    pub(super) fn external_result(
        &mut self,
        call: ToolCallId,
        result: &str,
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let Next::External(step, expected) = self.next else {
            return Err(invalid("no external continuation"));
        };
        if expected != call {
            return Err(invalid("stale external result"));
        }
        observe(Kind::ToolResult, result)?;
        self.next = Next::Plan(call.turn(), step.result(result));
        self.stamp += 1;
        Ok(())
    }

    /// Cooperative cancellation before dispatch admission. An approved
    /// job is not represented as cancelled without a delivery outcome.
    pub(super) fn cancel(
        &mut self,
        runtime: &mut Runtime,
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        if !self.can_cancel() {
            return Err(invalid("mock run cannot cancel in current continuation"));
        }
        let turn = self.next.turn().expect("cancellable continuation");
        let result = (|| {
            runtime.cancel(turn, self.stamp, |_| Ok(()))?;
            self.next = Next::Terminal(turn, Outcome::Cancelled);
            self.stamp += 1;
            observe(Kind::CancelRequested, "")
        })();
        if result.is_err() {
            self.fail(runtime, Some(turn));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture_tui::{mock_catalog, mock_exchange};
    use ovvu::runtime::Phase;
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
                "ovvu-coop-{}-{}.bin",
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
    fn quiet(_: Kind, _: &str) -> io::Result<()> {
        Ok(())
    }
    fn no_exchange(_: &[u8], _: &mut Vec<u8>) -> io::Result<()> {
        panic!("unexpected dispatch")
    }
    fn wait(run: &mut MockRun, r: &mut Runtime, c: &Catalog, rpc: &mut Rpc) -> ToolCallId {
        for _ in 0..4 {
            match run.advance(r, (c, rpc), no_exchange, quiet).unwrap() {
                Pulse::Permission(call) => return call,
                Pulse::Advanced => {}
                Pulse::Finished(_) => panic!("premature terminal"),
            }
        }
        panic!("no request")
    }
    fn finish(run: &mut MockRun, r: &mut Runtime, c: &Catalog, rpc: &mut Rpc) -> Outcome {
        for _ in 0..4 {
            match run.advance(r, (c, rpc), no_exchange, quiet).unwrap() {
                Pulse::Finished(outcome) => return outcome,
                Pulse::Advanced => {}
                Pulse::Permission(_) => panic!("unexpected request"),
            }
        }
        panic!("no terminal")
    }
    fn kinds(r: &mut Runtime, s: SessionId) -> Vec<Kind> {
        let mut out = Vec::new();
        r.visit(s, |event| {
            out.push(event.kind);
            Ok(())
        })
        .unwrap();
        out
    }

    #[test]
    fn interleaved_runs_wait_independently_and_dispatch_only_once() {
        let (a, b) = (Temp::new(), Temp::new());
        let mut r = Runtime::default();
        let sa = r.create(&a.0).unwrap();
        let sb = r.create(&b.0).unwrap();
        let mut rpc = Rpc::default();
        let c = mock_catalog(&mut rpc).unwrap();
        let mut first =
            MockRun::begin(&mut r, sa, Model::Claude, "a", Step::Collect, quiet).unwrap();
        let ca = wait(&mut first, &mut r, &c, &mut rpc);
        let before = fs::read(&a.0).unwrap();
        let mut second =
            MockRun::begin(&mut r, sb, Model::Codex, "b", Step::Single, quiet).unwrap();
        let cb = wait(&mut second, &mut r, &c, &mut rpc);
        assert_ne!(ca, cb);
        let shown = r.pending_action(cb).unwrap();
        assert!(
            first
                .decide(&mut r, cb, &shown, Decision::Allow, quiet)
                .is_err()
        );
        assert_eq!(
            first
                .advance(&mut r, (&c, &mut rpc), no_exchange, quiet)
                .unwrap(),
            Pulse::Permission(ca)
        );
        assert_eq!(fs::read(&a.0).unwrap(), before);
        second
            .decide(&mut r, cb, &shown, Decision::Allow, quiet)
            .unwrap();
        assert_eq!(r.phase(sb).unwrap(), Phase::ToolRunning);
        assert_eq!(
            kinds(&mut r, sb),
            [
                Kind::TurnStarted,
                Kind::TextDelta,
                Kind::ToolRequested,
                Kind::ToolApproved
            ]
        );
        assert!(
            second
                .decide(&mut r, cb, &shown, Decision::Allow, quiet)
                .is_err()
        );
        assert!(second.cancel(&mut r, quiet).is_err());
        let mut dispatches = 0;
        second
            .advance(
                &mut r,
                (&c, &mut rpc),
                |req, resp| {
                    dispatches += 1;
                    mock_exchange(req, resp)
                },
                quiet,
            )
            .unwrap();
        assert_eq!(dispatches, 1);
        assert_eq!(
            finish(&mut second, &mut r, &c, &mut rpc),
            Outcome::Completed
        );
        let done = fs::read(&b.0).unwrap();
        assert_eq!(
            finish(&mut second, &mut r, &c, &mut rpc),
            Outcome::Completed
        );
        assert_eq!(fs::read(&b.0).unwrap(), done);
        assert_eq!(r.phase(sa).unwrap(), Phase::AwaitingApproval);
        assert_eq!(fs::read(&a.0).unwrap(), before);
        first.cancel(&mut r, quiet).unwrap();
        assert_eq!(r.phase(sa).unwrap(), Phase::Cancelling);
        assert_eq!(finish(&mut first, &mut r, &c, &mut rpc), Outcome::Cancelled);
        assert!(!kinds(&mut r, sa).contains(&Kind::ToolApproved));
        assert_eq!(r.phase(sa).unwrap(), Phase::Idle);
        assert_eq!(r.phase(sb).unwrap(), Phase::Idle);
        println!(
            "MockRun={} bytes Next={} bytes",
            std::mem::size_of::<MockRun>(),
            std::mem::size_of::<Next>()
        );
    }

    #[test]
    fn cancelled_before_first_delta_never_requests_tool() {
        let a = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&a.0).unwrap();
        let mut rpc = Rpc::default();
        let c = mock_catalog(&mut rpc).unwrap();
        let mut run = MockRun::begin(&mut r, s, Model::Claude, "a", Step::Collect, quiet).unwrap();
        run.cancel(&mut r, quiet).unwrap();
        assert_eq!(finish(&mut run, &mut r, &c, &mut rpc), Outcome::Cancelled);
        assert_eq!(
            kinds(&mut r, s),
            [
                Kind::TurnStarted,
                Kind::CancelRequested,
                Kind::TurnCancelled
            ]
        );
    }

    #[test]
    fn failed_delivery_stays_unresolved_and_stale_admission_cannot_dispatch() {
        for stale in [false, true] {
            let a = Temp::new();
            let mut r = Runtime::default();
            let s = r.create(&a.0).unwrap();
            let mut rpc = Rpc::default();
            let c = mock_catalog(&mut rpc).unwrap();
            let mut run =
                MockRun::begin(&mut r, s, Model::Claude, "a", Step::Collect, quiet).unwrap();
            let call = wait(&mut run, &mut r, &c, &mut rpc);
            let shown = r.pending_action(call).unwrap();
            run.decide(&mut r, call, &shown, Decision::Allow, quiet)
                .unwrap();
            if stale {
                r.receive(call.turn(), 5, ProviderEvent::Lost).unwrap();
                r.abandon(s, 6).unwrap();
                r.submit(s, 7, "new turn", |_, _| Ok(())).unwrap();
            }
            let mut calls = 0;
            assert!(
                run.advance(
                    &mut r,
                    (&c, &mut rpc),
                    |_, _| {
                        calls += 1;
                        Err(io::Error::other("injected delivery failure"))
                    },
                    quiet
                )
                .is_err()
            );
            assert_eq!(calls, usize::from(!stale));
            assert!(
                run.advance(&mut r, (&c, &mut rpc), no_exchange, quiet)
                    .is_err()
            );
            assert_eq!(
                r.phase(s).unwrap(),
                if stale {
                    Phase::Running
                } else {
                    Phase::Unresolved
                }
            );
            assert!(!kinds(&mut r, s).contains(&Kind::ToolResult));
            if !stale {
                r.close(s).unwrap();
                let reopened = r.open(&a.0).unwrap();
                assert_eq!(r.phase(reopened).unwrap(), Phase::Unresolved);
            }
        }
    }
    #[test]
    fn shutdown_after_admission_never_dispatches_or_claims_cancelled() {
        let a = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&a.0).unwrap();
        let mut rpc = Rpc::default();
        let c = mock_catalog(&mut rpc).unwrap();
        let mut run = MockRun::begin(&mut r, s, Model::Claude, "a", Step::Single, quiet).unwrap();
        let call = wait(&mut run, &mut r, &c, &mut rpc);
        let shown = r.pending_action(call).unwrap();
        run.decide(&mut r, call, &shown, Decision::Allow, quiet)
            .unwrap();
        run.stop(&mut r, (&c, &mut rpc)).unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert_eq!(
            kinds(&mut r, s),
            [
                Kind::TurnStarted,
                Kind::TextDelta,
                Kind::ToolRequested,
                Kind::ToolApproved
            ]
        );
        assert!(
            run.advance(&mut r, (&c, &mut rpc), no_exchange, quiet)
                .is_err()
        );
    }
}
