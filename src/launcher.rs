//! Application-owned auth configuration and native entry. Credentials remain
//! in adapter-owned private profiles; this stores only explicit path bindings.
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Provider {
    ChatGpt,
    Claude,
    Copilot,
    Quick,
}
impl Provider {
    pub(super) const ALL: [Self; 4] = [Self::ChatGpt, Self::Claude, Self::Copilot, Self::Quick];
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::ChatGpt => "chatgpt",
            Self::Claude => "claude",
            Self::Copilot => "copilot",
            Self::Quick => "quick",
        }
    }
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::ChatGpt => "ChatGPT plan",
            Self::Claude => "Claude metered API",
            Self::Copilot => "GitHub Copilot",
            Self::Quick => "Amazon Quick",
        }
    }
    pub(super) fn blocked(self) -> Option<&'static str> {
        match self {
            Self::ChatGpt if cfg!(feature = "chatgpt-plan") => None,
            Self::Claude if cfg!(feature = "claude-api") => None,
            Self::Copilot => Some("inference not qualified"),
            Self::Quick => Some("corporate inference not qualified"),
            _ => Some("not compiled in"),
        }
    }
    fn parse(name: &str) -> io::Result<Self> {
        Self::ALL
            .into_iter()
            .find(|p| p.name() == name)
            .ok_or_else(|| io::Error::other("unknown provider"))
    }
    fn credential(self) -> Option<&'static str> {
        match self {
            Self::ChatGpt => Some("connection.json"),
            Self::Claude => Some("claude.key"),
            _ => None,
        }
    }
}

fn root() -> io::Result<PathBuf> {
    let path = std::env::var_os("OVVU_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ovvu")))
        .ok_or_else(|| io::Error::other("HOME is unset"))?;
    if !path.is_absolute() {
        return Err(io::Error::other("OVVU_HOME must be absolute"));
    }
    Ok(path)
}

fn private(meta: &fs::Metadata, directory: bool) -> bool {
    (if directory {
        meta.is_dir()
    } else {
        meta.is_file() && meta.nlink() == 1
    }) && meta.uid() == unsafe { libc::geteuid() }
        && meta.mode() & 0o077 == 0
}

fn check_dir(path: &Path) -> io::Result<()> {
    if !private(&fs::symlink_metadata(path)?, true) {
        return Err(io::Error::other(
            "directory must be private, owner-controlled and not a symlink",
        ));
    }
    Ok(())
}
fn create_dir(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    check_dir(path)
}
fn binding(root: &Path, provider: Provider) -> PathBuf {
    root.join(format!("{}.profile", provider.name()))
}
fn default_profile(root: &Path, provider: Provider) -> PathBuf {
    root.join("profiles").join(provider.name())
}

