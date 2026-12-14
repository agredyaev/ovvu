//! Local, provider-independent retrieval over explicitly selected private journals.
//! No index, background task, credential access, or network transmission.
use crate::journal::{self, Event, Kind};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawFd, FromRawFd},
    },
    path::Path,
};

const MAX_FILES: usize = 128;
const MAX_ENTRIES: usize = 4096;
const MAX_SCAN: u64 = 128 * 1024 * 1024;
const MAX_HITS: usize = 32;
const MAX_QUERY: usize = 256;
const MAX_READ: usize = 64 * 1024;
const MAX_EVENTS: u64 = 128;

fn invalid(s: &'static str) -> io::Error {
    io::Error::other(s)
}

fn private(m: &fs::Metadata, directory: bool) -> bool {
    (if directory {
        m.is_dir()
    } else {
        m.is_file() && m.nlink() == 1
    }) && m.uid() == unsafe { libc::geteuid() }
        && m.mode() & 0o077 == 0
}

fn valid_name(s: &str) -> bool {
    s.len() <= 128
        && !s.starts_with('.')
        && (s.ends_with(".journal") || (s.starts_with("session-") && s.ends_with(".bin")))
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// One explicitly chosen owner-only directory. Only direct children, never
/// recursion, provider-selected roots, arbitrary paths or followed symlinks.
/// The scope is local authority, not authorization to send data remotely.
pub struct Scope<'a> {
    path: &'a Path,
    dir: File,
}
impl<'a> Scope<'a> {
    pub fn open(path: &'a Path) -> io::Result<Self> {
        let path = path.components().as_path();
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        if !private(&dir.metadata()?, true) {
            return Err(invalid("memory root must be owner-only"));
        }
        Ok(Self { path, dir })
    }

    fn names(&self) -> io::Result<Vec<String>> {
        // Enumeration uses the chosen path; subsequent file opens are
        // descriptor-relative. No access to files in a substituted root.
        let held = self.dir.metadata()?;
        let check = || -> io::Result<()> {
            let named = fs::symlink_metadata(self.path)?;
            if !private(&held, true)
                || !private(&named, true)
                || (held.dev(), held.ino()) != (named.dev(), named.ino())
            {
                return Err(invalid("memory root changed"));
            }
            Ok(())
        };
        check()?;
        let mut names = Vec::new();
        for (i, entry) in fs::read_dir(self.path)?.enumerate() {
            if i == MAX_ENTRIES {
                return Err(invalid("memory directory entry budget exceeded"));
            }
            let entry = entry?;
            if let Ok(name) = entry.file_name().into_string()
                && valid_name(&name)
            {
                if names.len() == MAX_FILES {
                    return Err(invalid("memory journal count budget exceeded"));
                }
                names.push(name);
            }
        }
        check()?;
        names.sort_unstable();
        Ok(names)
    }

    fn file(&self, name: &str) -> io::Result<File> {
        if !valid_name(name) || !private(&self.dir.metadata()?, true) {
            return Err(invalid("invalid memory journal or root"));
        }
        let name = CString::new(name).map_err(|_| invalid("invalid memory journal name"))?;
        // SAFETY: held directory descriptor and a validated single component.
        let fd = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd is a newly owned descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        if !private(&file.metadata()?, false) {
            return Err(invalid(
                "memory journal must be private, regular and single-linked",
            ));
        }
        Ok(file)
    }

    /// List names and status, without opening payloads. Names aren't authority.
    pub fn list(&self) -> io::Result<Vec<Session>> {
        self.names()?
            .into_iter()
            .map(|name| {
                let bytes = self
                    .file(&name)
                    .and_then(|f| f.metadata())
                    .ok()
                    .map(|m| m.len());
                Ok(Session { name, bytes })
            })
            .collect()
    }

