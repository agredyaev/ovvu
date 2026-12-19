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

// Only the known earlier OVVU profile in the normal HOME workspace.
// Never scan arbitrary directories or silently select a different account.
fn legacy_candidate(root: &Path, provider: Provider) -> Option<PathBuf> {
    if provider != Provider::ChatGpt || provider.blocked().is_some() {
        return None;
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    legacy_at(root, &home, provider)
}
fn legacy_at(root: &Path, home: &Path, provider: Provider) -> Option<PathBuf> {
    if root != home.join(".ovvu") || provider != Provider::ChatGpt || provider.blocked().is_some() {
        return None;
    }
    // An explicit binding always wins, even when it needs repair.
    if !matches!(fs::symlink_metadata(binding(root,provider)),Err(e) if e.kind()==io::ErrorKind::NotFound)
    {
        return None;
    }
    let candidate = home.join(".logvyr-chatgpt-test");
    let current = profile(root, provider).ok()?;
    if configured(provider, &current).ok()? || !configured(provider, &candidate).ok()? {
        return None;
    }
    Some(candidate)
}
pub(super) fn previous_sign_in(provider: Provider) -> bool {
    root()
        .ok()
        .and_then(|r| legacy_candidate(&r, provider))
        .is_some()
}
pub(super) fn reuse_previous(provider: Provider) -> io::Result<()> {
    let root = root()?;
    let path = legacy_candidate(&root, provider)
        .ok_or_else(|| io::Error::other("previous sign-in unavailable"))?;
    bind(&root, provider, &path)
}

fn sign_in_state(root: &Path, p: Provider) -> io::Result<bool> {
    profile(root, p).and_then(|path| configured(p, &path))
}
pub(super) fn provider_status(p: Provider) -> &'static str {
    if p.blocked().is_some() {
        return "Unavailable";
    }
    match root().and_then(|r| sign_in_state(&r, p)) {
        Ok(true) => "Saved sign-in",
        Ok(false) if previous_sign_in(p) => "Previous sign-in available",
        Ok(false) => "Sign in",
        Err(_) => "Configuration error",
    }
}

fn list(root: &Path, provider: Option<Provider>, out: &mut impl Write) -> io::Result<()> {
    for p in Provider::ALL {
        if provider.is_some_and(|selected| selected != p) {
            continue;
        }
        if let Some(reason) = p.blocked() {
            writeln!(out, "{}\tUnavailable: {}", p.name(), reason)?;
            continue;
        }
        match sign_in_state(root, p) {
            Ok(true) => writeln!(out, "{}\tSigned in locally (not verified)", p.name())?,
            Ok(false) => writeln!(
                out,
                "{}\tSign-in required | {}ovvu auth login {}",
                p.name(),
                if legacy_candidate(root, p).is_some() {
                    "previous sign-in available; "
                } else {
                    ""
                },
                p.name()
            )?,
            Err(_) => writeln!(
                out,
                "{}\tConfiguration error | check profile permissions",
                p.name()
            )?,
        }
    }
    Ok(())
}

// The terminal is in its normal (cooked) mode here, never inside the raw
// renderer. Read at most one bounded line without echoing the API key.
#[cfg(feature = "claude-api")]
fn claude_sign_in(path: &Path) -> io::Result<()> {
    if std::env::var_os("ANTHROPIC_API_KEY").is_some() {
        return ovvu::claude_api::login(path);
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other(
            "Claude sign-in requires a terminal or ANTHROPIC_API_KEY",
        ));
    }
    struct Echo(libc::termios);
    impl Drop for Echo {
        fn drop(&mut self) {
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &self.0);
            }
        }
    }
    let mut saved = std::mem::MaybeUninit::<libc::termios>::uninit();
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, saved.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let saved = unsafe { saved.assume_init() };
    let mut hidden = saved;
    hidden.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ISIG);
    print!("Claude workspace API key (hidden; Ctrl+D cancels): ");
    io::stdout().flush()?;
    if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &hidden) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let guard = Echo(saved);
    let mut key = Vec::new();
    use std::io::BufRead;
    let read = io::BufReader::new(io::stdin().lock().take(8194)).read_until(b'\n', &mut key);
    drop(guard);
    println!();
    let result = (|| {
        read?;
        if key.last() != Some(&b'\n') {
            return Err(io::Error::other("Claude sign-in cancelled or key too long"));
        }
        key.pop();
        if key.last() == Some(&b'\r') {
            key.pop();
        }
        ovvu::claude_api::login_key(path, &key)
    })();
    key.fill(0);
    result
}

