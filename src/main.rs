#[cfg(all(unix, not(feature = "fixtures")))]
mod auto_route;
#[cfg(feature = "fixtures")]
mod delegation;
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
#[cfg(all(test, feature = "fixtures"))]
mod tui_tests;
#[cfg(all(unix, feature = "self-update", not(feature = "fixtures")))]
mod updater;

use ovvu::{
    catalog::Catalog,
    composer::{self, Editor},
    journal::{self, Journal, Kind, MAX_PAYLOAD},
    matrix::{Screen, Style},
    mcp::Rpc,
    mcp_http::LoopbackHttp,
    runtime::{Phase, Runtime, SessionId},
    transcript::{Detail, HistoryPage, Transcript},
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

// A deterministic offline driver of the actual public core API.
// Synthetic server only. Value is confined to this mock fixture, not the client codec.
#[cfg(feature = "fixtures")]
fn mock_exchange(request: &[u8], response: &mut Vec<u8>) -> io::Result<()> {
    use serde_json::{Value, json};
    let req: Value = serde_json::from_slice(request).map_err(io::Error::other)?;
    let result = match req["method"].as_str() {
        Some("tools/list") => {
            json!({"tools":[{"name":"echo","description":"Synthetic echo","inputSchema":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}}]})
        }
        Some("tools/call") if req["params"]["name"] == "echo" => {
            let text = req["params"]["arguments"]["text"]
                .as_str()
                .filter(|text| matches!(*text, "hello" | "verify" | "summary"))
                .ok_or_else(|| io::Error::other("unexpected synthetic echo argument"))?;
            if req["params"]["arguments"] != json!({"text": text}) {
                return Err(io::Error::other("unexpected synthetic echo argument shape"));
            }
            json!({"content":[{"type":"text","text":text}]})
        }
        _ => return Err(io::Error::other("unexpected synthetic MCP request")),
    };
    serde_json::to_writer(
        response,
        &json!({"jsonrpc":"2.0","id":req["id"],"result":result}),
    )
    .map_err(io::Error::other)
}

#[cfg(feature = "fixtures")]
fn mock_catalog(rpc: &mut Rpc) -> io::Result<Catalog> {
    let mut catalog = Catalog::default();
    rpc.discover(&mut catalog, "mock", mock_exchange)?;
    Ok(catalog)
}

#[derive(Clone, Copy)]
#[cfg(feature = "fixtures")]
enum Decision {
    Allow,
    Deny,
    Cancel,
}

#[cfg(feature = "fixtures")]
fn mock_turn(
    r: &mut Runtime,
    s: SessionId,
    catalog: &Catalog,
    rpc: &mut Rpc,
    input: (Model, &str, Step),
    mut choose: impl FnMut(&str) -> io::Result<Decision>,
    mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
) -> io::Result<Outcome> {
    use mock_run::{MockRun, Pulse};
    let (model, prompt, step) = input;
    let mut run = MockRun::begin(r, s, model, prompt, step, &mut observe)?;
    loop {
        match run.advance(r, (catalog, rpc), mock_exchange, &mut observe)? {
            Pulse::Advanced => {}
            Pulse::Permission(call) => {
                let shown = r.pending_action(call)?;
                match choose(&shown) {
                    Ok(choice) => run.decide(r, call, &shown, choice, &mut observe)?,
                    Err(error) => {
                        run.cancel(r, &mut observe)?;
                        run.advance(r, (catalog, rpc), mock_exchange, &mut observe)?;
                        return Err(error);
                    }
                }
            }
            Pulse::Finished(outcome) => return Ok(outcome),
        }
    }
}

// Explicit local mock delegation. The root comes from the user's original
// journal location, never from a provider request or a child name.
#[cfg(feature = "fixtures")]
fn delegation_root(path: &Path) -> io::Result<std::path::PathBuf> {
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()?;
    let metadata = root.metadata()?;
    if !metadata.is_dir() {
        return Err(io::Error::other("delegation root is not a directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other(
                "delegation requires a private journal directory (0700)",
            ));
        }
    }
    #[cfg(not(unix))]
    return Err(io::Error::other(
        "private delegation root is not qualified on this platform",
    ));
    #[cfg(unix)]
    Ok(root)
}

#[cfg(feature = "fixtures")]
fn delegate_mock(
    r: &mut Runtime,
    parent: SessionId,
    input: (Model, &str, &Path, &str, &str),
    mut choose: impl FnMut(&str) -> io::Result<Decision>,
    mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
) -> io::Result<(Outcome, Option<SessionId>)> {
    let (model, prompt, root, name, spawn) = input;
    let t = r.submit(parent, 1, prompt, |_, _| Ok(()))?;
    observe(Kind::TurnStarted, prompt)?;
    let delta = "# Delegate\n- Start a separate local synthetic child.";
    r.receive(t, 2, ProviderEvent::Delta(delta))?;
    observe(Kind::TextDelta, delta)?;
    let mut stamp = 3;
    let mut child = None;
    let read = format!(r#"session.read: {{"journal":"{name}"}}"#);
    for action in [spawn, read.as_str()] {
        let call = r
            .receive(t, stamp, ProviderEvent::ToolRequest(action))?
            .ok_or_else(|| io::Error::other("missing delegation request"))?;
        let shown = r.pending_action(call)?;
        observe(Kind::ToolRequested, &shown)?;
        let choice = choose(&shown);
        match choice {
            Ok(Decision::Allow) => {
                if let Some(id) = child {
                    r.approve_tool(call, stamp + 1, &shown, |_, _| Ok(()))?;
                    let mut result = String::new();
                    match r.read_child(parent, id, name, &mut result) {
                        Ok(Some(Kind::TurnCompleted)) => {}
                        outcome => {
                            r.receive(t, stamp + 2, ProviderEvent::Lost)?;
                            return Err(outcome.err().unwrap_or_else(|| {
                                io::Error::other("child outcome not completed")
                            }));
                        }
                    }
                    r.tool_result(call, stamp + 2, &result, |_, _| Ok(()))?;
                    observe(Kind::ToolApproved, "")?;
                    observe(Kind::ToolResult, &result)?;
                } else {
                    let (id, ct, receipt) =
                        r.spawn_child(call, stamp + 1, &shown, root, |_, _| Ok(()))?;
                    r.tool_result(call, stamp + 2, &receipt, |_, _| Ok(()))?;
                    observe(Kind::ToolApproved, "")?;
                    observe(Kind::ToolResult, &receipt)?;
                    // Child has its own durable turn. No parent history is copied.
                    r.receive(ct, stamp + 3, ProviderEvent::Delta(model.first_delta()))?;
                    r.receive(
                        ct,
                        stamp + 4,
                        ProviderEvent::Delta(
                            "\nSynthetic child completed. No external files inspected.",
                        ),
                    )?;
                    r.receive(ct, stamp + 5, ProviderEvent::Terminal(Outcome::Completed))?;
                    child = Some(id);
                }
            }
            Ok(Decision::Deny) => {
                r.deny_tool(call, stamp + 1, |_| Ok(()))?;
                observe(Kind::ToolDenied, "")?;
                let delta = "Delegation stopped: permission denied.";
                r.receive(t, stamp + 2, ProviderEvent::Delta(delta))?;
                observe(Kind::TextDelta, delta)?;
                r.receive(t, stamp + 3, ProviderEvent::Terminal(Outcome::Completed))?;
                observe(Kind::TurnCompleted, "")?;
                return Ok((Outcome::Completed, child));
            }
            _ => {
                r.cancel(t, stamp + 1, |_| Ok(()))?;
                r.receive(t, stamp + 2, ProviderEvent::Terminal(Outcome::Cancelled))?;
                observe(Kind::CancelRequested, "")?;
                observe(Kind::TurnCancelled, "")?;
                choice?;
                return Ok((Outcome::Cancelled, child));
            }
        }
        stamp += 6;
    }
    let delta = "Delegation completed: child result received.";
    r.receive(t, stamp, ProviderEvent::Delta(delta))?;
    observe(Kind::TextDelta, delta)?;
    r.receive(t, stamp + 1, ProviderEvent::Terminal(Outcome::Completed))?;
    observe(Kind::TurnCompleted, "")?;
    Ok((Outcome::Completed, child))
}

#[cfg(feature = "fixtures")]
fn parse_decision(decision: &str) -> io::Result<Decision> {
    match decision {
        "allow" => Ok(Decision::Allow),
        "deny" => Ok(Decision::Deny),
        "cancel" => Ok(Decision::Cancel),
        _ => Err(usage()),
    }
}

#[cfg(feature = "fixtures")]
fn mock(
    path: &Path,
    decision: &str,
    observe: impl FnMut(Kind, &str) -> io::Result<()>,
) -> io::Result<()> {
    let decision = parse_decision(decision)?;
    let mut rpc = Rpc::default();
    let catalog = mock_catalog(&mut rpc)?;
    let mut r = Runtime::default();
    let s = r.create(path)?;
    mock_turn(
        &mut r,
        s,
        &catalog,
        &mut rpc,
        (Model::Generic, "synthetic prompt", Step::Single),
        |_| Ok(decision),
        observe,
    )?;
    r.close(s)
}

// Cooked terminal mode: no terminal mode mutation, raw escape handling,
// full-screen renderer, event queue or retained transcript.
#[cfg(feature = "fixtures")]
fn input_line(input: &mut impl BufRead, scratch: &mut String) -> io::Result<bool> {
    const MAX_LINE: u64 = 4096;
    scratch.clear();
    let count = input.take(MAX_LINE + 1).read_line(scratch)?;
    if count == 0 {
        return Ok(false);
    }
    if count as u64 > MAX_LINE || !scratch.ends_with('\n') {
        scratch.clear();
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "oversized or incomplete input line",
        ));
    }
    scratch.pop();
    if scratch.ends_with('\r') {
        scratch.pop();
    }
    Ok(true)
}

