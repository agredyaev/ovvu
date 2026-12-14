//! Bounded incremental stdio transport for an already admitted tool call.
//! Only caller-owned, nonblocking, unbuffered streams. No process launch,
//! automatic retry, implicit permission, or claim of physical delivery.
use crate::mcp::{MAX_MESSAGE, MAX_WIRE_CAPACITY, PreparedCall};
use crate::wire::append_wire;
use std::{
    io::{self, Read, Write},
    time::Instant,
};

const CHUNK: usize = 8192;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delivery {
    NotSent,
    Uncertain,
    ResponseValidated,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Progress {
    Pending,
    Ready,
}
fn invalid(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Unsent,
    Writing(u32),
    Reading,
    Ready { start: u32, len: u32 },
    Stopped(Delivery),
}

pub struct StdioCall {
    request: PreparedCall,
    deadline: Instant,
    state: State,
}

impl StdioCall {
    pub fn new(request: PreparedCall, deadline: Instant) -> io::Result<Self> {
        let wire = request.wire();
        if wire.is_empty()
            || wire.len() > MAX_MESSAGE
            || request.capacity() > MAX_WIRE_CAPACITY
            || wire.contains(&b'\r')
            || wire.contains(&b'\n')
        {
            return Err(invalid("invalid stdio request"));
        }
        Ok(Self {
            request,
            deadline,
            state: State::Unsent,
        })
    }
    pub fn delivery(&self) -> Delivery {
        match self.state {
            State::Unsent => Delivery::NotSent,
            State::Writing(_) | State::Reading => Delivery::Uncertain,
            State::Ready { .. } => Delivery::ResponseValidated,
            State::Stopped(d) => d,
        }
    }
    pub fn cancel(&mut self) -> Delivery {
        let d = self.delivery();
        if !matches!(self.state, State::Ready { .. }) {
            self.state = State::Stopped(d);
            // A stopped operation cannot send or recycle this allocation.
            *self.request.wire_mut() = Vec::new();
        }
        d
    }
    fn fail(&mut self, error: io::Error) -> io::Result<Progress> {
        self.cancel();
        Err(error)
    }
    /// At most one read or write, <=8 KiB per pulse. Caller supplies a
    /// monotonic time and MUST use nonblocking I/O. No flush on this raw
    /// stream: the request's final LF is the write completion boundary.
    /// Discard/reconcile an uncertain channel; never reuse it implicitly.
    pub fn poll(
        &mut self,
        now: Instant,
        input: &mut impl Read,
        output: &mut impl Write,
    ) -> io::Result<Progress> {
        match self.state {
            State::Ready { .. } => return Ok(Progress::Ready),
            State::Stopped(_) => return Err(io::Error::other("transport stopped")),
            _ => {}
        }
        if now >= self.deadline {
            return self.fail(io::Error::new(io::ErrorKind::TimedOut, "MCP call deadline"));
        }
        match self.state {
            State::Unsent | State::Writing(_) => {
                let offset = match self.state {
                    State::Writing(n) => n as usize,
                    _ => 0,
                };
                let wire = self.request.wire();
                let len = wire.len();
                let bytes = if offset < len {
                    &wire[offset..len.min(offset + CHUNK)]
                } else {
                    b"\n"
                };
                let limit = bytes.len();
                // Once a write is attempted, conservatively do not claim
                // non-delivery based on the absence of a byte count.
                self.state = State::Writing(offset as u32);
                match output.write(bytes) {
                    Ok(n) if n > 0 && n <= limit => {
                        let next = offset + n;
                        self.state = if next == len + 1 {
                            self.request.wire_mut().clear();
                            State::Reading
                        } else {
                            State::Writing(next as u32)
                        };
                    }
                    Ok(_) => {
                        return self.fail(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "invalid stdio write count",
                        ));
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(e) => return self.fail(e),
                }
                Ok(Progress::Pending)
            }
            State::Reading => {
                let mut buf = [0u8; CHUNK];
                // Permit exactly payload + optional CR + LF; never retain
                // an oversized frame or accept a second frame in one read.
                let cap = buf.len().min(MAX_MESSAGE + 2 - self.request.wire().len());
                let n = match input.read(&mut buf[..cap]) {
                    Ok(0) => {
                        return self.fail(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "MCP response EOF",
                        ));
                    }
                    Ok(n) if n <= cap => n,
                    Ok(_) => return self.fail(invalid("invalid stdio read count")),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        return Ok(Progress::Pending);
                    }
                    Err(e) => return self.fail(e),
                };
                let bytes = &buf[..n];
                // No need to compute a delimiter index: LF must be the
                // final byte of this read, and no earlier LF is permitted.
                let terminal = bytes[n - 1] == b'\n';
                let end = n - usize::from(terminal);
                if bytes[..end].contains(&b'\n') {
                    return self.fail(invalid("unexpected trailing stdio bytes"));
                }
                if terminal {
                    if let Err(e) =
                        append_wire(self.request.wire_mut(), &bytes[..end], MAX_WIRE_CAPACITY)
                    {
                        return self.fail(e);
                    }
                    if self.request.wire().last() == Some(&b'\r') {
                        self.request.wire_mut().pop();
                    }
                    if self.request.wire().is_empty()
                        || self.request.wire().len() > MAX_MESSAGE
                        || self.request.wire().contains(&b'\r')
                    {
                        return self.fail(invalid("invalid stdio frame"));
                    }
                    let bytes = self.request.wire();
                    let result = match self.request.result(bytes) {
                        Ok(result) => result,
                        Err(e) => return self.fail(e),
                    };
                    // RawValue borrows an exact slice of this immutable frame.
                    let start = result.as_ptr().addr() - bytes.as_ptr().addr();
                    self.state = State::Ready {
                        start: start as u32,
                        len: result.len() as u32,
                    };
                    Ok(Progress::Ready)
                } else {
                    if let Err(e) = append_wire(self.request.wire_mut(), bytes, MAX_WIRE_CAPACITY) {
                        return self.fail(e);
                    }
                    if self.request.wire().len() > MAX_MESSAGE + 1
                        || (self.request.wire().len() == MAX_MESSAGE + 1
                            && self.request.wire().last() != Some(&b'\r'))
                    {
                        return self.fail(invalid("oversized stdio response"));
                    }
                    Ok(Progress::Pending)
                }
            }
            _ => unreachable!(),
        }
    }
    /// Validated protocol response, not proof of successful external effect.
    /// The owner must commit it to the correct durable call exactly once.
    pub fn result(&self) -> io::Result<&str> {
        let State::Ready { start, len } = self.state else {
            return Err(io::Error::other("response not ready"));
        };
        std::str::from_utf8(&self.request.wire()[start as usize..(start + len) as usize])
            .map_err(|_| invalid("invalid result UTF-8"))
    }
}

