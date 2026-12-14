//! Native launch menu. No persistent catalog, account discovery, secret
//! import, implicit login, fallback or history transfer. One selected owner
//! is handed directly to the existing text TUI.
use std::{
    io::{self, BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Provider {
    Offline,
    ChatGpt,
    Claude,
    Copilot,
    Quick,
}

impl Provider {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "1" => Some(Self::Offline),
            "2" => Some(Self::ChatGpt),
            "3" => Some(Self::Claude),
            "4" => Some(Self::Copilot),
            "5" => Some(Self::Quick),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Offline => "Offline",
            Self::ChatGpt => "ChatGPT plan",
            Self::Claude => "Claude metered API",
            Self::Copilot => "GitHub Copilot",
            Self::Quick => "Amazon Quick",
        }
    }

    fn blocked(self) -> Option<&'static str> {
        match self {
            Self::Offline => None,
            Self::ChatGpt if cfg!(feature = "chatgpt-plan") => None,
            Self::Claude if cfg!(feature = "claude-api") => None,
            Self::Copilot => Some("inference endpoint and entitlement not qualified"),
            Self::Quick => Some("authorized corporate inference transport not qualified"),
            _ => Some("provider not compiled in"),
        }
    }
}

const INPUT_LIMIT: usize = 4096;
#[cfg(any(feature = "chatgpt-plan", feature = "claude-api", test))]
const PAGE: usize = 20;

// A bounded cooked-line baseline, before entering the existing raw TUI.
// EOF and explicit cancellation never imply confirmation.
fn ask(input: &mut impl BufRead, out: &mut impl Write, prompt: &str) -> io::Result<Option<String>> {
    write!(out, "{prompt}")?;
    out.flush()?;
    let mut bytes = Vec::new();
    let n = io::Read::take(&mut *input, (INPUT_LIMIT + 2) as u64).read_until(b'\n', &mut bytes)?;
    if n == 0 {
        return Ok(None);
    }
    if bytes.last() != Some(&b'\n') || n > INPUT_LIMIT + 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "incomplete or oversized launcher input",
        ));
    }
    bytes.pop();
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid UTF-8 launcher input"))?;
    if text.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "control character in launcher input",
        ));
    }
    Ok(Some(text))
}

fn path_input(
    input: &mut impl BufRead,
    out: &mut impl Write,
    prompt: &str,
) -> io::Result<Option<PathBuf>> {
    let Some(value) = ask(input, out, prompt)? else {
        return Ok(None);
    };
    if value.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(PathBuf::from(value)))
}

#[derive(Debug, Eq, PartialEq)]
struct Session {
    path: PathBuf,
    reopen: bool,
}

fn session(input: &mut impl BufRead, out: &mut impl Write) -> io::Result<Option<Session>> {
    let Some(mode) = ask(input, out, "Session: 1 New, 2 Open existing, Enter Back: ")? else {
        return Ok(None);
    };
    let reopen = match mode.as_str() {
        "1" => false,
        "2" => true,
        _ => return Ok(None),
    };
    let Some(path) = path_input(
        input,
        out,
        "Journal path (absolute or relative; Enter Back): ",
    )?
    else {
        return Ok(None);
    };
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if reopen && meta.is_file() => {}
        Err(e) if !reopen && e.kind() == io::ErrorKind::NotFound => {}
        Ok(_) if !reopen => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "journal already exists",
            ));
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "select a regular journal file, not a symlink",
            ));
        }
        Err(e) => return Err(e),
    }
    Ok(Some(Session { path, reopen }))
}

fn consent(
    input: &mut impl BufRead,
    out: &mut impl Write,
    provider: Provider,
    profile: &Path,
    session: &Session,
) -> io::Result<bool> {
    if !session.reopen {
        return Ok(true);
    }
    // V1 has no trustworthy provider/account provenance. Require explicit
    // consent for *every* reopen with a remote provider; do not infer identity.
    writeln!(out, "Existing journal: {:?}", session.path)?;
    writeln!(
        out,
        "Destination: {} / profile {:?}",
        provider.label(),
        profile
    )?;
    writeln!(
        out,
        "Completed turns may be sent with new prompts. Journal origin is not verified. Do not share confidential history without authorization."
    )?;
    Ok(ask(
        input,
        out,
        "Type SEND HISTORY to authorize this session, or Enter Back: ",
    )?
    .as_deref()
        == Some("SEND HISTORY"))
}

