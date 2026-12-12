//! Bounded transcript projection for the offline renderer fixture.
//! No terminal mode, widget tree or complete retained transcript.
//! ASCII-safe diagnostic rendering only; a real Unicode cell renderer is
//! a separate qualification step, not implemented by approximating char width.
use crate::journal::{Event, Kind};
use std::io::{self, Write};

use crate::matrix::{MAX_ROWS, MAX_WIDTH};

const _: () = assert!(MAX_WIDTH <= u8::MAX as usize);
const _: () = assert!(MAX_ROWS <= u8::MAX as usize);

/// Shared event label; adjacent streamed deltas continue the same row.
pub(crate) fn label(kind: Kind, last_delta: bool) -> Option<&'static str> {
    use Kind::*;
    Some(match kind {
        TurnStarted | User => "You: ",
        Assistant => "Agent: ",
        TextDelta if last_delta => return None,
        TextDelta => "Agent: ",
        Note => "Note: ",
        ToolRequested => "? Tool: ",
        ToolApproved => "+ Approved",
        ToolDenied => "- Denied",
        ToolResult => "Tool: ",
        CancelRequested => "! Cancelling",
        TurnCompleted => "+ Completed",
        TurnCancelled => "- Cancelled",
        TurnFailed => "! Failed",
        TurnAbandoned => "! Abandoned",
    })
}

/// Shared ASCII diagnostic projection. No terminal controls from content.
pub(crate) fn ascii_bytes(text: &str, mut emit: impl FnMut(u8)) {
    for c in text.chars() {
        if (' '..='~').contains(&c) {
            emit(c as u8);
        } else {
            for escaped in c.escape_default() {
                emit(escaped as u8);
            }
        }
    }
}

/// Ring occupancy and adjacent-delta continuation form a four-state machine.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Ring {
    GrowingRecord,
    GrowingDelta,
    FullRecord,
    FullDelta,
}
impl Ring {
    fn full(self) -> bool {
        matches!(self, Self::FullRecord | Self::FullDelta)
    }

    fn delta(self) -> bool {
        matches!(self, Self::GrowingDelta | Self::FullDelta)
    }

    fn fill(self) -> Self {
        match self {
            Self::GrowingRecord => Self::FullRecord,
            Self::GrowingDelta => Self::FullDelta,
            full => full,
        }
    }

    fn tail(self, kind: Kind) -> Self {
        match (self.full(), kind == Kind::TextDelta) {
            (false, false) => Self::GrowingRecord,
            (false, true) => Self::GrowingDelta,
            (true, false) => Self::FullRecord,
            (true, true) => Self::FullDelta,
        }
    }
}

/// One owned fixed-width ASCII ring. Before filling it, next is the count
/// of rows; once full, next is the oldest row and next write position.
/// Derive row count from the allocation length and head/len from Ring.
pub struct Viewport {
    cells: Vec<u8>,
    width: u8,
    next: u8,
    col: u8,
    state: Ring,
}

