//! Unix terminal ownership, deliberately isolated from rendering and Runtime.
use crate::keys::{Byte, Wait};
use std::io;
#[cfg(unix)]
use std::io::Write;

// stdout is borrowed from the process. Do not initialize std's line
// buffer beneath the explicitly buffered, single-owner rendering path.
#[cfg(unix)]
struct Output;
#[cfg(unix)]
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // SAFETY: the slice is valid for this synchronous write; fd 1 is
        // borrowed, never closed or replaced here.
        let n = unsafe { libc::write(libc::STDOUT_FILENO, bytes.as_ptr().cast(), bytes.len()) };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn output() -> impl io::Write {
    #[cfg(unix)]
    {
        io::BufWriter::new(Output)
    }
    #[cfg(not(unix))]
    {
        io::BufWriter::new(io::stdout().lock())
    }
}

#[cfg(target_os = "macos")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdleEvent {
    Input,
    Resize,
    Timeout,
}

/// Darwin's readiness and resize notification share one kernel wait. The
/// descriptor is scoped to an idle wait; no global signal handler or thread.
#[cfg(target_os = "macos")]
struct IdleEvents(OwnedFd);

#[cfg(target_os = "macos")]
impl IdleEvents {
    fn new(input: libc::c_int) -> io::Result<Self> {
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let event = |ident, filter, flags| libc::kevent {
            ident,
            filter,
            flags,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let changes = [
            event(
                input as libc::uintptr_t,
                libc::EVFILT_READ,
                libc::EV_ADD | libc::EV_ENABLE,
            ),
            event(
                libc::SIGWINCH as libc::uintptr_t,
                libc::EVFILT_SIGNAL,
                libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
            ),
        ];
        if unsafe {
            libc::kevent(
                fd.as_raw_fd(),
                changes.as_ptr(),
                2,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(fd))
    }

    fn wait(&self, timeout: Option<std::time::Duration>) -> io::Result<IdleEvent> {
        let deadline = timeout.map(|t| std::time::Instant::now() + t);
        loop {
            let time = deadline.map(|d| {
                let t = d.saturating_duration_since(std::time::Instant::now());
                libc::timespec {
                    tv_sec: t.as_secs() as libc::time_t,
                    tv_nsec: t.subsec_nanos() as libc::c_long,
                }
            });
            let mut events = [std::mem::MaybeUninit::<libc::kevent>::uninit(); 2];
            let n = unsafe {
                libc::kevent(
                    self.0.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr().cast(),
                    2,
                    time.as_ref().map_or(std::ptr::null(), |t| t as *const _),
                )
            };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if n == 0 {
                return Ok(IdleEvent::Timeout);
            }
            let mut input = false;
            let mut resize = false;
            for e in &events[..n as usize] {
                let e = unsafe { e.assume_init() };
                if e.flags & libc::EV_ERROR != 0 {
                    return Err(io::Error::from_raw_os_error(e.data as i32));
                }
                resize |= e.filter == libc::EVFILT_SIGNAL;
                input |= e.filter == libc::EVFILT_READ;
            }
            // Don't consume a key on a stale geometry.
            if resize {
                return Ok(IdleEvent::Resize);
            }
            if input {
                return Ok(IdleEvent::Input);
            }
        }
    }
}

#[cfg(unix)]
pub struct Terminal {
    saved: libc::termios,
}

#[cfg(unix)]
impl Terminal {
    pub fn size() -> io::Result<(usize, usize)> {
        let mut size = std::mem::MaybeUninit::<libc::winsize>::zeroed();
        // SAFETY: ioctl writes a winsize to the supplied valid pointer.
        if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, size.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: zero-initialized storage, filled by successful ioctl.
        let size = unsafe { size.assume_init() };
        let (w, h) = (usize::from(size.ws_col), usize::from(size.ws_row));
        if w < 40 || h < 8 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "terminal must be at least 40x8",
            ));
        }
        Ok((w.min(240), h.min(80)))
    }

    /// Park until input, resize or the next idle maintenance deadline.
    /// None parks indefinitely; a due deadline uses the existing bounded
    /// polling path (active/reap/error recovery). False requests a scheduler
    /// pulse and geometry check before consuming input.
    pub fn wait_idle(
        expected: (usize, usize),
        deadline: Option<std::time::Instant>,
    ) -> io::Result<bool> {
        #[cfg(target_os = "macos")]
        {
            if deadline.is_some_and(|t| t <= std::time::Instant::now()) {
                return Ok(true);
            }
            // Registration first, then sample size to close the resize race.
            let Ok(events) = IdleEvents::new(libc::STDIN_FILENO) else {
                return Ok(true);
            };
            if Self::size()? != expected {
                return Ok(false);
            }
            let timeout = deadline.map(|t| t.saturating_duration_since(std::time::Instant::now()));
            match events.wait(timeout) {
                Ok(IdleEvent::Resize | IdleEvent::Timeout) => Ok(false),
                Ok(IdleEvent::Input) => {
                    Ok(!deadline.is_some_and(|t| t <= std::time::Instant::now()))
                }
                Err(_) => Ok(true), // retain the established poll fallback
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (expected, deadline);
            Ok(true)
        }
    }

    // No stdio read-ahead: poll and read use the same owned descriptor.
    pub fn read_byte(wait: Wait) -> io::Result<Byte> {
        Self::read_with_initial(wait, 100)
    }

    #[cfg(any(
        not(feature = "fixtures"),
        feature = "chatgpt-plan",
        feature = "claude-api"
    ))]
    pub fn read_stream_byte(wait: Wait) -> io::Result<Byte> {
        Self::read_with_initial(wait, 10)
    }

    #[cfg(any(
        not(feature = "fixtures"),
        feature = "chatgpt-plan",
        feature = "claude-api"
    ))]
    pub fn read_ready_stream_byte(wait: Wait) -> io::Result<Byte> {
        Self::read_with_initial(wait, 0)
    }

    fn read_with_initial(wait: Wait, initial_ms: u64) -> io::Result<Byte> {
        Self::read_fd(libc::STDIN_FILENO, wait, initial_ms)
    }

    fn read_fd(input: libc::c_int, wait: Wait, initial_ms: u64) -> io::Result<Byte> {
        let ms = match wait {
            Wait::Initial => initial_ms,
            Wait::Escape => 50,
            Wait::Paste => 2000,
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let timeout = if ms == 0 {
                0
            } else {
                remaining.as_millis().max(1) as libc::c_int
            };
            let mut fd = libc::pollfd {
                fd: input,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: fd points to one initialized pollfd.
            let count = unsafe { libc::poll(&mut fd, 1, timeout) };
            if count == 0 {
                return Ok(Byte::Timeout);
            }
            if count < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    if std::time::Instant::now() >= deadline {
                        return Ok(Byte::Timeout);
                    }
                    continue;
                }
                return Err(err);
            }
            if fd.revents & libc::POLLIN != 0 {
                let mut b = 0u8;
                // SAFETY: valid single byte output buffer; one terminal reader.
                let n = unsafe { libc::read(input, (&raw mut b).cast(), 1) };
                if n == 1 {
                    return Ok(Byte::Data(b));
                }
                if n == 0 {
                    return Ok(Byte::Eof);
                }
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    if std::time::Instant::now() >= deadline {
                        return Ok(Byte::Timeout);
                    }
                    continue;
                }
                return Err(err);
            }
            if fd.revents & libc::POLLHUP != 0 {
                return Ok(Byte::Eof);
            }
            return Err(io::Error::other("terminal input poll failed"));
        }
    }

    pub fn enter() -> io::Result<Self> {
        // The native reader uses these exact descriptors. Constructing
        // std::io::stdin here initializes an unused 8 KiB read-ahead buffer.
        // SAFETY: isatty only inspects the supplied integer descriptors.
        if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1
            || unsafe { libc::isatty(libc::STDOUT_FILENO) } != 1
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "tui requires a terminal; use tui-keys for a controlled stream",
            ));
        }
        let mut saved = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: tcgetattr initializes the supplied termios on success.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, saved.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let saved = unsafe { saved.assume_init() };
        let mut raw = saved;
        // SAFETY: pointers refer to initialized termios values.
        unsafe {
            libc::cfmakeraw(&mut raw);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
        }
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let guard = Self { saved };
        // Any setup failure drops the guard and restores the terminal.
        let mut out = Output;
        out.write_all(b"\x1b[?1049h\x1b[?25l\x1b[?2004h\x1b[?1000h\x1b[?1006h")?;
        out.flush()?;
        Ok(guard)
    }
}