fn profile(root: &Path, provider: Provider) -> io::Result<PathBuf> {
    match check_dir(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(default_profile(root, provider));
        }
        Err(e) => return Err(e),
        Ok(()) => {}
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(binding(root, provider))
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(default_profile(root, provider));
        }
        Err(e) => return Err(e),
    };
    if !private(&file.metadata()?, false) {
        return Err(io::Error::other("unsafe profile binding"));
    }
    let mut value = String::new();
    file.take(4097).read_to_string(&mut value)?;
    if value.len() > 4096 || value.chars().any(char::is_control) || !Path::new(&value).is_absolute()
    {
        return Err(io::Error::other("invalid profile binding"));
    }
    Ok(PathBuf::from(value))
}
fn configured(provider: Provider, path: &Path) -> io::Result<bool> {
    let Some(name) = provider.credential() else {
        return Ok(false);
    };
    match check_dir(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    }
    match fs::symlink_metadata(path.join(name)) {
        Ok(m) if private(&m, false) => Ok(true),
        Ok(_) => Err(io::Error::other("unsafe credential file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
pub(super) fn selected_profile(provider: Provider) -> io::Result<PathBuf> {
    if provider.blocked().is_some() {
        return Err(io::Error::other("provider unavailable"));
    }
    let path = profile(&root()?, provider)?;
    if !configured(provider, &path)? {
        return Err(io::Error::other("profile not configured"));
    }
    Ok(path)
}
fn nonce() -> io::Result<String> {
    Ok(format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos()
    ))
}
fn write_private(root: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    create_dir(root)?;
    let temp = root.join(format!(".write-{}", nonce()?));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&temp, root.join(name))?;
        fs::File::open(root)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn bind(root: &Path, provider: Provider, path: &Path) -> io::Result<()> {
    check_dir(path)?;
    if !configured(provider, path)? {
        return Err(io::Error::other("profile credentials missing"));
    }
    let path = fs::canonicalize(path)?;
    let value = path
        .to_str()
        .filter(|v| v.len() <= 4096 && !v.chars().any(char::is_control))
        .ok_or_else(|| io::Error::other("invalid profile path"))?;
    write_private(
        root,
        &format!("{}.profile", provider.name()),
        value.as_bytes(),
    )
}

fn list(root: &Path, out: &mut impl Write) -> io::Result<()> {
    for provider in Provider::ALL {
        if let Some(reason) = provider.blocked() {
            writeln!(out, "{}\tblocked: {}", provider.name(), reason)?;
            continue;
        }
        let path = profile(root, provider)?;
        let state = if configured(provider, &path)? {
            "configured (not verified)"
        } else {
            "not configured"
        };
        writeln!(out, "{}\t{}\t{:?}", provider.name(), state, path)?;
    }
    Ok(())
}
pub(super) fn auth(mut args: impl Iterator<Item = String>) -> io::Result<()> {
    let root = root()?;
    match args.next().as_deref() {
        Some("list") if args.next().is_none() => list(&root, &mut io::stdout().lock()),
        Some("use") => {
            let p = Provider::parse(&args.next().ok_or_else(super::usage)?)?;
            let path = PathBuf::from(args.next().ok_or_else(super::usage)?);
            if args.next().is_some() || p.blocked().is_some() {
                return Err(super::usage());
            }
            bind(&root, p, &path)?;
            println!("{} profile configured (verified on connection)", p.name());
            Ok(())
        }
        Some("login") => {
            let p = Provider::parse(&args.next().ok_or_else(super::usage)?)?;
            let custom = args.next().map(PathBuf::from);
            if args.next().is_some() || p.blocked().is_some() {
                return Err(super::usage());
            }
            create_dir(&root)?;
            let path = if let Some(path) = custom {
                path
            } else {
                create_dir(&root.join("profiles"))?;
                profile(&root, p)?
            };
            #[cfg(any(feature = "chatgpt-plan", feature = "claude-api"))]
            {
                match p {
                    #[cfg(feature = "chatgpt-plan")]
                    Provider::ChatGpt => ovvu::chatgpt_plan::live::login(&path)?,
                    #[cfg(feature = "claude-api")]
                    Provider::Claude => ovvu::claude_api::login(&path)?,
                    _ => return Err(io::Error::other("provider unavailable")),
                }
                bind(&root, p, &path)
            }
            #[cfg(not(any(feature = "chatgpt-plan", feature = "claude-api")))]
            {
                let _ = path;
                Err(io::Error::other("provider unavailable"))
            }
        }
        _ => Err(io::Error::other(
            "usage: ovvu auth list | auth login <chatgpt|claude> [profile] | auth use <chatgpt|claude> <profile>",
        )),
    }
}

fn mcp_port(root: &Path) -> io::Result<Option<u16>> {
    match check_dir(root) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join("mcp.port"))
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !private(&file.metadata()?, false) {
        return Err(io::Error::other("unsafe MCP config"));
    }
    let mut value = String::new();
    file.take(7).read_to_string(&mut value)?;
    let port = value
        .parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| io::Error::other("invalid MCP port"))?;
    Ok(Some(port))
}
pub(super) fn mcp(mut args: impl Iterator<Item = String>) -> io::Result<()> {
    let root = root()?;
    match args.next().as_deref() {
        Some("list") if args.next().is_none() => {
            match mcp_port(&root)? {
                Some(port) => println!("local\t127.0.0.1:{port}/mcp\tconfigured (not verified)"),
                None => println!("No configured MCP endpoint"),
            }
            Ok(())
        }
        Some("use") => {
            let port = args
                .next()
                .and_then(|v| v.parse::<u16>().ok())
                .filter(|p| *p > 0)
                .ok_or_else(super::usage)?;
            if args.next().is_some() {
                return Err(super::usage());
            }
            write_private(&root, "mcp.port", port.to_string().as_bytes())?;
            println!("Configured local endpoint; no request sent");
            Ok(())
        }
        Some("clear") if args.next().is_none() => {
            if mcp_port(&root)?.is_some() {
                fs::remove_file(root.join("mcp.port"))?;
                fs::File::open(&root)?.sync_all()?;
            }
            Ok(())
        }
        _ => Err(io::Error::other(
            "usage: ovvu mcp list | mcp use <loopback-port> | mcp clear",
        )),
    }
}

// A preference is not authorization. No credentials or conversation bytes
// are written here. Re-admit the selected model/account on the first action.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub provider: Provider,
    pub profile: PathBuf,
    pub model: String,
    pub effort: Option<String>,
}
impl Selection {
    fn valid(&self) -> bool {
        !self.model.is_empty()
            && self.model.len() <= 256
            && self.model.bytes().all(|b| b.is_ascii_graphic())
            && self.profile.is_absolute()
            && self
                .profile
                .to_str()
                .is_some_and(|s| s.len() <= 4096 && !s.chars().any(char::is_control))
            && match self.provider {
                Provider::ChatGpt => self
                    .effort
                    .as_deref()
                    .is_some_and(|e| ovvu::runtime::Effort::ALL.iter().any(|v| v.label() == e)),
                Provider::Claude => self.effort.is_none(),
                _ => false,
            }
    }
    pub(super) fn requested_effort(&self) -> Option<ovvu::runtime::Effort> {
        self.effort.as_deref().and_then(|e| {
            ovvu::runtime::Effort::ALL
                .into_iter()
                .find(|v| v.label() == e)
        })
    }
    pub(super) fn profile_current(&self) -> bool {
        selected_profile(self.provider).ok().as_ref() == Some(&self.profile)
    }
}