    /// Exact UTF-8 literal search, including matches split across adjacent
    /// streamed deltas. Fully validate each scanned file before exposing hits.
    pub fn search(&self, query: &str) -> io::Result<Search> {
        if query.is_empty() || query.len() > MAX_QUERY {
            return Err(invalid("memory query must be 1..256 UTF-8 bytes"));
        }
        let mut result = Search {
            hits: Vec::new(),
            scanned_bytes: 0,
            scanned: 0,
            unavailable: 0,
            truncated: false,
        };
        let mut remaining = MAX_SCAN;
        for name in self.names()? {
            let file = match self.file(&name) {
                Ok(f) => f,
                Err(_) => {
                    result.unavailable += 1;
                    continue;
                }
            };
            let size = file.metadata()?.len();
            if size > remaining {
                result.truncated = true;
                break;
            }
            // Charge the attempted scan even on failure. Locked file length
            // is independently bounded by visit_bounded, including growth.
            remaining -= size;
            let checkpoint = result.hits.len();
            let truncated = result.truncated;
            let mut overlap = Overlap::default();
            let visit = journal::visit_bounded(file, size, |e| {
                let found = overlap.matches(e.kind, e.sequence, e.text, query);
                if let Some((first, snippet)) = found {
                    if result.hits.len() == MAX_HITS {
                        result.truncated = true;
                    } else {
                        result.hits.push(Hit {
                            session: name.clone(),
                            first_sequence: first,
                            sequence: e.sequence,
                            timestamp_ms: e.timestamp_ms,
                            kind: e.kind as u16,
                            excerpt: snippet.to_owned(),
                        });
                    }
                }
                Ok(())
            });
            match visit {
                Ok(_) => {
                    result.scanned += 1;
                    result.scanned_bytes += size;
                }
                Err(_) => {
                    result.hits.truncate(checkpoint);
                    result.truncated = truncated;
                    result.unavailable += 1;
                }
            }
        }
        Ok(result)
    }

    /// Read a bounded event range only, after validating the complete journal.
    /// No implicit history projection or remote upload. Large events require
    /// narrower retrieval; they are never silently truncated.
    pub fn read(&self, name: &str, first: u64, count: u64) -> io::Result<Vec<Record>> {
        if count == 0 || count > MAX_EVENTS {
            return Err(invalid("memory read must request 1..128 events"));
        }
        let end = first
            .checked_add(count)
            .ok_or_else(|| invalid("invalid memory range"))?;
        let mut records = Vec::new();
        let mut bytes = 0usize;
        journal::visit_bounded(self.file(name)?, MAX_SCAN, |e| {
            if e.sequence >= first && e.sequence < end {
                bytes = bytes
                    .checked_add(e.text.len())
                    .filter(|&n| n <= MAX_READ)
                    .ok_or_else(|| invalid("memory read exceeds text budget"))?;
                records.push(Record::from(e));
            }
            Ok(())
        })?;
        Ok(records)
    }
}