#[cfg(feature = "fixtures")]
fn chat(
    path: &Path,
    skill: Option<(&Path, &str)>,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut rpc = Rpc::default();
    let mut catalog = mock_catalog(&mut rpc)?;
    // One explicit selection, no role registry or runtime state. Read the
    // selected text before creating a journal, then snapshot it at submission.
    let mut instructions = String::new();
    if let Some((root, name)) = skill {
        catalog.discover_skills(root, &mut instructions)?;
        catalog.load_skill(root, name, &mut instructions)?;
    }
    let mut r = Runtime::default();
    let s = r.create(path)?;
    let mut prompt = String::new();
    let mut answer = String::new();
    writeln!(out, "OVVU | offline mock | :quit to exit")?;
    if let Some((_, name)) = skill {
        writeln!(out, "Selected skill: {name:?}")?;
    }
    let mut initial_skill = skill.map(|(_, name)| name);
    loop {
        write!(out, "You > ")?;
        out.flush()?;
        if !input_line(input, &mut prompt)? || prompt == ":quit" {
            break;
        }
        if prompt.trim().is_empty() {
            continue;
        }
        // The first submitted prompt carries the exact selected skill bytes,
        // not just a mutable path. Subsequent turns remain ordinary prompts.
        // This is a mock prompt envelope, not a provider-specific system role.
        if let Some(name) = initial_skill.take() {
            #[derive(serde::Serialize)]
            struct Initial<'a> {
                skill: &'a str,
                instructions: &'a str,
                prompt: &'a str,
            }
            prompt = serde_json::to_string(&Initial {
                skill: name,
                instructions: &instructions,
                prompt: &prompt,
            })
            .map_err(io::Error::other)?;
            // No retained second copy after the first submission.
            instructions = String::new();
        }
        let outcome = mock_turn(
            &mut r,
            s,
            &catalog,
            &mut rpc,
            (Model::Generic, &prompt, Step::Single),
            |shown| {
                // Escaped display, including control characters. No untrusted
                // action text can emit terminal escape sequences.
                writeln!(out, "\nPermission required: {:?}", shown)?;
                write!(out, "[y] Allow once  [n] Deny  [c] Cancel > ")?;
                out.flush()?;
                if !input_line(input, &mut answer)? {
                    return Ok(Decision::Cancel);
                }
                match answer.as_str() {
                    "y" => Ok(Decision::Allow),
                    "n" => Ok(Decision::Deny),
                    "c" => Ok(Decision::Cancel),
                    _ => {
                        writeln!(out, "\nInvalid response; cancelling without execution.")?;
                        Ok(Decision::Cancel)
                    }
                }
            },
            |_, _| Ok(()),
        )?;
        writeln!(out, "\nMock outcome: {outcome:?}")?;
    }
    r.close(s)
}

fn paint_chrome(screen: &mut Screen, footer: &str) {
    let (width, rows) = screen.size();
    screen.paint(0, 0, "OVVU", Style::Accent);
    if width >= 25 {
        screen.paint(0, width - 15, "OFFLINE PREVIEW", Style::Muted);
    }
    screen.paint(rows - 1, 0, footer, Style::Muted);
}

// UI navigation is a projection of live Runtime handles. No second registry.
#[cfg(feature = "fixtures")]
fn navigate(runtime: &Runtime, active: SessionId, command: &str) -> io::Result<SessionId> {
    if command == "next-session" {
        return runtime
            .sessions()
            .find(|s| s.number() > active.number())
            .or_else(|| runtime.sessions().next())
            .ok_or_else(usage);
    }
    if command == "prev-session" {
        return runtime
            .sessions()
            .take_while(|s| s.number() < active.number())
            .last()
            .or_else(|| runtime.sessions().last())
            .ok_or_else(usage);
    }
    let number = command
        .strip_prefix("select ")
        .ok_or_else(usage)?
        .parse::<usize>()
        .map_err(|_| usage())?;
    runtime
        .sessions()
        .find(|s| s.number() == number)
        .ok_or_else(usage)
}

fn editor_footer(screen: &mut Screen, message: &str, style: Style) {
    let row = screen.size().1 - 1;
    screen.clear_row(row);
    let pad = composer::padding(screen.size().0);
    screen.paint(row, pad, message, style);
}

fn editor_status(screen: &mut Screen, runtime: &Runtime, active: SessionId) -> io::Result<()> {
    let phase = runtime.phase(active)?;
    let message = match phase {
        Phase::Idle => "Scripted editor | Idle | no live effects",
        Phase::Running => "Scripted editor | Running",
        Phase::AwaitingApproval => "Scripted editor | Awaiting approval",
        Phase::ToolRunning => "Scripted editor | Tool running",
        Phase::Cancelling => "Scripted editor | Cancelling",
        Phase::Unresolved => "Scripted editor | Unresolved",
    };
    editor_footer(
        screen,
        message,
        if phase == Phase::Unresolved {
            Style::Warning
        } else {
            Style::Muted
        },
    );
    Ok(())
}

// UI-only filename labels. Slot numbers distinguish identical names.
// Slots are not closed/reused until this shell exits.
#[derive(Default)]
struct Shell {
    #[cfg(feature = "fixtures")]
    labels: Vec<[u8; 24]>,
    #[cfg(not(feature = "fixtures"))]
    label: [u8; 24],
    detail: Detail,
}