#[derive(Default, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    session: String,
    selection: Option<Selection>,
}

fn valid_session(name: &str) -> bool {
    name.strip_prefix("session-")
        .and_then(|s| s.strip_suffix(".bin"))
        .is_some_and(|s| {
            !s.is_empty()
                && s.len() <= 96
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn read_state(root: &Path) -> io::Result<State> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join("workspace.json"))
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(State::default()),
        Err(e) => return Err(e),
    };
    if !private(&file.metadata()?, false) {
        return Err(io::Error::other("unsafe workspace state"));
    }
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes)?;
    if bytes.len() > 8192 {
        return Err(io::Error::other("workspace state exceeds limit"));
    }
    let state: State =
        serde_json::from_slice(&bytes).map_err(|_| io::Error::other("invalid workspace state"))?;
    if !valid_session(&state.session) || state.selection.as_ref().is_some_and(|s| !s.valid()) {
        return Err(io::Error::other("invalid workspace selection"));
    }
    Ok(state)
}

pub(super) struct Workspace {
    root: PathBuf,
    state: State,
    // Move only nonempty drafts and their cursors. No cached transcripts or
    // journal copies. Unsent drafts are intentionally not written to disk.
    drafts: Vec<(String, ovvu::composer::Editor)>,
}
impl Workspace {
    fn load(root: PathBuf) -> io::Result<Self> {
        create_dir(&root)?;
        create_dir(&root.join("sessions"))?;
        let mut state = read_state(&root)?;
        if state.session.is_empty() {
            state.session = format!("session-{}.bin", nonce()?);
        }
        Ok(Self {
            root,
            state,
            drafts: Vec::new(),
        })
    }
    pub(super) fn name(&self) -> &str {
        &self.state.session
    }
    pub(super) fn path(&self) -> PathBuf {
        self.path_for(self.name())
    }
    #[cfg(feature = "chatgpt-plan")]
    pub(super) fn local_tools(&self) -> io::Result<ovvu::agent_tools::LocalTools> {
        Ok(ovvu::agent_tools::LocalTools::new(
            self.root.join("skills"),
            mcp_port(&self.root)?,
        ))
    }
    #[cfg(feature = "chatgpt-plan")]
    pub(super) fn sessions_root(&self) -> PathBuf {
        self.root.join("sessions")
    }
    pub(super) fn path_for(&self, name: &str) -> PathBuf {
        self.root.join("sessions").join(name)
    }
    pub(super) fn reopen(&self) -> io::Result<bool> {
        match fs::symlink_metadata(self.path()) {
            Ok(m) if private(&m, false) => Ok(true),
            Ok(_) => Err(io::Error::other("unsafe session journal")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
    pub(super) fn selection(&self) -> Option<&Selection> {
        self.state.selection.as_ref()
    }
    pub(super) fn select(&mut self, selection: Option<Selection>) -> io::Result<()> {
        if selection.as_ref().is_some_and(|s| !s.valid()) {
            return Err(io::Error::other("invalid selection"));
        }
        if self.state.selection == selection {
            return Ok(());
        }
        self.state.selection = selection;
        self.save()
    }
    pub(super) fn save(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec(&self.state).map_err(io::Error::other)?;
        if bytes.len() > 8192 {
            return Err(io::Error::other("workspace state exceeds limit"));
        }
        write_private(&self.root, "workspace.json", &bytes)
    }
    pub(super) fn new_name(&self) -> io::Result<String> {
        Ok(format!("session-{}.bin", nonce()?))
    }
    // Bounded transient directory projection, newest generated journals
    // first. The active journal is always reachable via the current view.
    pub(super) fn sessions(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(self.root.join("sessions"))? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name == self.name()
                || !valid_session(&name)
                || !private(&fs::symlink_metadata(entry.path())?, false)
            {
                continue;
            }
            let key = |s: &str| {
                s.strip_suffix(".bin")
                    .and_then(|v| v.rsplit('-').next())
                    .and_then(|v| v.parse::<u128>().ok())
                    .unwrap_or(0)
            };
            let rank = |s: &str| (self.drafts.iter().any(|(draft, _)| draft == s), key(s));
            let pos = names
                .partition_point(|s: &String| (rank(s), s.as_str()) > (rank(&name), name.as_str()));
            if pos < 128 {
                if names.len() == 128 {
                    names.pop();
                }
                names.insert(pos, name);
            }
        }
        Ok(names)
    }
    pub(super) fn can_switch(&self, editor: &ovvu::composer::Editor, target: &str) -> bool {
        editor.text().is_empty()
            || self.drafts.len() < 128
            || self.drafts.iter().any(|(name, _)| name == target)
    }
    pub(super) fn switched(
        &mut self,
        target: String,
        editor: &mut ovvu::composer::Editor,
    ) -> io::Result<()> {
        let old = std::mem::replace(&mut self.state.session, target);
        let next = self
            .drafts
            .iter()
            .position(|(name, _)| name == self.name())
            .map(|i| self.drafts.swap_remove(i).1)
            .unwrap_or_default();
        let previous = std::mem::replace(editor, next);
        if !previous.text().is_empty() {
            self.drafts.push((old, previous));
        }
        self.save()
    }
}

pub(super) fn run() -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "launcher requires a terminal; use explicit ovvu commands for noninteractive work",
        ));
    }
    super::live_tui::run_managed(Workspace::load(root()?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_preferences_and_drafts_roundtrip_without_credentials() {
        let root = std::env::temp_dir().join(format!("ovvu-workspace-{}", nonce().unwrap()));
        let mut ws = Workspace::load(root.clone()).unwrap();
        let first = ws.name().to_owned();
        assert!(!ws.reopen().unwrap());
        ovvu::journal::Journal::create(&ws.path()).unwrap();
        let saved = Selection {
            provider: Provider::ChatGpt,
            profile: root.join("never-open-profile"),
            model: "gpt-fixture".into(),
            effort: Some("high".into()),
        };
        ws.select(Some(saved.clone())).unwrap();
        let second = ws.new_name().unwrap();
        ovvu::journal::Journal::create(&ws.path_for(&second)).unwrap();
        let mut editor = ovvu::composer::Editor::default();
        editor.insert("abc").unwrap();
        editor.edit("left").unwrap();
        ws.switched(second.clone(), &mut editor).unwrap();
        assert!(editor.text().is_empty());
        editor.insert("other").unwrap();
        ws.switched(first.clone(), &mut editor).unwrap();
        editor.insert("X").unwrap();
        assert_eq!(editor.text(), "abXc");
        ws.switched(second.clone(), &mut editor).unwrap();
        assert_eq!(editor.text(), "other");
        assert_eq!(ws.sessions().unwrap(), vec![first.clone()]);
        let reopened = Workspace::load(root.clone()).unwrap();
        assert!(reopened.reopen().unwrap());
        assert_eq!(reopened.name(), second);
        assert_eq!(reopened.selection(), Some(&saved));
        assert_eq!(
            reopened.selection().unwrap().requested_effort(),
            Some(ovvu::runtime::Effort::High)
        );
        let state = fs::read(root.join("workspace.json")).unwrap();
        assert!(!String::from_utf8_lossy(&state).contains("other"));
        assert!(!String::from_utf8_lossy(&state).contains("abXc"));
        assert!(!saved.profile.exists());
        assert_eq!(
            fs::metadata(root.join("workspace.json")).unwrap().mode() & 0o077,
            0
        );
        // Reject unsafe state rather than treating it as authorization.
        write_private(
            &root,
            "workspace.json",
            br#"{"session":"../escape.bin","selection":null}"#,
        )
        .unwrap();
        assert!(Workspace::load(root.clone()).is_err());
        write_private(&root, "workspace.json", &state).unwrap();
        let link = root.join("sessions").join("session-symlink.bin");
        std::os::unix::fs::symlink(ws.path(), &link).unwrap();
        assert!(
            !reopened
                .sessions()
                .unwrap()
                .contains(&"session-symlink.bin".to_owned())
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn path_bindings_are_private_and_no_secret_is_read_by_list() {
        let root = std::env::temp_dir().join(format!("ovvu-auth-{}", nonce().unwrap()));
        create_dir(&root).unwrap();
        let profile = root.join("test");
        create_dir(&profile).unwrap();
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(profile.join("connection.json"))
            .unwrap();
        f.write_all(b"synthetic-not-a-token").unwrap();
        bind(&root, Provider::ChatGpt, &profile).unwrap();
        assert_eq!(
            super::profile(&root, Provider::ChatGpt).unwrap(),
            fs::canonicalize(&profile).unwrap()
        );
        assert!(configured(Provider::ChatGpt, &profile).unwrap());
        let mut out = Vec::new();
        list(&root, &mut out).unwrap();
        assert!(!String::from_utf8_lossy(&out).contains("synthetic-not-a-token"));
        fs::remove_dir_all(&root).unwrap();
    }
}
