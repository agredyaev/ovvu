//! Operation-local owners for independently executing children. Only
//! the foreground Runtime commits events. No detached worker or new profile.
use super::*;
use ovvu::{
    agent_tools::LocalTools,
    chatgpt_memory::{Round, ToolCall},
    chatgpt_plan::live::{ChildAgent, ChildRequest},
    runtime::{ToolCallId, Usage},
};
enum Completion {
    Text(Option<Usage>),
    Agent(ChildAgent, Round),
}
struct Pending {
    agent: ChildAgent,
    call: ToolCall,
    id: ToolCallId,
}
use std::thread::JoinHandle;

pub(super) const MAX_CHILDREN: usize = 32;
// Bound simultaneous transport workers, not the number of logical agents.
const MAX_WORKERS: usize = 4;
#[cfg(test)]
type ProbeJob =
    Box<dyn FnOnce(&mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Option<Usage>> + Send>;
enum Queued {
    Text(ChildRequest),
    Agent(ChildAgent),
    #[cfg(test)]
    Probe(ProbeJob),
}
struct Run {
    name: String,
    turn: TurnId,
    rx: Option<mpsc::Receiver<Delta>>,
    worker: Option<JoinHandle<io::Result<Completion>>>,
    interrupt: Option<Box<dyn FnOnce()>>,
    pending: Option<Pending>,
    queued: Option<Box<Queued>>,
    local: Option<Box<LocalTools>>,
    started: std::time::Instant,
}
impl Run {
    fn new(name: String, turn: TurnId) -> Self {
        Self {
            name,
            turn,
            rx: None,
            worker: None,
            interrupt: None,
            pending: None,
            queued: None,
            local: None,
            started: std::time::Instant::now(),
        }
    }
    #[cfg(test)]
    fn launch(
        name: String,
        turn: TurnId,
        generate: impl FnOnce(&mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Option<Usage>>
        + Send
        + 'static,
        interrupt: impl FnOnce() + 'static,
    ) -> io::Result<Self> {
        let mut run = Self::new(name, turn);
        run.start(move |emit| generate(emit).map(Completion::Text), interrupt)?;
        Ok(run)
    }
    fn enqueue(name: String, turn: TurnId, request: Queued, local: Option<LocalTools>) -> Self {
        let mut run = Self::new(name, turn);
        run.queued = Some(Box::new(request));
        run.local = local.map(Box::new);
        run
    }
    fn dispatch(&mut self) -> io::Result<()> {
        let Some(request) = self.queued.take() else {
            return Ok(());
        };
        match *request {
            Queued::Text(mut request) => {
                let interrupt = request.activate();
                self.start(
                    move |emit| request.generate(emit).map(Completion::Text),
                    move || interrupt.stop(),
                )
            }
            Queued::Agent(mut agent) => {
                let interrupt = agent.activate();
                self.start(
                    move |emit| {
                        agent
                            .round(emit)
                            .map(|(agent, round)| Completion::Agent(agent, round))
                    },
                    move || interrupt.stop(),
                )
            }
            #[cfg(test)]
            Queued::Probe(generate) => {
                self.start(move |emit| generate(emit).map(Completion::Text), || {})
            }
        }
    }
    fn start(
        &mut self,
        generate: impl FnOnce(&mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<Completion>
        + Send
        + 'static,
        interrupt: impl FnOnce() + 'static,
    ) -> io::Result<()> {
        if self.active() {
            return Err(io::Error::other("child round already active"));
        }
        let (tx, rx) = mpsc::sync_channel::<Delta>(1);
        let worker = std::thread::Builder::new()
            .name("ovvu-child".into())
            .spawn(move || {
                generate(&mut |text| {
                    if text.is_empty() {
                        return Ok(());
                    }
                    tx.send(Delta::new(text))
                        .map_err(|_| io::Error::other("child handoff closed"))
                })
            })?;
        self.rx = Some(rx);
        self.worker = Some(worker);
        self.interrupt = Some(Box::new(interrupt));
        Ok(())
    }
    fn session(&self) -> SessionId {
        self.turn.session()
    }
    fn active(&self) -> bool {
        self.worker.is_some() || self.pending.is_some() || self.queued.is_some()
    }
    fn stop_transport(&mut self) {
        self.rx.take();
        self.pending.take();
        self.queued.take();
        if let Some(interrupt) = self.interrupt.take() {
            interrupt();
        }
    }
    fn join(&mut self) -> Option<Completion> {
        let worker = self.worker.take()?;
        self.rx.take();
        self.interrupt.take();
        worker.join().ok().and_then(Result::ok)
    }
    fn cancel(&mut self, r: &mut Runtime) -> io::Result<()> {
        if self.active() {
            let result = r.cancel(self.turn, stamp()?, |_| {
                self.stop_transport();
                Ok(())
            });
            // Even a poisoned journal must not leave the worker running.
            self.stop_transport();
            self.join();
            let lost = r.receive(self.turn, 0, ProviderEvent::Lost);
            result?;
            lost?;
        }
        Ok(())
    }
    fn pulse(&mut self, r: &mut Runtime) -> io::Result<bool> {
        if self.worker.is_none() {
            return Ok(false);
        }
        let mut batch: [Delta; BATCH_SIZE] = std::array::from_fn(|_| Delta::EMPTY);
        let mut n = 0;
        let mut terminal = false;
        if let Some(rx) = &self.rx {
            for slot in &mut batch {
                match rx.try_recv() {
                    Ok(delta) => {
                        *slot = delta;
                        n += 1;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        terminal = true;
                        break;
                    }
                }
            }
        }
        if n > 0 {
            let at = stamp()?;
            let records: [(u64, &str); BATCH_SIZE] =
                std::array::from_fn(|i| (at, batch[i].as_str()));
            r.receive_deltas(self.turn, &records[..n])?;
        }
        if terminal {
            match self.join() {
                Some(Completion::Text(usage)) => self.complete(r, usage)?,
                Some(Completion::Agent(agent, Round::Answer)) => self.complete(r, agent.usage())?,
                Some(Completion::Agent(mut agent, Round::Call(call))) => {
                    // Only the foreground owner admits a tool request. A
                    // worker cannot dispatch effects or mutate the journal.
                    agent.park();
                    match agent.exchange().admit_call(r, self.turn, stamp()?, &call) {
                        Ok(id) => self.pending = Some(Pending { agent, call, id }),
                        Err(_) => r.receive(self.turn, 0, ProviderEvent::Lost).map(|_| ())?,
                    }
                }
                None => {
                    r.receive(self.turn, 0, ProviderEvent::Lost)?;
                }
            }
        }
        Ok(n > 0 || terminal)
    }
    fn complete(&self, r: &mut Runtime, usage: Option<Usage>) -> io::Result<()> {
        r.complete_with_stats(
            self.turn,
            stamp()?,
            journal::TurnStats {
                elapsed_ms: self.started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                tokens: usage.map(|u| (u.input_tokens, u.output_tokens)),
            },
        )
    }

    fn resolve(&mut self, r: &mut Runtime, allowed: bool) -> io::Result<()> {
        let Some(Pending {
            mut agent,
            call,
            id,
        }) = self.pending.take()
        else {
            return Ok(());
        };
        let result = agent
            .exchange()
            .resolve_local(r, id, stamp()?, &call, allowed, |action| {
                self.local
                    .as_mut()
                    .expect("child local tools")
                    .execute(action)
            });
        if result.is_err() {
            // No retry after an uncertain local dispatch. An individual
            // child failure does not stop a sibling or release partial text.
            if matches!(
                r.phase(self.session())?,
                Phase::Running | Phase::AwaitingApproval | Phase::ToolRunning
            ) {
                r.receive(self.turn, 0, ProviderEvent::Lost)?;
            }
            return Ok(());
        }
        self.queued = Some(Box::new(Queued::Agent(agent)));
        Ok(())
    }
}
impl Drop for Run {
    fn drop(&mut self) {
        if self.active() {
            self.stop_transport();
            self.join();
        }
    }
}
#[derive(Default)]
pub(super) struct Runs {
    items: Vec<Run>,
    pub(super) grant: bool,
}
impl Runs {
    pub(super) fn any_active(&self) -> bool {
        self.items.iter().any(Run::active)
    }
    fn position(&self, name: &str) -> Option<usize> {
        self.items.iter().position(|x| x.name == name)
    }
    pub(super) fn pulse(&mut self, r: &mut Runtime) -> io::Result<bool> {
        let mut dirty = false;
        for child in &mut self.items {
            dirty |= child.pulse(r)?;
        }
        let mut workers = self.items.iter().filter(|c| c.worker.is_some()).count();
        for child in &mut self.items {
            if workers >= MAX_WORKERS {
                break;
            }
            if child.queued.is_some() {
                if child.dispatch().is_err() {
                    r.receive(child.turn, 0, ProviderEvent::Lost)?;
                } else {
                    workers += 1;
                }
                dirty = true;
            }
        }
        Ok(dirty)
    }
    fn name(action: &str) -> io::Result<&str> {
        #[derive(serde::Deserialize)]
        struct Name<'a> {
            journal: &'a str,
        }
        let (_, body) = action
            .split_once(": ")
            .ok_or_else(|| io::Error::other("invalid child action"))?;
        let n: Name<'_> =
            serde_json::from_str(body).map_err(|_| io::Error::other("invalid child name"))?;
        if !ovvu::runtime::valid_child_name(n.journal) {
            return Err(io::Error::other("invalid child name"));
        }
        Ok(n.journal)
    }
    fn path(root: &Path, name: &str) -> std::path::PathBuf {
        root.join(format!("session-{name}.bin"))
    }
    pub(super) fn can_spawn(&self, root: &Path, action: &str) -> io::Result<bool> {
        let name = Self::name(action)?;
        let absent = matches!(std::fs::symlink_metadata(Self::path(root,name)),Err(e) if e.kind()==io::ErrorKind::NotFound);
        Ok(self.items.len() < MAX_CHILDREN && self.position(name).is_none() && absent)
    }
    pub(super) fn spawn(
        &mut self,
        r: &mut Runtime,
        call: ovvu::runtime::ToolCallId,
        action: &str,
        root: &Path,
        (connection, effort, local): (
            &mut ovvu::chatgpt_plan::live::Connection,
            ovvu::runtime::Effort,
            &LocalTools,
        ),
    ) -> io::Result<String> {
        if !self.can_spawn(root, action)? {
            return Err(io::Error::other("child capacity or identity unavailable"));
        }
        let name = Self::name(action)?.to_owned();
        self.items.try_reserve(1).map_err(io::Error::other)?;
        let read_only = ovvu::runtime::spawn_request(action)?.read_only;
        let (_, _, receipt) = r.spawn_child_with_role(
            call,
            stamp()?,
            action,
            root,
            |skill| local.role_skill(skill),
            |turn, brief, skill, tools| {
                let run = if tools {
                    let agent = connection.prepare_child_agent(brief, skill, effort, read_only)?;
                    Run::enqueue(name, turn, Queued::Agent(agent), Some(local.fork()))
                } else {
                    let request = connection.prepare_child_with_skill(brief, skill, effort)?;
                    Run::enqueue(name, turn, Queued::Text(request), None)
                };
                self.items.push(run);
                Ok(())
            },
        )?;
        Ok(receipt)
    }
    pub(super) fn cleanup(&mut self, r: &mut Runtime) -> io::Result<()> {
        let mut result = Ok(());
        for child in &mut self.items {
            if let Err(e) = child.cancel(r) {
                result = Err(e);
            }
            if let Err(e) = r.close(child.session()) {
                result = Err(e);
            }
        }
        self.items.clear();
        result
    }
    // One foreground approval surface for parent and children. Pending
    // operations retain only their continuation and exact tool action.
    pub(super) fn service_pending(
        &mut self,
        r: &mut Runtime,
        displayed: SessionId,
        view: &mut View,
        out: &mut impl Write,
        profile: &Path,
    ) -> io::Result<bool> {
        let mut redraw = false;
        for child in &mut self.items {
            let Some(pending) = &child.pending else {
                continue;
            };
            let scope = child
                .local
                .as_ref()
                .expect("child local tools")
                .target(pending.call.action())?;
            let target = format!("Child {} / {}", child.name, scope);
            let mut scratch = String::new();
            let decision = if self.grant && workflow_grantable(pending.call.action()) {
                Pick::Select(1)
            } else {
                memory_permission(
                    view,
                    out,
                    &mut scratch,
                    pending.call.action(),
                    &target,
                    (profile, None),
                )?
            };
            if matches!(decision, Pick::Quit) {
                return Ok(true);
            }
            child.resolve(r, matches!(decision, Pick::Select(1)))?;
            redraw = true;
        }
        if redraw {
            view.replay(r, displayed)?;
            view.screen.invalidate();
            view.draw(r.phase(displayed)?, None, out)?;
        }
        Ok(false)
    }
    // A snapshot inspector reuses the active view and keeps every child
    // progressing. No extra screen, no second Runtime.
    fn inspect(
        &mut self,
        r: &mut Runtime,
        parent: SessionId,
        view: &mut View,
        out: &mut impl Write,
        (root, profile): (&Path, &Path),
    ) -> io::Result<bool> {
        if self.items.is_empty() {
            return Ok(false);
        }
        let labels = self
            .items
            .iter()
            .map(|c| {
                format!(
                    "{}  {}",
                    c.name,
                    if c.queued.is_some() {
                        "Queued".to_owned()
                    } else {
                        format!("{:?}", r.phase(c.session()).unwrap_or(Phase::Unresolved))
                    }
                )
            })
            .collect::<Vec<_>>();
        let mut scratch = String::new();
        let index = match pick(
            &mut view.screen,
            out,
            &mut scratch,
            "Children",
            (labels.len(), |i| labels[i].as_str()),
            0,
            Key::Sessions,
        )? {
            Pick::Quit => return Ok(true),
            Pick::Back => return Ok(false),
            Pick::Select(i) => i,
        };
        let child = self.items[index].session();
        let label = view.shell.label(parent).to_owned();
        let history = view.history;
        view.history = 0;
        view.cursor = Default::default();
        view.shell
            .path(child, &Self::path(root, &self.items[index].name));
        view.replay(r, child)?;
        let result = (|| -> io::Result<bool> {
            view.draw(
                r.phase(child)?,
                Some("Ctrl+O back / Esc stop this child"),
                out,
            )?;
            loop {
                let dirty = self.pulse(r)?;
                if self.service_pending(r, child, view, out, profile)? {
                    return Ok(true);
                }
                if dirty {
                    view.replay(r, child)?;
                    view.draw(
                        r.phase(child)?,
                        Some("Ctrl+O back / Esc stop this child"),
                        out,
                    )?;
                }
                let key = keys::read_with(&mut terminal::Terminal::read_stream_byte, &mut scratch)?;
                match key {
                    None | Some(Key::Quit) => return Ok(true),
                    Some(Key::Open | Key::Sessions) => return Ok(false),
                    Some(Key::Cancel) => {
                        self.items[index].cancel(r)?;
                        view.replay(r, child)?;
                        view.draw(
                            r.phase(child)?,
                            Some("Child stopped locally / Ctrl+O back"),
                            out,
                        )?;
                    }
                    Some(k) => {
                        if view.scroll(r, child, k)? {
                            view.draw(r.phase(child)?, None, out)?;
                        }
                    }
                }
                if view.resize(r, child, terminal::Terminal::size()?)? {
                    view.draw(r.phase(child)?, None, out)?;
                }
            }
        })();
        view.shell.remember(parent, &label);
        view.history = history;
        view.cursor = Default::default();
        view.replay(r, parent)?;
        view.screen.invalidate();
        result
    }
    pub(super) fn wait(
        &mut self,
        r: &mut Runtime,
        parent: SessionId,
        view: &mut View,
        out: &mut impl Write,
        (root, profile): (&Path, &Path),
        target: Option<&str>,
    ) -> io::Result<bool> {
        let index = target.and_then(|n| self.position(n));
        if target.is_some() && index.is_none() {
            return Ok(false);
        }
        let mut scratch = String::new();
        view.draw(
            r.phase(parent)?,
            Some("Children running / Ctrl+S inspect / Esc stop"),
            out,
        )?;
        loop {
            self.pulse(r)?;
            if self.service_pending(r, parent, view, out, profile)? {
                return Ok(true);
            }
            let pending = index.map_or_else(|| self.any_active(), |i| self.items[i].active());
            if !pending {
                return Ok(false);
            }
            let key = keys::read_with(&mut terminal::Terminal::read_stream_byte, &mut scratch)?;
            match key {
                None | Some(Key::Quit) => return Ok(true),
                Some(Key::Sessions) => {
                    if self.inspect(r, parent, view, out, (root, profile))? {
                        return Ok(true);
                    }
                    view.draw(
                        r.phase(parent)?,
                        Some("Children running / Ctrl+S inspect / Esc stop"),
                        out,
                    )?;
                }
                Some(Key::Cancel) => {
                    if let Some(i) = index {
                        self.items[i].cancel(r)?;
                    } else {
                        for child in &mut self.items {
                            child.cancel(r)?;
                        }
                    }
                }
                _ => {}
            }
            if view.resize(r, parent, terminal::Terminal::size()?)? {
                view.draw(r.phase(parent)?, None, out)?;
            }
        }
    }
    pub(super) fn target(action: &str) -> io::Result<&str> {
        Self::name(action)
    }
    pub(super) fn read(
        &mut self,
        r: &mut Runtime,
        parent: SessionId,
        root: &Path,
        name: &str,
    ) -> io::Result<String> {
        let position = self.position(name);
        let child = if let Some(i) = position {
            if self.items[i].active() {
                return Err(io::Error::other("child still active"));
            }
            self.items[i].session()
        } else {
            use std::os::unix::fs::MetadataExt;
            let path = Self::path(root, name);
            let meta = std::fs::symlink_metadata(&path)?;
            if !meta.is_file()
                || meta.nlink() != 1
                || meta.uid() != unsafe { libc::geteuid() }
                || meta.mode() & 0o077 != 0
            {
                return Err(io::Error::other("unsafe child journal"));
            }
            r.open(&path)?
        };
        let mut scratch = String::new();
        let result = r.read_child(parent, child, name, &mut scratch);
        r.close(child)?;
        if let Some(i) = position {
            self.items.swap_remove(i);
        }
        let terminal = result?;
        let status = match terminal {
            Some(Kind::TurnCompleted) => "completed",
            Some(Kind::TurnCancelled) => "cancelled",
            Some(Kind::TurnFailed) => "failed",
            Some(Kind::TurnAbandoned) => "abandoned",
            _ => "unresolved or pending",
        };
        serde_json::to_string(&serde_json::json!({"journal":name,"status":status,"output":scratch}))
            .map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn collecting_completed_child_frees_slot_and_reopen_uses_durable_link() {
        use std::os::unix::fs::DirBuilderExt;
        let root = std::env::temp_dir().join(format!("ovvu-child-collect-{}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .unwrap();
        let mut r = Runtime::default();
        let parent = r.create(&root.join("parent.bin")).unwrap();
        let pt = r.submit(parent, 1, "workflow", |_, _| Ok(())).unwrap();
        let action = r#"session.spawn: {"journal":"review","role":"Reviewer","prompt":"Check evidence","skill":"","tools":false}"#;
        let id = r
            .receive(pt, 2, ProviderEvent::ToolRequest(action))
            .unwrap()
            .unwrap();
        let (child, ct, receipt) = r
            .spawn_child_with_role(
                id,
                3,
                action,
                &root,
                |_| panic!("generated role"),
                |_, _, _, _| Ok(()),
            )
            .unwrap();
        r.tool_result(id, 4, &receipt, |_, _| Ok(())).unwrap();
        r.receive(ct, 5, ProviderEvent::Delta("compact result"))
            .unwrap();
        r.receive(
            ct,
            6,
            ProviderEvent::Terminal(ovvu::runtime::Outcome::Completed),
        )
        .unwrap();
        let mut runs = Runs::default();
        runs.items.push(Run::new("review".into(), ct));
        let result = runs.read(&mut r, parent, &root, "review").unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&result).unwrap()["output"],
            "compact result"
        );
        assert!(runs.items.is_empty());
        assert!(r.phase(child).is_err());
        assert_eq!(runs.read(&mut r, parent, &root, "review").unwrap(), result);
        assert!(runs.items.is_empty());
        r.receive(
            pt,
            7,
            ProviderEvent::Terminal(ovvu::runtime::Outcome::Completed),
        )
        .unwrap();
        r.close(parent).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn independent_children_overlap_and_cancel_without_stopping_sibling() {
        use std::os::unix::fs::DirBuilderExt;
        let root = std::env::temp_dir().join(format!("ovvu-child-overlap-{}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .unwrap();
        let mut r = Runtime::default();
        let mut runs = Runs::default();
        let barrier = Arc::new(Barrier::new(3));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        for n in 0..2 {
            let name = format!("child-{n}");
            let id = r.create(&Runs::path(&root, &name)).unwrap();
            let t = r.submit(id, 1, "child brief", |_, _| Ok(())).unwrap();
            let (barrier, active, peak, stop_worker) =
                (barrier.clone(), active.clone(), peak.clone(), stop.clone());
            let stop_handle = stop.clone();
            runs.items.push(
                Run::launch(
                    name,
                    t,
                    move |emit| {
                        let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(count, Ordering::SeqCst);
                        barrier.wait();
                        if n == 0 {
                            while !stop_worker.load(Ordering::SeqCst) {
                                std::thread::yield_now();
                            }
                            active.fetch_sub(1, Ordering::SeqCst);
                            return Err(io::Error::other("stopped"));
                        }
                        emit("sibling result")?;
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(None)
                    },
                    move || {
                        if n == 0 {
                            stop_handle.store(true, Ordering::SeqCst);
                        }
                    },
                )
                .unwrap(),
            );
        }
        barrier.wait();
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        runs.items[0].cancel(&mut r).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while runs.any_active() {
            runs.pulse(&mut r).unwrap();
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(r.phase(runs.items[0].session()).unwrap(), Phase::Unresolved);
        assert_eq!(r.phase(runs.items[1].session()).unwrap(), Phase::Idle);
        runs.cleanup(&mut r).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    fn scale_probe(eager: bool, n: usize, cancel_last: bool) -> (u128, usize, usize) {
        use std::os::unix::fs::DirBuilderExt;
        let root = std::env::temp_dir().join(format!(
            "ovvu-scale-{}-{}-{}",
            std::process::id(),
            eager,
            stamp().unwrap()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .unwrap();
        let mut r = Runtime::default();
        let mut runs = Runs::default();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(AtomicUsize::new(0));
        let mut turns = Vec::new();
        for i in 0..n {
            let name = format!("child-{i}");
            let id = r.create(&Runs::path(&root, &name)).unwrap();
            let turn = r
                .submit(id, 1, "same compact brief", |_, _| Ok(()))
                .unwrap();
            turns.push((name, turn));
        }
        let t = std::time::Instant::now();
        for (name, turn) in turns {
            let (active, peak, started) = (active.clone(), peak.clone(), started.clone());
            let generate = move |emit: &mut dyn FnMut(&str) -> io::Result<()>| {
                started.fetch_add(1, Ordering::SeqCst);
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(current, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(12));
                let result = emit("same result");
                active.fetch_sub(1, Ordering::SeqCst);
                result?;
                Ok(None)
            };
            let run = if eager {
                Run::launch(name, turn, generate, || {}).unwrap()
            } else {
                Run::enqueue(name, turn, Queued::Probe(Box::new(generate)), None)
            };
            runs.items.push(run);
        }
        if !eager {
            assert_eq!(runs.items.iter().filter(|r| r.worker.is_some()).count(), 0);
            assert!(
                runs.items
                    .iter()
                    .all(|r| r.queued.is_some() && r.rx.is_none() && r.interrupt.is_none())
            );
        }
        if cancel_last {
            assert!(!eager);
            runs.items.last_mut().unwrap().cancel(&mut r).unwrap();
        }
        let mut handles = 0;
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        while runs.any_active() {
            runs.pulse(&mut r).unwrap();
            handles = handles.max(runs.items.iter().filter(|r| r.worker.is_some()).count());
            if !eager {
                assert!(handles <= MAX_WORKERS);
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let elapsed = t.elapsed().as_micros();
        let peak = peak.load(Ordering::SeqCst);
        assert_eq!(started.load(Ordering::SeqCst), n - usize::from(cancel_last));
        for (i, run) in runs.items.iter().enumerate() {
            let cancelled = cancel_last && i == n - 1;
            assert_eq!(
                r.phase(run.session()).unwrap(),
                if cancelled {
                    Phase::Unresolved
                } else {
                    Phase::Idle
                }
            );
            let mut output = String::new();
            r.visit(run.session(), |e| {
                if e.kind == Kind::TextDelta {
                    output.push_str(e.text);
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(output, if cancelled { "" } else { "same result" });
        }
        runs.cleanup(&mut r).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        (elapsed, peak, handles)
    }

    #[test]
    fn thirty_two_queued_children_are_bounded_and_cancel_before_dispatch() {
        let (_, peak, handles) = scale_probe(false, 32, true);
        assert!(peak <= MAX_WORKERS && handles <= MAX_WORKERS);
    }

    #[test]
    #[ignore = "matched eager versus bounded workers; synthetic transport"]
    fn queue_scale_ab() {
        // Run each arm in a fresh process for external RSS/CPU measurement.
        let arm = std::env::var("OVVU_QUEUE_PROBE_ARM").unwrap_or_else(|_| "bounded".into());
        assert!(matches!(arm.as_str(), "eager" | "bounded"));
        let (elapsed, peak, handles) = scale_probe(arm == "eager", 32, false);
        println!(
            "queue-scale arm={arm} n=32 elapsed_us={elapsed} peak_active={peak} peak_handles={handles} run_inline_bytes={}",
            std::mem::size_of::<Run>()
        );
    }

    #[test]
    #[ignore = "matched synthetic transport timing; run separately"]
    fn child_overlap_ab() {
        let root = std::env::temp_dir().join(format!("ovvu-child-ab-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let mut results = [Vec::new(), Vec::new()];
        for round in 0..11 {
            for mode in [round % 2, 1 - round % 2] {
                let mut r = Runtime::default();
                let mut runs = Runs::default();
                let mut turns = Vec::new();
                for n in 0..2 {
                    let name = format!("{round}-{mode}-{n}");
                    let id = r.create(&Runs::path(&root, &name)).unwrap();
                    turns.push((name, r.submit(id, 1, "same brief", |_, _| Ok(())).unwrap()));
                }
                let start = std::time::Instant::now();
                for (name, turn) in turns {
                    runs.items.push(
                        Run::launch(
                            name,
                            turn,
                            |emit| {
                                std::thread::sleep(Duration::from_millis(30));
                                emit("same result")?;
                                Ok(None)
                            },
                            || {},
                        )
                        .unwrap(),
                    );
                    if mode == 0 {
                        while runs.any_active() {
                            runs.pulse(&mut r).unwrap();
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                }
                while runs.any_active() {
                    runs.pulse(&mut r).unwrap();
                    std::thread::sleep(Duration::from_millis(1));
                }
                results[mode].push(start.elapsed().as_micros());
                for run in &runs.items {
                    assert_eq!(r.phase(run.session()).unwrap(), Phase::Idle);
                    let mut output = String::new();
                    r.visit(run.session(), |e| {
                        if e.kind == Kind::TextDelta {
                            output.push_str(e.text);
                        }
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(output, "same result");
                }
                runs.cleanup(&mut r).unwrap();
            }
        }
        for (mode, times) in results.iter_mut().enumerate() {
            times.sort_unstable();
            println!(
                "mode={mode} n={} p50_us={} p95_us={}",
                times.len(),
                times[5],
                times[10]
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
