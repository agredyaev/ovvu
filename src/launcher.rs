//! Application-owned auth configuration and native entry. Credentials remain
//! in adapter-owned private profiles; this stores only explicit path bindings.
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
    create_dir(root)?;
    let temp = root.join(format!(".profile-{}", nonce()?));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        f.write_all(value.as_bytes())?;
        f.sync_all()?;
        // Never follow the destination; rename replaces only its directory entry.
        fs::rename(&temp, binding(root, provider))?;
        fs::File::open(root)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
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

pub(super) fn run() -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "launcher requires a terminal; use explicit ovvu commands for noninteractive work",
        ));
    }
    let root = root()?;
    create_dir(&root)?;
    let sessions = root.join("sessions");
    create_dir(&sessions)?;
    let path = sessions.join(format!("session-{}.bin", nonce()?));
    super::live_tui::run_managed(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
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