/// The same strict, provider-independent local tool action format used by
/// the Runtime permission boundary. A model cannot choose the memory root.
enum Call {
    List,
    Search(String),
    Read {
        session: String,
        first: u64,
        count: u64,
    },
}
impl Call {
    fn parse(action: &str) -> io::Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Empty {}
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct SearchArgs {
            query: String,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct ReadArgs {
            session: String,
            first: u64,
            count: u64,
        }
        fn args<T: serde::de::DeserializeOwned>(s: &str) -> io::Result<T> {
            serde_json::from_str(s).map_err(|_| invalid("invalid memory tool arguments"))
        }
        if action.len() > 2048 {
            return Err(invalid("memory action exceeds budget"));
        }
        let (name, body) = action
            .split_once(": ")
            .ok_or_else(|| invalid("invalid memory action"))?;
        match name {
            "sessions_list" => {
                let _: Empty = args(body)?;
                Ok(Self::List)
            }
            "sessions_search" => {
                let query = args::<SearchArgs>(body)?.query;
                if query.is_empty() || query.len() > MAX_QUERY {
                    return Err(invalid("invalid memory query"));
                }
                Ok(Self::Search(query))
            }
            "sessions_read" => {
                let r: ReadArgs = args(body)?;
                if !valid_name(&r.session)
                    || r.count == 0
                    || r.count > MAX_EVENTS
                    || r.first.checked_add(r.count).is_none()
                {
                    return Err(invalid("invalid memory range or journal name"));
                }
                Ok(Self::Read {
                    session: r.session,
                    first: r.first,
                    count: r.count,
                })
            }
            _ => Err(invalid("unknown memory tool")),
        }
    }
    fn execute(self, scope: &Scope<'_>) -> io::Result<String> {
        fn json(value: impl Serialize) -> io::Result<String> {
            serde_json::to_string(&value).map_err(io::Error::other)
        }
        match self {
            Self::List => json(scope.list()?),
            Self::Search(query) => json(scope.search(&query)?),
            Self::Read {
                session,
                first,
                count,
            } => json(scope.read(&session, first, count)?),
        }
    }
}

#[cfg(feature = "chatgpt-plan")]
pub(crate) fn validate_action(action: &str) -> io::Result<()> {
    Call::parse(action).map(|_| ())
}

impl Scope<'_> {
    /// Trusted caller must display and approve the exact action and bind
    /// this scope to the selected provider/account before invoking.
    /// No implicit approval, remote transfer, retry or new Runtime state.
    /// Local read occurs only after durable approval; result is committed
    /// before notification, including a bounded generic local error.
    pub fn approved_call(
        &self,
        runtime: &mut crate::runtime::Runtime,
        call: crate::runtime::ToolCallId,
        timestamp_ms: u64,
        shown: &str,
        notify: impl FnOnce(crate::runtime::ToolCallId, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let request = Call::parse(shown)?;
        let mut result = String::new();
        runtime.approve_tool(call, timestamp_ms, shown, |_, _| {
            result = request.execute(self).unwrap_or_else(|_| {
                String::from(r#"{"error":"memory retrieval failed or exceeds scope/budget"}"#)
            });
            Ok(())
        })?;
        runtime.tool_result(call, timestamp_ms, &result, notify)
    }
}

#[derive(Serialize)]
pub struct Session {
    pub name: String,
    /// None means the name could not be opened safely. This is not a
    /// validity/completion claim; content is verified on search/read.
    pub bytes: Option<u64>,
}
#[derive(Serialize)]
pub struct Hit {
    pub session: String,
    pub first_sequence: u64,
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub kind: u16,
    pub excerpt: String,
}
#[derive(Serialize)]
pub struct Search {
    pub hits: Vec<Hit>,
    pub scanned_bytes: u64,
    pub scanned: usize,
    pub unavailable: usize,
    pub truncated: bool,
}
#[derive(Serialize)]
pub struct Record {
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub kind: u16,
    pub text: String,
}
impl From<Event<'_>> for Record {
    fn from(e: Event<'_>) -> Self {
        Self {
            sequence: e.sequence,
            timestamp_ms: e.timestamp_ms,
            kind: e.kind as u16,
            text: e.text.to_owned(),
        }
    }
}

