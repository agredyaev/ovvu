//! Direct transcript projection into the desired screen plane. Only a bounded
//! current-token scratch, no retained transcript or paragraph. Streaming
//! Markdown source highlighting, not a CommonMark parser.
use crate::{
    journal::{Event, Kind},
    matrix::{MAX_ROWS, MAX_WIDTH, Screen, Style, glyph_cells, printable_ascii, visible_chars},
    viewport::{ascii_bytes, label},
};

// The column may equal width at a pending wrap. Keep the limits tied to
// the actual matrix bounds, not a second independently configured geometry.
const _: () = assert!(MAX_WIDTH <= u8::MAX as usize);
const _: () = assert!(MAX_ROWS <= u8::MAX as usize);

/// Logical line and stream continuation are a single state. Outside is used
/// between nonadjacent delta events. Fence transitions preserve source markers.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Line {
    #[default]
    Outside,
    Start,
    Tick1,
    Tick2,
    Heading,
    Body,
    OpenFence,
    CodeStart,
    CodeTick1,
    CodeTick2,
    CodeBody,
    CloseFence,
    ToolRequest,
    ToolAllowed,
    List,
    List3,
    List4,
    List5,
    Quote,
    Plain,
    PromptEnd,
}

impl Line {
    fn newline(self) -> Self {
        match self {
            Self::OpenFence
            | Self::CodeStart
            | Self::CodeTick1
            | Self::CodeTick2
            | Self::CodeBody => Self::CodeStart,
            _ => Self::Start,
        }
    }

    fn highlight(&mut self, b: u8) -> Style {
        use Line::*;
        let (next, style) = match *self {
            Start if b == b'\x60' => (Tick1, Style::Code),
            Tick1 if b == b'\x60' => (Tick2, Style::Code),
            Tick2 if b == b'\x60' => (OpenFence, Style::Code),
            CodeStart if b == b'\x60' => (CodeTick1, Style::Code),
            CodeTick1 if b == b'\x60' => (CodeTick2, Style::Code),
            CodeTick2 if b == b'\x60' => (CloseFence, Style::Code),
            Start if b == b'#' => (Heading, Style::Heading),
            Start if matches!(b, b'-' | b'*' | b'>') => (Body, Style::Muted),
            Heading => (Heading, Style::Heading),
            OpenFence => (OpenFence, Style::Code),
            CloseFence => (CloseFence, Style::Code),
            CodeStart | CodeTick1 | CodeTick2 | CodeBody => (CodeBody, Style::Code),
            _ => (Body, Style::Normal),
        };
        *self = next;
        style
    }
}

/// Presentation policy belongs to the view, never to the journal or authority.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Detail {
    #[default]
    Full,
    Compact,
}

#[derive(Clone, Copy)]
pub struct Transcript {
    row: u8,
    col: u8,
    state: Line,
    word: [u8; 64],
    len: u8,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            row: 0,
            col: 0,
            state: Line::Outside,
            word: [0; 64],
            len: 0,
        }
    }
}

// Static projection targets share one wrapping/label/Markdown implementation.
// No trait object, extra screen or retained transcript.
trait Target {
    const BULK_ASCII: bool = true;
    const FAST_PARSER: bool = true;
    fn edge(&self) -> usize;
    fn advance(&mut self, row: u8) -> u8;
    fn put(&mut self, row: u8, col: u8, byte: u8, style: Style);
    fn put_char(&mut self, row: u8, col: u8, c: char, cells: usize, style: Style);
    fn span(&mut self, row: u8, col: u8, bytes: &[u8], style: Style);
}

#[derive(Clone, Copy)]
enum Scroll {
    Copy,
    Batch(u8),
    Ring(u8),
}

struct Live<'a> {
    screen: &'a mut Screen,
    top: usize,
    bottom: usize,
    left: usize,
    edge: usize,
    scroll: Scroll,
}

impl Live<'_> {
    fn physical(&self, row: u8) -> usize {
        let row = usize::from(row);
        let Scroll::Ring(origin) = self.scroll else {
            return row;
        };
        let r = row + usize::from(origin);
        if r >= self.bottom {
            r - (self.bottom - self.top)
        } else {
            r
        }
    }
}

impl Target for Live<'_> {
    fn edge(&self) -> usize {
        self.edge
    }
    fn advance(&mut self, row: u8) -> u8 {
        if row == 0 {
            self.top as u8
        } else if usize::from(row) >= self.bottom - 1 {
            if let Scroll::Ring(origin) = &mut self.scroll {
                let row = self.top + usize::from(*origin);
                self.screen
                    .clear_region_row(row, self.left, self.left + self.edge);
                *origin += 1;
                if usize::from(*origin) == self.bottom - self.top {
                    *origin = 0;
                }
            } else {
                if self.left == 0 {
                    self.screen.scroll_left(self.top, self.bottom, self.edge);
                } else {
                    self.screen.scroll_region(
                        self.top,
                        self.bottom,
                        self.left,
                        self.left + self.edge,
                    );
                }
                // A short group uses the cheap copy path. Only switch after
                // two actual scrolls, not an estimate of source newlines.
                if let Scroll::Batch(left) = &mut self.scroll {
                    *left -= 1;
                    if *left == 0 {
                        self.scroll = Scroll::Ring(0);
                    }
                }
            }
            (self.bottom - 1) as u8
        } else {
            row + 1
        }
    }
    fn put(&mut self, row: u8, col: u8, byte: u8, style: Style) {
        self.screen.put_ascii(
            self.physical(row),
            self.left + usize::from(col),
            byte,
            style,
        );
    }
    fn put_char(&mut self, row: u8, col: u8, c: char, cells: usize, style: Style) {
        let row = self.physical(row);
        let col = self.left + usize::from(col);
        if cells == 2 {
            self.screen.put_wide(row, col, c, style);
        } else {
            self.screen.put_char(row, col, c, style);
        }
    }
    fn span(&mut self, row: u8, col: u8, bytes: &[u8], style: Style) {
        self.screen.put_span(
            self.physical(row),
            self.left + usize::from(col),
            bytes,
            style,
        );
    }
}

struct Window<'a> {
    screen: &'a mut Screen,
    top: usize,
    bottom: usize,
    left: usize,
    edge: usize,
    first: u64,
    row: u64,
}

impl Target for Window<'_> {
    fn edge(&self) -> usize {
        self.edge
    }
    fn advance(&mut self, _: u8) -> u8 {
        self.row = self.row.saturating_add(1);
        1 // nonzero marks that a logical line exists
    }
    fn put(&mut self, _: u8, col: u8, byte: u8, style: Style) {
        if let Some(offset) = self.row.checked_sub(self.first)
            && offset < (self.bottom - self.top) as u64
        {
            self.screen.put_ascii(
                offset as usize + self.top,
                self.left + usize::from(col),
                byte,
                style,
            );
        }
    }
    fn span(&mut self, _: u8, col: u8, bytes: &[u8], style: Style) {
        if let Some(offset) = self.row.checked_sub(self.first)
            && offset < (self.bottom - self.top) as u64
        {
            self.screen.put_span(
                offset as usize + self.top,
                self.left + usize::from(col),
                bytes,
                style,
            );
        }
    }
    fn put_char(&mut self, _: u8, col: u8, c: char, cells: usize, style: Style) {
        if let Some(offset) = self.row.checked_sub(self.first)
            && offset < (self.bottom - self.top) as u64
        {
            let row = offset as usize + self.top;
            let col = self.left + usize::from(col);
            if cells == 2 {
                self.screen.put_wide(row, col, c, style);
            } else {
                self.screen.put_char(row, col, c, style);
            }
        }
    }
}

fn check_region(screen: &Screen, top: usize, bottom: usize, left: usize, edge: usize) {
    assert!(top >= 1 && top < bottom && bottom < screen.size().1);
    assert!(
        edge >= 12
            && left.is_multiple_of(2)
            && left + edge <= screen.size().0
            && (left + edge == screen.size().0 || edge.is_multiple_of(2))
    );
}

/// A transient row-window projection. One-based first row, or u64::MAX
/// for a count-only pass. Does not scroll or retain rows outside the window.
/// The caller clears the desired region before a painting pass.
/// One parser checkpoint, not an index or a copy of projected history.
#[derive(Clone, Copy, Default)]
pub struct HistoryCursor {
    pub sequence: u64,
    pub row: u64,
    transcript: Transcript,
}