impl Shell {
    fn remember(&mut self, id: SessionId, name: &str) {
        let mut label = [0; 24];
        let mut chars = name.chars();
        for b in &mut label {
            let Some(c) = chars.next() else {
                break;
            };
            *b = if c.is_ascii_graphic() || c == ' ' {
                c as u8
            } else {
                b'?'
            };
        }
        if chars.next().is_some() {
            label[21..].copy_from_slice(b"...");
        }
        #[cfg(feature = "fixtures")]
        {
            let i = id.number() - 1;
            if self.labels.len() <= i {
                self.labels.resize(i + 1, [0; 24]);
            }
            self.labels[i] = label;
        }
        #[cfg(not(feature = "fixtures"))]
        {
            let _ = id;
            self.label = label;
        }
    }
    fn path(&mut self, id: SessionId, path: &Path) {
        self.remember(
            id,
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Untitled"),
        );
    }
    fn label(&self, id: SessionId) -> &str {
        #[cfg(feature = "fixtures")]
        let label = self.labels.get(id.number() - 1);
        #[cfg(not(feature = "fixtures"))]
        let label = {
            let _ = id;
            Some(&self.label)
        };
        label
            .map(|b| {
                let end = b.iter().position(|&x| x == 0).unwrap_or(b.len());
                std::str::from_utf8(&b[..end]).expect("ASCII label")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or("Untitled")
    }
}

fn editor_header(screen: &mut Screen, runtime: &Runtime, active: SessionId, shell: &Shell) {
    let (width, rows) = screen.size();
    let top = composer::conversation_top(rows, shell.detail == Detail::Compact);
    let header_row = usize::from(top > 1);
    screen.clear_row(header_row);
    let count = runtime.sessions().count();
    let pad = composer::padding(width);
    if shell.detail == Detail::Compact {
        screen.paint(header_row, pad, "ovvu", Style::Heading);
        let col = pad + 6;
        let label = shell.label(active);
        // Keep the session identity even when several journals share a name.
        if count > 1 {
            let mut slot = [0u8; 8];
            let mut output = io::Cursor::new(&mut slot[..]);
            write!(&mut output, "S{}/{}", active.number(), count).expect("bounded session label");
            let len = output.position() as usize;
            let slot = std::str::from_utf8(&slot[..len]).expect("ASCII slot");
            let right = (width - pad).saturating_sub(slot.len());
            screen.paint(header_row, right, slot, Style::Muted);
            let room = right.saturating_sub(col + 2);
            screen.paint(
                header_row,
                col,
                &label[..label.len().min(room)],
                Style::Muted,
            );
        } else {
            let room = (width - pad).saturating_sub(col);
            screen.paint(
                header_row,
                col,
                &label[..label.len().min(room)],
                Style::Muted,
            );
        }
        return;
    }
    let header = format!("OVVU S{}/{}", active.number(), count);
    screen.paint(0, pad, &header, Style::Heading);
    let hint = "^S Sessions";
    let right = if width >= 40 {
        screen.paint(0, width - pad - hint.len(), hint, Style::Muted);
        width - pad - hint.len()
    } else {
        width
    };
    let room = right.saturating_sub(pad + header.len() + 3);
    if room > 0 {
        let label = shell.label(active);
        screen.paint(
            0,
            pad + header.len() + 2,
            &label[..label.len().min(room)],
            Style::Normal,
        );
    }
}

// Readable prose measure; full diagnostics retain the entire width.
// Even right boundaries share no packed style byte with the unused region.
fn text_width(width: usize, detail: Detail) -> usize {
    if detail == Detail::Compact {
        width.min(88)
    } else {
        width
    }
}

// Derive a single region used by live, history and replay. Even boundaries
// keep packed style bytes disjoint from the surrounding chrome.
fn conversation_region(screen: &Screen, detail: Detail) -> (usize, usize, usize, usize) {
    let (width, rows) = screen.size();
    let left = composer::padding(width);
    let room = width - 2 * left;
    let edge = text_width(if left == 0 { room } else { room & !1 }, detail);
    (
        composer::conversation_top(rows, detail == Detail::Compact),
        composer::transcript_bottom(rows),
        left,
        edge,
    )
}

fn editor_replay(
    screen: &mut Screen,
    transcript: &mut Transcript,
    runtime: &mut Runtime,
    active: SessionId,
    shell: &Shell,
) -> io::Result<()> {
    editor_replay_with(screen, transcript, runtime, active, shell, |runtime, f| {
        runtime.visit(active, f)
    })
}

fn editor_replay_with(
    screen: &mut Screen,
    transcript: &mut Transcript,
    runtime: &mut Runtime,
    active: SessionId,
    shell: &Shell,
    visit: impl FnOnce(
        &mut Runtime,
        &mut dyn FnMut(journal::Event<'_>) -> io::Result<()>,
    ) -> io::Result<u64>,
) -> io::Result<()> {
    screen.clear();
    let region = conversation_region(screen, shell.detail);
    editor_header(screen, runtime, active, shell);
    if shell.detail == Detail::Full {
        composer::divider(screen, "");
    }
    editor_status(screen, runtime, active)?;
    *transcript = Transcript::default();
    transcript.replay(screen, region, shell.detail, |f| visit(runtime, f))?;
    // Preserve the pending token when resuming an adjacent live delta.
    // Terminal/incomplete recovered histories are final read-only views.
    if !matches!(runtime.phase(active)?, Phase::Running | Phase::Cancelling) {
        transcript.finish(screen, region, shell.detail);
    }
    Ok(())
}

// Read-only historical projection. Explicit navigation may scan twice,
// but neither typing nor idle redraw scans the journal.
#[cfg(feature = "fixtures")]
fn editor_history(
    screen: &mut Screen,
    transcript: &mut Transcript,
    runtime: &mut Runtime,
    active: SessionId,
    shell: &Shell,
    requested: u64,
) -> io::Result<u64> {
    if requested == 0 {
        editor_replay(screen, transcript, runtime, active, shell)?;
        return Ok(0);
    }
    let mut tail = 0;
    let first = editor_history_at(screen, transcript, runtime, active, shell, |latest| {
        tail = latest;
        latest.saturating_sub(requested)
    })?;
    Ok(if first == 0 { 0 } else { tail - first })
}

// Return absolute first logical row, or zero for following the live tail.
fn editor_history_at(
    screen: &mut Screen,
    transcript: &mut Transcript,
    runtime: &mut Runtime,
    active: SessionId,
    shell: &Shell,
    select: impl FnOnce(u64) -> u64,
) -> io::Result<u64> {
    let region = conversation_region(screen, shell.detail);
    let height = (region.1 - region.0) as u64;
    let total = {
        let mut count = HistoryPage::new_region(screen, region, u64::MAX);
        runtime.visit(active, |event| {
            count.push_detail(event.kind, event.text, shell.detail);
            Ok(())
        })?;
        count.finish(shell.detail);
        count.rows()
    };
    let latest = total.saturating_sub(height) + 1;
    let first = select(latest).clamp(1, latest);
    if first == latest {
        editor_replay(screen, transcript, runtime, active, shell)?;
        return Ok(0);
    }
    screen.clear();
    editor_header(screen, runtime, active, shell);
    if shell.detail == Detail::Full {
        composer::divider(screen, "");
    }
    let mut page = HistoryPage::new_region(screen, region, first);
    runtime.visit(active, |event| {
        page.push_detail(event.kind, event.text, shell.detail);
        Ok(())
    })?;
    page.finish(shell.detail);
    Ok(first)
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg(feature = "fixtures")]
enum InputMode {
    Script,
    Keys,
    Terminal,
}

#[cfg(feature = "fixtures")]
fn read_key(
    input: &mut impl BufRead,
    scratch: &mut String,
    mode: InputMode,
) -> io::Result<Option<keys::Key>> {
    if mode == InputMode::Terminal {
        keys::read_with(&mut terminal::Terminal::read_byte, scratch)
    } else {
        keys::read(input, scratch)
    }
}

#[cfg(feature = "fixtures")]
fn modal_key(
    screen: &Screen,
    input: &mut impl BufRead,
    scratch: &mut String,
    mode: InputMode,
) -> io::Result<Option<keys::Key>> {
    let key = read_key(input, scratch, mode)?;
    if mode == InputMode::Terminal && terminal::Terminal::size().ok() != Some(screen.size()) {
        return Ok(Some(keys::Key::Cancel));
    }
    Ok(key)
}

// Fit complete actions, not a string clipped in the middle of a shortcut.
// The model is the control closest to the composer; session navigation
// stays in the header. The rest of the chrome is secondary.
#[cfg(feature = "fixtures")]
fn footer_actions(room: usize, detail: Detail) -> &'static str {
    if detail == Detail::Compact {
        return ["Ctrl+P Commands", "^P Commands", "^P"]
            .into_iter()
            .find(|s| s.len() <= room)
            .unwrap_or("");
    }
    let full = "Ctrl+K Model  Ctrl+P Commands  Ctrl+T Compact  Enter Send";
    let medium = "^K Model  ^P Commands  ^T Compact  Enter";
    [
        full,
        medium,
        "^K Model  ^P Cmds  Enter",
        "^K Model  Enter",
        "^K Model",
        "",
    ]
    .into_iter()
    .find(|s| s.len() <= room)
    .unwrap_or("")
}

#[cfg(feature = "fixtures")]
fn key_footer(
    screen: &mut Screen,
    runtime: &Runtime,
    active: SessionId,
    mode: InputMode,
    detail: Detail,
    model: Model,
    history: u64,
) -> io::Result<()> {
    let phase = runtime.phase(active)?;
    let (width, rows) = screen.size();
    let row = rows - 1;
    screen.clear_row(row);
    let name = model.name();
    let pad = composer::padding(width);
    screen.paint(row, pad, name, Style::Heading);
    screen.paint(row, pad + name.len(), " / mock", Style::Muted);
    let col = pad + name.len() + 9;
    let room = (width - pad).saturating_sub(col);
    let hint = if phase == Phase::Unresolved {
        "Unresolved"
    } else if phase == Phase::Running {
        if room >= 19 {
            "Running | ^G Cancel"
        } else if room >= 13 {
            "Run ^G Cancel"
        } else {
            "Running"
        }
    } else if phase == Phase::Cancelling {
        "Cancelling"
    } else if phase == Phase::ToolRunning {
        "Tool running"
    } else if phase != Phase::Idle {
        "Awaiting approval"
    } else if history != 0 {
        if room >= 36 {
            "History | PgUp/PgDn | Ctrl+End Latest"
        } else {
            "History | ^End"
        }
    } else if mode == InputMode::Script {
        "Scripted editor | Idle | no live effects"
    } else {
        footer_actions(room, detail)
    };
    // Place secondary actions at the right edge when space permits.
    screen.paint(
        row,
        col.max((width - pad).saturating_sub(hint.len())),
        hint,
        if phase == Phase::Unresolved {
            Style::Warning
        } else {
            Style::Muted
        },
    );
    Ok(())
}

// Modal actions use the existing composer area and one transient selection.
// No overlay buffer, widget tree or palette registry.
#[cfg(feature = "fixtures")]
const COMMANDS: [(&str, &str); 18] = [
    ("Model: Copilot", "model copilot"),
    ("Model: Claude", "model claude"),
    ("Model: Codex", "model codex"),
    ("Model: Amazon Quick", "model quick"),
    ("Next session", "next-session"),
    ("Previous session", "prev-session"),
    ("New session", "new "),
    ("Open journal", "open "),
    ("Clear draft", "clear"),
    ("Run multi-step agent", "agent ask"),
    ("Delegate child (local)", "delegate "),
    ("History: previous page", "history-up"),
    ("History: next page", "history-down"),
    ("History: latest message", "history-latest"),
    ("Toggle tool details", "details"),
    ("Choose model", "models"),
    ("Sessions", "sessions"),
    ("Quit", "quit"),
];

#[cfg(feature = "fixtures")]
fn path_entry(
    screen: &mut Screen,
    input: &mut impl BufRead,
    out: &mut impl Write,
    scratch: &mut String,
    prefix: &str,
    (mode, pump): (InputMode, &mut impl FnMut(&mut Screen) -> io::Result<()>),
) -> io::Result<()> {
    // Only allocated while explicitly choosing a path, not per session.
    let mut path = String::new();
    loop {
        pump(screen)?;
        let (width, rows) = screen.size();
        let top = composer::top(rows);
        let pad = composer::padding(width);
        composer::divider(screen, "Journal");
        screen.clear_row(top);
        screen.clear_row(top + 1);
        screen.clear_row(top + 2);
        screen.paint(
            top,
            pad,
            match prefix {
                "new " => "New journal path",
                "delegate " => "Child name (a-z, 0-9, hyphen)",
                _ => "Open journal path",
            },
            Style::Heading,
        );
        screen.paint(top + 1, pad, "> ", Style::Muted);
        let start = path.len().saturating_sub(width - 2 * pad - 3);
        screen.paint(top + 1, pad + 2, &path[start..], Style::Normal);
        editor_footer(screen, "Enter Confirm  Ctrl+G Back", Style::Muted);
        screen.draw(out)?;
        match modal_key(screen, input, scratch, mode)? {
            Some(keys::Key::Text(b)) if path.len() < 4096 => path.push(char::from(b)),
            Some(keys::Key::Backspace) => {
                path.pop();
            }
            Some(keys::Key::Paste)
                if scratch.is_ascii()
                    && !scratch.contains('\n')
                    && path.len() + scratch.len() <= 4096 =>
            {
                path.push_str(scratch)
            }
            Some(keys::Key::Enter) if !path.is_empty() => {
                scratch.clear();
                scratch.push_str(prefix);
                scratch.push_str(&path);
                return Ok(());
            }
            Some(keys::Key::Cancel) => {
                scratch.clear();
                return Ok(());
            }
            Some(keys::Key::Quit) | None => {
                scratch.clear();
                scratch.push_str("quit");
                return Ok(());
            }
            _ => {}
        }
    }
}

// Filter against the static command labels; never retain a result list.
#[cfg(feature = "fixtures")]
fn matching_commands(query: &[u8]) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
    COMMANDS.into_iter().filter(move |(label, _)| {
        query.is_empty()
            || label
                .as_bytes()
                .windows(query.len())
                .any(|part| part.eq_ignore_ascii_case(query))
    })
}

#[cfg(feature = "fixtures")]
fn palette(
    screen: &mut Screen,
    input: &mut impl BufRead,
    out: &mut impl Write,
    scratch: &mut String,
    model: Model,
    (mode, pump): (InputMode, &mut impl FnMut(&mut Screen) -> io::Result<()>),
) -> io::Result<()> {
    // The filter lives only while the palette is open. No heap allocation.
    let mut query = [0u8; 32];
    let mut len = 0;
    let mut selected = Model::CHOICES.iter().position(|m| *m == model).unwrap_or(0);
    loop {
        pump(screen)?;
        let (width, rows) = screen.size();
        let pad = composer::padding(width);
        composer::divider(screen, "Commands");
        let top = composer::top(rows);
        let count = matching_commands(&query[..len]).count();
        let height = if len == 0 { 3 } else { 2 };
        let first = selected.saturating_sub(1).min(count.saturating_sub(height));
        for row in top..top + 3 {
            screen.clear_row(row);
        }
        if len != 0 {
            screen.paint(top, pad, "Find: ", Style::Muted);
            screen.paint(
                top,
                pad + 6,
                std::str::from_utf8(&query[..len]).expect("ASCII filter"),
                Style::Normal,
            );
        }
        let start = top + usize::from(len != 0);
        if count == 0 {
            screen.paint(start, pad, "No matching commands", Style::Muted);
        }
        for (i, (label, _)) in matching_commands(&query[..len])
            .skip(first)
            .take(height)
            .enumerate()
        {
            let active = first + i == selected;
            let style = if active {
                Style::Selected
            } else {
                Style::Normal
            };
            screen.paint(start + i, pad, if active { "> " } else { "  " }, style);
            screen.paint(start + i, pad + 2, label, style);
        }
        editor_footer(
            screen,
            if width - 2 * pad >= 39 {
                "Type to filter  Up/Down  Enter  Esc Back"
            } else {
                "Filter  Up/Down  Enter  Esc Back"
            },
            Style::Muted,
        );
        screen.draw(out)?;
        match modal_key(screen, input, scratch, mode)? {
            Some(keys::Key::Text(b)) if len < query.len() => {
                query[len] = b;
                len += 1;
                selected = 0;
            }
            Some(keys::Key::Backspace) if len != 0 => {
                len -= 1;
                selected = 0;
            }
            Some(keys::Key::Up) if count != 0 => selected = (selected + count - 1) % count,
            Some(keys::Key::Down) if count != 0 => selected = (selected + 1) % count,
            Some(keys::Key::Enter) if count != 0 => {
                let cmd = matching_commands(&query[..len])
                    .nth(selected)
                    .expect("selection invariant")
                    .1;
                if matches!(cmd, "new " | "open " | "delegate ") {
                    return path_entry(screen, input, out, scratch, cmd, (mode, pump));
                }
                scratch.clear();
                scratch.push_str(cmd);
                return Ok(());
            }
            Some(keys::Key::Cancel | keys::Key::Palette) => {
                scratch.clear();
                return Ok(());
            }
            Some(keys::Key::Quit) | None => {
                scratch.clear();
                scratch.push_str("quit");
                return Ok(());
            }
            _ => {}
        }
    }
}

// Modal model picker reuses the composer; no permanent list or model cache.
#[cfg(feature = "fixtures")]
fn model_picker(
    screen: &mut Screen,
    input: &mut impl BufRead,
    out: &mut impl Write,
    scratch: &mut String,
    (mode, pump): (InputMode, &mut impl FnMut(&mut Screen) -> io::Result<()>),
    model: Model,
) -> io::Result<Model> {
    let mut selected = Model::CHOICES.iter().position(|m| *m == model).unwrap_or(0);
    loop {
        pump(screen)?;
        let (width, rows) = screen.size();
        let pad = composer::padding(width);
        composer::divider(screen, "Models");
        let top = composer::top(rows);
        let first = selected.saturating_sub(1).min(Model::CHOICES.len() - 3);
        for (i, choice) in Model::CHOICES[first..first + 3].iter().enumerate() {
            screen.clear_row(top + i);
            let style = if first + i == selected {
                Style::Selected
            } else {
                Style::Normal
            };
            screen.paint(
                top + i,
                pad,
                if first + i == selected { "> " } else { "  " },
                style,
            );
            screen.paint(top + i, pad + 2, choice.name(), style);
            if *choice == model {
                screen.paint(
                    top + i,
                    pad + choice.name().len() + 4,
                    "(current)",
                    Style::Muted,
                );
            }
        }
        editor_footer(
            screen,
            if width - 2 * pad >= 39 {
                "Select model (mock) | Up/Down Enter Esc"
            } else {
                "Up/Down Model  Enter  Esc Back"
            },
            Style::Muted,
        );
        screen.draw(out)?;
        match modal_key(screen, input, scratch, mode)? {
            Some(keys::Key::Up) => {
                selected = (selected + Model::CHOICES.len() - 1) % Model::CHOICES.len()
            }
            Some(keys::Key::Down) => selected = (selected + 1) % Model::CHOICES.len(),
            Some(keys::Key::Enter) => return Ok(Model::CHOICES[selected]),
            Some(keys::Key::Cancel | keys::Key::ModelPicker) => {
                scratch.clear();
                return Ok(model);
            }
            Some(keys::Key::Quit) | None => {
                scratch.clear();
                scratch.push_str("quit");
                return Ok(model);
            }
            _ => {}
        }
    }
}

// Temporary left drawer, with a read-only reflow of the active conversation
// alongside it on wide displays. The normal live transcript is restored by
// the caller. Only a selected slot is retained while this modal is open.
#[cfg(feature = "fixtures")]
fn session_drawer(
    screen: &mut Screen,
    runtime: &mut Runtime,
    (active, shell): (SessionId, &Shell),
    input: &mut impl BufRead,
    out: &mut impl Write,
    input_mode: (&mut String, InputMode),
    jobs: (&mut ActiveRuns, &Catalog, &mut Rpc),
) -> io::Result<SessionId> {
    let (scratch, mode) = input_mode;
    let (runs, catalog, rpc) = jobs;
    let (width, rows) = screen.size();
    let left = if width >= 80 { 30 } else { width };
    let pad = composer::padding(width);
    let preview_left = left + 4;
    let bottom = composer::transcript_bottom(rows);
    screen.clear();
    let edge = if left < width {
        text_width((width - preview_left - pad) & !1, shell.detail)
    } else {
        0
    };
    let mut preview = Transcript::default();
    if left < width {
        runtime.visit(active, |event| {
            preview.push_offset(
                screen,
                (1, bottom, preview_left, edge),
                event.kind,
                event.text,
                shell.detail,
            );
            Ok(())
        })?;
        if !matches!(runtime.phase(active)?, Phase::Running | Phase::Cancelling) {
            preview.finish(screen, (1, bottom, preview_left, edge), shell.detail);
        }
        screen.paint(0, preview_left, shell.label(active), Style::Heading);
        screen.vertical_rule(left, 0, rows - 2);
    }
    let count = runtime.sessions().count();
    let mut selected = runtime
        .sessions()
        .position(|id| id == active)
        .expect("active slot");
    let visible = rows - 4;
    loop {
        // The drawer remains interactive during synthetic progress. Offscreen
        // sessions only update their derived phase; preview receives events
        // for its own session without rescanning the journal.
        runs.sweep(
            runtime,
            catalog,
            rpc,
            (active, mode == InputMode::Keys),
            |kind, text| {
                if left < width {
                    preview.push_offset(
                        screen,
                        (1, bottom, preview_left, edge),
                        kind,
                        text,
                        shell.detail,
                    );
                }
                Ok(())
            },
        )?;
        for row in 0..rows - 2 {
            // Bound the drawer writes; never touch the reflowed conversation.
            screen.paint(
                row,
                0,
                &"                                        "[..left.min(40)],
                Style::Normal,
            );
        }
        screen.paint(0, pad, "Sessions", Style::Heading);
        let first = selected
            .saturating_sub(visible / 2)
            .min(count.saturating_sub(visible));
        for (i, id) in runtime.sessions().skip(first).take(visible).enumerate() {
            let style = if first + i == selected {
                Style::Selected
            } else {
                Style::Normal
            };
            let prefix = format!(
                "{} {} ",
                if first + i == selected { ">" } else { " " },
                id.number()
            );
            screen.paint(i + 2, pad, &prefix, style);
            let label = shell.label(id);
            let status = match runtime.phase(id)? {
                Phase::Idle => "",
                Phase::Running if runs.waiting_child(id) => "wait",
                Phase::Running => "run",
                Phase::AwaitingApproval => "ask",
                Phase::ToolRunning => "tool",
                Phase::Cancelling => "stop",
                Phase::Unresolved => "lost",
            };
            let end = left.saturating_sub(2);
            let room = end.saturating_sub(
                pad + prefix.len()
                    + if status.is_empty() {
                        0
                    } else {
                        status.len() + 1
                    },
            );
            if !status.is_empty() {
                screen.paint(
                    i + 2,
                    end - status.len(),
                    status,
                    if status == "ask" || status == "lost" {
                        Style::Warning
                    } else {
                        Style::Muted
                    },
                );
            }
            screen.paint(
                i + 2,
                pad + prefix.len(),
                &label[..label.len().min(room)],
                style,
            );
        }
        screen.clear_row(rows - 2);
        screen.horizontal_rule(rows - 2, pad, width - pad);
        editor_footer(screen, "Up/Down Select  Enter Open  Esc Back", Style::Muted);
        screen.draw(out)?;
        let key = read_key(input, scratch, mode)?;
        if mode == InputMode::Terminal && terminal::Terminal::size().ok() != Some(screen.size()) {
            return Ok(active);
        }
        match key {
            Some(keys::Key::Up) => selected = (selected + count - 1) % count,
            Some(keys::Key::Down) => selected = (selected + 1) % count,
            Some(keys::Key::Enter) => {
                return Ok(runtime.sessions().nth(selected).expect("selection"));
            }
            Some(keys::Key::Cancel | keys::Key::Sessions) => {
                scratch.clear();
                return Ok(active);
            }
            Some(keys::Key::Quit) | None => {
                scratch.clear();
                scratch.push_str("quit");
                return Ok(active);
            }
            _ => {}
        }
    }
}

#[cfg(feature = "fixtures")]
fn key_command(
    screen: &mut Screen,
    input: &mut impl BufRead,
    out: &mut impl Write,
    scratch: &mut String,
    model: Model,
    (mode, phase, pump): (
        InputMode,
        Phase,
        &mut impl FnMut(&mut Screen) -> io::Result<()>,
    ),
) -> io::Result<bool> {
    use keys::Key::*;
    let Some(key) = read_key(input, scratch, mode)? else {
        return Ok(false);
    };
    if matches!(
        phase,
        Phase::Running | Phase::AwaitingApproval | Phase::ToolRunning | Phase::Cancelling
    ) {
        let command = match key {
            Text(b'y') if phase == Phase::AwaitingApproval => "approve",
            Text(b'n') if phase == Phase::AwaitingApproval => "deny",
            Text(b'c') if phase == Phase::AwaitingApproval => "cancel-run",
            Cancel => "cancel-run",
            Quit => "quit",
            Idle => "idle",
            Next => "next-session",
            Prev => "prev-session",
            Sessions => "sessions",
            New | Open => {
                path_entry(
                    screen,
                    input,
                    out,
                    scratch,
                    if key == New { "new " } else { "open " },
                    (mode, pump),
                )?;
                return Ok(true);
            }
            _ => "",
        };
        scratch.clear();
        scratch.push_str(command);
        return Ok(true);
    }
    let command = match key {
        Text(b) => {
            scratch.push_str("insert ");
            scratch.push(char::from(b));
            return Ok(true);
        }
        Paste | Unicode => {
            scratch.insert_str(0, "insert ");
            return Ok(true);
        }
        Palette => {
            palette(screen, input, out, scratch, model, (mode, pump))?;
            return Ok(true);
        }
        New | Open => {
            path_entry(
                screen,
                input,
                out,
                scratch,
                if key == New { "new " } else { "open " },
                (mode, pump),
            )?;
            return Ok(true);
        }
        Enter => "submit ask",
        Newline => "newline",
        Left => "left",
        Right => "right",
        Up => "up",
        Down => "down",
        Home => "home",
        End => "end",
        PageUp | WheelUp => "history-up",
        PageDown | WheelDown => "history-down",
        Latest => "history-latest",
        Details => "details",
        ModelPicker => "models",
        Sessions => "sessions",
        Delete => "delete",
        Backspace => "backspace",
        Next => "next-session",
        Prev => "prev-session",
        Clear => "clear",
        Quit => "quit",
        Idle => "idle",
        _ => "",
    };
    scratch.push_str(command);
    Ok(true)
}

// Dense, lazy list of active synthetic continuations only. Each run owns
// its exact typed identity; no mirrored session registry or per-run screen.
#[derive(Default)]
#[cfg(feature = "fixtures")]
struct ActiveRuns(
    Vec<mock_run::MockRun>,
    Vec<delegation::Delegation>,
    #[cfg(unix)] Option<Box<ovvu::process::EndpointSlots>>,
);

#[cfg(feature = "fixtures")]
impl ActiveRuns {
    // Active continuations retain their ordinary bounded pulse. With
    // only cached owners left, derive the next deadline, never store it.
    fn idle_deadline(&self, runtime: &Runtime) -> Option<std::time::Instant> {
        let now = std::time::Instant::now();
        if !self.0.is_empty() || !self.1.is_empty() {
            return Some(now);
        }
        #[cfg(unix)]
        if let Some(slots) = self.2.as_ref() {
            return slots.idle_deadline(runtime, now);
        }
        let _ = runtime;
        None
    }