#[cfg(any(feature = "chatgpt-plan", feature = "claude-api", test))]
fn model_picker(
    input: &mut impl BufRead,
    out: &mut impl Write,
    choices: &ovvu::provider_wire::ModelChoices,
) -> io::Result<Option<usize>> {
    if choices.is_empty() {
        return Err(io::Error::other("no models available"));
    }
    let mut first = 0;
    loop {
        let end = (first + PAGE).min(choices.len());
        writeln!(out, "\nModels {}–{} of {}", first + 1, end, choices.len())?;
        for i in first..end {
            writeln!(
                out,
                "{:>4}. {}",
                i + 1,
                choices.get(i).expect("catalog index").escape_debug()
            )?;
        }
        let Some(value) = ask(input, out, "Model number, n Next, p Previous, Enter Back: ")? else {
            return Ok(None);
        };
        match value.as_str() {
            "" => return Ok(None),
            "n" if end < choices.len() => first = end,
            "p" => first = first.saturating_sub(PAGE),
            _ => {
                if let Ok(index) = value.parse::<usize>()
                    && (1..=choices.len()).contains(&index)
                {
                    return Ok(Some(index - 1));
                }
                writeln!(out, "Choose a listed model number.")?;
            }
        }
    }
}

#[cfg(any(feature = "chatgpt-plan", feature = "claude-api"))]
fn selected(provider: Provider, profile: &Path, session: &Session) -> io::Result<()> {
    // Drop buffered stdin/stdout locks before the raw terminal owns them.
    let choose = |choices: &ovvu::provider_wire::ModelChoices| {
        model_picker(&mut io::stdin().lock(), &mut io::stdout().lock(), choices)
    };
    match provider {
        #[cfg(feature = "chatgpt-plan")]
        Provider::ChatGpt => {
            if let Some(connection) =
                ovvu::chatgpt_plan::live::Connection::open_initial_picker(profile, choose)?
            {
                super::live_tui::run_connected(&session.path, profile, session.reopen, connection)?;
            }
        }
        #[cfg(feature = "claude-api")]
        Provider::Claude => {
            if let Some(connection) =
                ovvu::claude_api::Connection::open_initial_picker(profile, choose)?
            {
                super::live_tui::run_connected(&session.path, profile, session.reopen, connection)?;
            }
        }
        _ => return Err(io::Error::other("provider unavailable")),
    }
    Ok(())
}