// Counting needs exact parser state and row advances, but never a screen
// or a visible-window test for each emitted glyph.
struct RowCount {
    edge: usize,
    row: u64,
}

impl Target for RowCount {
    fn edge(&self) -> usize {
        self.edge
    }
    fn advance(&mut self, _: u8) -> u8 {
        self.row = self.row.saturating_add(1);
        1
    }
    fn put(&mut self, _: u8, _: u8, _: u8, _: Style) {}
    fn put_char(&mut self, _: u8, _: u8, _: char, _: usize, _: Style) {}
    fn span(&mut self, _: u8, _: u8, _: &[u8], _: Style) {}
}

pub struct HistoryCount {
    transcript: Transcript,
    target: RowCount,
}
impl HistoryCount {
    pub fn new(edge: usize) -> Self {
        assert!((12..=255).contains(&edge));
        Self {
            transcript: Transcript::default(),
            target: RowCount { edge, row: 0 },
        }
    }
    pub fn resume(&mut self, cursor: HistoryCursor) {
        self.target.row = cursor.row;
        self.transcript = cursor.transcript;
    }
    pub fn checkpoint(&self, sequence: u64) -> HistoryCursor {
        HistoryCursor {
            sequence,
            row: self.target.row,
            transcript: self.transcript,
        }
    }
    pub fn push_detail(&mut self, kind: Kind, text: &str, detail: Detail) {
        self.transcript
            .push_to(&mut self.target, kind, text, detail);
    }
    pub fn finish(&mut self, detail: Detail) {
        self.transcript.finish_token(&mut self.target, detail);
    }
    pub fn rows(&self) -> u64 {
        self.target.row
    }
}

pub struct HistoryPage<'a> {
    transcript: Transcript,
    window: Window<'a>,
}

impl<'a> HistoryPage<'a> {
    pub fn new(screen: &'a mut Screen, bottom: usize, edge: usize, first: u64) -> Self {
        Self::new_region(screen, (1, bottom, 0, edge), first)
    }

    pub fn new_region(
        screen: &'a mut Screen,
        region: (usize, usize, usize, usize),
        first: u64,
    ) -> Self {
        let (top, bottom, left, edge) = region;
        check_region(screen, top, bottom, left, edge);
        assert!(first != 0);
        Self {
            transcript: Transcript::default(),
            window: Window {
                screen,
                top,
                bottom,
                left,
                edge,
                first,
                row: 0,
            },
        }
    }

    pub fn checkpoint(&self, sequence: u64) -> HistoryCursor {
        HistoryCursor {
            sequence,
            row: self.window.row,
            transcript: self.transcript,
        }
    }

    /// The caller must start strictly after the checkpoint row because
    /// its existing cells are not retained, and use the same geometry/detail.
    pub fn resume(&mut self, cursor: HistoryCursor) {
        assert!(self.window.first > cursor.row);
        self.window.row = cursor.row;
        self.transcript = cursor.transcript;
    }

    pub fn push(&mut self, kind: Kind, text: &str) {
        self.push_detail(kind, text, Detail::Full);
    }

    pub fn push_detail(&mut self, kind: Kind, text: &str, detail: Detail) {
        self.transcript
            .push_to(&mut self.window, kind, text, detail);
    }

    pub fn finish(&mut self, detail: Detail) {
        self.transcript.finish_token(&mut self.window, detail);
    }

    pub fn rows(&self) -> u64 {
        self.window.row
    }
}

impl Transcript {
    fn next_row(&mut self, target: &mut impl Target) {
        self.row = target.advance(self.row);
        self.col = 0;
    }

    fn byte(&mut self, target: &mut impl Target, byte: u8, style: Style) {
        if self.row == 0 || usize::from(self.col) == target.edge() {
            self.next_row(target);
        }
        target.put(self.row, self.col, byte, style);
        self.col += 1;
    }

    fn scalar(&mut self, target: &mut impl Target, c: char, cells: usize, style: Style) {
        if c.is_ascii() {
            self.byte(target, c as u8, style);
            return;
        }
        if self.row == 0 || usize::from(self.col) + cells > target.edge() {
            self.next_row(target);
        }
        target.put_char(self.row, self.col, c, cells, style);
        self.col += cells as u8;
    }

    fn span(&mut self, target: &mut impl Target, mut bytes: &[u8], style: Style) {
        while !bytes.is_empty() {
            if self.row == 0 || usize::from(self.col) == target.edge() {
                self.next_row(target);
            }
            let n = bytes.len().min(target.edge() - usize::from(self.col));
            target.span(self.row, self.col, &bytes[..n], style);
            self.col += n as u8;
            bytes = &bytes[n..];
        }
    }

    fn literal(&mut self, target: &mut impl Target, text: &str, style: Style) {
        if printable_ascii(text.as_bytes()) {
            self.span(target, text.as_bytes(), style);
        } else {
            ascii_bytes(text, |b| self.byte(target, b, style));
        }
    }

    // Only the prefix of a full-mode Markdown line can change its style.
    // Once a terminal line state is reached, the entire printable span
    // shares one style; preserve scalar escaping for all other input.
    fn full_line(&mut self, target: &mut impl Target, text: &str, markdown: bool) {
        if !markdown {
            self.literal(target, text, Style::Normal);
            return;
        }
        if !printable_ascii(text.as_bytes()) {
            ascii_bytes(text, |b| {
                let style = self.state.highlight(b);
                self.byte(target, b, style);
            });
            return;
        }
        let mut bytes = text.as_bytes();
        while let Some((&b, tail)) = bytes.split_first() {
            let style = self.state.highlight(b);
            let stable = match self.state {
                Line::Body => Some(Style::Normal),
                Line::Heading => Some(Style::Heading),
                Line::OpenFence | Line::CloseFence | Line::CodeBody => Some(Style::Code),
                _ => None,
            };
            if stable == Some(style) {
                self.span(target, bytes, style);
                break;
            }
            self.byte(target, b, style);
            bytes = tail;
        }
    }

    // The compact grammar is intentionally bounded, not CommonMark. A
    // pending token doubles as lookahead for block prefixes and inline code.
    fn indent(&self) -> usize {
        match self.state {
            Line::List | Line::Quote => 2,
            Line::List3 => 3,
            Line::List4 => 4,
            Line::List5 => 5,
            _ => 0,
        }
    }

    fn wrap_indent(&mut self, target: &mut impl Target) {
        self.next_row(target);
        if self.state == Line::Quote {
            self.literal(target, "| ", Style::Muted);
        } else {
            self.literal(target, &"     "[..self.indent()], Style::Normal);
        }
    }

    fn compact_glyph(&mut self, target: &mut impl Target, c: char, style: Style) {
        let cells = glyph_cells(c);
        if usize::from(self.col) + cells > target.edge() && self.indent() != 0 {
            self.wrap_indent(target);
        }
        self.scalar(target, c, cells, style);
    }

    fn code_glyph(&mut self, target: &mut impl Target, c: char) {
        let cells = glyph_cells(c);
        if usize::from(self.col) + cells > target.edge() {
            self.next_row(target);
        }
        if self.col == 0 {
            self.literal(target, "  | ", Style::Muted);
        }
        self.scalar(target, c, cells, Style::Code);
    }

    fn compact_style(&self) -> Style {
        match self.state {
            Line::Heading | Line::Plain => Style::Heading,
            Line::Quote => Style::Muted,
            Line::CodeStart | Line::CodeBody => Style::Code,
            _ => Style::Normal,
        }
    }