impl Viewport {
    pub fn new(width: usize, rows: usize) -> io::Result<Self> {
        if !(12..=MAX_WIDTH).contains(&width) || !(1..=MAX_ROWS).contains(&rows) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "viewport size outside fixture limits",
            ));
        }
        Ok(Self {
            cells: vec![b' '; width * rows],
            width: width as u8,
            next: 0,
            col: 0,
            state: Ring::GrowingRecord,
        })
    }

    fn next_row(&mut self, width: usize, rows: usize) {
        let start = usize::from(self.next) * width;
        self.cells[start..start + width].fill(b' ');
        self.next += 1;
        if usize::from(self.next) == rows {
            self.next = 0;
            self.state = self.state.fill();
        }
        self.col = 0;
    }

    fn byte(&mut self, width: usize, rows: usize, b: u8) {
        // Every public push starts a row or continues an existing delta.
        if self.col == self.width {
            self.next_row(width, rows);
        }
        let row = if self.next == 0 {
            rows - 1
        } else {
            usize::from(self.next) - 1
        };
        self.cells[row * width + usize::from(self.col)] = b;
        self.col += 1;
    }

    fn text(&mut self, width: usize, rows: usize, text: &str) {
        ascii_bytes(text, |b| self.byte(width, rows, b));
    }

    /// Apply a committed event once. Adjacent deltas are concatenated without
    /// token-boundary line breaks. Caller must attach via ordered journal replay
    /// and then supply committed events in order, never speculative text.
    pub fn push(&mut self, event: Event<'_>) {
        let width = usize::from(self.width);
        let rows = self.cells.len() / width;
        if let Some(label) = label(event.kind, self.state.delta()) {
            self.next_row(width, rows);
            self.text(width, rows, label);
        }
        self.text(width, rows, event.text);
        self.state = self.state.tail(event.kind);
    }

    pub fn lines(&self) -> impl Iterator<Item = &str> {
        let width = usize::from(self.width);
        let rows = self.cells.len() / width;
        let next = usize::from(self.next);
        let (head, len) = if self.state.full() {
            (next, rows)
        } else {
            (0, next)
        };
        (0..len).map(move |i| {
            let row = (head + i) % rows;
            let bytes = &self.cells[row * width..(row + 1) * width];
            // All written bytes are printable ASCII.
            std::str::from_utf8(bytes)
                .expect("ASCII viewport invariant")
                .trim_end()
        })
    }

    /// Diagnostic snapshot, not an interactive full-screen terminal backend.
    pub fn write(&self, out: &mut impl Write) -> io::Result<()> {
        for line in self.lines() {
            writeln!(out, "{line}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(sequence: u64, kind: Kind, text: &str) -> Event<'_> {
        Event {
            sequence,
            timestamp_ms: 0,
            kind,
            text,
        }
    }

    #[test]
    fn ring_wrap_retains_only_visible_rows() {
        let mut v = Viewport::new(20, 3).unwrap();
        for i in 0..1000 {
            v.push(event(i, Kind::Note, &format!("row {i}")));
        }
        assert_eq!(
            v.lines().collect::<Vec<_>>(),
            ["Note: row 997", "Note: row 998", "Note: row 999"]
        );
    }

    #[test]
    fn split_delta_and_whole_delta_are_identical() {
        let mut split = Viewport::new(12, 4).unwrap();
        let mut whole = Viewport::new(12, 4).unwrap();
        split.push(event(0, Kind::TextDelta, "hello "));
        split.push(event(1, Kind::TextDelta, "world"));
        whole.push(event(0, Kind::TextDelta, "hello world"));
        assert_eq!(
            split.lines().collect::<Vec<_>>(),
            ["Agent: hello", " world"]
        );
        assert_eq!(
            split.lines().collect::<Vec<_>>(),
            whole.lines().collect::<Vec<_>>()
        );
    }

    #[test]
    fn untrusted_text_cannot_emit_terminal_controls() {
        let mut v = Viewport::new(80, 2).unwrap();
        v.push(event(0, Kind::TextDelta, "\x1b[2J\n\r\tЖ"));
        let mut out = Vec::new();
        v.write(&mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Agent: \\u{1b}[2J\\n\\r\\t\\u{416}\n"
        );
    }

    #[test]
    fn bounds_checked_and_long_payload_does_not_grow_viewport() {
        assert!(Viewport::new(0, 3).is_err());
        assert!(Viewport::new(240, 81).is_err());
        let mut v = Viewport::new(40, 4).unwrap();
        let capacity = v.cells.capacity();
        v.push(event(0, Kind::TextDelta, &"x".repeat(1024 * 1024)));
        assert_eq!(v.cells.len(), 160);
        assert_eq!(v.cells.capacity(), capacity);
        assert_eq!(v.lines().count(), 4);
    }

    #[test]
    fn compact_ring_layout_and_all_four_states() {
        assert_eq!(std::mem::size_of::<Ring>(), 1);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<Viewport>(), 32);
        let mut v = Viewport::new(12, 2).unwrap();
        assert_eq!(v.lines().count(), 0);
        v.push(event(0, Kind::TextDelta, ""));
        assert!(v.state == Ring::GrowingDelta);
        v.push(event(1, Kind::TextDelta, "x"));
        assert_eq!(v.lines().collect::<Vec<_>>(), ["Agent: x"]);
        v.push(event(2, Kind::Note, "y"));
        assert!(v.state == Ring::FullRecord);
        assert_eq!(v.next, 0);
        v.push(event(3, Kind::TextDelta, "z"));
        assert!(v.state == Ring::FullDelta);
        v.push(event(4, Kind::TextDelta, "q"));
        assert_eq!(v.lines().collect::<Vec<_>>(), ["Note: y", "Agent: zq"]);
        v.push(event(5, Kind::Note, ""));
        assert!(v.state == Ring::FullRecord);
    }

    #[test]
    fn one_row_and_maximum_width_wrap_without_overflow() {
        let mut v = Viewport::new(MAX_WIDTH, 1).unwrap();
        v.push(event(0, Kind::TextDelta, &"x".repeat(MAX_WIDTH - 7)));
        assert_eq!(usize::from(v.col), MAX_WIDTH);
        v.push(event(1, Kind::TextDelta, "y"));
        assert_eq!(v.lines().collect::<Vec<_>>(), ["y"]);
        v.push(event(2, Kind::Note, "done"));
        assert_eq!(v.lines().collect::<Vec<_>>(), ["Note: done"]);
    }
}