    #[cfg(unix)]
    fn enable_fixture(&mut self) {
        self.2 = Some(Box::default());
    }

    fn decide_mock(
        &mut self,
        runtime: &mut Runtime,
        codec: (&Catalog, &mut Rpc),
        permission: (ToolCallId, &str),
        decision: Decision,
        observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let (call, shown) = permission;
        #[cfg(unix)]
        if matches!(decision, Decision::Allow)
            && let Some(endpoints) = self.2.as_mut()
        {
            let run = self
                .0
                .iter_mut()
                .find(|r| r.session() == Some(call.turn().session()))
                .ok_or_else(|| io::Error::other("no mock continuation"))?;
            return run.admit_external(
                runtime,
                call,
                shown,
                |runtime, stamp| {
                    let deadline = std::time::Instant::now() + Duration::from_secs(5);
                    if endpoints.has_idle(call.turn().session()) {
                        endpoints.resume(runtime, call, stamp, shown, codec, deadline)
                    } else {
                        let mut command = std::process::Command::new(std::env::current_exe()?);
                        command.arg("fixture-stdio");
                        endpoints.launch(
                            runtime,
                            (call, stamp, shown),
                            (codec.0, codec.1, "mock"),
                            deadline,
                            &mut command,
                        )
                    }
                },
                observe,
            );
        }
        let _ = codec;
        self.get_mut(call.turn().session())
            .ok_or_else(|| io::Error::other("no mock continuation"))?
            .decide(runtime, call, shown, decision, observe)
    }