/// Durable binding for one explicitly approved stdio job. Caller must supply
/// a trusted isolated endpoint and nonblocking raw streams for its lifetime.
/// This does not launch a server or authorize an endpoint.
#[must_use = "an admitted operation must be polled or explicitly stopped"]
pub struct AdmittedStdio {
    call: crate::runtime::ToolCallId,
    job: Option<StdioCall>,
}
impl AdmittedStdio {
    pub fn admit(
        runtime: &mut crate::runtime::Runtime,
        call: crate::runtime::ToolCallId,
        timestamp: u64,
        shown: &str,
        codec: (&crate::catalog::Catalog, &mut crate::mcp::Rpc, &str),
        deadline: Instant,
    ) -> io::Result<Self> {
        let (catalog, rpc, namespace) = codec;
        // Encoding is not dispatch. Reject invalid local input before approval.
        let job = StdioCall::new(rpc.prepare_call(catalog, namespace, shown)?, deadline)?;
        runtime.approve_tool(call, timestamp, shown, |_, _| Ok(()))?;
        Ok(Self {
            call,
            job: Some(job),
        })
    }
    /// Revalidate the exact current call before every I/O pulse. Once the
    /// response is validated, consume the job before the durable result and
    /// notification, so neither error nor repeated polling can repeat it.
    pub(crate) fn request_id(&self) -> Option<u64> {
        self.job.as_ref().map(|job| job.request.id())
    }
    pub(crate) fn session(&self) -> crate::runtime::SessionId {
        self.call.turn().session()
    }
    pub fn poll(
        &mut self,
        runtime: &mut crate::runtime::Runtime,
        time: (Instant, u64),
        streams: (&mut impl Read, &mut impl Write),
        notify: impl FnOnce(crate::runtime::ToolCallId, &str) -> io::Result<()>,
    ) -> io::Result<Progress> {
        self.poll_inner(runtime, time, streams, None, notify)
    }

    pub(crate) fn poll_recycle(
        &mut self,
        runtime: &mut crate::runtime::Runtime,
        time: (Instant, u64),
        streams: (&mut impl Read, &mut impl Write),
        rpc: &mut crate::mcp::Rpc,
        notify: impl FnOnce(crate::runtime::ToolCallId, &str) -> io::Result<()>,
    ) -> io::Result<Progress> {
        self.poll_inner(runtime, time, streams, Some(rpc), notify)
    }

