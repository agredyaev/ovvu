#[cfg(all(unix, not(feature = "fixtures")))]
mod auto_route;
#[cfg(feature = "fixtures")]
mod delegation;
#[cfg(feature = "fixtures")]
mod fixture_tui;
mod keys;
#[cfg(all(unix, not(feature = "fixtures")))]
mod launcher;
#[cfg(any(
    not(feature = "fixtures"),
    all(unix, any(feature = "chatgpt-plan", feature = "claude-api"))
))]
mod live_provider;
#[cfg(any(
    not(feature = "fixtures"),
    all(unix, any(feature = "chatgpt-plan", feature = "claude-api"))
))]
mod live_tui;
#[cfg(feature = "fixtures")]
mod mock_run;
mod terminal;
mod tui_view;
#[cfg(all(unix, feature = "self-update", not(feature = "fixtures")))]
mod updater;

#[cfg(all(unix, feature = "fixtures"))]
use fixture_tui::fixture_stdio;
#[cfg(feature = "fixtures")]
use fixture_tui::{InputMode, chat, edit_mock, mock};
use tui_view::paint_chrome;
#[cfg(feature = "fixtures")]
use tui_view::{Shell, conversation_region, editor_footer, editor_header, editor_replay};

use ovvu::{
    catalog::Catalog,
    composer::{self, Editor},
    journal::{self, Journal, Kind, MAX_PAYLOAD},
    matrix::{Screen, Style},
    mcp::Rpc,
    mcp_http::LoopbackHttp,
    runtime::{Phase, Runtime, SessionId},
    transcript::{Detail, Transcript},
    viewport::Viewport,
};
use std::{
    io::{self, Read, Write},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(any(feature = "fixtures", all(test, unix, feature = "chatgpt-plan")))]
use ovvu::runtime::Outcome;
#[cfg(feature = "fixtures")]
use ovvu::runtime::ProviderEvent;
#[cfg(feature = "fixtures")]
use ovvu::{
    provider::{Model, Step},
    runtime::ToolCallId,
};
#[cfg(feature = "fixtures")]
use std::io::BufRead;

fn usage() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        #[cfg(feature = "fixtures")]
        "usage: ovvu init|recover|read <journal> | append <journal> user|assistant|note (text via stdin) | search <journal> <query> | mock <new-journal> allow|deny|cancel | chat <new-journal> [--skill <root> <name>] (offline mock only) | mcp-list <loopback-port> | view|frame <journal> [width rows] | tui-mock <new-journal> allow|deny|cancel | tui-edit|tui-keys <journal> [width rows [--open]] | tui|tui-fixture <journal> [--open] | tui-keys-fixture <journal> [width rows [--open]]",
        #[cfg(not(feature = "fixtures"))]
        "usage: ovvu [auth [list [provider] | login <chatgpt|claude> | help]] | auto [list | allow <provider> | deny <provider> | evidence <json-file>] | init|recover|read <journal> | append <journal> user|assistant|note | search <journal> <query> | mcp-list <loopback-port> | view|frame <journal> [width rows] | tui <journal> [--open] (offline editor) | tui-chatgpt <journal> <profile> <model> [--open] | tui-claude <journal> <profile> <model> [--open] (metered API) | chatgpt-memory <new-journal> <profile> <model> <memory-root> | chatgpt-transport-bench <profile> <model> <pairs-per-arm> (chatgpt-plan feature)",
    )
}
#[cfg(all(unix, any(feature = "chatgpt-plan", feature = "claude-api")))]
fn provider_tui_args(
    args: &mut impl Iterator<Item = String>,
) -> io::Result<(String, String, bool)> {
    let profile = args.next().ok_or_else(usage)?;
    let model = args.next().ok_or_else(usage)?;
    let reopen = match args.next().as_deref() {
        None => false,
        Some("--open") if args.next().is_none() => true,
        _ => return Err(usage()),
    };
    Ok((profile, model, reopen))
}