    fn fence_language(token: &[u8]) -> Option<&str> {
        let lang = token.strip_prefix(b"\x60\x60\x60")?;
        if lang.len() <= 32
            && lang
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'.'))
        {
            std::str::from_utf8(lang).ok()
        } else {
            None
        }
    }

    // Only isolated single backticks participate. A doubled run is literal.
    // No delimiter is removed before its matching nonempty span is known.
    fn tick(bytes: &[u8], i: usize) -> bool {
        bytes[i] == b'\x60'
            && (i == 0 || !matches!(bytes[i - 1], b'\x60' | b'\\'))
            && bytes.get(i + 1) != Some(&b'\x60')
    }

    fn marker(bytes: &[u8], i: usize) -> usize {
        if Self::tick(bytes, i) {
            return 1;
        }
        if bytes[i] == b'*'
            && bytes.get(i + 1) == Some(&b'*')
            && (i == 0 || !matches!(bytes[i - 1], b'*' | b'\\'))
            && bytes.get(i + 2) != Some(&b'*')
        {
            return 2;
        }
        0
    }

    fn inline_candidate(token: &[u8]) -> bool {
        token.contains(&b'\x60') || token.contains(&b'*')
    }

    fn pending_inline<T: Target>(&self) -> bool {
        let token = &self.word[..usize::from(self.len)];
        if T::FAST_PARSER && !Self::inline_candidate(token) {
            return false;
        }
        let mut active = 0;
        let mut i = 0;
        while i < token.len() {
            let marker = Self::marker(token, i);
            if marker != 0 {
                if active == 0 {
                    active = marker;
                } else if active == marker {
                    active = 0;
                }
                i += marker;
            } else {
                i += 1;
            }
        }
        active != 0
    }

    fn finish_token(&mut self, target: &mut impl Target, detail: Detail) {
        if self.state == Line::CodeStart && self.len == 3 && &self.word[..3] == b"\x60\x60\x60" {
            self.len = 0;
            self.state = Line::Start;
        } else {
            self.flush_word(target, detail);
        }
    }

    fn flush_word<T: Target>(&mut self, target: &mut T, detail: Detail) {
        if self.len == 0 {
            return;
        }
        debug_assert!(detail == Detail::Compact);
        let len = usize::from(self.len);
        let word = self.word;
        let checked = (!T::FAST_PARSER)
            .then(|| std::str::from_utf8(&word[..len]).expect("complete UTF-8 token"));
        if matches!(self.state, Line::CodeStart | Line::CodeBody) {
            let token = checked.unwrap_or_else(|| {
                std::str::from_utf8(&word[..len]).expect("complete UTF-8 token")
            });
            for c in token.chars() {
                self.code_glyph(target, c);
            }
            self.state = Line::CodeBody;
            self.len = 0;
            return;
        }
        let indent = self.indent();
        let literal =
            self.state == Line::Plain || (T::FAST_PARSER && !Self::inline_candidate(&word[..len]));
        let bulk = T::BULK_ASCII
            && indent == 0
            && printable_ascii(&word[..len])
            && (literal || (!T::FAST_PARSER && !Self::inline_candidate(&word[..len])));
        // Printable ASCII already proves valid UTF-8; only decode scalar words.
        let token = if bulk {
            ""
        } else {
            checked
                .unwrap_or_else(|| std::str::from_utf8(&word[..len]).expect("complete UTF-8 token"))
        };
        let cells = if bulk {
            len
        } else {
            token.chars().map(glyph_cells).sum()
        };
        if self.col != 0
            && usize::from(self.col) + cells > target.edge()
            && cells + indent <= target.edge()
        {
            self.wrap_indent(target);
        }
        let style = self.compact_style();
        if bulk {
            self.span(target, &word[..len], style);
        }
        let mut i = if bulk { len } else { 0 };
        if T::FAST_PARSER && !bulk && literal {
            for c in token.chars() {
                self.compact_glyph(target, c, style);
            }
            i = len;
        }
        while i < len {
            let marker = if self.state == Line::Plain {
                0
            } else {
                Self::marker(&word[..len], i)
            };
            if marker != 0
                && let Some(end) =
                    (i + marker + 1..len).find(|&j| Self::marker(&word[..len], j) == marker)
            {
                let emphasis = if marker == 2 {
                    Style::Heading
                } else {
                    Style::InlineCode
                };
                for c in token[i + marker..end].chars() {
                    self.compact_glyph(target, c, emphasis);
                }
                i = end + marker;
            } else {
                let c = token[i..].chars().next().expect("token scalar");
                self.compact_glyph(target, c, style);
                i += c.len_utf8();
            }
        }
        if self.state == Line::Start {
            self.state = Line::Body;
        }
        self.len = 0;
    }

    // A block prefix is recognized only before a source ASCII space.
    // Unrecognized prefixes remain literal, including user-entered Markdown.
    fn compact_prefix(&mut self, target: &mut impl Target) -> bool {
        if self.state != Line::Start {
            return false;
        }
        let token = &self.word[..usize::from(self.len)];
        let next = match token {
            [b'-' | b'*' | b'+'] => Line::List,
            [b'>'] => Line::Quote,
            _ if !token.is_empty() && token.len() <= 6 && token.iter().all(|b| *b == b'#') => {
                Line::Heading
            }
            _ if (2..=4).contains(&token.len())
                && token.last() == Some(&b'.')
                && token[..token.len() - 1].iter().all(u8::is_ascii_digit) =>
            {
                match token.len() {
                    2 => Line::List3,
                    3 => Line::List4,
                    _ => Line::List5,
                }
            }
            _ => return false,
        };
        // A message label may precede the first source block; keep block
        // content on its own row rather than merging it into the label.
        if self.col != 0 {
            self.next_row(target);
        }
        match next {
            Line::List => self.literal(target, "- ", Style::Muted),
            Line::Quote => self.literal(target, "| ", Style::Muted),
            Line::List3 | Line::List4 | Line::List5 => {
                for i in 0..usize::from(self.len) {
                    self.byte(target, self.word[i], Style::Muted);
                }
                self.byte(target, b' ', Style::Muted);
            }
            _ => {}
        }
        self.state = next;
        self.len = 0;
        true
    }

    fn compact_byte<T: Target>(&mut self, target: &mut T, b: u8) {
        if self.state == Line::CodeStart {
            if b == b'\x60' && self.len < 3 {
                self.word[usize::from(self.len)] = b;
                self.len += 1;
                return;
            }
            // Only an exact three-backtick line is a supported closer.
            self.flush_word(target, Detail::Compact);
            self.state = Line::CodeBody;
        }
        if self.state == Line::CodeBody {
            self.code_glyph(target, char::from(b));
            return;
        }
        if b == b' ' && (self.state == Line::Plain || !self.pending_inline::<T>()) {
            if self.compact_prefix(target) {
                return;
            }
            self.flush_word(target, Detail::Compact);
            if self.state == Line::Start {
                self.state = Line::Body;
            }
            if usize::from(self.col) < target.edge() {
                self.byte(target, b, self.compact_style());
            }
            return;
        }
        if usize::from(self.len) == self.word.len() {
            self.flush_word(target, Detail::Compact);
        }
        self.word[usize::from(self.len)] = b;
        self.len += 1;
    }

    fn compact_char(&mut self, target: &mut impl Target, c: char) {
        if c.is_ascii() {
            self.compact_byte(target, c as u8);
            return;
        }
        if matches!(self.state, Line::CodeStart | Line::CodeBody) {
            self.flush_word(target, Detail::Compact);
            self.state = Line::CodeBody;
            self.code_glyph(target, c);
            return;
        }
        let mut bytes = [0; 4];
        let s = c.encode_utf8(&mut bytes).as_bytes();
        if usize::from(self.len) + s.len() > self.word.len() {
            self.flush_word(target, Detail::Compact);
        }
        let start = usize::from(self.len);
        self.word[start..start + s.len()].copy_from_slice(s);
        self.len += s.len() as u8;
    }

    fn compact_newline(&mut self, target: &mut impl Target) {
        if self.state == Line::Start
            && let Some(lang) = Self::fence_language(&self.word[..usize::from(self.len)])
        {
            // Language length is bounded; read in place after writing the label.
            let has_lang = !lang.is_empty();
            if self.col != 0 {
                self.next_row(target);
            }
            self.literal(target, "Code", Style::Muted);
            if has_lang {
                self.literal(target, " | ", Style::Muted);
                for i in 3..usize::from(self.len) {
                    self.byte(target, self.word[i], Style::Muted);
                }
            }
            self.len = 0;
            self.next_row(target);
            self.state = Line::CodeStart;
            return;
        }
        if self.state == Line::CodeStart && self.len == 3 && &self.word[..3] == b"\x60\x60\x60" {
            self.len = 0;
            self.state = Line::Start;
            return;
        }
        self.flush_word(target, Detail::Compact);
        if self.state == Line::CodeStart && self.col == 0 {
            self.literal(target, "  | ", Style::Muted);
        }
        self.next_row(target);
        self.state = match self.state {
            Line::CodeStart | Line::CodeBody => Line::CodeStart,
            Line::Plain => Line::Plain,
            _ => Line::Start,
        };
    }

    fn multiline(&mut self, target: &mut impl Target, text: &str, markdown: bool, detail: Detail) {
        for part in text.split_inclusive('\n') {
            let line = part.strip_suffix('\n');
            if detail == Detail::Compact {
                visible_chars(line.unwrap_or(part), |c| self.compact_char(target, c));
            } else {
                self.full_line(target, line.unwrap_or(part), markdown);
            }
            if line.is_some() {
                if detail == Detail::Compact {
                    self.compact_newline(target);
                } else {
                    self.next_row(target);
                    self.state = if markdown {
                        self.state.newline()
                    } else {
                        Line::Body
                    };
                }
            }
        }
    }

    /// One scan, one existing desired plane. Circular addressing is local
    /// to replay; normalize before exposing the screen to the caller.
    pub fn replay<T>(
        &mut self,
        screen: &mut Screen,
        region: (usize, usize, usize, usize),
        detail: Detail,
        visit: impl FnOnce(&mut dyn FnMut(Event<'_>) -> std::io::Result<()>) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let (top, bottom, left, edge) = region;
        check_region(screen, top, bottom, left, edge);
        let mut target = Live {
            screen,
            top,
            bottom,
            left,
            edge,
            scroll: Scroll::Ring(0),
        };
        let result = visit(&mut |event| {
            self.push_to(&mut target, event.kind, event.text, detail);
            Ok(())
        });
        target.screen.rotate_region(
            top,
            bottom,
            left,
            left + edge,
            match target.scroll {
                Scroll::Ring(n) => usize::from(n),
                Scroll::Copy | Scroll::Batch(_) => 0,
            },
        );
        result
    }

    /// Project already committed text fragments in order; normalize once.
    pub fn push_deltas<'a>(
        &mut self,
        screen: &mut Screen,
        region: (usize, usize, usize, usize),
        detail: Detail,
        mut texts: impl ExactSizeIterator<Item = &'a str>,
    ) {
        if texts.len() <= 1 {
            if let Some(text) = texts.next() {
                self.push_offset(screen, region, Kind::TextDelta, text, detail);
            }
            return;
        }
        let (top, bottom, left, edge) = region;
        check_region(screen, top, bottom, left, edge);
        let mut target = Live {
            screen,
            top,
            bottom,
            left,
            edge,
            scroll: Scroll::Batch(2),
        };
        for text in texts {
            self.push_to(&mut target, Kind::TextDelta, text, detail);
        }
        if let Scroll::Ring(origin) = target.scroll {
            target
                .screen
                .rotate_region(top, bottom, left, left + edge, usize::from(origin));
        }
    }

    /// Finalize a read-only projection at end of a durable stream.
    /// Call only when no subsequent adjacent delta will be supplied.
    pub fn finish(
        &mut self,
        screen: &mut Screen,
        region: (usize, usize, usize, usize),
        detail: Detail,
    ) {
        let (top, bottom, left, edge) = region;
        check_region(screen, top, bottom, left, edge);
        self.finish_token(
            &mut Live {
                screen,
                top,
                bottom,
                left,
                edge,
                scroll: Scroll::Copy,
            },
            detail,
        );
    }

    /// Apply committed events in order. New transcript requires a cleared
    /// desired plane; geometry must stay unchanged until a fresh replay.
    pub fn push(&mut self, screen: &mut Screen, kind: Kind, text: &str) {
        self.push_until(screen, screen.size().1 - 1, kind, text);
    }

    /// Bottom is exclusive, computed from the current layout. A changed
    /// region requires a new projection from the journal.
    pub fn push_until(&mut self, screen: &mut Screen, bottom: usize, kind: Kind, text: &str) {
        self.push_region(screen, bottom, screen.size().0, kind, text);
    }

    /// Left-hand transcript; dimensions are derived by the caller, never retained.
    pub fn push_region(
        &mut self,
        screen: &mut Screen,
        bottom: usize,
        edge: usize,
        kind: Kind,
        text: &str,
    ) {
        self.push_detail(screen, (bottom, edge), kind, text, Detail::Full);
    }

    pub fn push_detail(
        &mut self,
        screen: &mut Screen,
        region: (usize, usize),
        kind: Kind,
        text: &str,
        detail: Detail,
    ) {
        self.push_offset(screen, (1, region.0, 0, region.1), kind, text, detail);
    }

    pub fn push_offset(
        &mut self,
        screen: &mut Screen,
        region: (usize, usize, usize, usize),
        kind: Kind,
        text: &str,
        detail: Detail,
    ) {
        let (top, bottom, left, edge) = region;
        check_region(screen, top, bottom, left, edge);
        self.push_to(
            &mut Live {
                screen,
                top,
                bottom,
                left,
                edge,
                scroll: Scroll::Copy,
            },
            kind,
            text,
            detail,
        );
    }

    // Only the transcript is summarized, never the trusted approval surface.
    // Avoid claiming success from an approved request or an opaque result.
    fn compact_tool(&mut self, target: &mut impl Target, kind: Kind, text: &str) -> bool {
        let (prefix, style, continued, next) = match kind {
            Kind::ToolRequested => ("  > Tool: ", Style::Muted, false, Line::ToolRequest),
            Kind::ToolApproved => (
                "  allowed",
                Style::Muted,
                self.state == Line::ToolRequest,
                Line::ToolAllowed,
            ),
            Kind::ToolDenied => (
                "  denied",
                Style::Warning,
                self.state == Line::ToolRequest,
                Line::Outside,
            ),
            Kind::ToolResult => (
                "  result recorded",
                Style::Muted,
                self.state == Line::ToolAllowed,
                Line::Outside,
            ),
            _ => return false,
        };
        // Keep status tokens intact on narrow terminals.
        if self.row == 0
            || (self.col != 0
                && (!continued || usize::from(self.col) + prefix.len() > target.edge()))
        {
            self.next_row(target);
        }
        self.literal(target, prefix, style);
        if kind == Kind::ToolRequested {
            let name = text.split_once(": ").map(|(name, _)| name).unwrap_or("");
            if !name.is_empty()
                && name.len() <= 48
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            {
                self.literal(target, name, Style::Normal);
            } else {
                self.literal(target, "(see details)", Style::Normal);
            }
        }
        self.state = next;
        true
    }

    fn compact_stats(&mut self, target: &mut impl Target, stats: crate::journal::TurnStats) {
        use std::io::Write;
        if self.row == 0 || self.col != 0 {
            self.next_row(target);
        }
        self.next_row(target);
        let mut buf = [0u8; 32];
        let mut out = std::io::Cursor::new(&mut buf[..]);
        write!(
            &mut out,
            "{}.{}s",
            stats.elapsed_ms / 1000,
            stats.elapsed_ms / 100 % 10
        )
        .expect("bounded duration");
        let len = out.position() as usize;
        self.span(target, &buf[..len], Style::Muted);
        if let Some((input, output)) = stats.tokens {
            self.literal(target, " (", Style::Muted);
            for (arrow, count) in [('↑', input), ('↓', output)] {
                if arrow == '↓' {
                    self.literal(target, " ", Style::Muted);
                }
                self.scalar(target, arrow, 1, Style::Muted);
                let mut out = std::io::Cursor::new(&mut buf[..]);
                write!(&mut out, "{count}").expect("bounded token count");
                let len = out.position() as usize;
                self.span(target, &buf[..len], Style::Muted);
            }
            self.literal(target, ")", Style::Muted);
        }
    }

    fn push_to(&mut self, target: &mut impl Target, kind: Kind, text: &str, detail: Detail) {
        // Adjacent deltas keep the bounded incomplete word. Every other
        // committed event closes that word before new layout/labels.
        if kind != Kind::TextDelta {
            self.finish_token(target, detail);
        }
        if detail == Detail::Compact {
            // Successful terminal state is represented by the idle composer.
            // Keep nonempty terminal payloads and every abnormal outcome visible.
            if kind == Kind::TurnCompleted
                && let Ok(stats) = crate::journal::TurnStats::decode(text)
            {
                if let Some(stats) = stats {
                    self.compact_stats(target, stats);
                }
                self.state = Line::Outside;
                return;
            }
            if self.compact_tool(target, kind, text) {
                return;
            }
        }
        if detail == Detail::Compact
            && matches!(kind, Kind::TurnStarted | Kind::User)
            && self.row != 0
        {
            if self.col != 0 {
                self.next_row(target);
            }
            self.next_row(target);
        }
        if detail == Detail::Compact
            && matches!(kind, Kind::Assistant | Kind::TextDelta)
            && self.state == Line::PromptEnd
        {
            // A blank line separates the user's prompt from the reply.
            if self.col != 0 {
                self.next_row(target);
            }
            self.next_row(target);
        }
        let style = match kind {
            Kind::ToolApproved | Kind::TurnCompleted => Style::Success,
            Kind::ToolRequested
            | Kind::ToolDenied
            | Kind::CancelRequested
            | Kind::TurnCancelled
            | Kind::TurnFailed
            | Kind::TurnAbandoned => Style::Warning,
            _ => Style::Normal,
        };
        if let Some(prefix) = label(
            kind,
            !matches!(
                self.state,
                Line::Outside | Line::ToolRequest | Line::ToolAllowed | Line::PromptEnd
            ),
        ) {
            // A trailing LF already advanced to the next empty row.
            if self.row == 0 || self.col != 0 {
                self.next_row(target);
            }
            self.state = Line::Start;
            let label_style = if detail == Detail::Compact {
                match kind {
                    Kind::TurnStarted | Kind::User => Style::Heading,
                    Kind::TextDelta | Kind::Assistant => Style::Muted,
                    _ => style,
                }
            } else {
                style
            };
            match (detail, kind) {
                (Detail::Compact, Kind::TurnStarted | Kind::User) => {
                    self.byte(target, b'>', Style::SentArrow);
                    self.byte(target, b' ', label_style);
                }
                (Detail::Compact, Kind::Assistant | Kind::TextDelta) => {}
                _ => self.literal(target, prefix, label_style),
            }
        }
        match kind {
            Kind::TextDelta | Kind::Assistant => self.multiline(target, text, true, detail),
            Kind::TurnStarted | Kind::User => {
                self.state = if detail == Detail::Compact {
                    Line::Plain
                } else {
                    Line::Body
                };
                self.multiline(target, text, false, detail);
            }
            // Tool data must remain literal and visibly escaped. Formatting
            // never substitutes for an exact approval display.
            _ => self.literal(target, text, style),
        }
        if kind != Kind::TextDelta {
            self.flush_word(target, detail);
            self.state =
                if detail == Detail::Compact && matches!(kind, Kind::User | Kind::TurnStarted) {
                    Line::PromptEnd
                } else {
                    Line::Outside
                };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Freeze the old scalar projection as a compile-time alternate target.
    // Both arms retain the same state machine, journal, geometry and output.
    struct Scalar<T, const BULK: bool = false, const FAST: bool = true>(T);
    impl<T: Target, const BULK: bool, const FAST: bool> Target for Scalar<T, BULK, FAST> {
        const BULK_ASCII: bool = BULK;
        const FAST_PARSER: bool = FAST;
        fn edge(&self) -> usize {
            self.0.edge()
        }
        fn advance(&mut self, row: u8) -> u8 {
            self.0.advance(row)
        }
        fn put(&mut self, row: u8, col: u8, byte: u8, style: Style) {
            self.0.put(row, col, byte, style)
        }
        fn put_char(&mut self, row: u8, col: u8, c: char, cells: usize, style: Style) {
            self.0.put_char(row, col, c, cells, style)
        }
        fn span(&mut self, row: u8, col: u8, bytes: &[u8], style: Style) {
            self.0.span(row, col, bytes, style)
        }
    }

    fn render<T: Target>(
        target: &mut T,
        t: &mut Transcript,
        detail: Detail,
        visit: impl FnOnce(&mut dyn FnMut(Event<'_>) -> std::io::Result<()>) -> std::io::Result<u64>,
    ) {
        visit(&mut |e| {
            t.push_to(target, e.kind, e.text, detail);
            Ok(())
        })
        .unwrap();
    }

    fn project<const BULK: bool>(
        w: usize,
        h: usize,
        detail: Detail,
        visit: impl FnOnce(&mut dyn FnMut(Event<'_>) -> std::io::Result<()>) -> std::io::Result<u64>,
    ) -> (Screen, Transcript) {
        project_mode::<BULK, true>(w, h, detail, visit)
    }

    fn project_mode<const BULK: bool, const FAST: bool>(
        w: usize,
        h: usize,
        detail: Detail,
        visit: impl FnOnce(&mut dyn FnMut(Event<'_>) -> std::io::Result<()>) -> std::io::Result<u64>,
    ) -> (Screen, Transcript) {
        let mut screen = Screen::new(w, h).unwrap();
        let mut t = Transcript::default();
        let top = 1;
        let bottom = h - 1;
        let mut target = Live {
            screen: &mut screen,
            top,
            bottom,
            left: 0,
            edge: w,
            scroll: Scroll::Ring(0),
        };
        if BULK && FAST {
            render(&mut target, &mut t, detail, visit);
        } else {
            let mut reference = Scalar::<_, BULK, FAST>(target);
            render(&mut reference, &mut t, detail, visit);
            target = reference.0;
        }
        let offset = match target.scroll {
            Scroll::Ring(n) => usize::from(n),
            Scroll::Copy | Scroll::Batch(_) => 0,
        };
        target.screen.rotate_region(top, bottom, 0, w, offset);
        t.finish(&mut screen, (top, bottom, 0, w), detail);
        (screen, t)
    }

    fn ring_fixture(
        w: usize,
        h: usize,
        left: usize,
        edge: usize,
        detail: Detail,
        unicode: bool,
    ) -> (Screen, Transcript) {
        let mut screen = Screen::new(w, h).unwrap();
        let mut t = Transcript::default();
        for row in 0..h {
            screen.paint(row, 0, &"=".repeat(w), Style::Muted);
        }
        for row in 1..h - 3 {
            screen.clear_region_row(row, left, left + edge);
        }
        let region = (1, h - 3, left, edge);
        t.push_offset(&mut screen, region, Kind::TurnStarted, "fixture", detail);
        let seed = if unicode {
            "русский text ↑\n"
        } else {
            "ordinary text ↑\n"
        };
        for _ in 0..h * 2 {
            t.push_offset(&mut screen, region, Kind::TextDelta, seed, detail);
        }
        (screen, t)
    }

    fn ring_case(case: usize) -> &'static str {
        match case {
            0 => "word ",
            1 => "word\n",
            2 => "ordinary text\nordinary text\nordinary text\nordinary text\n",
            3 => "русский текст ñ\nрусский текст ñ\nрусский текст ñ\nрусский текст ñ\n",
            4 => "```rust\nlet a = 1;\n```\n# Heading\n",
            _ => {
                "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz"
            }
        }
    }

    #[test]
    fn ring_batch_matches_copy_projection() {
        for (w, h, left, edge) in [
            (12, 6, 0, 12),
            (39, 10, 2, 34),
            (120, 40, 0, 120),
            (120, 40, 4, 112),
            (240, 80, 4, 232),
        ] {
            let region = (1, h - 3, left, edge);
            for detail in [Detail::Compact, Detail::Full] {
                for unicode in [false, true] {
                    let (mut a, mut ta) = ring_fixture(w, h, left, edge, detail, unicode);
                    let (mut b, mut tb) = ring_fixture(w, h, left, edge, detail, unicode);
                    let (mut x, mut y) = (Vec::new(), Vec::new());
                    a.draw(&mut x).unwrap();
                    b.draw(&mut y).unwrap();
                    assert_eq!(x, y);
                    for i in 0..100 {
                        let texts = [
                            ring_case(i % 6),
                            "`",
                            "code",
                            " with space",
                            "`",
                            "\n",
                            "👍",
                            "русский",
                            "\x1b[2J",
                            "tail ",
                        ];
                        let n = 1 + i % texts.len();
                        for text in &texts[..n] {
                            ta.push_offset(&mut a, region, Kind::TextDelta, text, detail);
                        }
                        tb.push_deltas(&mut b, region, detail, texts[..n].iter().copied());
                        x.clear();
                        y.clear();
                        a.draw(&mut x).unwrap();
                        b.draw(&mut y).unwrap();
                        assert_eq!(x, y, "{w} {h} {left} {i}");
                        assert_eq!(
                            (ta.row, ta.col, ta.state as u8, ta.len, ta.word),
                            (tb.row, tb.col, tb.state as u8, tb.len, tb.word)
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "matched copy vs batch ring projection and ANSI"]
    fn ring_batch_ab() {
        use std::time::Instant;
        fn arm<const RING: bool>(
            w: usize,
            h: usize,
            left: usize,
            case: usize,
            n: usize,
        ) -> (u128, usize) {
            let edge = if left == 0 { w } else { (w - left * 2).min(88) };
            let region = (1, h - 3, left, edge);
            let detail = Detail::Compact;
            let (mut screen, mut t) = ring_fixture(w, h, left, edge, detail, case == 3);
            let mut wire = Vec::with_capacity(w * h * 16 + 1024);
            screen.draw(&mut wire).unwrap();
            let cap = wire.capacity();
            let text = ring_case(case);
            let mut elapsed = 0;
            let mut bytes = 0;
            for _ in 0..512 {
                wire.clear();
                let start = Instant::now();
                if RING {
                    t.push_deltas(&mut screen, region, detail, std::iter::repeat_n(text, n));
                } else {
                    for _ in 0..n {
                        t.push_offset(&mut screen, region, Kind::TextDelta, text, detail);
                    }
                }
                screen.draw(&mut wire).unwrap();
                elapsed += start.elapsed().as_nanos();
                bytes += std::hint::black_box(wire.len());
            }
            assert_eq!(wire.capacity(), cap);
            (elapsed, bytes)
        }
        for (w, h, left) in [(120, 40, 0), (120, 40, 4), (240, 80, 6)] {
            for case in 0..6 {
                for n in [1, 3, 8, 16] {
                    for round in 0..8 {
                        let mut expected = None;
                        for variant in [round % 2, 1 - round % 2] {
                            let (ns, bytes) = if variant == 0 {
                                arm::<false>(w, h, left, case, n)
                            } else {
                                arm::<true>(w, h, left, case, n)
                            };
                            if let Some(b) = expected {
                                assert_eq!(bytes, b)
                            } else {
                                expected = Some(bytes);
                            }
                            println!(
                                "ring-ab w={w} h={h} left={left} case={case} n={n} round={round} arm={variant} frames=512 ns={ns} ansi={bytes}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn simplified_parser_matches_previous_projection() {
        let cases = [
            "ASCII body words heading and long words abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnop",
            "Russian: Привет мир, ñ e\u{301} and emoji 👍.",
            "# Heading long words\n- list abcdefghijklmnopqrstuvwxyz\n1. item\n> quote words",
            "inline `code with space` `` literal `unclosed and escaped \\`",
            "```rust\nlet example = 42;\n```\n",
            "\x1b[2J and\t controls\n\n",
            " `a` `b c` `` \\` `русский код` ",
        ];
        for (w, h) in [(12, 5), (13, 8), (80, 24), (120, 40), (240, 80)] {
            for detail in [Detail::Compact, Detail::Full] {
                for split in [false, true] {
                    let visit = |f: &mut dyn FnMut(Event<'_>) -> std::io::Result<()>| {
                        let mut n = 0;
                        for input in cases {
                            for (kind, text) in [
                                (Kind::TurnStarted, input),
                                (Kind::TextDelta, input),
                                (Kind::TurnCompleted, "stats/1 1000 2 3"),
                            ] {
                                if split && kind == Kind::TextDelta {
                                    for c in text.chars() {
                                        f(Event {
                                            sequence: n,
                                            timestamp_ms: 0,
                                            kind,
                                            text: c.encode_utf8(&mut [0; 4]),
                                        })?;
                                        n += 1;
                                    }
                                } else {
                                    f(Event {
                                        sequence: n,
                                        timestamp_ms: 0,
                                        kind,
                                        text,
                                    })?;
                                    n += 1;
                                }
                            }
                        }
                        Ok(n)
                    };
                    let (mut a, ta) = project_mode::<true, false>(w, h, detail, visit);
                    let (mut b, tb) = project_mode::<true, true>(w, h, detail, visit);
                    let (mut x, mut y) = (Vec::new(), Vec::new());
                    a.draw(&mut x).unwrap();
                    b.draw(&mut y).unwrap();
                    assert_eq!(x, y, "{w} {h} {split}");
                    assert_eq!(
                        (ta.row, ta.col, ta.len, ta.state as u8, ta.word),
                        (tb.row, tb.col, tb.len, tb.state as u8, tb.word)
                    );
                }
            }
        }
        assert_eq!(std::mem::size_of::<Transcript>(), 68);
    }

    #[test]
    #[ignore = "matched original bulk ASCII parser versus simplified parser"]
    fn simplified_parser_ab() {
        use std::time::Instant;
        fn arm<const FAST: bool>(input: &str, split: bool) -> (u128, usize) {
            let start = Instant::now();
            let mut bytes = 0;
            for _ in 0..32 {
                let (mut screen, _) = project_mode::<true, FAST>(120, 40, Detail::Compact, |f| {
                    let mut n = 0;
                    for _ in 0..32 {
                        for (kind, text) in [
                            (Kind::TurnStarted, "fixture"),
                            (Kind::TextDelta, input),
                            (Kind::TurnCompleted, "stats/1 1000 2 3"),
                        ] {
                            if split && kind == Kind::TextDelta {
                                for part in text.split_inclusive(' ') {
                                    f(Event {
                                        sequence: n,
                                        timestamp_ms: 0,
                                        kind,
                                        text: part,
                                    })?;
                                    n += 1;
                                }
                            } else {
                                f(Event {
                                    sequence: n,
                                    timestamp_ms: 0,
                                    kind,
                                    text,
                                })?;
                                n += 1;
                            }
                        }
                    }
                    Ok(n)
                });
                let mut wire = Vec::new();
                screen.draw(&mut wire).unwrap();
                bytes += std::hint::black_box(wire.len());
            }
            (start.elapsed().as_nanos(), bytes)
        }
        for (case, line) in [
            "History ordinary English words and some code.\n",
            "History English русский ñ and some `code`.\n",
            "Русский текст с обычными словами, кириллица и код.\n",
            "```rust\nlet a = 1;\n```\n\n",
            "- list with `inline code` and `` repeated \\` markers\n",
            "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnop\n",
        ]
        .into_iter()
        .enumerate()
        {
            let input = line.repeat(32);
            for split in [false, true] {
                for round in 0..10 {
                    let mut expected = None;
                    for variant in [round % 2, 1 - round % 2] {
                        let (ns, bytes) = if variant == 0 {
                            arm::<false>(&input, split)
                        } else {
                            arm::<true>(&input, split)
                        };
                        if let Some(b) = expected {
                            assert_eq!(bytes, b);
                        } else {
                            expected = Some(bytes);
                        }
                        println!(
                            "parser-ab case={case} split={split} round={round} arm={variant} iters=32 ns={ns} ansi={bytes}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn bulk_ascii_word_projection_matches_scalar() {
        let cases = [
            "ASCII body words heading and long words abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnop",
            "Russian: Привет мир, ñ e\u{301} and emoji 👍.",
            "# Heading long words\n- list abcdefghijklmnopqrstuvwxyz\n1. item\n> quote words",
            "inline `code with space` `` literal `unclosed and escaped \\`",
            "```rust\nlet example = 42;\n```\n",
            "\x1b[2J and\t controls\n\n",
        ];
        for (w, h) in [(12, 5), (13, 8), (80, 24), (120, 40), (240, 80)] {
            for detail in [Detail::Compact, Detail::Full] {
                for split in [false, true] {
                    let visit = |f: &mut dyn FnMut(Event<'_>) -> std::io::Result<()>| {
                        let mut n = 0;
                        for input in cases {
                            for (kind, text) in [
                                (Kind::TurnStarted, input),
                                (Kind::TextDelta, input),
                                (Kind::TurnCompleted, "stats/1 1000 2 3"),
                            ] {
                                if split && kind == Kind::TextDelta {
                                    for c in text.chars() {
                                        f(Event {
                                            sequence: n,
                                            timestamp_ms: 0,
                                            kind,
                                            text: c.encode_utf8(&mut [0; 4]),
                                        })?;
                                        n += 1;
                                    }
                                } else {
                                    f(Event {
                                        sequence: n,
                                        timestamp_ms: 0,
                                        kind,
                                        text,
                                    })?;
                                    n += 1;
                                }
                            }
                        }
                        Ok(n)
                    };
                    let (mut a, mut ta) = project::<false>(w, h, detail, visit);
                    let (mut b, mut tb) = project::<true>(w, h, detail, visit);
                    let (mut x, mut y) = (Vec::new(), Vec::new());
                    a.draw(&mut x).unwrap();
                    b.draw(&mut y).unwrap();
                    assert_eq!(x, y, "{w} {h} {split}");
                    ta.push_offset(
                        &mut a,
                        (1, h - 1, 0, w),
                        Kind::TurnStarted,
                        "next continuation",
                        detail,
                    );
                    tb.push_offset(
                        &mut b,
                        (1, h - 1, 0, w),
                        Kind::TurnStarted,
                        "next continuation",
                        detail,
                    );
                    x.clear();
                    y.clear();
                    a.draw(&mut x).unwrap();
                    b.draw(&mut y).unwrap();
                    assert_eq!(x, y);
                }
            }
        }
    }

    #[test]
    #[ignore = "matched scalar/bulk word projection including full journal validation"]
    fn history_word_ab() {
        use crate::runtime::Runtime;
        use std::{fs, time::Instant};
        let path =
            std::env::temp_dir().join(format!("ovvu-history-word-ab-{}.bin", std::process::id()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let mut runtime = Runtime::default();
        let session = runtime.create(&path).unwrap();
        let _cleanup = Cleanup(path.clone());
        for case in 0..3 {
            let input = match case {
                0 => "History fixture with ordinary English words and some `code`.\n",
                1 => "History fixture with English, русский, ñ and some `code`.\n",
                _ => "Русский текст с обычными словами, кириллица и код.\n",
            }
            .repeat(12);
            // Separate journal per distribution. All variants read the same bytes.
            let p = path.with_extension(format!("{case}.bin"));
            let mut r = Runtime::default();
            let id = r.create(&p).unwrap();
            let _guard = Cleanup(p.clone());
            for i in 0..128 {
                let t = r
                    .submit(id, i * 3, "synthetic history", |_, _| Ok(()))
                    .unwrap();
                r.receive_deltas(t, &[(i * 3 + 1, input.as_str()); 16])
                    .unwrap();
                r.complete_with_stats(
                    t,
                    i * 3 + 2,
                    crate::journal::TurnStats {
                        elapsed_ms: 1320,
                        tokens: Some((1200, 134)),
                    },
                )
                .unwrap();
            }
            let bytes = fs::metadata(&p).unwrap().len();
            let draw = |r: &mut Runtime, bulk: bool| {
                let (mut screen, _) = if bulk {
                    project::<true>(120, 40, Detail::Compact, |f| r.visit(id, f))
                } else {
                    project::<false>(120, 40, Detail::Compact, |f| r.visit(id, f))
                };
                let mut wire = Vec::new();
                screen.draw(&mut wire).unwrap();
                wire
            };
            assert_eq!(draw(&mut r, false), draw(&mut r, true));
            for round in 0..10 {
                for arm in [round % 2, 1 - round % 2, 2] {
                    let start = Instant::now();
                    let n = if arm == 2 {
                        r.visit(id, |_| Ok(())).unwrap() as usize
                    } else {
                        std::hint::black_box(draw(&mut r, arm == 1)).len()
                    };
                    println!(
                        "history-word case={case} bytes={bytes} round={round} arm={arm} ns={} output={n}",
                        start.elapsed().as_nanos()
                    );
                }
            }
            r.close(id).unwrap();
        }
        runtime.close(session).unwrap();
    }

    #[test]
    fn replay_ring_matches_incremental_projection_and_continuation() {
        for (w, h, region) in [
            (13, 5, (1, 4, 0, 13)),
            (120, 40, (1, 39, 0, 120)),
            (160, 32, (3, 27, 6, 88)),
        ] {
            for detail in [Detail::Full, Detail::Compact] {
                let mut a = Screen::new(w, h).unwrap();
                let mut b = Screen::new(w, h).unwrap();
                for s in [&mut a, &mut b] {
                    s.paint(0, 0, "Header", Style::Heading);
                    s.paint(h - 1, 0, "Footer", Style::Muted);
                }
                let mut t = Transcript::default();
                let mut r = Transcript::default();
                let text = "plain \u{416} # text\n```rust\nlet a = 1;\n```\n".repeat(90);
                let events = [
                    (Kind::TurnStarted, "prompt"),
                    (Kind::TextDelta, text.as_str()),
                    (Kind::TextDelta, "pending"),
                ];
                for (kind, text) in events {
                    t.push_offset(&mut a, region, kind, text, detail);
                }
                r.replay(&mut b, region, detail, |f| {
                    for (i, (kind, text)) in events.into_iter().enumerate() {
                        f(Event {
                            sequence: i as u64,
                            timestamp_ms: 0,
                            kind,
                            text,
                        })?;
                    }
                    Ok(events.len() as u64)
                })
                .unwrap();
                let mut x = Vec::new();
                let mut y = Vec::new();
                a.draw(&mut x).unwrap();
                b.draw(&mut y).unwrap();
                assert_eq!(x, y);
                t.push_offset(&mut a, region, Kind::TextDelta, " continuation", detail);
                r.push_offset(&mut b, region, Kind::TextDelta, " continuation", detail);
                t.finish(&mut a, region, detail);
                r.finish(&mut b, region, detail);
                x.clear();
                y.clear();
                a.draw(&mut x).unwrap();
                b.draw(&mut y).unwrap();
                assert_eq!(x, y);
            }
        }
    }

    #[test]
    fn transcript_has_bounded_word_scratch() {
        assert_eq!(std::mem::size_of::<Transcript>(), 68);
        assert_eq!(std::mem::align_of::<Transcript>(), 1);
    }

    #[test]
    fn maximum_geometry_handles_pending_wrap_and_scroll_without_overflow() {
        let mut screen = Screen::new(MAX_WIDTH, MAX_ROWS).unwrap();
        let mut t = Transcript::default();
        t.push(
            &mut screen,
            Kind::TextDelta,
            &"x".repeat(MAX_WIDTH - "Agent: ".len()),
        );
        assert_eq!(usize::from(t.col), MAX_WIDTH);
        t.push(&mut screen, Kind::TextDelta, "x");
        assert_eq!((t.row, t.col), (2, 1));
        t.push(&mut screen, Kind::TextDelta, &"x\n".repeat(MAX_ROWS * 2));
        assert_eq!(usize::from(t.row), MAX_ROWS - 2);
        assert_eq!(t.col, 0);
        t.push(&mut screen, Kind::TurnCompleted, "");
        assert!(t.state == Line::Outside);
    }
    #[test]
    fn history_tail_equals_live_projection_including_styles() {
        let long = "abcdefghijklmnopqrstuvwxyz".repeat(80);
        let events = [
            (Kind::TurnStarted, "test\nnext"),
            (Kind::TextDelta, "# Heading\n\x60\x60"),
            (Kind::TextDelta, "\x60rust\nlet x=1;\n\x60\x60\x60\n"),
            (Kind::ToolRequested, "hello\nliteral"),
            (Kind::ToolDenied, ""),
            (Kind::TextDelta, "Ж\n"),
            (Kind::TextDelta, long.as_str()),
            (Kind::TurnCompleted, ""),
        ];
        for (width, rows, edge) in [(12, 5, 12), (40, 12, 40), (100, 24, 74)] {
            let bottom = rows - 1;
            let mut live = Screen::new(width, rows).unwrap();
            let mut window = Screen::new(width, rows).unwrap();
            let mut transcript = Transcript::default();
            for (kind, text) in events {
                transcript.push_region(&mut live, bottom, edge, kind, text);
            }
            let total = {
                let mut count = HistoryPage::new(&mut window, bottom, edge, u64::MAX);
                for (kind, text) in events {
                    count.push(kind, text);
                }
                count.rows()
            };
            assert!(total >= (bottom - 1) as u64);
            let mut blank = Screen::new(width, rows).unwrap();
            let mut a = Vec::new();
            let mut b = Vec::new();
            window.draw(&mut a).unwrap();
            blank.draw(&mut b).unwrap();
            assert_eq!(a, b, "count pass must not paint");
            window.invalidate();
            let mut page =
                HistoryPage::new(&mut window, bottom, edge, total - (bottom - 1) as u64 + 1);
            for (kind, text) in events {
                page.push(kind, text);
            }
            a.clear();
            b.clear();
            live.draw(&mut a).unwrap();
            window.draw(&mut b).unwrap();
            assert_eq!(a, b, "{width}x{rows}");
        }
    }
    #[test]
    fn inset_scroll_and_history_keep_chrome_and_gutters() {
        let (width, rows) = (160, 32);
        let region = (3, 27, 6, 88);
        let mut live = Screen::new(width, rows).unwrap();
        let mut window = Screen::new(width, rows).unwrap();
        for screen in [&mut live, &mut window] {
            screen.paint(1, 6, "ovvu", Style::Heading);
            screen.paint(27, 6, "composer", Style::Normal);
        }
        let text = "word wrapping across the conversation area\n".repeat(90);
        let events = [
            (Kind::TurnStarted, "Prompt"),
            (Kind::TextDelta, text.as_str()),
            (Kind::TurnCompleted, ""),
        ];
        let mut transcript = Transcript::default();
        for (kind, text) in events {
            transcript.push_offset(&mut live, region, kind, text, Detail::Compact);
        }
        let total = {
            let mut count = HistoryPage::new_region(&mut window, region, u64::MAX);
            for (kind, text) in events {
                count.push_detail(kind, text, Detail::Compact);
            }
            count.finish(Detail::Compact);
            count.rows()
        };
        let mut page = HistoryPage::new_region(
            &mut window,
            region,
            total - (region.1 - region.0) as u64 + 1,
        );
        for (kind, text) in events {
            page.push_detail(kind, text, Detail::Compact);
        }
        page.finish(Detail::Compact);
        let mut a = Vec::new();
        let mut b = Vec::new();
        live.draw(&mut a).unwrap();
        window.draw(&mut b).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn wide_cjk_live_history_and_count_share_geometry() {
        let text = format!(
            "{}界語\n- 日本語 漢字 한글\n> abc界 カナ\n```rust\n{}界\n```\n{}\n",
            "x".repeat(11),
            "y".repeat(31),
            "漢字あカ한𠀀".repeat(80)
        );
        for (w, h) in [(12, 5), (39, 7), (40, 12), (120, 40)] {
            let region = (1, h - 1, 0, w);
            let mut a = Screen::new(w, h).unwrap();
            let mut b = Screen::new(w, h).unwrap();
            let mut t = Transcript::default();
            for c in text.chars() {
                t.push_offset(
                    &mut a,
                    region,
                    Kind::TextDelta,
                    c.encode_utf8(&mut [0; 4]),
                    Detail::Compact,
                );
            }
            t.finish(&mut a, region, Detail::Compact);
            let mut count = HistoryCount::new(w);
            count.push_detail(Kind::TextDelta, &text, Detail::Compact);
            count.finish(Detail::Compact);
            let total = count.rows();
            let mut p = HistoryPage::new_region(
                &mut b,
                region,
                total
                    .saturating_sub((h - 2) as u64)
                    .saturating_add(1)
                    .max(1),
            );
            p.push_detail(Kind::TextDelta, &text, Detail::Compact);
            p.finish(Detail::Compact);
            assert_eq!(p.rows(), total);
            let (mut aa, mut bb) = (Vec::new(), Vec::new());
            a.draw(&mut aa).unwrap();
            b.draw(&mut bb).unwrap();
            assert_eq!(aa, bb, "{w}x{h}");
            assert!(std::str::from_utf8(&aa).unwrap().contains('漢'));
            assert!(!aa.contains(&0x7f));
        }
    }

    #[test]
    fn unicode_single_cell_stream_and_history_are_equivalent() {
        let text = "Привет! I’m — español. `код`\n".repeat(12);
        let mut a = Screen::new(40, 12).unwrap();
        let mut b = Screen::new(40, 12).unwrap();
        let region = (1, 11, 2, 36);
        let mut t = Transcript::default();
        for c in text.chars() {
            t.push_offset(
                &mut a,
                region,
                Kind::TextDelta,
                c.encode_utf8(&mut [0; 4]),
                Detail::Compact,
            );
        }
        t.finish(&mut a, region, Detail::Compact);
        let mut p = HistoryPage::new_region(&mut b, region, u64::MAX);
        p.push_detail(Kind::TextDelta, &text, Detail::Compact);
        p.finish(Detail::Compact);
        let total = p.rows();
        let mut p =
            HistoryPage::new_region(&mut b, region, total - (region.1 - region.0) as u64 + 1);
        p.push_detail(Kind::TextDelta, &text, Detail::Compact);
        p.finish(Detail::Compact);
        let (mut aa, mut bb) = (Vec::new(), Vec::new());
        a.draw(&mut aa).unwrap();
        b.draw(&mut bb).unwrap();
        assert_eq!(aa, bb);
        let wire = std::str::from_utf8(&aa).unwrap();
        assert!(wire.contains("Привет"));
        assert!(wire.contains("I’m"));
        assert!(wire.contains('—'));
        assert!(wire.contains("español"));
    }

    #[test]
    fn short_bold_spans_render_without_markers_across_deltas() {
        let text = "**аналитик качества** and \x60**code**\x60 then **unclosed";
        let render = |parts: &[&str]| {
            let mut screen = Screen::new(100, 16).unwrap();
            let mut t = Transcript::default();
            for part in parts {
                t.push_detail(
                    &mut screen,
                    (15, 100),
                    Kind::TextDelta,
                    part,
                    Detail::Compact,
                );
            }
            t.finish(&mut screen, (1, 15, 0, 100), Detail::Compact);
            let mut out = Vec::new();
            screen.draw(&mut out).unwrap();
            out
        };
        let whole = render(&[text]);
        let wire = String::from_utf8_lossy(&whole);
        assert!(wire.contains("аналитик качества"));
        assert!(!wire.contains("**аналитик"));
        assert!(wire.contains("**code**"));
        assert!(wire.contains("**unclosed"));
        assert!(wire.contains("\x1b[0;1m"));
        for (i, _) in text.char_indices() {
            assert_eq!(whole, render(&[&text[..i], &text[i..]]));
        }
    }

    #[test]
    fn compact_words_are_independent_of_stream_fragments() {
        let text = format!(
            "# A readable heading\nSeveral words should stay together even near the edge.\n- item with words and escaped Ж\n12. numbered item with a long continuation\n> a quote with \x60inline code\x60 and unmatched \x60tick\n\x60\x60\x60rust\n    let x = 1;    \n\x60\x60\x60\n{}\nlast word",
            "x".repeat(150)
        );
        for (width, rows) in [(12, 5), (40, 12), (88, 24)] {
            let render = |parts: &[&str]| {
                let mut screen = Screen::new(width, rows).unwrap();
                let mut t = Transcript::default();
                for part in parts {
                    t.push_detail(
                        &mut screen,
                        (rows - 1, width),
                        Kind::TextDelta,
                        part,
                        Detail::Compact,
                    );
                }
                t.finish(&mut screen, (1, rows - 1, 0, width), Detail::Compact);
                let mut out = Vec::new();
                screen.draw(&mut out).unwrap();
                out
            };
            let whole = render(&[&text]);
            for (cut, _) in text.char_indices() {
                assert_eq!(
                    whole,
                    render(&[&text[..cut], &text[cut..]]),
                    "{width}x{rows} cut {cut}"
                );
            }
            let parts = text
                .char_indices()
                .map(|(i, c)| &text[i..i + c.len_utf8()])
                .collect::<Vec<_>>();
            assert_eq!(whole, render(&parts));
        }
    }

    #[test]
    fn compact_history_and_live_have_same_word_wrapping() {
        let text = "some words with a long sentence ".repeat(80);
        let events = [
            (Kind::TurnStarted, "Review this"),
            (Kind::TextDelta, "# Heading\n"),
            (Kind::TextDelta, &text),
            (Kind::TextDelta, "unfinished tail"),
        ];
        for (width, rows) in [(12, 5), (40, 12), (100, 24)] {
            let edge = width.min(88);
            let bottom = rows - 1;
            let mut live = Screen::new(width, rows).unwrap();
            let mut window = Screen::new(width, rows).unwrap();
            let mut transcript = Transcript::default();
            for (kind, text) in events {
                transcript.push_detail(&mut live, (bottom, edge), kind, text, Detail::Compact);
            }
            transcript.finish(&mut live, (1, bottom, 0, edge), Detail::Compact);
            let total = {
                let mut count = HistoryPage::new(&mut window, bottom, edge, u64::MAX);
                for (kind, text) in events {
                    count.push_detail(kind, text, Detail::Compact);
                }
                count.finish(Detail::Compact);
                count.rows()
            };
            let mut page =
                HistoryPage::new(&mut window, bottom, edge, total - (bottom - 1) as u64 + 1);
            for (kind, text) in events {
                page.push_detail(kind, text, Detail::Compact);
            }
            page.finish(Detail::Compact);
            let mut a = Vec::new();
            let mut b = Vec::new();
            live.draw(&mut a).unwrap();
            window.draw(&mut b).unwrap();
            assert_eq!(a, b, "{width}x{rows}");
        }
    }
}