    fn poll_inner(
        &mut self,
        runtime: &mut crate::runtime::Runtime,
        (now, timestamp): (Instant, u64),
        (input, output): (&mut impl Read, &mut impl Write),
        recycle: Option<&mut crate::mcp::Rpc>,
        notify: impl FnOnce(crate::runtime::ToolCallId, &str) -> io::Result<()>,
    ) -> io::Result<Progress> {
        if self.job.is_none() {
            return Err(io::Error::other("transport job consumed"));
        }
        if let Err(e) = runtime.check_admitted_tool(self.call) {
            self.job.take();
            return Err(e);
        }
        let status = self
            .job
            .as_mut()
            .expect("live job")
            .poll(now, input, output);
        match status {
            Ok(Progress::Pending) => Ok(Progress::Pending),
            Ok(Progress::Ready) => {
                let job = self.job.take().expect("ready job");
                let result = job.result()?;
                runtime.tool_result(self.call, timestamp, result, notify)?;
                if let Some(rpc) = recycle {
                    rpc.recycle_wire(job.request.into_wire());
                }
                Ok(Progress::Ready)
            }
            Err(e) => {
                self.job.take();
                // No automatic resubmission, including local timeout.
                let _ = runtime.receive(
                    self.call.turn(),
                    timestamp,
                    crate::runtime::ProviderEvent::Lost,
                );
                Err(e)
            }
        }
    }
    /// Stop local transport work, not remote execution. The existing
    /// durable approval is sufficient to recover as Unresolved. Do not
    /// manufacture a provider cancellation or change the journal transition
    /// rules for a ToolRunning turn.
    pub fn cancel(
        mut self,
        runtime: &mut crate::runtime::Runtime,
        timestamp: u64,
    ) -> io::Result<Delivery> {
        runtime.check_admitted_tool(self.call)?;
        let mut job = self
            .job
            .take()
            .ok_or_else(|| io::Error::other("transport job consumed"))?;
        let delivery = job.cancel();
        runtime.receive(
            self.call.turn(),
            timestamp,
            crate::runtime::ProviderEvent::Lost,
        )?;
        Ok(delivery)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        catalog::{Catalog, EntryKind},
        journal::Kind,
        mcp::Rpc,
        runtime::{Phase, ProviderEvent, Runtime},
    };
    use std::{
        fs,
        io::Cursor,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    const ACTION: &str = r#"mock.echo: {"text":"hello"}"#;
    fn catalog() -> Catalog {
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "mock.echo", "echo", r#"{"type":"object"}"#)
            .unwrap();
        c
    }
    fn reply(id: u64) -> Vec<u8> {
        format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"hello\"}}]}}}}\r\n").into_bytes()
    }
    struct Chopped<T> {
        inner: T,
        limit: usize,
        stall: bool,
        calls: usize,
    }
    impl<T> Chopped<T> {
        fn new(inner: T, limit: usize) -> Self {
            Self {
                inner,
                limit,
                stall: true,
                calls: 0,
            }
        }
    }
    impl<T: Read> Read for Chopped<T> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            self.stall = !self.stall;
            if !self.stall {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let cap = buf.len().min(self.limit);
            self.inner.read(&mut buf[..cap])
        }
    }
    impl<T: Write> Write for Chopped<T> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.calls += 1;
            self.stall = !self.stall;
            if !self.stall {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            self.inner.write(&buf[..buf.len().min(self.limit)])
        }
        fn flush(&mut self) -> io::Result<()> {
            panic!("raw stream must not flush")
        }
    }
    fn drive(job: &mut StdioCall, now: Instant, wire: &[u8]) -> io::Result<Vec<u8>> {
        let mut input = Chopped::new(Cursor::new(wire), 3);
        let mut output = Chopped::new(Vec::new(), 7);
        for _ in 0..2000 {
            let before = input.calls + output.calls;
            let progress = job.poll(now, &mut input, &mut output)?;
            assert_eq!(input.calls + output.calls, before + 1);
            if progress == Progress::Ready {
                return Ok(output.inner);
            }
        }
        panic!("no completion")
    }

    #[test]
    fn prepared_calls_match_sync_wire_and_interleave_without_borrowing_codec() {
        let c = catalog();
        let mut rpc = Rpc::default();
        let a = rpc.prepare_call(&c, "mock", ACTION).unwrap();
        let b = rpc.prepare_call(&c, "mock", ACTION).unwrap();
        let expected = a.wire().to_vec();
        let now = Instant::now();
        let mut first = StdioCall::new(a, now + Duration::from_secs(2)).unwrap();
        let mut second = StdioCall::new(b, now + Duration::from_secs(2)).unwrap();
        let mut sync = Rpc::default();
        sync.call(&c, "mock", ACTION, |request, response| {
            assert_eq!(request, expected);
            response.extend_from_slice(&reply(1)[..reply(1).len() - 2]);
            Ok(())
        })
        .unwrap();
        let mut empty = io::empty();
        let mut out = Vec::new();
        assert_eq!(
            first.poll(now, &mut empty, &mut out).unwrap(),
            Progress::Pending
        );
        assert_eq!(out, expected);
        assert!(first.result().is_err());
        let sent = drive(&mut second, now, &reply(2)).unwrap();
        assert_eq!(sent.last(), Some(&b'\n'));
        assert!(second.result().unwrap().contains("hello"));
        assert_eq!(second.delivery(), Delivery::ResponseValidated);
        let rest = drive(&mut first, now, &reply(1)).unwrap();
        assert_eq!(rest, b"\n");
        assert_eq!(first.result().unwrap(), second.result().unwrap());
        println!(
            "PreparedCall={} StdioCall={} AdmittedStdio={} Rpc={}",
            std::mem::size_of::<PreparedCall>(),
            std::mem::size_of::<StdioCall>(),
            std::mem::size_of::<AdmittedStdio>(),
            std::mem::size_of::<Rpc>()
        );
    }

    #[test]
    fn absolute_deadline_and_cancellation_are_sticky_without_resending() {
        let c = catalog();
        let mut rpc = Rpc::default();
        let now = Instant::now();
        for attempted in [false, true] {
            let mut job = StdioCall::new(
                rpc.prepare_call(&c, "mock", ACTION).unwrap(),
                now + Duration::from_secs(1),
            )
            .unwrap();
            let mut output = Chopped::new(Vec::new(), 1);
            let mut input = io::empty();
            if attempted {
                job.poll(now, &mut input, &mut output).unwrap();
            } // WouldBlock: conservative
            let expected = if attempted {
                Delivery::Uncertain
            } else {
                Delivery::NotSent
            };
            assert_eq!(
                job.poll(now + Duration::from_secs(1), &mut input, &mut output)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::TimedOut
            );
            assert_eq!(job.cancel(), expected);
            let calls = output.calls;
            assert!(job.poll(now, &mut input, &mut output).is_err());
            assert_eq!(output.calls, calls);
            assert!(job.result().is_err());
        }
    }

    #[test]
    fn framing_matches_scalar_oracle_across_partial_reads() {
        struct Split<'a> {
            rest: &'a [u8],
            chunk: usize,
            reads: usize,
        }
        impl Read for Split<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                let n = self.rest.len().min(buf.len()).min(self.chunk);
                buf[..n].copy_from_slice(&self.rest[..n]);
                self.rest = &self.rest[n..];
                Ok(n)
            }
        }
        fn normalize(r: io::Result<&str>) -> Result<String, (io::ErrorKind, String)> {
            r.map(str::to_owned).map_err(|e| (e.kind(), e.to_string()))
        }
        let c = catalog();
        let now = Instant::now();
        let original = reply(1);
        let mut frames = vec![
            original.clone(),
            original[..original.len() - 2].to_vec(),
            b"\n".to_vec(),
            b"\r\n".to_vec(),
            b"\xff\n".to_vec(),
        ];
        for pos in 0..=original.len() {
            for b in [b'\r', b'\n', 0xff] {
                let mut wire = original.clone();
                wire.insert(pos, b);
                frames.push(wire);
            }
        }
        for wire in &frames {
            for chunk in [1, 2, 3, 7, 16, 63, 8192] {
                let prepared = Rpc::default().prepare_call(&c, "mock", ACTION).unwrap();
                // Independent pre-change first-LF scalar oracle, with the
                // same byte budget and exact JSON-RPC result validation.
                let mut expected = Vec::new();
                let mut consumed = 0;
                let mut reads = 0;
                let expected_result = loop {
                    reads += 1;
                    let cap = chunk.min(CHUNK).min(MAX_MESSAGE + 2 - expected.len());
                    let n = cap.min(wire.len() - consumed);
                    if n == 0 {
                        break normalize(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "MCP response EOF",
                        )));
                    }
                    let bytes = &wire[consumed..consumed + n];
                    consumed += n;
                    if let Some(end) = bytes.iter().position(|&b| b == b'\n') {
                        if end + 1 != n {
                            break normalize(Err(invalid("unexpected trailing stdio bytes")));
                        }
                        expected.extend_from_slice(&bytes[..end]);
                        if expected.last() == Some(&b'\r') {
                            expected.pop();
                        }
                        if expected.is_empty()
                            || expected.len() > MAX_MESSAGE
                            || expected.contains(&b'\r')
                        {
                            break normalize(Err(invalid("invalid stdio frame")));
                        }
                        break normalize(prepared.result(&expected));
                    }
                    expected.extend_from_slice(bytes);
                    if expected.len() > MAX_MESSAGE + 1
                        || (expected.len() == MAX_MESSAGE + 1 && expected.last() != Some(&b'\r'))
                    {
                        break normalize(Err(invalid("oversized stdio response")));
                    }
                };
                let mut job = StdioCall::new(prepared, now + Duration::from_secs(2)).unwrap();
                let mut input = Split {
                    rest: wire,
                    chunk,
                    reads: 0,
                };
                let mut output = Vec::new();
                let actual = loop {
                    match job.poll(now, &mut input, &mut output) {
                        Ok(Progress::Pending) => {}
                        Ok(Progress::Ready) => break normalize(job.result()),
                        Err(e) => break normalize(Err(e)),
                    }
                };
                assert_eq!(actual, expected_result, "wire={wire:?}, chunk={chunk}");
                assert_eq!(input.reads, reads);
                assert_eq!(wire.len() - input.rest.len(), consumed);
                assert_eq!(output.iter().filter(|&&b| b == b'\n').count(), 1);
                assert_eq!(
                    job.delivery(),
                    if actual.is_ok() {
                        Delivery::ResponseValidated
                    } else {
                        Delivery::Uncertain
                    }
                );
            }
        }
    }

    #[test]
    fn malformed_wrong_id_truncated_and_oversized_frames_never_ready() {
        let c = catalog();
        let now = Instant::now();
        let huge = vec![b'x'; MAX_MESSAGE + 100];
        for wire in [
            reply(2),
            b"{}\n".to_vec(),
            b"\xff\n".to_vec(),
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":{}}}\n".to_vec(),
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[]}}".to_vec(),
            huge,
        ] {
            let mut rpc = Rpc::default();
            let mut job = StdioCall::new(
                rpc.prepare_call(&c, "mock", ACTION).unwrap(),
                now + Duration::from_secs(1),
            )
            .unwrap();
            let mut input = Cursor::new(wire);
            let mut out = Vec::new();
            for _ in 0..(MAX_MESSAGE / CHUNK + 10) {
                match job.poll(now, &mut input, &mut out) {
                    Ok(Progress::Pending) => {}
                    Ok(Progress::Ready) => panic!("bad reply accepted"),
                    Err(_) => break,
                }
            }
            assert_eq!(job.delivery(), Delivery::Uncertain);
            assert!(job.result().is_err());
            assert!(job.poll(now, &mut input, &mut out).is_err());
            assert!(input.position() <= (MAX_MESSAGE + 2) as u64);
            assert_eq!(out.iter().filter(|&&b| b == b'\n').count(), 1);
        }
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!(
                "ovvu-transport-{}-{}.bin",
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

    #[test]
    fn durable_admission_result_and_cancel_are_bound_to_the_exact_call() {
        for cancel in [false, true] {
            let path = Temp::new();
            let mut r = Runtime::default();
            let s = r.create(&path.0).unwrap();
            let turn = r.submit(s, 1, "review", |_, _| Ok(())).unwrap();
            let call = r
                .receive(turn, 2, ProviderEvent::ToolRequest(ACTION))
                .unwrap()
                .unwrap();
            let c = catalog();
            let mut rpc = Rpc::default();
            let now = Instant::now();
            let mut job = AdmittedStdio::admit(
                &mut r,
                call,
                3,
                ACTION,
                (&c, &mut rpc, "mock"),
                now + Duration::from_secs(2),
            )
            .unwrap();
            let mut out = Vec::new();
            let mut input = Cursor::new(reply(1));
            let mut notifications = 0;
            assert_eq!(r.phase(s).unwrap(), Phase::ToolRunning);
            job.poll(&mut r, (now, 4), (&mut input, &mut out), |_, _| {
                panic!("premature notify")
            })
            .unwrap();
            if cancel {
                assert_eq!(job.cancel(&mut r, 5).unwrap(), Delivery::Uncertain);
                assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
            } else {
                for _ in 0..4 {
                    let p = job
                        .poll(&mut r, (now, 5), (&mut input, &mut out), |id, result| {
                            assert_eq!(id, call);
                            assert!(
                                fs::read(&path.0)?
                                    .windows(result.len())
                                    .any(|x| x == result.as_bytes())
                            );
                            notifications += 1;
                            Ok(())
                        })
                        .unwrap();
                    if p == Progress::Ready {
                        break;
                    }
                }
                assert_eq!(notifications, 1);
                assert_eq!(r.phase(s).unwrap(), Phase::Running);
                assert!(
                    job.poll(&mut r, (now, 6), (&mut input, &mut out), |_, _| panic!(
                        "repeat"
                    ))
                    .is_err()
                );
            }
            let mut kinds = Vec::new();
            r.visit(s, |e| {
                kinds.push(e.kind);
                Ok(())
            })
            .unwrap();
            assert_eq!(
                &kinds[..3],
                [Kind::TurnStarted, Kind::ToolRequested, Kind::ToolApproved]
            );
            assert_eq!(
                kinds.last(),
                Some(&if cancel {
                    Kind::ToolApproved
                } else {
                    Kind::ToolResult
                })
            );
        }
    }

    #[test]
    fn stale_job_cannot_write_into_a_new_turn() {
        let path = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&path.0).unwrap();
        let t = r.submit(s, 1, "old", |_, _| Ok(())).unwrap();
        let call = r
            .receive(t, 2, ProviderEvent::ToolRequest(ACTION))
            .unwrap()
            .unwrap();
        let c = catalog();
        let mut rpc = Rpc::default();
        let now = Instant::now();
        let mut job = AdmittedStdio::admit(
            &mut r,
            call,
            3,
            ACTION,
            (&c, &mut rpc, "mock"),
            now + Duration::from_secs(1),
        )
        .unwrap();
        r.receive(t, 4, ProviderEvent::Lost).unwrap();
        r.abandon(s, 5).unwrap();
        r.submit(s, 6, "new", |_, _| Ok(())).unwrap();
        let mut output = Vec::new();
        assert!(
            job.poll(
                &mut r,
                (now, 7),
                (&mut io::empty(), &mut output),
                |_, _| panic!("stale notify")
            )
            .is_err()
        );
        assert!(output.is_empty());
        assert_eq!(r.phase(s).unwrap(), Phase::Running);
    }
    #[test]
    fn timeout_and_notification_failure_recover_as_unresolved() {
        for timeout in [true, false] {
            let path = Temp::new();
            let mut r = Runtime::default();
            let s = r.create(&path.0).unwrap();
            let turn = r.submit(s, 1, "review", |_, _| Ok(())).unwrap();
            let call = r
                .receive(turn, 2, ProviderEvent::ToolRequest(ACTION))
                .unwrap()
                .unwrap();
            let c = catalog();
            let mut rpc = Rpc::default();
            let now = Instant::now();
            let mut job = AdmittedStdio::admit(
                &mut r,
                call,
                3,
                ACTION,
                (&c, &mut rpc, "mock"),
                now + Duration::from_secs(1),
            )
            .unwrap();
            let mut out = Vec::new();
            let mut input = Cursor::new(reply(1));
            job.poll(&mut r, (now, 4), (&mut input, &mut out), |_, _| {
                panic!("premature notify")
            })
            .unwrap();
            if timeout {
                assert_eq!(
                    job.poll(
                        &mut r,
                        (now + Duration::from_secs(1), 5),
                        (&mut input, &mut out),
                        |_, _| panic!("timed out notify")
                    )
                    .unwrap_err()
                    .kind(),
                    io::ErrorKind::TimedOut
                );
            } else {
                job.poll(&mut r, (now, 5), (&mut input, &mut out), |_, _| {
                    panic!("premature notify")
                })
                .unwrap();
                assert!(
                    job.poll(&mut r, (now, 6), (&mut input, &mut out), |_, _| Err(
                        io::Error::other("notification lost")
                    ))
                    .is_err()
                );
            }
            assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
            let before = out.len();
            assert!(
                job.poll(&mut r, (now, 7), (&mut input, &mut out), |_, _| panic!(
                    "retry"
                ))
                .is_err()
            );
            assert_eq!(out.len(), before);
            r.close(s).unwrap();
            let reopened = r.open(&path.0).unwrap();
            assert_eq!(r.phase(reopened).unwrap(), Phase::Unresolved);
            let mut results = 0;
            r.visit(reopened, |e| {
                results += usize::from(e.kind == Kind::ToolResult);
                Ok(())
            })
            .unwrap();
            assert_eq!(results, usize::from(!timeout));
        }
    }

    #[cfg(unix)]
    #[test]
    fn physical_nonblocking_pipe_pair() {
        use std::{
            fs::File,
            os::fd::{AsRawFd, FromRawFd},
        };
        fn pair() -> (File, File) {
            let mut fds = [-1; 2];
            // Test-owned descriptors only; no child process or external endpoint.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            let (r, w) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
            for fd in [&r, &w] {
                let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
                assert!(flags >= 0);
                assert_eq!(
                    unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) },
                    0
                );
            }
            (r, w)
        }
        let (mut server_input, mut client_output) = pair();
        let (mut client_input, mut server_output) = pair();
        let c = catalog();
        let mut rpc = Rpc::default();
        let now = Instant::now();
        let prepared = rpc.prepare_call(&c, "mock", ACTION).unwrap();
        let mut expected = prepared.wire().to_vec();
        expected.push(b'\n');
        let mut job = StdioCall::new(prepared, now + Duration::from_secs(2)).unwrap();
        job.poll(now, &mut client_input, &mut client_output)
            .unwrap();
        job.poll(now, &mut client_input, &mut client_output)
            .unwrap();
        assert_eq!(
            job.poll(now, &mut client_input, &mut client_output)
                .unwrap(),
            Progress::Pending
        );
        let mut got = vec![0; expected.len()];
        server_input.read_exact(&mut got).unwrap();
        assert_eq!(got, expected);
        let wire = reply(1);
        server_output.write_all(&wire[..10]).unwrap();
        assert_eq!(
            job.poll(now, &mut client_input, &mut client_output)
                .unwrap(),
            Progress::Pending
        );
        server_output.write_all(&wire[10..]).unwrap();
        assert_eq!(
            job.poll(now, &mut client_input, &mut client_output)
                .unwrap(),
            Progress::Ready
        );
        assert!(job.result().unwrap().contains("hello"));
    }
    #[test]
    fn single_wire_switches_to_response_only_after_final_lf() {
        let c = catalog();
        let mut rpc = Rpc::default();
        let now = Instant::now();
        let prepared = rpc.prepare_call(&c, "mock", ACTION).unwrap();
        let original = prepared.wire().to_vec();
        let mut job = StdioCall::new(prepared, now + Duration::from_secs(2)).unwrap();
        let ptr = job.request.wire().as_ptr();
        let mut input = Cursor::new(reply(1));
        let mut out = Vec::new();
        assert_eq!(
            job.poll(now, &mut input, &mut out).unwrap(),
            Progress::Pending
        );
        assert_eq!(out, original);
        assert_eq!(job.request.wire(), original);
        assert_eq!(
            job.poll(now, &mut input, &mut out).unwrap(),
            Progress::Pending
        );
        assert_eq!(out.last(), Some(&b'\n'));
        assert!(job.request.wire().is_empty());
        assert_eq!(job.request.wire().as_ptr(), ptr);
        assert_eq!(
            job.poll(now, &mut input, &mut out).unwrap(),
            Progress::Ready
        );
        let result = job.result().unwrap();
        let frame = job.request.wire();
        assert_eq!(frame.as_ptr(), ptr);
        assert_eq!(result, r#"{"content":[{"type":"text","text":"hello"}]}"#);
        assert!(
            frame
                .windows(result.len())
                .any(|w| w.as_ptr() == result.as_ptr())
        );
        assert_eq!(job.result().unwrap().as_ptr(), result.as_ptr());
    }
    #[test]
    fn exact_maximum_response_crlf_and_one_byte_overflow() {
        let c = catalog();
        let now = Instant::now();
        for extra in [0, 1] {
            let mut rpc = Rpc::default();
            let prefix = br#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":""#;
            let suffix = br#""}]}}"#;
            let mut wire = prefix.to_vec();
            wire.resize(MAX_MESSAGE + extra - suffix.len(), b'x');
            wire.extend_from_slice(suffix);
            assert_eq!(wire.len(), MAX_MESSAGE + extra);
            wire.extend_from_slice(b"\r\n");
            let mut job = StdioCall::new(
                rpc.prepare_call(&c, "mock", ACTION).unwrap(),
                now + Duration::from_secs(2),
            )
            .unwrap();
            let mut input = Cursor::new(wire);
            let mut out = Vec::new();
            for _ in 0..(MAX_MESSAGE / CHUNK + 6) {
                let status = job.poll(now, &mut input, &mut out);
                assert!(job.request.capacity() <= MAX_WIRE_CAPACITY);
                match status {
                    Ok(Progress::Pending) => {}
                    Ok(Progress::Ready) => {
                        assert_eq!(extra, 0);
                        break;
                    }
                    Err(_) => {
                        assert_eq!(extra, 1);
                        break;
                    }
                }
            }
            assert_eq!(
                job.delivery(),
                if extra == 0 {
                    Delivery::ResponseValidated
                } else {
                    Delivery::Uncertain
                }
            );
        }
    }
    #[test]
    fn stopped_call_releases_wire_capacity_immediately() {
        let c = catalog();
        let now = Instant::now();
        let mut rpc = Rpc::default();
        let action = format!(r#"mock.echo: {{"text":"{}"}}"#, "x".repeat(128 * 1024));
        let mut job = StdioCall::new(
            rpc.prepare_call(&c, "mock", &action).unwrap(),
            now + Duration::from_secs(2),
        )
        .unwrap();
        assert!(job.request.capacity() >= 128 * 1024);
        assert_eq!(job.cancel(), Delivery::NotSent);
        assert_eq!(job.request.capacity(), 0);
        let mut out = Vec::new();
        assert!(job.poll(now, &mut io::empty(), &mut out).is_err());
        assert!(out.is_empty());
    }
}

#[cfg(all(test, unix))]
mod framing_probe {
    use super::*;
    use crate::{
        catalog::{Catalog, EntryKind},
        mcp::Rpc,
        process::probe::snapshot,
    };
    use std::{hint::black_box, io::Cursor, time::Duration};

    struct Split<'a> {
        input: Cursor<&'a [u8]>,
        chunk: usize,
        reads: usize,
    }
    impl Read for Split<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            let cap = self.chunk.min(buf.len());
            self.input.read(&mut buf[..cap])
        }
    }

    fn digest(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf29ce484222325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
    }

    #[test]
    #[ignore = "isolated release stdio framing A/B"]
    fn framing_ab() {
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "local.echo", "", "{}").unwrap();
        let now = Instant::now();
        for (request_size, response_size, chunk, crlf) in [
            (0, 0, 8192, false),
            (0, 64, 3, true),
            (0, 4096, 8192, true),
            (0, 65536, 8192, false),
            (0, 524288, 8192, true),
            (65536, 0, 8192, false),
            (524288, 0, 8192, false),
        ] {
            let action = format!(r#"local.echo: {{"text":"{}"}}"#, "x".repeat(request_size));
            let mut wire = br#"{"jsonrpc":"2.0","id":"#.to_vec();
            let id_at = wire.len();
            wire.extend_from_slice(b"1000000001");
            wire.extend_from_slice(br#","result":{"content":[{"type":"text","text":""#);
            wire.extend(std::iter::repeat_n(b'x', response_size));
            wire.extend_from_slice(if crlf { b"\"}]}}\r\n" } else { b"\"}]}}\n" });
            let mut rpc = Rpc::default();
            rpc.advance_floor(1_000_000_000);
            let mut id = 1_000_000_001u64;
            let mut op = |verify| {
                write!(&mut wire[id_at..id_at + 10], "{id}").unwrap();
                id += 1;
                let prepared = rpc.prepare_call(&c, "local", black_box(&action)).unwrap();
                let mut job = StdioCall::new(prepared, now + Duration::from_secs(2)).unwrap();
                let mut input = Split {
                    input: Cursor::new(black_box(&wire[..])),
                    chunk,
                    reads: 0,
                };
                let mut out = io::sink();
                let mut polls = 0;
                loop {
                    polls += 1;
                    if job.poll(now, &mut input, &mut out).unwrap() == Progress::Ready {
                        break;
                    }
                }
                let result = job.result().unwrap();
                black_box(result);
                let hash = if verify { digest(result.as_bytes()) } else { 0 };
                let read_count = input.reads;
                assert_eq!(input.input.position(), wire.len() as u64);
                rpc.recycle_wire(job.request.into_wire());
                (hash, polls, read_count)
            };
            let (oracle, polls, reads) = op(true);
            let batch = if request_size + response_size >= 524288 {
                4
            } else if request_size + response_size >= 65536 {
                16
            } else {
                128
            };
            let mut samples = [0u128; 101];
            let before = snapshot();
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..batch {
                    black_box(op(false));
                }
                *sample = start.elapsed().as_nanos() / batch;
            }
            let after = snapshot();
            samples.sort_unstable();
            println!(
                "case=deferred-{request_size}-{response_size}-{chunk}-{crlf} p50={} p95={} p99={} alloc={} bytes={} wire={oracle:016x}-{polls}-{reads} ops={}",
                samples[50],
                samples[95],
                samples[99],
                after.0 - before.0,
                after.1 - before.1,
                101 * batch
            );
        }
        for size in [0, 64, 4096, 65536, 524288] {
            let request = format!(r#"{{"payload":"{}"}}"#, "x".repeat(size));
            let mut wire = request.as_bytes().to_vec();
            wire.extend_from_slice(b"\r\n");
            let mut response = Vec::new();
            let mut op = || {
                let mut input = Cursor::new(black_box(&wire[..]));
                crate::mcp_stdio::exchange(
                    &mut input,
                    &mut io::sink(),
                    black_box(request.as_bytes()),
                    &mut response,
                )
                .unwrap();
                assert_eq!(response.len(), request.len());
                black_box(&response);
            };
            op();
            let oracle = digest(request.as_bytes());
            let batch = if size >= 524288 {
                4
            } else if size >= 65536 {
                16
            } else {
                128
            };
            let mut samples = [0u128; 101];
            let before = snapshot();
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..batch {
                    op();
                }
                *sample = start.elapsed().as_nanos() / batch;
            }
            let after = snapshot();
            samples.sort_unstable();
            println!(
                "case=blocking-{size} p50={} p95={} p99={} alloc={} bytes={} wire={oracle:016x} ops={}",
                samples[50],
                samples[95],
                samples[99],
                after.0 - before.0,
                after.1 - before.1,
                101 * batch
            );
        }
    }
}