fn run() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        #[cfg(all(unix, not(feature = "fixtures")))]
        return launcher::run();
        #[cfg(not(all(unix, not(feature = "fixtures"))))]
        return Err(usage());
    };
    if matches!(command.as_str(), "--version" | "-V") {
        if args.next().is_some() {
            return Err(usage());
        }
        println!("ovvu {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if matches!(command.as_str(), "--help" | "-h") {
        if args.next().is_some() {
            return Err(usage());
        }
        println!("ovvu {}\n{}", env!("CARGO_PKG_VERSION"), usage());
        #[cfg(all(unix, feature = "self-update", not(feature = "fixtures")))]
        println!("       ovvu update [--repo OWNER/REPO]");
        return Ok(());
    }
    #[cfg(all(unix, feature = "fixtures"))]
    if command == "fixture-stdio" && args.next().is_none() {
        return fixture_stdio();
    }
    #[cfg(all(unix, not(feature = "fixtures")))]
    if command == "auto" {
        return launcher::auto(args);
    }
    #[cfg(all(unix, not(feature = "fixtures")))]
    if command == "auth" {
        return launcher::auth(args);
    }
    #[cfg(all(unix, feature = "self-update", not(feature = "fixtures")))]
    if command == "update" {
        return updater::run(args);
    }
    #[cfg(all(unix, not(feature = "fixtures")))]
    if command == "mcp" {
        return launcher::mcp(args);
    }
    let path = args.next().ok_or_else(usage)?;
    if command == "mcp-list" {
        if args.next().is_some() {
            return Err(usage());
        }
        let port = path.parse::<u16>().map_err(|_| usage())?;
        let http = LoopbackHttp::new(port, Duration::from_secs(10))?;
        let mut rpc = Rpc::default();
        let mut catalog = Catalog::default();
        http.discover(&mut rpc, &mut catalog, "local")?;
        let mut out = io::BufWriter::new(io::stdout().lock());
        for i in 0..catalog.len() {
            writeln!(
                out,
                "{:?} {:?}",
                catalog.name(i).unwrap_or_default(),
                catalog.description(i).unwrap_or_default()
            )?;
        }
        out.flush()?;
        return Ok(());
    }
    let path = Path::new(&path);
    match command.as_str() {
        #[cfg(unix)]
        "sessions-list" if args.next().is_none() => {
            let result = ovvu::memory::Scope::open(path)?.list()?;
            serde_json::to_writer(io::stdout().lock(), &result).map_err(io::Error::other)?;
            println!();
        }
        #[cfg(unix)]
        "sessions-search" => {
            let query = args.next().ok_or_else(usage)?;
            if args.next().is_some() {
                return Err(usage());
            }
            let result = ovvu::memory::Scope::open(path)?.search(&query)?;
            serde_json::to_writer(io::stdout().lock(), &result).map_err(io::Error::other)?;
            println!();
        }
        #[cfg(unix)]
        "sessions-read" => {
            let name = args.next().ok_or_else(usage)?;
            let first = args
                .next()
                .ok_or_else(usage)?
                .parse()
                .map_err(|_| usage())?;
            let count = args
                .next()
                .ok_or_else(usage)?
                .parse()
                .map_err(|_| usage())?;
            if args.next().is_some() {
                return Err(usage());
            }
            let result = ovvu::memory::Scope::open(path)?.read(&name, first, count)?;
            serde_json::to_writer(io::stdout().lock(), &result).map_err(io::Error::other)?;
            println!();
        }
        #[cfg(all(unix, feature = "claude-api"))]
        "claude-test" => {
            let model = args.next().ok_or_else(usage)?;
            if args.next().is_some() {
                return Err(usage());
            }
            ovvu::claude_api::test(path, &model)?;
        }
        #[cfg(all(unix, feature = "claude-api"))]
        "claude-login" if args.next().is_none() => ovvu::claude_api::login(path)?,
        #[cfg(all(unix, feature = "claude-api"))]
        "claude-models" if args.next().is_none() => ovvu::claude_api::models(path)?,
        #[cfg(all(unix, feature = "copilot-direct"))]
        "copilot-login" => {
            let client = args.next().ok_or_else(usage)?;
            if args.next().is_some() {
                return Err(usage());
            }
            ovvu::copilot_direct::login(path, &client)?;
        }
        #[cfg(all(unix, feature = "chatgpt-plan"))]
        "chatgpt-login" if args.next().is_none() => ovvu::chatgpt_plan::live::login(path)?,
        #[cfg(all(unix, feature = "chatgpt-plan"))]
        "chatgpt-models" if args.next().is_none() => ovvu::chatgpt_plan::live::list(path)?,
        #[cfg(all(unix, feature = "chatgpt-plan"))]
        "chatgpt-memory" => {
            let profile = args.next().ok_or_else(usage)?;
            let model = args.next().ok_or_else(usage)?;
            let root = args.next().ok_or_else(usage)?;
            if args.next().is_some() {
                return Err(usage());
            }
            ovvu::chatgpt_plan::live::memory_test(
                path,
                Path::new(&profile),
                &model,
                Path::new(&root),
            )?;
        }
        #[cfg(all(unix, feature = "chatgpt-plan"))]
        "chatgpt-transport-bench" => {
            let model = args.next().ok_or_else(usage)?;
            let pairs: usize = args
                .next()
                .ok_or_else(usage)?
                .parse()
                .map_err(|_| usage())?;
            if args.next().is_some() {
                return Err(usage());
            }
            ovvu::chatgpt_plan::live::transport_bench(path, &model, pairs)?;
        }
        #[cfg(all(unix, feature = "chatgpt-plan"))]
        "chatgpt-test" => {
            let model = args.next().ok_or_else(usage)?;
            if args.next().is_some() {
                return Err(usage());
            }
            ovvu::chatgpt_plan::live::test(path, &model)?;
        }
        #[cfg(all(unix, feature = "chatgpt-plan"))]
        "tui-chatgpt" => {
            let (profile, model, reopen) = provider_tui_args(&mut args)?;
            live_tui::run::<live_provider::SelectedConnection>(
                path,
                Some((Path::new(&profile), &model)),
                reopen,
            )?;
        }
        #[cfg(all(unix, feature = "claude-api"))]
        "tui-claude" => {
            let (profile, model, reopen) = provider_tui_args(&mut args)?;
            live_tui::run::<ovvu::claude_api::Connection>(
                path,
                Some((Path::new(&profile), &model)),
                reopen,
            )?;
        }
        "init" if args.next().is_none() => {
            Journal::create(path)?;
        }
        "recover" if args.next().is_none() => {
            Journal::open(path, true)?;
        }
        #[cfg(feature = "fixtures")]
        "mock" | "tui-mock" => {
            let decision = args.next().ok_or_else(usage)?;
            if args.next().is_some() {
                return Err(usage());
            }
            if command == "mock" {
                mock(path, &decision, |_, _| Ok(()))?;
            } else {
                let mut screen = Screen::new(80, 24)?;
                let mut transcript = Transcript::default();
                paint_chrome(&mut screen, "Scripted mock | no live effects");
                let mut out = io::BufWriter::new(io::stdout().lock());
                mock(path, &decision, |kind, text| {
                    transcript.push(&mut screen, kind, text);
                    screen.draw(&mut out)?;
                    Ok(())
                })?;
            }
        }
        #[cfg(not(feature = "fixtures"))]
        "tui" => {
            let reopen = match args.next().as_deref() {
                None => false,
                Some("--open") => true,
                _ => return Err(usage()),
            };
            if args.next().is_some() {
                return Err(usage());
            }
            live_tui::run::<live_provider::SelectedConnection>(path, None, reopen)?;
        }
        #[cfg(feature = "fixtures")]
        "tui" | "tui-fixture" => {
            let reopen = match args.next().as_deref() {
                None => false,
                Some("--open") => true,
                _ => return Err(usage()),
            };
            if args.next().is_some() {
                return Err(usage());
            }
            let (width, rows) = terminal::Terminal::size()?;
            let _terminal = terminal::Terminal::enter()?;
            edit_mock(
                path,
                (width, rows, InputMode::Terminal),
                (reopen, command == "tui-fixture"),
                &mut io::empty(),
                &mut io::BufWriter::new(io::stdout().lock()),
            )?;
        }
        #[cfg(feature = "fixtures")]
        "tui-edit" | "tui-keys" | "tui-keys-fixture" => {
            let (width, rows) = match args.next() {
                None => (80, 24),
                Some(w) => (
                    w.parse::<usize>().map_err(|_| usage())?,
                    args.next()
                        .ok_or_else(usage)?
                        .parse::<usize>()
                        .map_err(|_| usage())?,
                ),
            };
            let reopen = match args.next().as_deref() {
                None => false,
                Some("--open") => true,
                _ => return Err(usage()),
            };
            if args.next().is_some() {
                return Err(usage());
            }
            edit_mock(
                path,
                (
                    width,
                    rows,
                    if command != "tui-edit" {
                        InputMode::Keys
                    } else {
                        InputMode::Script
                    },
                ),
                (reopen, command == "tui-keys-fixture"),
                &mut io::stdin().lock(),
                &mut io::BufWriter::new(io::stdout().lock()),
            )?;
        }
        #[cfg(feature = "fixtures")]
        "chat" => {
            let selection = match args.next() {
                None => None,
                Some(flag) if flag == "--skill" => {
                    let root = args.next().ok_or_else(usage)?;
                    let name = args.next().ok_or_else(usage)?;
                    if args.next().is_some() {
                        return Err(usage());
                    }
                    Some((root, name))
                }
                _ => return Err(usage()),
            };
            let skill = selection
                .as_ref()
                .map(|(root, name)| (Path::new(root), name.as_str()));
            chat(
                path,
                skill,
                &mut io::stdin().lock(),
                &mut io::stdout().lock(),
            )?;
        }
        "append" => {
            let kind = Kind::parse(&args.next().ok_or_else(usage)?)?;
            if args.next().is_some() {
                return Err(usage());
            }
            let mut text = String::new();
            io::stdin()
                .take((MAX_PAYLOAD + 1) as u64)
                .read_to_string(&mut text)?;
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_millis();
            let ts = u64::try_from(ts).map_err(io::Error::other)?;
            let seq = Journal::open(path, false)?.append(kind, ts, &text)?;
            println!("{seq}");
        }
        "view" | "frame" => {
            let (width, rows) = match args.next() {
                None => (80, 20),
                Some(width) => (
                    width.parse::<usize>().map_err(|_| usage())?,
                    args.next()
                        .ok_or_else(usage)?
                        .parse::<usize>()
                        .map_err(|_| usage())?,
                ),
            };
            if args.next().is_some() {
                return Err(usage());
            }
            let mut out = terminal::output();
            if command == "frame" {
                let mut screen = Screen::new(width, rows)?;
                let mut transcript = Transcript::default();
                paint_chrome(&mut screen, "Read-only journal preview");
                transcript.replay(&mut screen, (1, rows - 1, 0, width), Detail::Full, |f| {
                    journal::visit(path, f)
                })?;
                screen.draw(&mut out)?;
            } else {
                let mut viewport = Viewport::new(width, rows)?;
                journal::visit(path, |event| {
                    viewport.push(event);
                    Ok(())
                })?;
                viewport.write(&mut out)?;
            }
            out.flush()?;
        }
        "read" | "search" => {
            let query = if command == "search" {
                Some(args.next().ok_or_else(usage)?)
            } else {
                None
            };
            if args.next().is_some() {
                return Err(usage());
            }
            let mut out = terminal::output();
            journal::visit(path, |e| {
                if query.as_ref().is_none_or(|q| e.text.contains(q)) {
                    // Debug escaping prevents untrusted journal text from emitting terminal escapes.
                    writeln!(
                        out,
                        "{} {} {:?} {:?}",
                        e.sequence, e.timestamp_ms, e.kind, e.text
                    )?;
                }
                Ok(())
            })?;
            out.flush()?;
        }
        _ => return Err(usage()),
    }
    Ok(())
}
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ovvu: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