    fn cancel_mock(
        &mut self,
        runtime: &mut Runtime,
        id: SessionId,
        observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        #[cfg(unix)]
        if let Some((_, stamp)) = self.get(id).and_then(mock_run::MockRun::external) {
            let result = self
                .2
                .as_mut()
                .expect("external owner")
                .stop(runtime, id, stamp);
            // After local stop the durable approval remains unresolved.
            self.0.retain(|r| r.session() != Some(id));
            return result;
        }
        if let Some(run) = self.get_mut(id)
            && run.can_cancel()
        {
            run.cancel(runtime, observe)?;
        }
        Ok(())
    }

    #[cfg(unix)]
    fn pump_external(
        &mut self,
        runtime: &mut Runtime,
        rpc: &mut Rpc,
        selected: SessionId,
        observe: &mut impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<bool> {
        let Some(endpoints) = self.2.as_mut() else {
            return Ok(false);
        };
        // Temporary shared borrow of the canonical continuations for the
        // timestamp and result callbacks. No parallel access or copied map.
        let runs = std::cell::RefCell::new(&mut self.0);
        let mut changed = false;
        let mut cleanup = None;
        endpoints.sweep_with(
            runtime,
            rpc,
            std::time::Instant::now(),
            |id| {
                runs.borrow()
                    .iter()
                    .find(|r| r.session() == Some(id))
                    .and_then(mock_run::MockRun::external)
                    .map_or(0, |(_, stamp)| stamp)
            },
            |call, result| {
                let id = call.turn().session();
                let mut runs = runs.borrow_mut();
                let run = runs
                    .iter_mut()
                    .find(|r| r.session() == Some(id))
                    .ok_or_else(|| io::Error::other("missing external continuation"))?;
                run.external_result(call, result, |kind, text| {
                    if id == selected {
                        observe(kind, text)?;
                        changed = true;
                    }
                    Ok(())
                })
            },
            |_, kind, error| {
                if kind == ovvu::process::EndpointFailure::Cleanup && cleanup.is_none() {
                    cleanup = Some(error);
                }
            },
        );
        runs.borrow_mut().retain(|r| {
            let lost = r.external().is_some_and(|(call, _)| {
                !matches!(runtime.phase(call.turn().session()), Ok(Phase::ToolRunning))
            });
            if lost && r.session() == Some(selected) {
                changed = true;
            }
            !lost && r.session().is_some()
        });
        if let Some(error) = cleanup {
            return Err(error);
        }
        Ok(changed)
    }
    fn waiting_child(&self, id: SessionId) -> bool {
        self.1
            .iter()
            .any(|r| r.session() == Some(id) && r.waiting())
    }
    fn parent_mut(&mut self, id: SessionId) -> Option<&mut delegation::Delegation> {
        self.1.iter_mut().find(|r| r.session() == Some(id))
    }
    fn pending(&self, id: SessionId) -> Option<ToolCallId> {
        self.get(id)
            .and_then(mock_run::MockRun::pending)
            .map(|(call, _)| call)
            .or_else(|| {
                self.1
                    .iter()
                    .find(|r| r.session() == Some(id))
                    .and_then(delegation::Delegation::pending)
            })
    }
    fn start_delegation(
        &mut self,
        runtime: &mut Runtime,
        id: SessionId,
        input: (Model, &str, String, &str),
        observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.0.len() + self.1.len() >= ovvu::runtime::MAX_OPEN_SESSIONS
            || self.get(id).is_some()
            || self.parent_mut(id).is_some()
        {
            return Err(io::Error::other(
                "active continuation capacity or duplicate",
            ));
        }
        self.1.try_reserve(1).map_err(io::Error::other)?;
        self.1
            .push(delegation::Delegation::begin(runtime, id, input, observe)?);
        Ok(())
    }
    fn decide_parent(
        &mut self,
        runtime: &mut Runtime,
        session: SessionId,
        permission: (ToolCallId, &str),
        decision: Decision,
        (root, shell): (&Path, &mut Shell),
        observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let (call, shown) = permission;
        // Reserve before possible child creation. Runtime enforces the
        // actual slot limit; insertion into this run list needs no later growth.
        self.0.try_reserve(1).map_err(io::Error::other)?;
        let parent = self
            .1
            .iter_mut()
            .find(|r| r.session() == Some(session))
            .ok_or_else(|| io::Error::other("no delegation"))?;
        if let Some((id, child)) = parent.decide(runtime, call, shown, decision, root, observe)? {
            shell.remember(id, &format!("session-{}", parent.name()));
            self.0.push(child);
        }
        Ok(())
    }
    fn get(&self, id: SessionId) -> Option<&mock_run::MockRun> {
        self.0.iter().find(|r| r.session() == Some(id))
    }
    fn get_mut(&mut self, id: SessionId) -> Option<&mut mock_run::MockRun> {
        self.0.iter_mut().find(|r| r.session() == Some(id))
    }
    fn start(
        &mut self,
        runtime: &mut Runtime,
        id: SessionId,
        model: Model,
        prompt: &str,
        step: Step,
        observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.0.len() + self.1.len() >= ovvu::runtime::MAX_OPEN_SESSIONS
            || self.get(id).is_some()
            || self.parent_mut(id).is_some()
        {
            return Err(io::Error::other(
                "active continuation capacity or duplicate",
            ));
        }
        // Reserve before durable submit.
        self.0.try_reserve(1).map_err(io::Error::other)?;
        self.0.push(mock_run::MockRun::begin(
            runtime, id, model, prompt, step, observe,
        )?);
        Ok(())
    }
    fn project(
        &mut self,
        runtime: &mut Runtime,
        (catalog, rpc): (&Catalog, &mut Rpc),
        (session, drain, detail): (SessionId, bool, Detail),
        screen: &mut Screen,
        transcript: &mut Transcript,
    ) -> io::Result<bool> {
        let region = conversation_region(screen, detail);
        self.sweep(runtime, catalog, rpc, (session, drain), |kind, text| {
            transcript.push_offset(screen, region, kind, text, detail);
            Ok(())
        })
    }

    // One bounded sweep for native input; deterministic controlled input
    // drains runnable synthetic pulses before the next key, not while waiting.
    fn sweep(
        &mut self,
        runtime: &mut Runtime,
        catalog: &Catalog,
        rpc: &mut Rpc,
        (selected, drain): (SessionId, bool),
        mut observe: impl FnMut(Kind, &str) -> io::Result<()>,
    ) -> io::Result<bool> {
        let mut changed = false;
        #[cfg(unix)]
        let mut pressure_deadline = None;
        loop {
            #[cfg(unix)]
            {
                changed |= self.pump_external(runtime, rpc, selected, &mut observe)?;
            }
            let mut progressed = false;
            let mut i = 0;
            while i < self.0.len() {
                if !self.0[i].runnable() {
                    i += 1;
                    continue;
                }
                let session = self.0[i].session().expect("runnable continuation");
                let visible = session == selected;
                let pulse =
                    self.0[i].advance(runtime, (catalog, rpc), mock_exchange, |kind, text| {
                        if visible {
                            observe(kind, text)?;
                        }
                        Ok(())
                    })?;
                changed |= visible;
                progressed = true;
                if let mock_run::Pulse::Finished(outcome) = pulse {
                    for parent in &mut self.1 {
                        parent.child_finished(session, outcome);
                    }
                    self.0.swap_remove(i);
                } else {
                    i += 1;
                }
            }
            let mut i = 0;
            while i < self.1.len() {
                if self.1[i].finished() {
                    self.1.swap_remove(i);
                    continue;
                }
                if !self.1[i].runnable() {
                    i += 1;
                    continue;
                }
                let visible = self.1[i].session() == Some(selected);
                self.1[i].advance(runtime, |kind, text| {
                    if visible {
                        observe(kind, text)?;
                    }
                    Ok(())
                })?;
                changed |= visible;
                progressed = true;
                if self.1[i].finished() {
                    self.1.swap_remove(i);
                } else {
                    i += 1;
                }
            }
            #[cfg(unix)]
            {
                // A selected pending request may need a new endpoint.
                // Reuse is still session-scoped. Expire one idle owner only
                // under real pressure; the next ordinary sweep confirms reap.
                let pending = self
                    .get(selected)
                    .and_then(mock_run::MockRun::pending)
                    .is_some();
                let pressure = pending
                    && self
                        .2
                        .as_mut()
                        .is_some_and(|slots| slots.expire_for(selected, std::time::Instant::now()));
                let waiting = pressure
                    && drain
                    && std::time::Instant::now()
                        < *pressure_deadline.get_or_insert_with(|| {
                            std::time::Instant::now() + Duration::from_secs(3)
                        });
                if drain && (waiting || self.0.iter().any(|r| r.external().is_some())) {
                    // Only controlled fixtures drain finite work. Native mode
                    // never waits here. No implicit approval on cleanup.
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
            }
            if !drain || !progressed {
                return Ok(changed);
            }
        }
    }
    fn stop(&mut self, runtime: &mut Runtime, catalog: &Catalog, rpc: &mut Rpc) -> io::Result<()> {
        let mut error = None;
        #[cfg(unix)]
        if let Some(endpoints) = self.2.as_mut() {
            endpoints.stop_all(runtime, 0, |_, e| {
                if error.is_none() {
                    error = Some(e);
                }
            });
            self.0.retain(|r| r.external().is_none());
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while !endpoints.is_empty() && std::time::Instant::now() < deadline {
                endpoints.sweep(
                    runtime,
                    rpc,
                    (std::time::Instant::now(), 0),
                    |_, _| Err(io::Error::other("shutdown cannot dispatch")),
                    |_, _, e| {
                        if error.is_none() {
                            error = Some(e);
                        }
                    },
                );
                if error.is_some() {
                    break;
                }
                if !endpoints.is_empty() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            if !endpoints.is_empty() && error.is_none() {
                error = Some(io::Error::other("fixture cleanup deadline"));
            }
        }
        // A cleanup error must not suppress cancellation of unrelated runs.
        for parent in &mut self.1 {
            if let Err(e) = parent.stop(runtime)
                && error.is_none()
            {
                error = Some(e);
            }
        }
        self.1.clear();
        for run in &mut self.0 {
            if let Err(e) = run.stop(runtime, (catalog, rpc))
                && error.is_none()
            {
                error = Some(e);
            }
        }
        self.0.clear();
        error.map_or(Ok(()), Err)
    }
}

// Read and validate exact immutable synthetic action against the journal
// before displaying it. Permission keys are enabled only on this surface;
// no paste, navigation modal, or stale frame can authorize a different call.
#[cfg(feature = "fixtures")]
fn pending_surface(
    screen: &mut Screen,
    runtime: &mut Runtime,
    runs: &ActiveRuns,
    session: SessionId,
    editor: &Editor,
) -> io::Result<Option<(ToolCallId, String)>> {
    let Some(call) = runs.pending(session) else {
        if runs.waiting_child(session) {
            editor.hide(screen);
            editor_footer(screen, "Waiting for child | ^G Cancel", Style::Muted);
        }
        return Ok(None);
    };
    let shown = runtime.pending_action(call)?;
    let width = screen.size().0;
    if runs
        .get(session)
        .and_then(mock_run::MockRun::pending)
        .is_some_and(|(_, action)| shown != action)
        || shown.len() > width * 2
        || !shown.bytes().all(|b| (b' '..=b'~').contains(&b))
    {
        return Err(io::Error::other("pending action cannot be shown exactly"));
    }
    editor.hide(screen);
    composer::divider(screen, "Permission");
    let bottom = composer::top(screen.size().1);
    screen.paint(bottom, 0, "Approve tool once?", Style::Warning);
    let split = shown.len().min(width);
    screen.paint(bottom + 1, 0, &shown[..split], Style::Normal);
    if split < shown.len() {
        screen.paint(bottom + 2, 0, &shown[split..], Style::Normal);
    }
    editor_footer(screen, "y Allow n Deny c Cancel Tab Next", Style::Warning);
    Ok(Some((call, shown)))
}

// Shared normalized command loop for scripted and byte-key input.
#[cfg(feature = "fixtures")]
fn edit_mock(
    path: &Path,
    geometry: (usize, usize, InputMode),
    (reopen, fixture): (bool, bool),
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> io::Result<()> {
    #[cfg(not(unix))]
    if fixture {
        return Err(io::Error::other("fixture transport requires Unix"));
    }
    let (width, rows, mode) = geometry;
    if rows < 4 || (mode != InputMode::Script && (width < 40 || rows < 8)) {
        return Err(usage());
    }
    let mut screen = Screen::new(width, rows)?;
    let mut editor = Editor::default();
    let mut transcript = Transcript::default();
    let mut rpc = Rpc::default();
    let catalog = mock_catalog(&mut rpc)?;
    let mut runtime = Runtime::default();
    let mut session = if reopen {
        runtime.open(path)?
    } else if mode == InputMode::Script {
        runtime.create(path)?
    } else {
        runtime.create_draft(path)?
    };
    let mut model = Model::default();
    let mut shell = Shell::default();
    shell.path(session, path);
    if mode != InputMode::Script {
        shell.detail = Detail::Compact;
    }
    // Zero = live tail; nonzero = rows above tail, only for selected session.
    let mut history = 0u64;
    editor_replay(&mut screen, &mut transcript, &mut runtime, session, &shell)?;
    key_footer(
        &mut screen,
        &runtime,
        session,
        mode,
        shell.detail,
        model,
        history,
    )?;
    editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
    screen.draw(out)?;
    let mut command = String::new();
    let mut runs = ActiveRuns::default();
    #[cfg(unix)]
    if fixture {
        runs.enable_fixture();
    }
    // A displayed call is independent of the runtime's pending state:
    // warnings, failed navigation and modals may hide the approval surface.
    let mut displayed_permission = None;
    loop {
        let changed = runs.project(
            &mut runtime,
            (&catalog, &mut rpc),
            (session, mode == InputMode::Keys, shell.detail),
            &mut screen,
            &mut transcript,
        )?;
        let pending = runs.pending(session);
        if changed || pending != displayed_permission.as_ref().map(|(call, _)| *call) {
            if changed {
                history = 0;
            }
            key_footer(
                &mut screen,
                &runtime,
                session,
                mode,
                shell.detail,
                model,
                history,
            )?;
            editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
            let shown = pending_surface(&mut screen, &mut runtime, &runs, session, &editor)?;
            screen.draw(out)?;
            displayed_permission = shown;
        }
        let input_permission = displayed_permission.take();
        let more = if mode == InputMode::Script {
            input_line(input, &mut command)?
        } else if mode == InputMode::Terminal
            && !terminal::Terminal::wait_idle(screen.size(), runs.idle_deadline(&runtime))?
        {
            command.clear();
            command.push_str("idle");
            true
        } else {
            let phase = runtime.phase(session)?;
            let detail = shell.detail;
            let mut pump = |screen: &mut Screen| {
                runs.project(
                    &mut runtime,
                    (&catalog, &mut rpc),
                    (session, mode == InputMode::Keys, detail),
                    screen,
                    &mut transcript,
                )
                .map(|_| ())
            };
            match key_command(
                &mut screen,
                input,
                out,
                &mut command,
                model,
                (mode, phase, &mut pump),
            ) {
                Ok(more) => more,
                Err(error) => {
                    runs.stop(&mut runtime, &catalog, &mut rpc)?;
                    return Err(error);
                }
            }
        };
        if !more {
            break;
        }
        if command == "quit" {
            break;
        }
        if mode == InputMode::Terminal {
            let (w, h) = terminal::Terminal::size()?;
            if screen.size() != (w, h) {
                screen.resize(w, h)?;
                history = 0;
                editor_replay(&mut screen, &mut transcript, &mut runtime, session, &shell)?;
                if matches!(command.as_str(), "approve" | "deny") {
                    command.clear(); // old frame does not authorize on resize
                }
                if matches!(command.as_str(), "idle" | "submit ask" | "agent ask")
                    || command.starts_with("delegate ")
                {
                    command.clear();
                }
            } else if command == "idle" {
                // The exact frame has not changed on an idle poll.
                displayed_permission = input_permission;
                continue;
            }
        }
        // A single unsubmitted draft belongs to the selected session.
        // Never silently carry it into another journal or discard it.
        if matches!(command.as_str(), "approve" | "deny" | "cancel-run") {
            let region = conversation_region(&screen, shell.detail);
            let detail = shell.detail;
            let mut observe = |kind, text: &str| {
                transcript.push_offset(&mut screen, region, kind, text, detail);
                Ok(())
            };
            if runs.get(session).is_some() {
                let result = if command == "cancel-run" {
                    runs.cancel_mock(&mut runtime, session, &mut observe)
                } else if let Some((call, shown)) =
                    runs.get(session).and_then(mock_run::MockRun::pending)
                    && input_permission
                        .as_ref()
                        .is_some_and(|(id, action)| *id == call && action == shown)
                {
                    runs.decide_mock(
                        &mut runtime,
                        (&catalog, &mut rpc),
                        (call, shown),
                        if command == "approve" {
                            Decision::Allow
                        } else {
                            Decision::Deny
                        },
                        &mut observe,
                    )
                } else {
                    Ok(())
                };
                if let Err(error) = result {
                    if !fixture {
                        return Err(error);
                    }
                    // Rejected preflight preserves the pending action.
                    // Failed admission remains unresolved. Do not retry.
                    runs.0.retain(|r| r.session().is_some());
                    editor_footer(
                        &mut screen,
                        "Fixture operation rejected; inspect session",
                        Style::Warning,
                    );
                    editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
                    screen.draw(out)?;
                    continue;
                }
                history = 0;
            } else if runs.parent_mut(session).is_some() {
                if command == "cancel-run" {
                    runs.parent_mut(session)
                        .expect("parent")
                        .cancel(&mut runtime, &mut observe)?;
                } else if let Some((call, shown)) = input_permission.as_ref()
                    && runs.pending(session) == Some(*call)
                {
                    let root = delegation_root(path)?;
                    runs.decide_parent(
                        &mut runtime,
                        session,
                        (*call, shown),
                        if command == "approve" {
                            Decision::Allow
                        } else {
                            Decision::Deny
                        },
                        (&root, &mut shell),
                        &mut observe,
                    )?;
                    editor_header(&mut screen, &runtime, session, &shell);
                }
                history = 0;
            }
        } else if command == "models" && mode != InputMode::Script {
            let detail = shell.detail;
            let mut pump = |screen: &mut Screen| {
                runs.project(
                    &mut runtime,
                    (&catalog, &mut rpc),
                    (session, mode == InputMode::Keys, detail),
                    screen,
                    &mut transcript,
                )
                .map(|_| ())
            };
            model = match model_picker(
                &mut screen,
                input,
                out,
                &mut command,
                (mode, &mut pump),
                model,
            ) {
                Ok(selected) => selected,
                Err(error) => {
                    runs.stop(&mut runtime, &catalog, &mut rpc)?;
                    return Err(error);
                }
            };
            if command == "quit" {
                break;
            }
        } else if command == "sessions" && mode != InputMode::Script {
            let target = match session_drawer(
                &mut screen,
                &mut runtime,
                (session, &shell),
                input,
                out,
                (&mut command, mode),
                (&mut runs, &catalog, &mut rpc),
            ) {
                Ok(target) => target,
                Err(error) => {
                    runs.stop(&mut runtime, &catalog, &mut rpc)?;
                    return Err(error);
                }
            };
            if command == "quit" {
                break;
            }
            let blocked = target != session && !editor.text().is_empty();
            if !blocked && target != session {
                session = target;
                history = 0;
            }
            history = editor_history(
                &mut screen,
                &mut transcript,
                &mut runtime,
                session,
                &shell,
                history,
            )?;
            if blocked {
                editor_footer(
                    &mut screen,
                    "Clear or submit draft before switching",
                    Style::Warning,
                );
                editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
                screen.draw(out)?;
                continue;
            }
        } else if command == "details" {
            shell.detail = if shell.detail == Detail::Compact {
                Detail::Full
            } else {
                Detail::Compact
            };
            history = 0;
            editor_replay(&mut screen, &mut transcript, &mut runtime, session, &shell)?;
        } else if matches!(
            command.as_str(),
            "history-up" | "history-down" | "history-latest"
        ) {
            let region = conversation_region(&screen, shell.detail);
            let page = (region.1 - region.0) as u64;
            let requested = match command.as_str() {
                "history-up" => history.saturating_add(page),
                "history-down" => history.saturating_sub(page),
                _ => 0,
            };
            if requested != history {
                history = editor_history(
                    &mut screen,
                    &mut transcript,
                    &mut runtime,
                    session,
                    &shell,
                    requested,
                )?;
            }
        } else if command == "next-session"
            || command == "prev-session"
            || command.starts_with("select ")
            || command.starts_with("new ")
            || command.starts_with("open ")
        {
            if !editor.text().is_empty() {
                editor_footer(
                    &mut screen,
                    "Clear or submit draft before switching",
                    Style::Warning,
                );
                editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
                screen.draw(out)?;
                continue;
            }
            let target = if let Some(path) = command.strip_prefix("new ") {
                if path.is_empty() {
                    Err(usage())
                } else {
                    if mode == InputMode::Script {
                        runtime.create(Path::new(path))
                    } else {
                        runtime.create_draft(Path::new(path))
                    }
                }
            } else if let Some(path) = command.strip_prefix("open ") {
                if path.is_empty() {
                    Err(usage())
                } else {
                    runtime.open(Path::new(path))
                }
            } else {
                navigate(&runtime, session, &command)
            };
            let target = match target {
                Ok(target) => target,
                Err(e) if mode == InputMode::Script => return Err(e),
                Err(_) => {
                    editor_footer(
                        &mut screen,
                        "Cannot open or create session; check path",
                        Style::Warning,
                    );
                    editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
                    screen.draw(out)?;
                    continue;
                }
            };
            if let Some(path) = command
                .strip_prefix("new ")
                .or_else(|| command.strip_prefix("open "))
            {
                shell.path(target, Path::new(path));
            }
            if target != session {
                session = target;
                history = 0;
                editor_replay(&mut screen, &mut transcript, &mut runtime, session, &shell)?;
            } else {
                editor_status(&mut screen, &runtime, session)?;
            }
        } else if let Some(name) = command
            .strip_prefix("model ")
            .or_else(|| command.strip_prefix("provider "))
        {
            let Some(selected) = Model::parse(name) else {
                editor_footer(
                    &mut screen,
                    "Models: copilot | claude | codex | quick",
                    Style::Warning,
                );
                screen.draw(out)?;
                continue;
            };
            model = selected;
            editor_header(&mut screen, &runtime, session, &shell);
        } else if let Some(text) = command.strip_prefix("insert ") {
            if let Err(e) = editor.insert(text) {
                if mode == InputMode::Script {
                    return Err(e);
                }
                editor_footer(
                    &mut screen,
                    "Draft limit: 4096 UTF-8 bytes; no controls",
                    Style::Warning,
                );
                editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
                screen.draw(out)?;
                continue;
            }
        } else if let Some(json) = command.strip_prefix("paste ") {
            let text: String = serde_json::from_str(json).map_err(|_| usage())?;
            editor.insert(&text)?;
        } else if let Some(decision) = command
            .strip_prefix("submit ")
            .or_else(|| command.strip_prefix("agent "))
            .or_else(|| command.strip_prefix("delegate "))
        {
            let delegation = command.starts_with("delegate ");
            let (name, decision) = if delegation {
                if mode == InputMode::Script {
                    decision.split_once(' ').ok_or_else(usage)?
                } else {
                    (decision, "ask")
                }
            } else {
                ("", decision)
            };
            let step = if command.starts_with("agent ") {
                Step::Collect
            } else {
                Step::Single
            };
            let interactive = mode != InputMode::Script && decision == "ask";
            // Bounded script choices are prevalidated before durable submit.
            // Each choice applies to exactly one request; missing choices cancel.
            let mut choices = [Decision::Cancel; Step::MAX_REQUESTS as usize];
            if !interactive {
                for (count, value) in decision.split(',').enumerate() {
                    if count == choices.len()
                        || (!delegation && step == Step::Single && count != 0)
                        || (delegation && count >= 2)
                    {
                        return Err(usage());
                    }
                    choices[count] = parse_decision(value)?;
                }
            }
            let mut choices = choices.into_iter();
            if editor.text().trim().is_empty() {
                if mode == InputMode::Script {
                    return Err(usage());
                }
                editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
                key_footer(
                    &mut screen,
                    &runtime,
                    session,
                    mode,
                    shell.detail,
                    model,
                    history,
                )?;
                screen.draw(out)?;
                continue;
            }
            if mode != InputMode::Script && runtime.phase(session)? != Phase::Idle {
                editor_footer(
                    &mut screen,
                    "Session unresolved; select another session",
                    Style::Warning,
                );
                editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
                screen.draw(out)?;
                continue;
            }
            // Keep name and normalized action only for this explicit turn.
            let delegate = if delegation {
                let prepared = (|| {
                    if !ovvu::runtime::valid_child_name(name) {
                        return Err(io::Error::other("invalid child name"));
                    }
                    let root = delegation_root(path)?;
                    if root
                        .join(format!("session-{name}.bin"))
                        .symlink_metadata()
                        .is_ok()
                    {
                        return Err(io::Error::other("child journal already exists"));
                    }
                    if runtime.sessions().count() >= ovvu::runtime::MAX_OPEN_SESSIONS {
                        return Err(io::Error::other("session capacity exhausted"));
                    }
                    let spawn = format!(
                        "session.spawn: {}",
                        serde_json::json!({"journal":name,"prompt":editor.text()})
                    );
                    if interactive
                        && (spawn.len() > screen.size().0 * 2
                            || !spawn.bytes().all(|b| (b' '..=b'~').contains(&b)))
                    {
                        return Err(io::Error::other(
                            "child brief cannot fit exact ASCII approval",
                        ));
                    }
                    Ok((root, name.to_owned(), spawn))
                })();
                match prepared {
                    Ok(value) => Some(value),
                    Err(e) if mode == InputMode::Script => return Err(e),
                    Err(_) => {
                        editor_footer(
                            &mut screen,
                            "Use private dir, unused name and short ASCII brief",
                            Style::Warning,
                        );
                        editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
                        screen.draw(out)?;
                        continue;
                    }
                }
            } else {
                None
            };
            // A new turn always continues the current durable tail, never
            // the historical window. Preserve draft until actual submission.
            if history != 0 {
                editor_replay(&mut screen, &mut transcript, &mut runtime, session, &shell)?;
                history = 0;
            }
            if interactive {
                let region = conversation_region(&screen, shell.detail);
                let mut observe = |kind, text: &str| {
                    transcript.push_offset(&mut screen, region, kind, text, shell.detail);
                    Ok(())
                };
                if let Some((_root, name, spawn)) = delegate {
                    runs.start_delegation(
                        &mut runtime,
                        session,
                        (model, editor.text(), name, &spawn),
                        &mut observe,
                    )?;
                } else {
                    runs.start(
                        &mut runtime,
                        session,
                        model,
                        editor.text(),
                        step,
                        &mut observe,
                    )?;
                }
                editor.clear();
                key_footer(
                    &mut screen,
                    &runtime,
                    session,
                    mode,
                    shell.detail,
                    model,
                    history,
                )?;
                editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
                let shown = pending_surface(&mut screen, &mut runtime, &runs, session, &editor)?;
                screen.draw(out)?;
                displayed_permission = shown;
                continue;
            }
            // Only prevalidated scripted choices reach this synchronous driver.
            let region = conversation_region(&screen, shell.detail);
            editor.hide(&mut screen);
            editor_footer(&mut screen, "Scripted editor | mock turn", Style::Muted);
            let choose = |_: &str| Ok(choices.next().unwrap_or(Decision::Cancel));
            let mut observe = |kind, text: &str| {
                transcript.push_offset(&mut screen, region, kind, text, shell.detail);
                screen.draw(out)?;
                Ok(())
            };
            if let Some((root, name, spawn)) = delegate {
                let (_, child) = delegate_mock(
                    &mut runtime,
                    session,
                    (model, editor.text(), &root, &name, &spawn),
                    choose,
                    &mut observe,
                )?;
                if let Some(id) = child {
                    shell.remember(id, &format!("session-{name}"));
                }
                editor_header(&mut screen, &runtime, session, &shell);
            } else {
                mock_turn(
                    &mut runtime,
                    session,
                    &catalog,
                    &mut rpc,
                    (model, editor.text(), step),
                    choose,
                    observe,
                )?;
            }
            editor.clear();
        } else if let Some(size) = command.strip_prefix("resize ") {
            let (w, h) = size.split_once(' ').ok_or_else(usage)?;
            let w = w.parse::<usize>().map_err(|_| usage())?;
            let h = h.parse::<usize>().map_err(|_| usage())?;
            if h < 4 {
                return Err(usage());
            }
            if screen.size() != (w, h) {
                screen.resize(w, h)?;
                history = 0;
                editor_replay(&mut screen, &mut transcript, &mut runtime, session, &shell)?;
            }
        } else if !command.is_empty() || mode == InputMode::Script {
            editor.edit(&command)?;
        }
        key_footer(
            &mut screen,
            &runtime,
            session,
            mode,
            shell.detail,
            model,
            history,
        )?;
        editor.paint_mode(&mut screen, shell.detail == Detail::Compact);
        let shown = pending_surface(&mut screen, &mut runtime, &runs, session, &editor)?;
        screen.draw(out)?;
        displayed_permission = shown;
    }
    runs.stop(&mut runtime, &catalog, &mut rpc)?;
    // Close all local journals, without collecting handles into a new vector.
    loop {
        let Some(id) = runtime.sessions().next() else {
            break;
        };
        runtime.close(id)?;
    }
    Ok(())
}

// Fixed local echo fixture, never a provider-supplied executable or action.
#[cfg(unix)]
#[cfg(feature = "fixtures")]
fn fixture_stdio() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut request = Vec::new();
    let mut response = Vec::new();
    loop {
        request.clear();
        let count = (&mut input)
            .take((MAX_PAYLOAD + 2) as u64)
            .read_until(b'\n', &mut request)?;
        if count == 0 {
            return Ok(());
        }
        if request.pop() != Some(b'\n') || request.len() > MAX_PAYLOAD {
            return Err(io::Error::other("invalid fixture frame"));
        }
        response.clear();
        mock_exchange(&request, &mut response)?;
        output.write_all(&response)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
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
