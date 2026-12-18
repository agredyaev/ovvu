//! Owned Unix process lifecycle for trusted sequential endpoints and
//! individually approved noninteractive project commands. No implicit
//! permission or cross-scope reuse. Process groups are not a security sandbox.
use crate::{
    catalog::Catalog,
    mcp::{MAX_WIRE_CAPACITY, Rpc},
    runtime::{Runtime, SessionId, ToolCallId},
    transport::{AdmittedStdio, Delivery, Progress},
};
use std::{
    io,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Live,
    Stopping,
    Reaped,
}

struct Process {
    child: Child,
    state: State,
}

fn nonblocking(fd: &impl AsRawFd) -> io::Result<()> {
    // The parent owns these pipe descriptors; flags are changed only here.
    let fd = fd.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Process {
    fn launch(command: &mut Command) -> io::Result<Self> {
        if !Path::new(command.get_program()).is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "fixture executable must be absolute",
            ));
        }
        let child = command
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        Ok(Self {
            child,
            state: State::Live,
        })
    }
    fn configure(&self) -> io::Result<()> {
        nonblocking(self.child.stdin.as_ref().expect("piped stdin"))?;
        nonblocking(self.child.stdout.as_ref().expect("piped stdout"))?;
        Ok(())
    }
    fn stop(&mut self) -> io::Result<()> {
        if self.state != State::Live {
            return Ok(());
        }
        // Never reap the leader before signaling its group. A zombie leader
        // still reserves the PID, preventing group-ID reuse by another job.
        // This assumes exclusive child ownership and no external waitpid.
        let pid = i32::try_from(self.child.id()).map_err(io::Error::other)?;
        if pid <= 1 {
            return Err(io::Error::other("invalid process group"));
        }
        if unsafe { libc::kill(-pid, libc::SIGKILL) } < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        self.state = State::Stopping;
        self.child.stdin.take();
        self.child.stdout.take();
        Ok(())
    }
    fn reap(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.state {
            State::Live => Err(io::Error::other("stop group before reaping leader")),
            State::Reaped => self.child.try_wait(),
            State::Stopping => {
                let status = self.child.try_wait()?;
                if status.is_some() {
                    self.state = State::Reaped;
                }
                Ok(status)
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.state == State::Reaped {
            return;
        }
        // Fallback only: the normal owner polls reap without blocking.
        // A SIGKILLed child can still be stuck in kernel I/O. Drop is not
        // a hard real-time bound; never claim it is.
        if self.stop().is_err() && self.child.kill().is_err() {
            // A denied signal must not trigger an unbounded wait for a live
            // child. Normal cleanup reports the error to the owner.
            let _ = self.child.try_wait();
            return;
        }
        let _ = self.child.wait();
    }
}

// One explicitly approved, noninteractive project command. Reuse the
// existing process owner and nonblocking pipe; no persistent shell/worker.
// The starting directory is NOT an OS sandbox, and the command runs as the
// local user. A deadline/output cap stops the owned process group.
#[cfg(feature = "chatgpt-plan")]
#[derive(serde::Serialize)]
pub(crate) struct ProjectResult {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stopped: Option<&'static str>,
    pub output: String,
}

#[cfg(feature = "chatgpt-plan")]
pub(crate) fn project_command(
    directory: &Path,
    script: &str,
    timeout: Duration,
    cap: usize,
) -> io::Result<ProjectResult> {
    // Fixed executable; the complete script is shown in the journal-bound
    // approval. Never allow the model to select a process cwd or environment.
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(format!("exec 2>&1\n{script}"))
        .current_dir(directory)
        .env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        let paths = std::env::split_paths(&path).filter(|p| p.is_absolute());
        if let Ok(path) = std::env::join_paths(paths) {
            command.env("PATH", path);
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|p| Path::new(p).is_absolute()) {
        command.env("HOME", home);
    }
    run_project_process(&mut command, timeout, cap, true, || Ok(false))
}

#[cfg(feature = "chatgpt-plan")]
pub(crate) fn run_project_process(
    command: &mut Command,
    timeout: Duration,
    cap: usize,
    stop_group: bool,
    mut cancelled: impl FnMut() -> io::Result<bool>,
) -> io::Result<ProjectResult> {
    use std::{io::Read, os::unix::process::ExitStatusExt};
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut process = Process {
        child: command
            .spawn()
            .map_err(|e| io::Error::other(format!("project spawn: {e}")))?,
        state: State::Live,
    };
    nonblocking(process.child.stdout.as_ref().expect("piped stdout"))
        .map_err(|e| io::Error::other(format!("project pipe: {e}")))?;
    let deadline = Instant::now() + timeout;
    let mut bytes = Vec::new();
    let mut block = [0u8; 4096];
    let mut stopped = None;
    loop {
        if cancelled()? {
            stopped = Some("cancelled");
            break;
        }
        if Instant::now() >= deadline {
            stopped = Some("deadline");
            break;
        }
        let pipe = process.child.stdout.as_mut().expect("piped stdout");
        match pipe.read(&mut block) {
            Ok(0) => {
                // Peek without reaping to keep the process-group identity
                // reserved until stop. This prevents a recycled PID signal.
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                let pid = process.child.id() as libc::id_t;
                if unsafe {
                    libc::waitid(
                        libc::P_PID,
                        pid,
                        &mut info,
                        libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                    )
                } < 0
                {
                    let e = io::Error::last_os_error();
                    if e.kind() != io::ErrorKind::Interrupted {
                        return Err(io::Error::other(format!("project waitid: {e}")));
                    }
                } else if info.si_signo != 0 {
                    break;
                }
            }
            Ok(n) => {
                let take = n.min(cap - bytes.len());
                bytes.extend_from_slice(&block[..take]);
                if take != n {
                    stopped = Some("output limit");
                    break;
                }
                continue;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(e) => return Err(e),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if stop_group {
        process
            .stop()
            .map_err(|e| io::Error::other(format!("project group stop: {e}")))?;
    } else if stopped.is_some() {
        // Docker Engine owns the guest process tree. This stops only the
        // owned foreground CLI; the adapter must confirm daemon cleanup.
        process
            .child
            .kill()
            .map_err(|e| io::Error::other(format!("project client stop: {e}")))?;
    }
    // SIGKILL is not a hard real-time guarantee for uninterruptible kernel
    // IO. Do not claim completion until the leader is actually reaped.
    let status = process.child.wait()?;
    process.state = State::Reaped;
    Ok(ProjectResult {
        exit_code: status.code(),
        signal: status.signal(),
        stopped,
        output: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

/// Idle owner: no active continuation, deadline or wire buffers. Scoped to
/// one Runtime instance, session and trusted configured namespace; callers
/// must not move this between Runtime instances. No general MCP handshake yet.
/// Move ownership into a call instead of retaining a second process handle.
#[must_use = "explicitly reap an unused endpoint"]
pub struct ProcessEndpoint {
    process: Process,
    namespace: Box<str>,
    session: SessionId,
    last_id: u64,
    expires: Instant,
}
// Provisional controlled fixture policy, not a configurable production TTL.
const IDLE_TTL: Duration = Duration::from_secs(30);
impl ProcessEndpoint {
    pub fn start(
        mut self,
        runtime: &mut Runtime,
        call: ToolCallId,
        timestamp: u64,
        shown: &str,
        codec: (&Catalog, &mut Rpc),
        deadline: Instant,
    ) -> io::Result<ProcessCall> {
        let job = self.admit(runtime, call, timestamp, shown, codec, deadline)?;
        Ok(self.activate(job))
    }
    // Keep ownership on rejection in the bounded scheduler path.
    fn admit(
        &mut self,
        runtime: &mut Runtime,
        call: ToolCallId,
        timestamp: u64,
        shown: &str,
        codec: (&Catalog, &mut Rpc),
        deadline: Instant,
    ) -> io::Result<AdmittedStdio> {
        let now = Instant::now();
        if self.process.state != State::Live
            || call.turn().session() != self.session
            || now >= deadline
            || now >= self.expires
        {
            return Err(io::Error::other(
                "endpoint scope, lifecycle or deadline mismatch",
            ));
        }
        let (catalog, rpc) = codec;
        rpc.advance_floor(self.last_id);
        AdmittedStdio::admit(
            runtime,
            call,
            timestamp,
            shown,
            (catalog, rpc, &self.namespace),
            deadline,
        )
    }
    fn activate(self, job: AdmittedStdio) -> ProcessCall {
        ProcessCall {
            process: self.process,
            namespace: self.namespace,
            state: CallState::Active(job),
        }
    }
    /// One maintenance pulse. Expiry or a closed/stale session starts
    /// cleanup; retain ownership until try_wait confirms leader reaped.
    /// No background timer or automatic restart.
    pub fn maintain(&mut self, runtime: &Runtime, now: Instant) -> io::Result<bool> {
        if self.process.state == State::Live
            && now < self.expires
            && runtime.phase(self.session).is_ok()
        {
            return Ok(false);
        }
        Ok(self.reap()?.is_some())
    }
    pub fn reap(&mut self) -> io::Result<Option<ExitStatus>> {
        self.process.stop()?;
        self.process.reap()
    }
}

// Active call already contains its scope in ToolCallId. Only retain that
// SessionId after a successful durable result; no duplicate identity.
enum CallState {
    Active(AdmittedStdio),
    Reusable(SessionId, u64, Instant),
    Failed(SessionId),
}
#[must_use = "poll or stop the admitted process and reap or reclaim its endpoint"]
pub struct ProcessCall {
    process: Process,
    namespace: Box<str>,
    state: CallState,
}
impl ProcessCall {
    fn session(&self) -> SessionId {
        match &self.state {
            CallState::Active(job) => job.session(),
            CallState::Reusable(id, ..) | CallState::Failed(id) => *id,
        }
    }
    pub fn launch(
        runtime: &mut Runtime,
        call: ToolCallId,
        timestamp: u64,
        shown: &str,
        codec: (&Catalog, &mut Rpc, &str),
        deadline: Instant,
        command: &mut Command,
    ) -> io::Result<Self> {
        let (owner, result) =
            Self::launch_owned(runtime, call, timestamp, shown, codec, deadline, command)?;
        result?;
        Ok(owner)
    }

    fn launch_owned(
        runtime: &mut Runtime,
        call: ToolCallId,
        timestamp: u64,
        shown: &str,
        codec: (&Catalog, &mut Rpc, &str),
        deadline: Instant,
        command: &mut Command,
    ) -> io::Result<(Self, io::Result<()>)> {
        if !Path::new(command.get_program()).is_absolute() || Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid fixture executable or expired deadline",
            ));
        }
        let (catalog, rpc, namespace) = codec;
        let job = AdmittedStdio::admit(
            runtime,
            call,
            timestamp,
            shown,
            (catalog, rpc, namespace),
            deadline,
        )?;
        let namespace: Box<str> = namespace.into();
        match Process::launch(command) {
            Ok(process) => {
                // Keep the OS owner even if configuring a pipe fails.
                let (state, result) = match process.configure() {
                    Ok(()) => (CallState::Active(job), Ok(())),
                    Err(error) => {
                        let result = job.cancel(runtime, timestamp).and(Err(error));
                        (CallState::Failed(call.turn().session()), result)
                    }
                };
                Ok((
                    Self {
                        process,
                        namespace,
                        state,
                    },
                    result,
                ))
            }
            Err(error) => {
                job.cancel(runtime, timestamp)?;
                Err(error)
            }
        }
    }

    /// One pulse; keep cleanup independent of protocol success. Recycling
    /// releases the owned buffer into the caller's bounded codec scratch.
    pub fn poll(
        &mut self,
        runtime: &mut Runtime,
        rpc: &mut Rpc,
        (now, timestamp): (Instant, u64),
        notify: impl FnOnce(ToolCallId, &str) -> io::Result<()>,
    ) -> io::Result<Progress> {
        let CallState::Active(job) = &mut self.state else {
            return Err(io::Error::other("process call consumed"));
        };
        let session = job.session();
        let request_id = job.request_id();
        let result = job.poll_recycle(
            runtime,
            (now, timestamp),
            (
                self.process.child.stdout.as_mut().expect("live stdout"),
                self.process.child.stdin.as_mut().expect("live stdin"),
            ),
            rpc,
            notify,
        );
        match result {
            Ok(Progress::Pending) => {}
            Ok(Progress::Ready) => {
                self.state = CallState::Reusable(
                    session,
                    request_id.expect("ready call had a wire id"),
                    now + IDLE_TTL,
                )
            }
            Err(_) => self.state = CallState::Failed(session),
        }
        result
    }

    /// Reclaim an idle owner only after validated, durably committed result
    /// and successful notification. Errors never permit endpoint reuse.
    // Return the owner on a premature reclaim; do not silently drop an
    // approved operation or allocate a boxed error merely for the state test.
    #[allow(clippy::result_large_err)]
    pub fn into_endpoint(self) -> Result<ProcessEndpoint, Self> {
        if let CallState::Reusable(session, last_id, expires) = self.state {
            Ok(ProcessEndpoint {
                process: self.process,
                namespace: self.namespace,
                session,
                last_id,
                expires,
            })
        } else {
            Err(self)
        }
    }

    pub fn stop(&mut self, runtime: &mut Runtime, timestamp: u64) -> io::Result<Option<Delivery>> {
        let session = self.session();
        let result = match std::mem::replace(&mut self.state, CallState::Failed(session)) {
            CallState::Active(job) => job.cancel(runtime, timestamp).map(Some),
            _ => Ok(None),
        };
        self.process.stop()?;
        result
    }

    pub fn reap(&mut self) -> io::Result<Option<ExitStatus>> {
        if matches!(self.state, CallState::Active(_)) {
            return Err(io::Error::other("transport still active"));
        }
        self.state = CallState::Failed(self.session());
        self.process.stop()?;
        self.process.reap()
    }
}

// A scheduler-owned bounded component, not a process registry. One
// configured fixture endpoint per session. Scope is one Runtime instance;
// callers must not reuse it with a different Runtime/configuration.
pub const ENDPOINT_LIMIT: usize = 4;
/// Worst-case retained wire capacity of admitted jobs, excluding codec
/// scratch, temporary reallocations, OS and parser resources.
pub const ACTIVE_WIRE_LIMIT: usize = ENDPOINT_LIMIT * MAX_WIRE_CAPACITY;
#[derive(Default)]
pub struct EndpointSlots {
    active: Vec<ProcessCall>,
    idle: Vec<ProcessEndpoint>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EndpointFailure {
    Exchange,
    Cleanup,
}

impl EndpointSlots {
    pub fn len(&self) -> usize {
        self.active.len() + self.idle.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Derive the next useful maintenance time from the canonical owners.
    /// None means no maintenance; now means the normal bounded pulse is
    /// still needed (active, expired, stopping or stale owner).
    pub fn idle_deadline(&self, runtime: &Runtime, now: Instant) -> Option<Instant> {
        if !self.active.is_empty() {
            return Some(now);
        }
        let mut next = None;
        for owner in &self.idle {
            if owner.process.state != State::Live
                || owner.expires <= now
                || runtime.phase(owner.session).is_err()
            {
                return Some(now);
            }
            next = Some(next.map_or(owner.expires, |t: Instant| t.min(owner.expires)));
        }
        next
    }

    pub fn has_idle(&self, id: SessionId) -> bool {
        self.idle.iter().any(|e| e.session == id)
    }
    /// Derive cache pressure from the current request and the existing owners.
    /// No reservation, queue or approval is created here. An expired idle
    /// owner remains charged until the normal maintenance pulse reaps it.
    pub fn expire_for(&mut self, requester: SessionId, now: Instant) -> bool {
        if self.len() < ENDPOINT_LIMIT
            || self.has_idle(requester)
            || self.active.iter().any(|job| job.session() == requester)
        {
            return false;
        }
        let Some(victim) = self.idle.iter_mut().min_by_key(|job| job.expires) else {
            return false;
        };
        // expires is last completed time + constant TTL: oldest completion
        // is the eviction candidate. Repeated pulses select the same victim
        // until confirmed reap; never extend an existing expiry.
        victim.expires = victim.expires.min(now);
        true
    }
    pub fn reserved_wire(&self) -> usize {
        self.active
            .iter()
            .filter(|job| matches!(job.state, CallState::Active(_)))
            .count()
            * MAX_WIRE_CAPACITY
    }
    pub fn launch(
        &mut self,
        runtime: &mut Runtime,
        (call, timestamp, shown): (ToolCallId, u64, &str),
        codec: (&Catalog, &mut Rpc, &str),
        deadline: Instant,
        command: &mut Command,
    ) -> io::Result<()> {
        let id = call.turn().session();
        if self.len() >= ENDPOINT_LIMIT
            || self.active.iter().any(|job| job.session() == id)
            || self.idle.iter().any(|job| job.session == id)
        {
            return Err(io::Error::other(
                "endpoint capacity or session already owns endpoint",
            ));
        }
        self.active.try_reserve(1).map_err(io::Error::other)?;
        let (owner, result) =
            ProcessCall::launch_owned(runtime, call, timestamp, shown, codec, deadline, command)?;
        self.active.push(owner);
        result
    }
    /// Reuse is explicit, never automatically match an executable supplied
    /// with another call. Configuration must remain the same for this scope.
    pub fn resume(
        &mut self,
        runtime: &mut Runtime,
        call: ToolCallId,
        timestamp: u64,
        shown: &str,
        codec: (&Catalog, &mut Rpc),
        deadline: Instant,
    ) -> io::Result<()> {
        let id = call.turn().session();
        let i = self
            .idle
            .iter()
            .position(|job| job.session == id)
            .ok_or_else(|| io::Error::other("no idle endpoint for session"))?;
        self.active.try_reserve(1).map_err(io::Error::other)?;
        let job = self.idle[i].admit(runtime, call, timestamp, shown, codec, deadline)?;
        self.active.push(self.idle.swap_remove(i).activate(job));
        Ok(())
    }
    /// One sweep: at most one I/O pulse per active call and one maintenance
    /// pulse per previously idle owner. Failures are reported per session
    /// and never skip unrelated work. No drain loop or hidden restart.
    pub fn sweep(
        &mut self,
        runtime: &mut Runtime,
        rpc: &mut Rpc,
        time: (Instant, u64),
        notify: impl FnMut(ToolCallId, &str) -> io::Result<()>,
        failure: impl FnMut(SessionId, EndpointFailure, io::Error),
    ) {
        self.sweep_with(runtime, rpc, time.0, |_| time.1, notify, failure);
    }

    pub fn sweep_with(
        &mut self,
        runtime: &mut Runtime,
        rpc: &mut Rpc,
        now: Instant,
        mut timestamp: impl FnMut(SessionId) -> u64,
        mut notify: impl FnMut(ToolCallId, &str) -> io::Result<()>,
        mut failure: impl FnMut(SessionId, EndpointFailure, io::Error),
    ) {
        let mut i = 0;
        while i < self.idle.len() {
            let id = self.idle[i].session;
            match self.idle[i].maintain(runtime, now) {
                Ok(true) => {
                    drop(self.idle.swap_remove(i));
                }
                Ok(false) => i += 1,
                Err(e) => {
                    failure(id, EndpointFailure::Cleanup, e);
                    i += 1;
                }
            }
        }
        let mut i = 0;
        while i < self.active.len() {
            let id = self.active[i].session();
            if matches!(self.active[i].state, CallState::Active(_)) {
                if let Err(e) = self.active[i].poll(runtime, rpc, (now, timestamp(id)), &mut notify)
                {
                    failure(id, EndpointFailure::Exchange, e);
                }
                // Do not clean up or reclaim until a subsequent sweep.
                i += 1;
            } else if matches!(self.active[i].state, CallState::Reusable(..)) {
                if let Err(e) = self.idle.try_reserve(1) {
                    failure(id, EndpointFailure::Cleanup, io::Error::other(e));
                    // Drop the reuse opportunity, retain ownership for reap.
                    self.active[i].state = CallState::Failed(id);
                    i += 1;
                    continue;
                }
                let job = self.active.swap_remove(i);
                match job.into_endpoint() {
                    Ok(idle) => self.idle.push(idle),
                    Err(_) => unreachable!("reusable state checked"),
                }
            } else {
                match self.active[i].reap() {
                    Ok(Some(_)) => {
                        drop(self.active.swap_remove(i));
                    }
                    Ok(None) => i += 1,
                    Err(e) => {
                        failure(id, EndpointFailure::Cleanup, e);
                        i += 1;
                    }
                }
            }
        }
    }
    /// Local cancellation, independent of external effect. The slot stays
    /// occupied until a later sweep confirms reap. Idle cancellation
    /// closes its endpoint, not the already committed tool result.
    pub fn stop(&mut self, runtime: &mut Runtime, id: SessionId, timestamp: u64) -> io::Result<()> {
        if let Some(job) = self.active.iter_mut().find(|job| job.session() == id) {
            job.stop(runtime, timestamp)?;
            return Ok(());
        }
        if let Some(job) = self.idle.iter_mut().find(|job| job.session == id) {
            // Expire before signaling: if the signal fails, resume is still forbidden.
            job.expires = Instant::now();
            job.process.stop()?;
            return Ok(());
        }
        Err(io::Error::other("no owned endpoint"))
    }
    /// Start shutdown for every owner, retaining failed cleanup slots.
    /// No new I/O after this call; caller continues sweep until empty.
    pub fn stop_all(
        &mut self,
        runtime: &mut Runtime,
        timestamp: u64,
        mut failure: impl FnMut(SessionId, io::Error),
    ) {
        for job in &mut self.active {
            let id = job.session();
            if let Err(e) = job.stop(runtime, timestamp) {
                failure(id, e);
            }
        }
        let now = Instant::now();
        for job in &mut self.idle {
            job.expires = now;
            if let Err(e) = job.process.stop() {
                failure(job.session, e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        catalog::EntryKind,
        journal::Kind,
        runtime::{Phase, ProviderEvent},
    };
    use std::{
        fs,
        io::Read,
        os::fd::AsFd,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    const ACTION: &str = r#"mock.echo: {"text":"hello"}"#;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!(
                "ovvu-process-{}-{}.bin",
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
    fn fixture() -> (
        Temp,
        Runtime,
        crate::runtime::SessionId,
        ToolCallId,
        Catalog,
        Rpc,
    ) {
        let path = Temp::new();
        let mut r = Runtime::default();
        let s = r.create(&path.0).unwrap();
        let t = r.submit(s, 1, "review", |_, _| Ok(())).unwrap();
        let call = r
            .receive(t, 2, ProviderEvent::ToolRequest(ACTION))
            .unwrap()
            .unwrap();
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "mock.echo", "echo", r#"{"type":"object"}"#)
            .unwrap();
        (path, r, s, call, c, Rpc::default())
    }
    fn reap(job: &mut ProcessCall) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(status) = job.reap().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "child not reaped");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn actual_process_roundtrip_commits_before_notification_and_reaps() {
        let (path, mut r, s, call, c, mut rpc) = fixture();
        // Fixed test fixture, never generated by a provider or user input.
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c",r#"IFS= read -r line || exit 1; printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"hello"}]}}'; IFS= read -r hold"#]);
        let mut job = ProcessCall::launch(
            &mut r,
            call,
            3,
            ACTION,
            (&c, &mut rpc, "mock"),
            Instant::now() + Duration::from_secs(3),
            &mut cmd,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut notified = 0;
        loop {
            let p = job
                .poll(&mut r, &mut rpc, (Instant::now(), 4), |id, result| {
                    assert_eq!(id, call);
                    assert!(
                        fs::read(&path.0)?
                            .windows(result.len())
                            .any(|x| x == result.as_bytes())
                    );
                    notified += 1;
                    Ok(())
                })
                .unwrap();
            if p == Progress::Ready {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let status = reap(&mut job);
        assert_eq!(job.reap().unwrap(), Some(status));
        assert_eq!(r.phase(s).unwrap(), Phase::Running);
        assert_eq!(notified, 1);
        assert!(
            job.poll(&mut r, &mut rpc, (Instant::now(), 5), |_, _| panic!(
                "repeated notification"
            ))
            .is_err()
        );
        let mut trace = Vec::new();
        r.visit(s, |e| {
            trace.push(e.kind);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            trace,
            [
                Kind::TurnStarted,
                Kind::ToolRequested,
                Kind::ToolApproved,
                Kind::ToolResult
            ]
        );
        println!(
            "Process={} ProcessCall={}",
            std::mem::size_of::<Process>(),
            std::mem::size_of::<ProcessCall>()
        );
    }

    #[test]
    fn launch_failure_does_not_retry_or_claim_terminal() {
        let (path, mut r, s, call, c, mut rpc) = fixture();
        let mut cmd = Command::new("/nonexistent-ovvu-fixture");
        assert!(
            ProcessCall::launch(
                &mut r,
                call,
                3,
                ACTION,
                (&c, &mut rpc, "mock"),
                Instant::now() + Duration::from_secs(1),
                &mut cmd
            )
            .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        r.close(s).unwrap();
        let s = r.open(&path.0).unwrap();
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
    }

    #[test]
    fn wrong_approval_does_not_launch() {
        let (_path, mut r, s, call, c, mut rpc) = fixture();
        let mut cmd = Command::new("/bin/cat");
        assert!(
            ProcessCall::launch(
                &mut r,
                call,
                3,
                r#"mock.echo: {"text":"other"}"#,
                (&c, &mut rpc, "mock"),
                Instant::now() + Duration::from_secs(1),
                &mut cmd
            )
            .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::AwaitingApproval);
    }

    #[test]
    fn timeout_or_stop_kills_group_even_after_leader_exits() {
        for timeout in [false, true] {
            let (_path, mut r, s, call, c, mut rpc) = fixture();
            // The descendant holds stdout open after the leader exits.
            // A leader-only kill cannot produce EOF on the retained reader.
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", r#"/bin/sleep 30 & printf 'ready\n'; exit 0"#]);
            let now = Instant::now();
            let deadline = now + Duration::from_secs(3);
            let mut job = ProcessCall::launch(
                &mut r,
                call,
                3,
                ACTION,
                (&c, &mut rpc, "mock"),
                deadline,
                &mut cmd,
            )
            .unwrap();
            let fd = job
                .process
                .child
                .stdout
                .as_ref()
                .unwrap()
                .as_fd()
                .try_clone_to_owned()
                .unwrap();
            let mut reader = fs::File::from(fd);
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\n") {
                let mut buf = [0; 32];
                match reader.read(&mut buf) {
                    Ok(n) if n > 0 => bytes.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    other => panic!("fixture did not hold pipe: {other:?}"),
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(bytes, b"ready\n");
            // Do not write to the exited leader; still terminate its group.
            if timeout {
                assert_eq!(
                    job.poll(&mut r, &mut rpc, (deadline, 4), |_, _| panic!(
                        "unexpected notify"
                    ))
                    .unwrap_err()
                    .kind(),
                    io::ErrorKind::TimedOut
                );
            } else {
                assert_eq!(job.stop(&mut r, 4).unwrap(), Some(Delivery::NotSent));
            }
            assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
            reap(&mut job);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match reader.read(&mut [0; 1]) {
                    Ok(0) => break,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    other => panic!("unexpected descendant output: {other:?}"),
                }
                assert!(Instant::now() < deadline, "descendant kept stdout open");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    const LOOP: &str = r#"while IFS= read -r line; do
id=${line#*'"id":'}
id=${id%%,*}
printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"hello"}]}}\n' "$id"
done"#;
    fn complete(job: &mut ProcessCall, r: &mut Runtime, rpc: &mut Rpc, stamp: u64) {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut count = 0;
        loop {
            let p = job
                .poll(r, rpc, (Instant::now(), stamp), |_, result| {
                    assert_eq!(result, r#"{"content":[{"type":"text","text":"hello"}]}"#);
                    count += 1;
                    Ok(())
                })
                .unwrap();
            if p == Progress::Ready {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_micros(100));
        }
        assert_eq!(count, 1);
    }
    #[test]
    fn endpoint_reuse_keeps_process_and_monotonic_ids_with_new_codec() {
        let (_path, mut r, s, call, c, mut rpc) = fixture();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", LOOP]);
        let mut job = ProcessCall::launch(
            &mut r,
            call,
            3,
            ACTION,
            (&c, &mut rpc, "mock"),
            Instant::now() + Duration::from_secs(3),
            &mut cmd,
        )
        .unwrap();
        let pid = job.process.child.id();
        // An early reclaim returns the active owner instead of dropping it.
        job = job
            .into_endpoint()
            .err()
            .expect("active job cannot reclaim");
        complete(&mut job, &mut r, &mut rpc, 4);
        let endpoint = job.into_endpoint().ok().unwrap();
        assert_eq!(endpoint.last_id, 1);
        assert_eq!(endpoint.session, s);
        let call2 = r
            .receive(call.turn(), 5, ProviderEvent::ToolRequest(ACTION))
            .unwrap()
            .unwrap();
        // Deliberately replace the shared codec: the endpoint floor prevents
        // response IDs from restarting on the same physical stream.
        let mut rpc = Rpc::default();
        let mut job = endpoint
            .start(
                &mut r,
                call2,
                6,
                ACTION,
                (&c, &mut rpc),
                Instant::now() + Duration::from_secs(3),
            )
            .unwrap();
        assert_eq!(job.process.child.id(), pid);
        complete(&mut job, &mut r, &mut rpc, 7);
        let mut endpoint = job.into_endpoint().ok().unwrap();
        assert_eq!(endpoint.last_id, 2);
        let deadline = Instant::now() + Duration::from_secs(3);
        while endpoint.reap().unwrap().is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut results = 0;
        r.visit(s, |e| {
            results += usize::from(e.kind == Kind::ToolResult);
            Ok(())
        })
        .unwrap();
        assert_eq!(results, 2);
        println!(
            "Process={} ProcessEndpoint={} ProcessCall={}",
            std::mem::size_of::<Process>(),
            std::mem::size_of::<ProcessEndpoint>(),
            std::mem::size_of::<ProcessCall>()
        );
    }

    #[test]
    fn idle_endpoint_rejects_another_session_before_approval() {
        let (_path, mut r, _s, call, c, mut rpc) = fixture();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", LOOP]);
        let mut job = ProcessCall::launch(
            &mut r,
            call,
            3,
            ACTION,
            (&c, &mut rpc, "mock"),
            Instant::now() + Duration::from_secs(3),
            &mut cmd,
        )
        .unwrap();
        complete(&mut job, &mut r, &mut rpc, 4);
        let endpoint = job.into_endpoint().ok().unwrap();
        let other = Temp::new();
        let sid = r.create(&other.0).unwrap();
        let t = r.submit(sid, 1, "other", |_, _| Ok(())).unwrap();
        let c2 = r
            .receive(t, 2, ProviderEvent::ToolRequest(ACTION))
            .unwrap()
            .unwrap();
        assert!(
            endpoint
                .start(
                    &mut r,
                    c2,
                    3,
                    ACTION,
                    (&c, &mut rpc),
                    Instant::now() + Duration::from_secs(3)
                )
                .is_err()
        );
        assert_eq!(r.phase(sid).unwrap(), Phase::AwaitingApproval);
    }

    #[test]
    fn failed_protocol_never_returns_reusable_endpoint() {
        let (_path, mut r, s, call, c, mut rpc) = fixture();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c",r#"IFS= read -r line; printf '%s\n' '{"jsonrpc":"2.0","id":99,"result":{"content":[]}}'; IFS= read -r hold"#]);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut job = ProcessCall::launch(
            &mut r,
            call,
            3,
            ACTION,
            (&c, &mut rpc, "mock"),
            deadline,
            &mut cmd,
        )
        .unwrap();
        loop {
            match job.poll(&mut r, &mut rpc, (Instant::now(), 4), |_, _| {
                panic!("wrong id notify")
            }) {
                Ok(Progress::Pending) => {}
                Ok(Progress::Ready) => panic!("wrong id accepted"),
                Err(_) => break,
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        let mut job = job
            .into_endpoint()
            .err()
            .expect("failed job cannot reclaim");
        reap(&mut job);
    }
    #[test]
    fn idle_expiry_and_closed_session_drive_cleanup_without_sleeping_ttl() {
        for closed in [false, true] {
            let (_path, mut r, s, call, c, mut rpc) = fixture();
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", LOOP]);
            let mut job = ProcessCall::launch(
                &mut r,
                call,
                3,
                ACTION,
                (&c, &mut rpc, "mock"),
                Instant::now() + Duration::from_secs(3),
                &mut cmd,
            )
            .unwrap();
            complete(&mut job, &mut r, &mut rpc, 4);
            let mut endpoint = job.into_endpoint().ok().unwrap();
            let expires = endpoint.expires;
            assert!(
                !endpoint
                    .maintain(&r, expires - Duration::from_nanos(1))
                    .unwrap()
            );
            assert_eq!(endpoint.process.state, State::Live);
            if closed {
                r.receive(
                    call.turn(),
                    5,
                    ProviderEvent::Terminal(crate::runtime::Outcome::Completed),
                )
                .unwrap();
                r.close(s).unwrap();
            }
            let now = if closed {
                expires - Duration::from_nanos(1)
            } else {
                expires
            };
            let deadline = Instant::now() + Duration::from_secs(3);
            while !endpoint.maintain(&r, now).unwrap() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(endpoint.process.state, State::Reaped);
            assert!(endpoint.maintain(&r, now).unwrap());
            println!(
                "ProcessEndpoint={} ProcessCall={}",
                std::mem::size_of::<ProcessEndpoint>(),
                std::mem::size_of::<ProcessCall>()
            );
        }
    }

    #[test]
    fn idle_deadline_rejects_stale_and_stopping_owners() {
        let (_path, mut r, s, call, c, mut rpc) = fixture();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", LOOP]);
        let mut job = ProcessCall::launch(
            &mut r,
            call,
            3,
            ACTION,
            (&c, &mut rpc, "mock"),
            Instant::now() + Duration::from_secs(3),
            &mut cmd,
        )
        .unwrap();
        complete(&mut job, &mut r, &mut rpc, 4);
        r.receive(
            call.turn(),
            5,
            ProviderEvent::Terminal(crate::runtime::Outcome::Completed),
        )
        .unwrap();
        let mut slots = EndpointSlots::default();
        slots.idle.push(job.into_endpoint().ok().unwrap());
        let now = Instant::now();
        assert_eq!(slots.idle_deadline(&r, now), Some(slots.idle[0].expires));
        r.close(s).unwrap();
        assert_eq!(slots.idle_deadline(&r, now), Some(now));
        // A stopping owner is not a cache hit even if its expiry is future.
        slots.idle[0].process.stop().unwrap();
        assert_eq!(slots.idle_deadline(&r, now), Some(now));
        assert_eq!(slots.len(), 1);
        let limit = Instant::now() + Duration::from_secs(3);
        while !slots.is_empty() {
            slots.sweep(
                &mut r,
                &mut rpc,
                (Instant::now(), 6),
                |_, _| panic!("idle cannot dispatch"),
                |id, k, e| panic!("{id:?} {k:?}: {e}"),
            );
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(slots.idle_deadline(&r, Instant::now()), None);
    }

    #[test]
    fn expired_idle_endpoint_cannot_admit_next_call() {
        let (_path, mut r, s, call, c, mut rpc) = fixture();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", LOOP]);
        let mut job = ProcessCall::launch(
            &mut r,
            call,
            3,
            ACTION,
            (&c, &mut rpc, "mock"),
            Instant::now() + Duration::from_secs(3),
            &mut cmd,
        )
        .unwrap();
        complete(&mut job, &mut r, &mut rpc, 4);
        let mut endpoint = job.into_endpoint().ok().unwrap();
        endpoint.expires = Instant::now();
        let next = r
            .receive(call.turn(), 5, ProviderEvent::ToolRequest(ACTION))
            .unwrap()
            .unwrap();
        assert!(
            endpoint
                .start(
                    &mut r,
                    next,
                    6,
                    ACTION,
                    (&c, &mut rpc),
                    Instant::now() + Duration::from_secs(3)
                )
                .is_err()
        );
        assert_eq!(r.phase(s).unwrap(), Phase::AwaitingApproval);
    }
    #[test]
    fn bounded_slots_admit_four_and_keep_capacity_until_reap() {
        let mut r = Runtime::default();
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "mock.echo", "echo", r#"{"type":"object"}"#)
            .unwrap();
        let mut rpc = Rpc::default();
        let mut slots = EndpointSlots::default();
        let paths = (0..=ENDPOINT_LIMIT)
            .map(|_| Temp::new())
            .collect::<Vec<_>>();
        let mut calls = Vec::new();
        for path in &paths {
            let s = r.create(&path.0).unwrap();
            let turn = r.submit(s, 1, "review", |_, _| Ok(())).unwrap();
            calls.push(
                r.receive(turn, 2, ProviderEvent::ToolRequest(ACTION))
                    .unwrap()
                    .unwrap(),
            );
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        for &call in &calls[..ENDPOINT_LIMIT] {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", LOOP]);
            slots
                .launch(
                    &mut r,
                    (call, 3, ACTION),
                    (&c, &mut rpc, "mock"),
                    deadline,
                    &mut cmd,
                )
                .unwrap();
        }
        assert_eq!(slots.len(), ENDPOINT_LIMIT);
        assert_eq!(slots.reserved_wire(), ACTIVE_WIRE_LIMIT);
        let now = Instant::now();
        assert_eq!(slots.idle_deadline(&r, now), Some(now));
        let last = calls[ENDPOINT_LIMIT];
        let before = fs::read(&paths[ENDPOINT_LIMIT].0).unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", LOOP]);
        assert!(
            slots
                .launch(
                    &mut r,
                    (last, 3, ACTION),
                    (&c, &mut rpc, "mock"),
                    deadline,
                    &mut cmd
                )
                .is_err()
        );
        assert_eq!(
            r.phase(last.turn().session()).unwrap(),
            Phase::AwaitingApproval
        );
        assert_eq!(fs::read(&paths[ENDPOINT_LIMIT].0).unwrap(), before);
        // No send yet. Release wire immediately, but retain process slot.
        let stopped = calls[0].turn().session();
        slots.stop(&mut r, stopped, 4).unwrap();
        assert_eq!(r.phase(stopped).unwrap(), Phase::Unresolved);
        assert_eq!(slots.len(), ENDPOINT_LIMIT);
        assert_eq!(slots.reserved_wire(), ACTIVE_WIRE_LIMIT - MAX_WIRE_CAPACITY);
        assert!(
            slots
                .launch(
                    &mut r,
                    (last, 3, ACTION),
                    (&c, &mut rpc, "mock"),
                    deadline,
                    &mut cmd
                )
                .is_err()
        );
        assert_eq!(fs::read(&paths[ENDPOINT_LIMIT].0).unwrap(), before);
        let mut notifications = Vec::new();
        while slots.len() == ENDPOINT_LIMIT || slots.idle.len() != ENDPOINT_LIMIT - 1 {
            slots.sweep(
                &mut r,
                &mut rpc,
                (Instant::now(), 5),
                |call, result| {
                    assert_eq!(result, r#"{"content":[{"type":"text","text":"hello"}]}"#);
                    notifications.push(call);
                    Ok(())
                },
                |id, kind, e| panic!("{id:?} {kind:?}: {e}"),
            );
            assert!(slots.reserved_wire() <= ACTIVE_WIRE_LIMIT);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(notifications.len(), ENDPOINT_LIMIT - 1);
        assert!(!notifications.contains(&calls[0]));
        assert_eq!(slots.reserved_wire(), 0);
        // Idle endpoints also occupy capacity; an explicitly resumed call
        // does not launch a new process or acquire a second endpoint.
        slots
            .launch(
                &mut r,
                (last, 6, ACTION),
                (&c, &mut rpc, "mock"),
                deadline,
                &mut cmd,
            )
            .unwrap();
        let turn = calls[1].turn();
        let next = r
            .receive(turn, 6, ProviderEvent::ToolRequest(ACTION))
            .unwrap()
            .unwrap();
        let index = slots
            .idle
            .iter()
            .position(|e| e.session == turn.session())
            .unwrap();
        let pid = slots.idle[index].process.child.id();
        assert!(
            slots
                .resume(
                    &mut r,
                    next,
                    7,
                    r#"mock.echo: {"text":"wrong"}"#,
                    (&c, &mut rpc),
                    deadline
                )
                .is_err()
        );
        assert_eq!(slots.len(), ENDPOINT_LIMIT);
        assert_eq!(r.phase(turn.session()).unwrap(), Phase::AwaitingApproval);
        assert_eq!(slots.idle[index].process.child.id(), pid);
        slots
            .resume(&mut r, next, 7, ACTION, (&c, &mut rpc), deadline)
            .unwrap();
        assert_eq!(
            slots
                .active
                .iter()
                .find(|job| job.session() == turn.session())
                .unwrap()
                .process
                .child
                .id(),
            pid
        );
        assert_eq!(slots.len(), ENDPOINT_LIMIT);
        assert_eq!(slots.reserved_wire(), 2 * MAX_WIRE_CAPACITY);
        while slots.idle.len() != ENDPOINT_LIMIT {
            slots.sweep(
                &mut r,
                &mut rpc,
                (Instant::now(), 8),
                |call, _| {
                    notifications.push(call);
                    Ok(())
                },
                |id, kind, e| panic!("{id:?} {kind:?}: {e}"),
            );
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(notifications.len(), ENDPOINT_LIMIT + 1);
        assert_eq!(slots.reserved_wire(), 0);
        // Pressure is derived from existing owners, never from a reservation.
        // Own reuse must not evict anyone; a new scope can expire only the
        // oldest idle owner. No result or permission changes during eviction.
        let now = Instant::now();
        assert_eq!(
            slots.idle_deadline(&r, now),
            slots.idle.iter().map(|e| e.expires).min()
        );
        assert!(!slots.expire_for(turn.session(), now));
        let extra = Temp::new();
        let other = r.create(&extra.0).unwrap();
        let other_turn = r.submit(other, 1, "review", |_, _| Ok(())).unwrap();
        let request = r
            .receive(other_turn, 2, ProviderEvent::ToolRequest(ACTION))
            .unwrap()
            .unwrap();
        let before = fs::read(&extra.0).unwrap();
        let victim = slots.idle.iter().min_by_key(|e| e.expires).unwrap().session;
        assert!(slots.expire_for(other, now));
        assert!(slots.expire_for(other, now));
        assert_eq!(slots.idle_deadline(&r, now), Some(now));
        assert_eq!(slots.len(), ENDPOINT_LIMIT);
        assert_eq!(slots.idle.iter().filter(|e| e.expires <= now).count(), 1);
        assert_eq!(
            slots
                .idle
                .iter()
                .find(|e| e.expires <= now)
                .unwrap()
                .session,
            victim
        );
        assert!(
            slots
                .launch(
                    &mut r,
                    (request, 3, ACTION),
                    (&c, &mut rpc, "mock"),
                    deadline,
                    &mut cmd
                )
                .is_err()
        );
        assert_eq!(fs::read(&extra.0).unwrap(), before);
        while slots.len() == ENDPOINT_LIMIT {
            slots.sweep(
                &mut r,
                &mut rpc,
                (Instant::now(), 9),
                |_, _| panic!("idle cannot dispatch"),
                |id, kind, e| panic!("{id:?} {kind:?}: {e}"),
            );
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(slots.len(), ENDPOINT_LIMIT - 1);
        assert!(!slots.has_idle(victim));
        assert_eq!(r.phase(other).unwrap(), Phase::AwaitingApproval);
        assert_eq!(fs::read(&extra.0).unwrap(), before);
        slots
            .launch(
                &mut r,
                (request, 3, ACTION),
                (&c, &mut rpc, "mock"),
                deadline,
                &mut cmd,
            )
            .unwrap();
        while slots.idle.len() != ENDPOINT_LIMIT {
            slots.sweep(
                &mut r,
                &mut rpc,
                (Instant::now(), 4),
                |id, _| {
                    assert_eq!(id, request);
                    Ok(())
                },
                |id, kind, e| panic!("{id:?} {kind:?}: {e}"),
            );
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        // Advance the supplied monotonic clock, not the physical test time.
        let expired = slots.idle.iter().map(|e| e.expires).max().unwrap();
        assert_eq!(slots.idle_deadline(&r, expired), Some(expired));
        while !slots.is_empty() {
            slots.sweep(
                &mut r,
                &mut rpc,
                (expired, 9),
                |_, _| panic!("idle cannot dispatch"),
                |id, kind, e| panic!("{id:?} {kind:?}: {e}"),
            );
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(slots.idle_deadline(&r, Instant::now()), None);
        println!(
            "EndpointSlots={} ProcessCall={} ProcessEndpoint={} wire_limit={}",
            std::mem::size_of::<EndpointSlots>(),
            std::mem::size_of::<ProcessCall>(),
            std::mem::size_of::<ProcessEndpoint>(),
            ACTIVE_WIRE_LIMIT
        );
    }

    #[test]
    fn endpoint_failure_is_local_and_shutdown_never_dispatches_again() {
        let (_path, mut r, s, call, c, mut rpc) = fixture();
        let path2 = Temp::new();
        let good = r.create(&path2.0).unwrap();
        let t = r.submit(good, 1, "good", |_, _| Ok(())).unwrap();
        let other = r
            .receive(t, 2, ProviderEvent::ToolRequest(ACTION))
            .unwrap()
            .unwrap();
        let mut slots = EndpointSlots::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut bad = Command::new("/bin/sh");
        bad.args(["-c",r#"IFS= read -r line; printf '%s\n' '{"jsonrpc":"2.0","id":999,"result":{"content":[]}}'; IFS= read -r hold"#]);
        let mut ok = Command::new("/bin/sh");
        ok.args(["-c", LOOP]);
        slots
            .launch(
                &mut r,
                (call, 3, ACTION),
                (&c, &mut rpc, "mock"),
                deadline,
                &mut bad,
            )
            .unwrap();
        slots
            .launch(
                &mut r,
                (other, 3, ACTION),
                (&c, &mut rpc, "mock"),
                deadline,
                &mut ok,
            )
            .unwrap();
        let mut errors = 0;
        let mut results = 0;
        while errors == 0 || slots.idle.len() != 1 || slots.len() != 1 {
            slots.sweep(
                &mut r,
                &mut rpc,
                (Instant::now(), 4),
                |id, _| {
                    assert_eq!(id, other);
                    results += 1;
                    Ok(())
                },
                |id, kind, _| {
                    assert_eq!(id, s);
                    assert_eq!(kind, EndpointFailure::Exchange);
                    errors += 1;
                },
            );
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!((errors, results), (1, 1));
        assert_eq!(r.phase(s).unwrap(), Phase::Unresolved);
        assert_eq!(r.phase(good).unwrap(), Phase::Running);
        let next = r
            .receive(t, 5, ProviderEvent::ToolRequest(ACTION))
            .unwrap()
            .unwrap();
        slots
            .resume(&mut r, next, 6, ACTION, (&c, &mut rpc), deadline)
            .unwrap();
        slots.stop_all(&mut r, 7, |id, e| panic!("{id:?}: {e}"));
        assert_eq!(slots.len(), 1);
        assert_eq!(slots.reserved_wire(), 0);
        assert_eq!(r.phase(good).unwrap(), Phase::Unresolved);
        while !slots.is_empty() {
            slots.sweep(
                &mut r,
                &mut rpc,
                (Instant::now(), 8),
                |_, _| panic!("shutdown dispatch"),
                |id, kind, e| panic!("{id:?} {kind:?}: {e}"),
            );
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut n = 0;
        r.visit(good, |e| {
            n += usize::from(e.kind == Kind::ToolResult);
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 1);
    }
}

#[cfg(test)]
#[path = "process_probe.rs"]
pub(crate) mod probe;