// One bounded suffix of adjacent text deltas. Byte offsets are intentional:
// an exact UTF-8 needle cannot match across a non-character boundary.
struct Overlap {
    tail: [u8; MAX_QUERY - 1],
    sequences: [u64; MAX_QUERY - 1],
    len: usize,
}
impl Default for Overlap {
    fn default() -> Self {
        Self {
            tail: [0; MAX_QUERY - 1],
            sequences: [0; MAX_QUERY - 1],
            len: 0,
        }
    }
}
impl Overlap {
    fn matches<'a>(
        &mut self,
        kind: Kind,
        seq: u64,
        text: &'a str,
        query: &'a str,
    ) -> Option<(u64, &'a str)> {
        let direct = text.find(query);
        if kind != Kind::TextDelta {
            self.len = 0;
            return direct.map(|i| (seq, excerpt(text, i, query.len())));
        }
        let keep = query.len() - 1;
        let prefix = &text.as_bytes()[..text.len().min(keep)];
        let mut boundary = [0u8; 2 * (MAX_QUERY - 1)];
        boundary[..self.len].copy_from_slice(&self.tail[..self.len]);
        boundary[self.len..self.len + prefix.len()].copy_from_slice(prefix);
        let across = if self.len == 0 || prefix.is_empty() {
            None
        } else {
            boundary[..self.len + prefix.len()]
                .windows(query.len())
                .enumerate()
                .find_map(|(i, w)| {
                    (i < self.len && i + query.len() > self.len && w == query.as_bytes())
                        .then(|| self.sequences[i])
                })
        };
        let matched = if let Some(first) = across {
            Some((first, query))
        } else {
            direct.map(|i| (seq, excerpt(text, i, query.len())))
        };
        if text.len() >= keep {
            self.tail[..keep].copy_from_slice(&text.as_bytes()[text.len() - keep..]);
            self.sequences[..keep].fill(seq);
            self.len = keep;
        } else {
            let preserve = self.len.min(keep - text.len());
            self.tail.copy_within(self.len - preserve..self.len, 0);
            self.sequences.copy_within(self.len - preserve..self.len, 0);
            self.tail[preserve..preserve + text.len()].copy_from_slice(text.as_bytes());
            self.sequences[preserve..preserve + text.len()].fill(seq);
            self.len = preserve + text.len();
        }
        matched
    }
}
fn excerpt(s: &str, at: usize, len: usize) -> &str {
    let mut lo = at.saturating_sub(80);
    while !s.is_char_boundary(lo) {
        lo += 1;
    }
    let mut hi = (at + len + 80).min(s.len());
    while !s.is_char_boundary(hi) {
        hi -= 1;
    }
    &s[lo..hi]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::{DirBuilderExt, symlink},
        sync::atomic::{AtomicU64, Ordering},
    };
    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let p = std::env::temp_dir().join(format!(
                "ovvu-memory-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::DirBuilder::new().mode(0o700).create(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cross_session_and_split_delta_search_is_read_only() {
        let root = Temp::new();
        let mut a = journal::Journal::create(&root.0.join("a.journal")).unwrap();
        a.append(Kind::TurnStarted, 1, "rust").unwrap();
        for s in ["hello ", "Co", "de", "x 世界"] {
            a.append(Kind::TextDelta, 2, s).unwrap();
        }
        a.append(Kind::TurnCompleted, 3, "").unwrap();
        drop(a);
        let mut b = journal::Journal::create(&root.0.join("b.journal")).unwrap();
        b.append(Kind::User, 4, "Codex").unwrap();
        let scope = Scope::open(&root.0).unwrap();
        assert_eq!(scope.list().unwrap().len(), 2);
        let locked = scope.search("Codex").unwrap();
        assert_eq!(locked.unavailable, 1);
        assert_eq!(locked.hits.len(), 1);
        assert_eq!(locked.hits[0].sequence, 4);
        drop(b);
        let before = fs::read(root.0.join("a.journal")).unwrap();
        let found = scope.search("Codex").unwrap();
        assert_eq!(found.scanned, 2);
        assert_eq!(found.hits.len(), 2);
        assert_eq!(found.hits[0].session, "a.journal");
        assert_eq!(found.hits[0].first_sequence, 2);
        let mut overlap = Overlap::default();
        for (i, ch) in "xxxxxxxxxxCodex".chars().enumerate() {
            let mut utf8 = [0; 4];
            let hit = overlap.matches(
                Kind::TextDelta,
                i as u64,
                ch.encode_utf8(&mut utf8),
                "Codex",
            );
            if i == 14 {
                assert_eq!(hit, Some((10, "Codex")));
            } else {
                assert!(hit.is_none());
            }
        }
        assert_eq!(
            scope
                .read("a.journal", 1, 4)
                .unwrap()
                .iter()
                .map(|r| r.text.as_str())
                .collect::<String>(),
            "hello Codex 世界"
        );
        assert_eq!(fs::read(root.0.join("a.journal")).unwrap(), before);
        assert!(scope.search("").is_err());
        assert!(scope.read("../outside.journal", 0, 1).is_err());
        assert!(scope.read("a.journal", 0, 129).is_err());
    }
    #[test]
    fn memory_tool_reuses_durable_approval_and_result() {
        use crate::runtime::{Outcome, ProviderEvent, Runtime};
        let root = Temp::new();
        let mut j = journal::Journal::create(&root.0.join("prior.journal")).unwrap();
        j.append(Kind::User, 1, "unique memory").unwrap();
        drop(j);
        let active = Temp::new();
        let path = active.0.join("active.journal");
        let mut r = Runtime::default();
        let s = r.create(&path).unwrap();
        let turn = r.submit(s, 1, "remember?", |_, _| Ok(())).unwrap();
        let action = r#"sessions_search: {"query":"unique memory"}"#;
        let call = r
            .receive(turn, 2, ProviderEvent::ToolRequest(action))
            .unwrap()
            .unwrap();
        let scope = Scope::open(&root.0).unwrap();
        assert_eq!(r.pending_action(call).unwrap(), action);
        assert!(
            scope
                .approved_call(
                    &mut r,
                    call,
                    3,
                    r#"sessions_search: {"query":"changed"}"#,
                    |_, _| panic!("unapproved")
                )
                .is_err()
        );
        assert!(Call::parse(r#"sessions_search: {"query":"memory","root":"/"}"#).is_err());
        let mut delivered = String::new();
        scope
            .approved_call(&mut r, call, 3, action, |_, result| {
                delivered.push_str(result);
                Ok(())
            })
            .unwrap();
        assert!(delivered.contains("prior.journal"));
        let mut kinds = Vec::new();
        r.visit(s, |e| {
            kinds.push(e.kind);
            if e.kind == Kind::ToolResult {
                assert_eq!(e.text, delivered);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(
            kinds,
            [
                Kind::TurnStarted,
                Kind::ToolRequested,
                Kind::ToolApproved,
                Kind::ToolResult
            ]
        );
        r.receive(turn, 4, ProviderEvent::Terminal(Outcome::Completed))
            .unwrap();
        r.close(s).unwrap();
    }
    #[test]
    fn no_partial_corrupt_or_unscoped_results() {
        let root = Temp::new();
        let other = Temp::new();
        let external = other.0.join("external.journal");
        let mut j = journal::Journal::create(&external).unwrap();
        j.append(Kind::User, 1, "private needle").unwrap();
        drop(j);
        symlink(&external, root.0.join("link.journal")).unwrap();
        fs::hard_link(&external, root.0.join("hard.journal")).unwrap();
        let bad = root.0.join("bad.journal");
        let mut j = journal::Journal::create(&bad).unwrap();
        j.append(Kind::User, 1, "needle").unwrap();
        j.append(Kind::Assistant, 2, "late").unwrap();
        drop(j);
        let mut data = fs::read(&bad).unwrap();
        *data.last_mut().unwrap() ^= 1;
        fs::write(&bad, data).unwrap();
        let scope = Scope::open(&root.0).unwrap();
        let found = scope.search("needle").unwrap();
        assert!(found.hits.is_empty());
        assert_eq!(found.unavailable, 3);
        assert!(scope.read("bad.journal", 0, 1).is_err());
        assert!(scope.read("link.journal", 0, 1).is_err());
        assert!(scope.read("hard.journal", 0, 1).is_err());
    }
}
