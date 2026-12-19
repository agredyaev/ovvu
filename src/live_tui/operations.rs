//! Read-only inspection of committed tool operations.
//!
//! The list is bounded and built on demand. Event sequences pair a preview
//! with its record in the selected journal. Previews may truncate and never
//! supply the text or authority for a tool decision.
use super::{
    Key, Kind, Pick, Runtime, Screen, SessionId, Style, Write, approval_action, approval_lines,
    approval_text, composer, editor_footer, io, keys, pick, terminal,
};

// An on-demand, bounded view of the existing Journal. Nothing is indexed
// or allocated during ordinary conversation rendering.
const RECENT_OPERATIONS: usize = 80;
pub(super) struct Operation {
    sequence: u64,
    pub(super) label: String,
    pub(super) status: &'static str,
}

pub(super) fn recent_operations(
    runtime: &mut Runtime,
    session: SessionId,
) -> io::Result<std::collections::VecDeque<Operation>> {
    let mut rows = std::collections::VecDeque::<Operation>::new();
    runtime.visit(session, |event| {
        match event.kind {
            Kind::ToolRequested => {
                if rows.len() == RECENT_OPERATIONS {
                    rows.pop_front();
                }
                let name = event.text.split_once(": ").map_or("", |(name, _)| name);
                let name = if !name.is_empty()
                    && name.len() <= 48
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                {
                    name
                } else {
                    "Tool"
                };
                let label = match ovvu::runtime::spawn_request(event.text) {
                    Ok(spec) => format!("Agent {}", spec.journal),
                    Err(_) => name.to_owned(),
                };
                rows.push_back(Operation {
                    sequence: event.sequence,
                    label,
                    status: "Requested",
                });
            }
            Kind::ToolApproved => {
                if let Some(row) = rows.back_mut() {
                    row.status = "Approved";
                }
            }
            Kind::ToolDenied => {
                if let Some(row) = rows.back_mut() {
                    row.status = "Denied";
                }
            }
            Kind::ToolResult => {
                if let Some(row) = rows.back_mut() {
                    row.status = "Result recorded";
                }
            }
            Kind::TurnAbandoned | Kind::TurnFailed | Kind::TurnCancelled | Kind::TurnCompleted => {
                if let Some(row) = rows.back_mut()
                    && matches!(row.status, "Requested" | "Approved")
                {
                    row.status = "Unresolved";
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(rows)
}

pub(super) fn operation_preview(text: &str) -> String {
    const LIMIT: usize = 16 * 1024;
    if text.len() <= LIMIT {
        return text.to_owned();
    }
    let mut end = LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[Preview truncated; full record in Journal]",
        &text[..end]
    )
}

pub(super) fn operation_fields(
    runtime: &mut Runtime,
    session: SessionId,
    op: &Operation,
) -> io::Result<Vec<(String, String)>> {
    let mut fields = vec![("Status".into(), op.status.into())];
    let mut selected = false;
    runtime.visit(session, |event| {
        if event.kind == Kind::ToolRequested {
            selected = event.sequence == op.sequence;
            if selected {
                if event.text.len() <= 16 * 1024 {
                    fields.extend(approval_action(event.text));
                } else {
                    fields.push(("Action preview".into(), operation_preview(event.text)));
                }
            }
        } else if selected && event.kind == Kind::ToolResult {
            fields.push(("Recorded result".into(), operation_preview(event.text)));
            selected = false;
        } else if selected
            && matches!(
                event.kind,
                Kind::ToolDenied
                    | Kind::TurnAbandoned
                    | Kind::TurnFailed
                    | Kind::TurnCancelled
                    | Kind::TurnCompleted
            )
        {
            selected = false;
        }
        Ok(())
    })?;
    Ok(fields)
}

fn inspect_operation(
    screen: &mut Screen,
    out: &mut impl Write,
    scratch: &mut String,
    fields: &[(String, String)],
) -> io::Result<Pick> {
    let (w, h) = screen.size();
    let pad = composer::padding(w);
    let room = w.saturating_sub(2 * pad);
    if room < 8 || h < 5 {
        return Ok(Pick::Back);
    }
    let values = fields
        .iter()
        .map(|(_, value)| value.split('\n').map(approval_text).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let mut lines = Vec::new();
    for ((label, _), value) in fields.iter().zip(&values) {
        approval_lines(label, room, Style::Muted, &mut lines);
        for part in value {
            approval_lines(part, room, Style::Normal, &mut lines);
        }
    }
    let per_page = h - 3;
    let pages = lines.len().div_ceil(per_page);
    let mut page = 0;
    loop {
        screen.clear();
        screen.paint(0, pad, "Operation details (read only)", Style::Heading);
        screen.paint(1, pad, &format!("{}/{}", page + 1, pages), Style::Muted);
        for (i, (line, style)) in lines
            .iter()
            .skip(page * per_page)
            .take(per_page)
            .enumerate()
        {
            screen.paint_exact(i + 2, pad, line, *style)?;
        }
        editor_footer(screen, "PgUp/PgDn pages / Esc back", Style::Muted);
        screen.draw(out)?;
        if !terminal::Terminal::wait_idle((w, h), None)? {
            return Ok(Pick::Back);
        }
        match keys::read_with(&mut terminal::Terminal::read_byte, scratch)? {
            None | Some(Key::Quit) => return Ok(Pick::Quit),
            Some(Key::Cancel | Key::Details) => return Ok(Pick::Back),
            Some(Key::PageDown | Key::Down) if page + 1 < pages => page += 1,
            Some(Key::PageUp | Key::Up) if page > 0 => page -= 1,
            _ if terminal::Terminal::size()? != (w, h) => return Ok(Pick::Back),
            _ => {}
        }
    }
}

pub(super) fn inspect_operations(
    runtime: &mut Runtime,
    session: SessionId,
    screen: &mut Screen,
    out: &mut impl Write,
    scratch: &mut String,
) -> io::Result<Pick> {
    let rows = recent_operations(runtime, session)?;
    if rows.is_empty() {
        return Ok(Pick::Select(0));
    }
    let labels = rows
        .iter()
        .rev()
        .map(|row| format!("{}  -  {}", row.label, row.status))
        .collect::<Vec<_>>();
    let mut selected = 0;
    loop {
        screen.clear();
        match pick(
            screen,
            out,
            scratch,
            "Recent operations (read only)",
            (labels.len(), |i| labels[i].as_str()),
            selected,
            Key::Details,
        )? {
            Pick::Select(i) => {
                selected = i;
                let fields = operation_fields(runtime, session, &rows[rows.len() - 1 - i])?;
                if matches!(
                    inspect_operation(screen, out, scratch, &fields)?,
                    Pick::Quit
                ) {
                    return Ok(Pick::Quit);
                }
                if terminal::Terminal::size()? != screen.size() {
                    return Ok(Pick::Back);
                }
            }
            other => return Ok(other),
        }
    }
}