pub(super) fn sign_in(provider: Provider, custom: Option<PathBuf>) -> io::Result<()> {
    if provider.blocked().is_some() {
        return Err(io::Error::other("provider unavailable"));
    }
    let root = root()?;
    create_dir(&root)?;
    let path = if let Some(path) = custom {
        path
    } else {
        create_dir(&root.join("profiles"))?;
        profile(&root, provider)?
    };
    #[cfg(any(feature = "chatgpt-plan", feature = "claude-api"))]
    {
        match provider {
            #[cfg(feature = "chatgpt-plan")]
            Provider::ChatGpt => ovvu::chatgpt_plan::live::login(&path)?,
            #[cfg(feature = "claude-api")]
            Provider::Claude => claude_sign_in(&path)?,
            _ => return Err(io::Error::other("provider unavailable")),
        }
        bind(&root, provider, &path)
    }
    #[cfg(not(any(feature = "chatgpt-plan", feature = "claude-api")))]
    {
        let _ = path;
        Err(io::Error::other("provider unavailable"))
    }
}

pub(super) fn auth(mut args: impl Iterator<Item = String>) -> io::Result<()> {
    let root = root()?;
    match args.next().as_deref() {
        None => list(&root, None, &mut io::stdout().lock()),
        Some("list") => {
            let p = args.next().as_deref().map(Provider::parse).transpose()?;
            if args.next().is_some() {
                return Err(super::usage());
            }
            list(&root, p, &mut io::stdout().lock())
        }
        Some("import" | "use") => {
            let p = Provider::parse(&args.next().ok_or_else(super::usage)?)?;
            let path = PathBuf::from(args.next().ok_or_else(super::usage)?);
            if args.next().is_some() || p.blocked().is_some() {
                return Err(super::usage());
            }
            bind(&root, p, &path)?;
            println!("{} sign-in saved; verified on connection", p.name());
            Ok(())
        }
        Some("login") => {
            let p = Provider::parse(&args.next().ok_or_else(super::usage)?)?;
            let custom = args.next().map(PathBuf::from);
            if args.next().is_some() {
                return Err(super::usage());
            }
            if custom.is_none()
                && legacy_candidate(&root, p).is_some()
                && io::stdin().is_terminal()
                && io::stdout().is_terminal()
            {
                print!("Reuse previous ChatGPT sign-in (~/.logvyr-chatgpt-test)? [y/N] ");
                io::stdout().flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                if matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
                    reuse_previous(p)?;
                    println!("Previous sign-in saved; verified on connection");
                    return Ok(());
                }
            }
            sign_in(p, custom)
        }
        Some("help" | "--help" | "-h") if args.next().is_none() => {
            println!(
                "ovvu auth                     Sign-in status\novvu auth list [provider]      Provider status\novvu auth login <chatgpt|claude> Sign in\novvu auth import <provider> <path> Advanced: import existing profile"
            );
            Ok(())
        }
        _ => Err(io::Error::other(
            "usage: ovvu auth [list [provider] | login <chatgpt|claude> | help]",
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    auto: bool,
}

const AUTO_EVIDENCE: &str = "auto-evidence.json";
const AUTO_EVIDENCE_BYTES: u64 = 32 * 1024;

fn read_auto_file(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !private(&file.metadata()?, false) {
        return Err(io::Error::other("unsafe Auto configuration"));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("Auto configuration exceeds budget"));
    }
    Ok(Some(bytes))
}

fn grant_name(provider: Provider) -> String {
    format!("auto-{}.profile", provider.name())
}

fn auto_profile(root: &Path, provider: Provider) -> io::Result<Option<PathBuf>> {
    if provider.blocked().is_some() {
        return Ok(None);
    }
    let Some(bytes) = read_auto_file(&root.join(grant_name(provider)), 4096)? else {
        return Ok(None);
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    let granted = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
    if !Path::new(granted).is_absolute() || granted.chars().any(char::is_control) {
        return Err(io::Error::other("invalid Auto account grant"));
    }
    let current = profile(root, provider)?;
    if current == Path::new(granted) && configured(provider, &current)? {
        Ok(Some(current))
    } else {
        Ok(None)
    }
}

pub(super) fn auto(mut args: impl Iterator<Item = String>) -> io::Result<()> {
    let op = args.next();
    let value = args.next();
    if args.next().is_some() {
        return Err(super::usage());
    }
    let root = root()?;
    match (op.as_deref(), value) {
        (Some("allow"), Some(name)) => {
            let provider = Provider::parse(&name)?;
            let profile = selected_profile(provider)?;
            let path = profile
                .to_str()
                .filter(|s| s.len() <= 4096 && !s.chars().any(char::is_control))
                .ok_or_else(|| io::Error::other("invalid Auto profile binding"))?;
            write_private(&root, &grant_name(provider), path.as_bytes())?;
            println!(
                "{} enabled for Auto{}",
                provider.name(),
                if provider == Provider::Claude {
                    " (metered API)"
                } else {
                    ""
                }
            );
        }
        (Some("deny"), Some(name)) => {
            let provider = Provider::parse(&name)?;
            create_dir(&root)?;
            write_private(&root, &grant_name(provider), b"")?;
            println!("{} disabled for Auto", provider.name());
        }
        (Some("evidence"), Some(path)) => {
            let mut input = Vec::new();
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)?
                .take(AUTO_EVIDENCE_BYTES + 1)
                .read_to_end(&mut input)?;
            if input.len() as u64 > AUTO_EVIDENCE_BYTES {
                return Err(io::Error::other("Auto evidence exceeds budget"));
            }
            let rows = super::auto_route::decode_evidence(&input)?;
            create_dir(&root)?;
            write_private(&root, AUTO_EVIDENCE, &input)?;
            println!("Auto evidence rows {}", rows.len());
        }
        (None | Some("list"), None) => {
            for provider in Provider::ALL {
                if auto_profile(&root, provider)?.is_some() {
                    println!("{} enabled", provider.name());
                }
            }
        }
        _ => {
            return Err(io::Error::other(
                "usage: ovvu auto [list | allow <provider> | deny <provider> | evidence <json-file>]",
            ));
        }
    }
    Ok(())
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
    #[cfg(all(test, feature = "chatgpt-plan", feature = "claude-api"))]
    pub(super) fn route_fixture(crossed: bool) -> io::Result<Self> {
        let root = root()?;
        let mut ws = Self::load(root.clone())?;
        create_dir(&root.join("profiles"))?;
        for provider in [Provider::ChatGpt, Provider::Claude] {
            let path = default_profile(&root, provider);
            create_dir(&path)?;
            write_private(&path, provider.credential().unwrap(), b"offline fixture")?;
            write_private(
                &root,
                &grant_name(provider),
                path.as_os_str().as_encoded_bytes(),
            )?;
        }
        let current = if crossed {
            Provider::Claude
        } else {
            Provider::ChatGpt
        };
        ws.select(Some(Selection {
            provider: current,
            profile: default_profile(&root, current),
            model: "fixture-a".into(),
            effort: (current == Provider::ChatGpt).then(|| "auto".into()),
        }))?;
        ws.set_auto(true)?;
        // Synthetic latency evidence is sufficient to prefer the same target
        // in both cases; only the selected account differs.
        write_private(
            &root,
            AUTO_EVIDENCE,
            if crossed {
                br#"[{"provider":"claude","model":"fixture-a","analysis":{"cases":12,"passed":12,"p50_ms":30}},{"provider":"chatgpt","model":"fixture-b","analysis":{"cases":12,"passed":12,"p50_ms":10}}]"#
            } else {
                br#"[{"provider":"chatgpt","model":"fixture-a","analysis":{"cases":12,"passed":12,"p50_ms":30}},{"provider":"chatgpt","model":"fixture-b","analysis":{"cases":12,"passed":12,"p50_ms":10}}]"#
            },
        )?;
        Ok(ws)
    }
    pub(super) fn name(&self) -> &str {
        &self.state.session
    }
    pub(super) fn path(&self) -> PathBuf {
        self.path_for(self.name())
    }
    #[cfg(feature = "chatgpt-plan")]
    pub(super) fn local_tools(&self) -> io::Result<ovvu::agent_tools::LocalTools> {
        ovvu::agent_tools::LocalTools::new(self.root.join("skills"), mcp_port(&self.root)?)
            .with_project(std::env::current_dir()?)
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
    pub(super) fn auto_enabled(&self) -> bool {
        self.state.auto
    }

    pub(super) fn set_auto(&mut self, enabled: bool) -> io::Result<()> {
        if enabled {
            let selected = self
                .selection()
                .ok_or_else(|| io::Error::other("select a provider and model first"))?;
            if auto_profile(&self.root, selected.provider)?.as_ref() != Some(&selected.profile) {
                return Err(io::Error::other(
                    "enable the selected account with ovvu auto allow",
                ));
            }
        }
        let previous = std::mem::replace(&mut self.state.auto, enabled);
        if previous != enabled
            && let Err(error) = self.save()
        {
            self.state.auto = previous;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn auto_allowed(&self, selection: &Selection) -> io::Result<bool> {
        Ok(auto_profile(&self.root, selection.provider)?.as_ref() == Some(&selection.profile))
    }

    pub(super) fn auto_target(
        &self,
        task: super::auto_route::Task,
        prompt: &str,
        previous_answer_visible: impl FnOnce() -> io::Result<bool>,
    ) -> io::Result<super::auto_route::AutoTurn> {
        use super::auto_route::{AutoTurn, TextSource, automatic_text};
        let current = self
            .selection()
            .ok_or_else(|| io::Error::other("select a provider and model first"))?;
        let chatgpt = auto_profile(&self.root, Provider::ChatGpt)?;
        let claude = auto_profile(&self.root, Provider::Claude)?;
        let account = |provider| match provider {
            Provider::ChatGpt => chatgpt.as_deref(),
            Provider::Claude => claude.as_deref(),
            _ => None,
        };
        if account(current.provider) != Some(current.profile.as_path()) {
            return Err(io::Error::other("current Auto account grant unavailable"));
        }
        match automatic_text(current, prompt) {
            Some(TextSource::Literal) => return Ok(AutoTurn::Text),
            Some(TextSource::PreviousAnswer) => {
                return Ok(if previous_answer_visible()? {
                    AutoTurn::Text
                } else {
                    AutoTurn::Standard(None)
                });
            }
            None => {}
        }
        let evidence = read_auto_file(&self.root.join(AUTO_EVIDENCE), AUTO_EVIDENCE_BYTES)?
            .map(|bytes| super::auto_route::decode_evidence(&bytes))
            .transpose()?
            .unwrap_or_default();
        let target = super::auto_route::choose(task, current, &evidence, account);
        if target.is_none() && task.tools && current.provider != Provider::ChatGpt {
            return Err(io::Error::other("no qualified Auto route for tools"));
        }
        Ok(AutoTurn::Standard(target))
    }

    pub(super) fn select(&mut self, selection: Option<Selection>) -> io::Result<()> {
        if selection.as_ref().is_some_and(|s| !s.valid()) {
            return Err(io::Error::other("invalid selection"));
        }
        if self.state.selection == selection {
            return Ok(());
        }
        let previous = std::mem::replace(&mut self.state.selection, selection);
        if let Err(error) = self.save() {
            self.state.selection = previous;
            return Err(error);
        }
        Ok(())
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

    #[cfg(feature = "chatgpt-plan")]
    #[test]
    fn auto_text_is_limited_to_qualified_literal_translations_and_current_grant() {
        use super::super::auto_route::{AutoTurn, classify};
        let root = std::env::temp_dir().join(format!("ovvu-auto-text-{}", nonce().unwrap()));
        let mut ws = Workspace::load(root.clone()).unwrap();
        let provider = Provider::ChatGpt;
        let fixture_profile = root.join("profile");
        create_dir(&fixture_profile).unwrap();
        write_private(&fixture_profile, "connection.json", b"fixture").unwrap();
        bind(&root, provider, &fixture_profile).unwrap();
        let profile = super::profile(&root, provider).unwrap();
        let mut selected = Selection {
            provider,
            profile,
            model: "gpt-6-luna".into(),
            effort: Some("auto".into()),
        };
        ws.select(Some(selected.clone())).unwrap();
        let literal = "Переведи на русский: «Tests passed»";
        assert!(
            ws.auto_target(classify(literal), literal, || panic!(
                "literal needs no history check"
            ))
            .is_err()
        );
        write_private(
            &root,
            &grant_name(provider),
            selected.profile.to_str().unwrap().as_bytes(),
        )
        .unwrap();
        ws.set_auto(true).unwrap();
        for prompt in [
            literal,
            "Translate to Russian: \"Build succeeded.\"",
            "переведи на русский: «Build succeeded»",
        ] {
            assert!(matches!(
                ws.auto_target(classify(prompt), prompt, || panic!(
                    "only previous-answer commands check history"
                )),
                Ok(AutoTurn::Text)
            ));
        }
        for prompt in [
            "Translate to Russian: previous answer",
            "Translate to Russian: \"Tests passed\" then read README.md",
            "Translate to Russian: \"hello\nworld\"",
            "Переведи на русский: « »",
            "Исправь опечатки в тексте: «Сборка заврешена»",
            "/memory найди прошлое решение",
        ] {
            assert!(matches!(
                ws.auto_target(classify(prompt), prompt, || panic!(
                    "only previous-answer commands check history"
                )),
                Ok(AutoTurn::Standard(None))
            ));
        }
        let previous = "переведи предыдущий ответ на русский";
        assert!(matches!(
            ws.auto_target(classify(previous), previous, || Ok(true)),
            Ok(AutoTurn::Text)
        ));
        assert!(matches!(
            ws.auto_target(classify(previous), previous, || Ok(false)),
            Ok(AutoTurn::Standard(None))
        ));
        selected.model = "other-model".into();
        ws.select(Some(selected)).unwrap();
        assert!(matches!(
            ws.auto_target(classify(literal), literal, || panic!(
                "literal needs no history check"
            )),
            Ok(AutoTurn::Standard(None))
        ));
        fs::remove_dir_all(&root).unwrap();
    }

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
    #[cfg(feature = "chatgpt-plan")]
    #[test]
    fn known_previous_profile_requires_explicit_binding() {
        let home = std::env::temp_dir().join(format!("ovvu-legacy-{}", nonce().unwrap()));
        create_dir(&home).unwrap();
        let root = home.join(".ovvu");
        let old = home.join(".logvyr-chatgpt-test");
        create_dir(&old).unwrap();
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(old.join("connection.json"))
            .unwrap()
            .write_all(b"synthetic-not-a-token")
            .unwrap();
        assert_eq!(
            legacy_at(&root, &home, Provider::ChatGpt),
            Some(old.clone())
        );
        assert!(!root.exists());
        assert_eq!(
            profile(&root, Provider::ChatGpt).unwrap(),
            default_profile(&root, Provider::ChatGpt)
        );
        assert!(legacy_at(&home.join("other-workspace"), &home, Provider::ChatGpt).is_none());
        bind(&root, Provider::ChatGpt, &old).unwrap();
        assert_eq!(
            profile(&root, Provider::ChatGpt).unwrap(),
            fs::canonicalize(&old).unwrap()
        );
        assert!(legacy_at(&root, &home, Provider::ChatGpt).is_none());
        assert_eq!(
            fs::read(old.join("connection.json")).unwrap(),
            b"synthetic-not-a-token"
        );
        fs::remove_dir_all(&home).unwrap();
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
        list(&root, None, &mut out).unwrap();
        assert!(!String::from_utf8_lossy(&out).contains("synthetic-not-a-token"));
        fs::remove_dir_all(&root).unwrap();
    }
}