pub(super) fn run() -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "launcher requires a terminal; use explicit ovvu commands for noninteractive work",
        ));
    }
    loop {
        let provider = {
            let mut input = io::stdin().lock();
            let mut out = io::stdout().lock();
            writeln!(out, "\nOVVU — choose provider")?;
            for (i, provider) in [
                Provider::Offline,
                Provider::ChatGpt,
                Provider::Claude,
                Provider::Copilot,
                Provider::Quick,
            ]
            .into_iter()
            .enumerate()
            {
                write!(out, "{}. {}", i + 1, provider.label())?;
                if let Some(reason) = provider.blocked() {
                    write!(out, " [blocked: {reason}]")?;
                }
                writeln!(out)?;
            }
            let Some(value) = ask(&mut input, &mut out, "Provider number, q Quit: ")? else {
                return Ok(());
            };
            if value == "q" || value.is_empty() {
                return Ok(());
            }
            let Some(provider) = Provider::parse(&value) else {
                continue;
            };
            if let Some(reason) = provider.blocked() {
                writeln!(out, "{}: {reason}", provider.label())?;
                continue;
            }
            provider
        };

        // No profile or journal opened until the operator explicitly chooses.
        let selection = (|| -> io::Result<Option<(Session, Option<PathBuf>)>> {
            let mut input = io::stdin().lock();
            let mut out = io::stdout().lock();
            let profile = if provider == Provider::Offline {
                None
            } else {
                writeln!(
                    out,
                    "Use a previously authorized private profile. ChatGPT: chatgpt-login; Claude: claude-login (workspace API key)."
                )?;
                let Some(profile) =
                    path_input(&mut input, &mut out, "Profile directory (Enter Back): ")?
                else {
                    return Ok(None);
                };
                if provider == Provider::Claude
                    && ask(
                        &mut input,
                        &mut out,
                        "Claude uses metered API credits. Type METERED to continue: ",
                    )?
                    .as_deref()
                        != Some("METERED")
                {
                    return Ok(None);
                }
                Some(profile)
            };
            let Some(session) = session(&mut input, &mut out)? else {
                return Ok(None);
            };
            if let Some(profile) = &profile
                && !consent(&mut input, &mut out, provider, profile, &session)?
            {
                return Ok(None);
            }
            writeln!(
                out,
                "Ctrl+Q returns here; submitted turns are saved. Unsent drafts are not saved."
            )?;
            out.flush()?;
            Ok(Some((session, profile)))
        })();
        let (session, profile) = match selection {
            Ok(Some(value)) => value,
            Ok(None) => continue,
            // Invalid/partial input is not reinterpreted as a new menu command.
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Err(e),
            Err(e) => {
                eprintln!("ovvu: {}", e.to_string().escape_debug());
                continue;
            }
        };
        let result = if let Some(profile) = profile {
            #[cfg(any(feature = "chatgpt-plan", feature = "claude-api"))]
            {
                selected(provider, &profile, &session)
            }
            #[cfg(not(any(feature = "chatgpt-plan", feature = "claude-api")))]
            {
                let _ = profile;
                Err(io::Error::other("provider unavailable"))
            }
        } else {
            super::live_tui::run::<super::live_provider::SelectedConnection>(
                &session.path,
                None,
                session.reopen,
            )
        };
        if let Err(e) = result {
            if e.kind() == io::ErrorKind::InvalidInput {
                return Err(e);
            }
            eprintln!("ovvu: {}", e.to_string().escape_debug());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn launcher_input_and_consent_are_explicit_and_bounded() {
        let mut out = Vec::new();
        assert_eq!(ask(&mut Cursor::new(b""), &mut out, "").unwrap(), None);
        assert!(ask(&mut Cursor::new(b"unfinished"), &mut out, "").is_err());
        assert!(ask(&mut Cursor::new(b"a\x1b\n"), &mut out, "").is_err());
        let oversized = format!("{}\n", "x".repeat(INPUT_LIMIT + 1));
        assert!(ask(&mut Cursor::new(oversized), &mut out, "").is_err());
        let session = Session {
            path: "old.journal".into(),
            reopen: true,
        };
        for input in ["", "\n", "yes\n", "SEND HISTORY \n", "send history\n"] {
            assert!(
                !consent(
                    &mut Cursor::new(input),
                    &mut out,
                    Provider::ChatGpt,
                    Path::new("profile"),
                    &session
                )
                .unwrap()
            );
        }
        assert!(
            consent(
                &mut Cursor::new("SEND HISTORY\n"),
                &mut out,
                Provider::ChatGpt,
                Path::new("profile"),
                &session
            )
            .unwrap()
        );
        assert!(Provider::Copilot.blocked().is_some());
        assert!(Provider::Quick.blocked().is_some());
    }

    #[test]
    fn model_menu_selects_exact_index_and_cancel_does_not_select() {
        let mut choices = ovvu::provider_wire::ModelChoices::default();
        for i in 0..45 {
            choices.push(&format!("model-{i}")).unwrap();
        }
        let mut out = Vec::new();
        assert_eq!(
            model_picker(&mut Cursor::new("n\nn\np\n45\n"), &mut out, &choices).unwrap(),
            Some(44)
        );
        assert_eq!(
            model_picker(&mut Cursor::new("\n"), &mut out, &choices).unwrap(),
            None
        );
        assert_eq!(
            model_picker(&mut Cursor::new("46\n0\n\n"), &mut out, &choices).unwrap(),
            None
        );
        assert!(model_picker(&mut Cursor::new("\n"), &mut out, &Default::default()).is_err());
    }
}
