//! Shared conversation projection for native and scripted terminals.
//!
//! The caller owns the screen, transcript and active session. Replay reads
//! committed events through Runtime and never drives tools or providers.
use ovvu::{
    composer, journal,
    matrix::{Screen, Style},
    runtime::{Phase, Runtime, SessionId},
    transcript::{Detail, HistoryPage, Transcript},
};
use std::{
    io::{self, Write},
    path::Path,
};

pub(super) fn paint_chrome(screen: &mut Screen, footer: &str) {
    let (width, rows) = screen.size();
    screen.paint(0, 0, "OVVU", Style::Accent);
    if width >= 25 {
        screen.paint(0, width - 15, "OFFLINE PREVIEW", Style::Muted);
    }
    screen.paint(rows - 1, 0, footer, Style::Muted);
}

pub(super) fn editor_footer(screen: &mut Screen, message: &str, style: Style) {
    let row = screen.size().1 - 1;
    screen.clear_row(row);
    let pad = composer::padding(screen.size().0);
    screen.paint(row, pad, message, style);
}

pub(super) fn editor_status(
    screen: &mut Screen,
    runtime: &Runtime,
    active: SessionId,
) -> io::Result<()> {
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
pub(super) struct Shell {
    #[cfg(feature = "fixtures")]
    labels: Vec<[u8; 24]>,
    #[cfg(not(feature = "fixtures"))]
    label: [u8; 24],
    pub(super) detail: Detail,
}

impl Shell {
    #[cfg(any(
        test,
        not(feature = "fixtures"),
        all(unix, any(feature = "chatgpt-plan", feature = "claude-api"))
    ))]
    pub(super) fn with_detail(detail: Detail) -> Self {
        Self {
            detail,
            ..Self::default()
        }
    }

    pub(super) fn remember(&mut self, id: SessionId, name: &str) {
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
    pub(super) fn path(&mut self, id: SessionId, path: &Path) {
        self.remember(
            id,
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Untitled"),
        );
    }
    pub(super) fn label(&self, id: SessionId) -> &str {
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

pub(super) fn editor_header(
    screen: &mut Screen,
    runtime: &Runtime,
    active: SessionId,
    shell: &Shell,
) {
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

/// Compact prose respects the 88-cell measure; full diagnostics use all cells.
/// The caller aligns the available width before applying this cap.
pub(super) fn text_width(width: usize, detail: Detail) -> usize {
    if detail == Detail::Compact {
        width.min(88)
    } else {
        width
    }
}

// Derive a single region used by live, history and replay. Even boundaries
// keep packed style bytes disjoint from the surrounding chrome.
pub(super) fn conversation_region(screen: &Screen, detail: Detail) -> (usize, usize, usize, usize) {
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

pub(super) fn editor_replay(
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

pub(super) fn editor_replay_with(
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
pub(super) fn editor_history(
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
pub(super) fn editor_history_at(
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