#[cfg(unix)]
impl Drop for Terminal {
    fn drop(&mut self) {
        // Best effort, including normal error/unwind. SIGKILL/external signals
        // cannot be covered by Drop. Ctrl+C is delivered as input in raw mode.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &self.saved);
        }
        let mut out = Output;
        let _ = out.write_all(b"\x1b[0m\x1b[?1006l\x1b[?1000l\x1b[?2004l\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
    }
}

#[cfg(not(unix))]
pub struct Terminal;

#[cfg(not(unix))]
impl Terminal {
    pub fn wait_idle(_: (usize, usize), _: Option<std::time::Instant>) -> io::Result<bool> {
        Ok(true)
    }
    pub fn read_byte(_: Wait) -> io::Result<Byte> {
        Err(io::Error::other("native terminal backend requires Unix"))
    }
    pub fn size() -> io::Result<(usize, usize)> {
        Err(io::Error::other("native terminal backend requires Unix"))
    }
    pub fn enter() -> io::Result<Self> {
        Err(io::Error::other("native terminal backend requires Unix"))
    }
}

#[cfg(all(test, unix))]
mod idle_bench {
    use super::*;
    use std::{
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        time::{Duration, Instant},
    };

    fn cpu_us() -> i128 {
        let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
        assert_eq!(
            unsafe { libc::getrusage(libc::RUSAGE_SELF, r.as_mut_ptr()) },
            0
        );
        let r = unsafe { r.assume_init() };
        let us = |t: libc::timeval| i128::from(t.tv_sec) * 1_000_000 + i128::from(t.tv_usec);
        us(r.ru_utime) + us(r.ru_stime)
    }
    fn probe(interval_ms: u64) {
        let mut fds = [-1; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // Keep the write side alive and silent for the entire measured interval.
        let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let _write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        let start = Instant::now();
        let limit = start + Duration::from_secs(300);
        let cpu = cpu_us();
        let mut wakeups = 0u64;
        while Instant::now() < limit {
            let ms = limit
                .saturating_duration_since(Instant::now())
                .as_millis()
                .max(1) as u64;
            assert_eq!(
                Terminal::read_fd(read.as_raw_fd(), Wait::Initial, interval_ms.min(ms)).unwrap(),
                Byte::Timeout
            );
            wakeups += 1;
        }
        let elapsed = start.elapsed();
        println!(
            "idle_pipe interval_ms={interval_ms} elapsed_us={} cpu_us={} timeout_returns={wakeups}",
            elapsed.as_micros(),
            cpu_us() - cpu
        );
    }
    #[test]
    #[ignore = "300-second native poll/read primitive on a silent real pipe"]
    fn idle_poll_300s() {
        probe(100);
    }
    #[test]
    #[ignore = "300-second blocking wait lower bound on a silent real pipe"]
    fn idle_block_300s() {
        probe(300_000);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod darwin_idle_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [-1; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn darwin_idle_input_eof_and_resize_wake() {
        let (r, w) = pipe();
        let events = IdleEvents::new(r.as_raw_fd()).unwrap();
        assert_eq!(
            events.wait(Some(Duration::ZERO)).unwrap(),
            IdleEvent::Timeout
        );
        assert_eq!(unsafe { libc::kill(libc::getpid(), libc::SIGWINCH) }, 0);
        assert_eq!(
            events.wait(Some(Duration::from_secs(1))).unwrap(),
            IdleEvent::Resize
        );
        assert_eq!(
            unsafe { libc::write(w.as_raw_fd(), b"x".as_ptr().cast(), 1) },
            1
        );
        assert_eq!(
            events.wait(Some(Duration::from_secs(1))).unwrap(),
            IdleEvent::Input
        );
        assert_eq!(
            Terminal::read_fd(r.as_raw_fd(), Wait::Initial, 100).unwrap(),
            Byte::Data(b'x')
        );
        drop(w);
        assert_eq!(
            events.wait(Some(Duration::from_secs(1))).unwrap(),
            IdleEvent::Input
        );
        assert_eq!(
            Terminal::read_fd(r.as_raw_fd(), Wait::Initial, 100).unwrap(),
            Byte::Eof
        );
    }

    #[test]
    #[ignore = "matched 35s cache maintenance A/B with physical child and real kernel waits"]
    fn darwin_cache_deadline_ab() {
        use ovvu::{
            catalog::{Catalog, EntryKind},
            mcp::Rpc,
            process::EndpointSlots,
            runtime::{Outcome, ProviderEvent, Runtime},
        };
        use std::{fs, path::PathBuf, process::Command};
        struct Temp(PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        fn cpu_us() -> i128 {
            let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
            assert_eq!(
                unsafe { libc::getrusage(libc::RUSAGE_SELF, r.as_mut_ptr()) },
                0
            );
            let r = unsafe { r.assume_init() };
            let us = |t: libc::timeval| i128::from(t.tv_sec) * 1_000_000 + i128::from(t.tv_usec);
            us(r.ru_utime) + us(r.ru_stime)
        }
        let mut golden = None;
        for candidate in [false, true] {
            let path = Temp(std::env::temp_dir().join(format!(
                "ovvu-cache-ab-{}-{candidate}.bin",
                std::process::id()
            )));
            let mut runtime = Runtime::default();
            let session = runtime.create(&path.0).unwrap();
            let turn = runtime.submit(session, 1, "check", |_, _| Ok(())).unwrap();
            let action = r#"mock.echo: {"text":"hello"}"#;
            let call = runtime
                .receive(turn, 2, ProviderEvent::ToolRequest(action))
                .unwrap()
                .unwrap();
            let mut c = Catalog::default();
            c.add(EntryKind::Tool, "mock.echo", "echo", r#"{"type":"object"}"#)
                .unwrap();
            let mut rpc = Rpc::default();
            let mut slots = EndpointSlots::default();
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c",r#"IFS= read -r line || exit 1; printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"hello"}]}}'; IFS= read -r hold"#]);
            let deadline = Instant::now() + Duration::from_secs(3);
            slots
                .launch(
                    &mut runtime,
                    (call, 3, action),
                    (&c, &mut rpc, "mock"),
                    deadline,
                    &mut cmd,
                )
                .unwrap();
            let mut results = 0;
            while !slots.has_idle(session) {
                slots.sweep(
                    &mut runtime,
                    &mut rpc,
                    (Instant::now(), 4),
                    |id, result| {
                        assert_eq!(id, call);
                        assert_eq!(result, r#"{"content":[{"type":"text","text":"hello"}]}"#);
                        results += 1;
                        Ok(())
                    },
                    |id, k, e| panic!("{id:?} {k:?}: {e}"),
                );
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(results, 1);
            runtime
                .receive(turn, 5, ProviderEvent::Terminal(Outcome::Completed))
                .unwrap();
            let journal = fs::read(&path.0).unwrap();
            if let Some(ref a) = golden {
                assert_eq!(a, &journal);
            } else {
                golden = Some(journal.clone());
            }
            let (r, _w) = pipe();
            let start = Instant::now();
            let end = start + Duration::from_secs(35);
            let before = cpu_us();
            let (mut polls, mut parks, mut sweeps) = (0, 0, 0);
            let mut reaped_at = None;
            while Instant::now() < end {
                let now = Instant::now();
                let next = if candidate {
                    slots.idle_deadline(&runtime, now)
                } else if slots.is_empty() {
                    None
                } else {
                    Some(now)
                };
                if next.is_some_and(|t| t <= now) {
                    let ms = end.saturating_duration_since(now).as_millis().clamp(1, 100) as u64;
                    assert_eq!(
                        Terminal::read_fd(r.as_raw_fd(), Wait::Initial, ms).unwrap(),
                        Byte::Timeout
                    );
                    polls += 1;
                } else {
                    let events = IdleEvents::new(r.as_raw_fd()).unwrap();
                    let deadline = next.map_or(end, |t| t.min(end));
                    assert_eq!(
                        events
                            .wait(Some(deadline.saturating_duration_since(Instant::now())))
                            .unwrap(),
                        IdleEvent::Timeout
                    );
                    parks += 1;
                }
                slots.sweep(
                    &mut runtime,
                    &mut rpc,
                    (Instant::now(), 6),
                    |_, _| panic!("idle cannot dispatch"),
                    |id, k, e| panic!("{id:?} {k:?}: {e}"),
                );
                sweeps += 1;
                if slots.is_empty() && reaped_at.is_none() {
                    reaped_at = Some(start.elapsed().as_micros());
                }
            }
            let cpu = cpu_us() - before;
            assert!(slots.is_empty());
            assert_eq!(fs::read(&path.0).unwrap(), journal);
            println!(
                "cache_idle candidate={candidate} elapsed_us={} cpu_us={cpu} poll_returns={polls} park_returns={parks} sweeps={sweeps} reap_us={} journal_bytes={}",
                start.elapsed().as_micros(),
                reaped_at.unwrap(),
                journal.len()
            );
        }
    }

    #[test]
    #[ignore = "300-second actual Darwin readiness/resize wait on a silent real pipe"]
    fn darwin_idle_300s() {
        let (r, _w) = pipe();
        let events = IdleEvents::new(r.as_raw_fd()).unwrap();
        let cpu = || {
            let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
            assert_eq!(
                unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
                0
            );
            let u = unsafe { usage.assume_init() };
            let us = |t: libc::timeval| i128::from(t.tv_sec) * 1_000_000 + i128::from(t.tv_usec);
            us(u.ru_utime) + us(u.ru_stime)
        };
        let start = Instant::now();
        let before = cpu();
        assert_eq!(
            events.wait(Some(Duration::from_secs(300))).unwrap(),
            IdleEvent::Timeout
        );
        println!(
            "idle_kqueue elapsed_us={} cpu_us={} timeout_returns=1",
            start.elapsed().as_micros(),
            cpu() - before
        );
    }
}
