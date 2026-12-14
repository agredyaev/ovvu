//! Small row-major screen matrix and ANSI diff. Lazy bounded Unicode plane.
//! No terminal mode ownership, event loop or widget tree.
use std::io::{self, Write};
use unicode_width::UnicodeWidthChar;

// Only directly printable width-one scalars are admitted. Controls, format
// characters and unsupported wide/zero-width scalars remain visibly escaped.
const CONTINUATION: u8 = 0x7f;
const UNICODE: u8 = 0x80;
// Stable screen-local scalar codes; no eviction while either frame may
// refer to a code. Overflow promotes both snapshots to the dense plane.
const PALETTE_FIRST: u8 = 0x83;
const PALETTE_LEN: usize = 256 - PALETTE_FIRST as usize;
// Odd palette lengths, even dense lengths. Two spare words tag wide
// mode without a separate field or losing any of the 125 scalar codes.
const WIDE_PALETTE_LEN: usize = PALETTE_LEN + 2;
#[inline]
fn palette(p: &[u32]) -> bool {
    p.len() % 2 == 1
}
fn dense_slice(p: &[u32]) -> Option<&[u32]> {
    (!palette(p)).then_some(p)
}
fn dense_slice_mut(p: &mut [u32]) -> Option<&mut [u32]> {
    (!palette(p)).then_some(p)
}
// Fixed, width-one UTF-8 glyphs. Never emit their internal byte values.
const UP: u8 = 0x81;
const DOWN: u8 = 0x82;
// The repertoire is a conservative admission policy, not a local width
// table. Actual width is always obtained from unicode-width.
#[inline]
fn cjk_candidate(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{3096}' | '\u{30a1}'..='\u{30fa}' |
        '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' |
        '\u{ac00}'..='\u{d7a3}' | '\u{f900}'..='\u{faff}' |
        '\u{20000}'..='\u{323af}')
}
#[inline]
pub(crate) fn native_cells(c: char) -> usize {
    if c.is_ascii() {
        return usize::from((' '..='~').contains(&c));
    }
    let mut escaped = c.escape_debug();
    if escaped.next() != Some(c) || escaped.next().is_some() {
        return 0;
    }
    match c.width() {
        Some(1) => 1,
        Some(2) if cjk_candidate(c) => 2,
        _ => 0,
    }
}
#[inline]
pub(crate) fn single_cell(c: char) -> bool {
    native_cells(c) == 1
}
#[inline]
pub(crate) fn wide_cell(c: char) -> bool {
    cjk_candidate(c) && native_cells(c) == 2
}
// Input is already admitted or ASCII-escaped. Recheck width only for a
// possible native wide scalar, never for ordinary Latin/Cyrillic/ASCII.
#[inline]
pub(crate) fn glyph_cells(c: char) -> usize {
    if (c as u32) < 0x3041 {
        1
    } else {
        1 + usize::from(cjk_candidate(c) && c.width() == Some(2))
    }
}

pub(crate) fn visible_chars(text: &str, mut emit: impl FnMut(char)) {
    for c in text.chars() {
        if c == '\n' || native_cells(c) != 0 {
            emit(c);
        } else {
            c.escape_default().for_each(&mut emit);
        }
    }
}

// Eight ASCII lanes at a time. Reject non-ASCII first; the guarded
// subtraction and addition cannot borrow/carry into neighboring lanes.
pub(crate) fn printable_ascii(bytes: &[u8]) -> bool {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    const LOW: u64 = 0x2020_2020_2020_2020;
    const ONE: u64 = 0x0101_0101_0101_0101;
    let (words, tail) = bytes.as_chunks::<8>();
    words.iter().all(|word| {
        let v = u64::from_ne_bytes(*word);
        v & HIGH == 0 && ((v | HIGH) - LOW) & HIGH == HIGH && (v + ONE) & HIGH == 0
    }) && tail.iter().all(|b| (b' '..=b'~').contains(b))
}

pub(crate) const MAX_WIDTH: usize = 240;
pub(crate) const MAX_ROWS: usize = 80;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Style {
    Normal,
    Muted,
    Accent,
    Success,
    Warning,
    Cursor,
    Code,
    Heading,
    Selected,
    InlineCode,
    Divider,
    SentArrow,
    DraftArrow,
}

impl Style {
    fn sgr(self) -> &'static [u8] {
        match self {
            Self::Normal => b"\x1b[0m",
            Self::Muted => b"\x1b[0;90m",
            Self::Accent => b"\x1b[0;1;36m",
            Self::Success => b"\x1b[0;32m",
            Self::Warning => b"\x1b[0;33m",
            Self::Cursor => b"\x1b[0;7m",
            // Neutral code foreground; do not assume a dark terminal background.
            Self::Code => b"\x1b[0;39m",
            Self::Heading => b"\x1b[0;1m",
            Self::Selected => b"\x1b[0;7m",
            Self::InlineCode => b"\x1b[0;4m",
            Self::Divider => b"\x1b[0;2m",
            Self::SentArrow => b"\x1b[0;1;32m",
            Self::DraftArrow => b"\x1b[0;90m",
        }
    }
}

fn code_at(plane: &[u8], stride: usize, row: usize, col: usize) -> u8 {
    (plane[row * stride + col / 2] >> ((col % 2) * 4)) & 15
}

// Native-endian equality is endian-independent; slice conversions do not
// require alignment, unsafe code, or reading beyond the eight-cell block.
#[inline]
fn word8(bytes: &[u8]) -> u64 {
    u64::from_ne_bytes(bytes.try_into().expect("eight bytes"))
}

#[inline]
fn word4(bytes: &[u8]) -> u32 {
    u32::from_ne_bytes(bytes.try_into().expect("four bytes"))
}

fn style_sgr(code: u8) -> &'static [u8] {
    match code {
        0 => Style::Normal.sgr(),
        1 => Style::Muted.sgr(),
        2 => Style::Accent.sgr(),
        3 => Style::Success.sgr(),
        4 => Style::Warning.sgr(),
        5 => Style::Cursor.sgr(),
        6 => Style::Code.sgr(),
        7 => Style::Heading.sgr(),
        8 => Style::Selected.sgr(),
        9 => Style::InlineCode.sgr(),
        10 => Style::Divider.sgr(),
        11 => Style::SentArrow.sgr(),
        12 => Style::DraftArrow.sgr(),
        _ => unreachable!("style code invariant"),
    }
}

/// One screen, one geometry. Each column contains desired cells followed by
/// the last successfully emitted cells. A zero previous glyph is reserved for
/// unknown output state; desired glyphs are printable ASCII or internal glyph codes.
pub struct Screen {
    width: usize,
    glyphs: Vec<u8>,
    styles: Vec<u8>,
    unicode: Option<Box<[u32]>>,
}

impl Screen {
    pub fn new(width: usize, rows: usize) -> io::Result<Self> {
        if !(12..=MAX_WIDTH).contains(&width) || !(3..=MAX_ROWS).contains(&rows) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "matrix size outside fixture limits",
            ));
        }
        let n = width * rows;
        let mut glyphs = vec![b' '; 2 * n];
        glyphs[n] = 0;
        Ok(Self {
            width,
            glyphs,
            styles: vec![0; 2 * width.div_ceil(2) * rows],
            unicode: None,
        })
    }

    // Each row starts on a byte boundary: two 4-bit style codes per byte.
    // Odd widths leave exactly one unused nibble per row, making clear and
    // scroll contiguous byte operations. Desired/previous ranges remain flat.
    fn style_stride(&self) -> usize {
        self.width.div_ceil(2)
    }

    #[cfg(test)]
    fn style_at(&self, row: usize, col: usize) -> u8 {
        code_at(&self.styles, self.style_stride(), row, col)
    }

    fn set_style(&mut self, row: usize, col: usize, style: Style) {
        let i = row * self.style_stride() + col / 2;
        let shift = (col % 2) * 4;
        self.styles[i] = (self.styles[i] & !(15 << shift)) | ((style as u8) << shift);
    }

    fn cells(&self) -> usize {
        self.glyphs.len() / 2
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.cells() / self.width)
    }

    pub fn resize(&mut self, width: usize, rows: usize) -> io::Result<()> {
        if self.size() != (width, rows) {
            *self = Self::new(width, rows)?;
        }
        Ok(())
    }

    /// Invalidate after external output, terminal reset or failed write.
    pub fn invalidate(&mut self) {
        let n = self.cells();
        self.glyphs[n] = 0;
    }

    pub fn clear(&mut self) {
        let n = self.cells();
        self.glyphs[..n].fill(b' ');
        let half = self.styles.len() / 2;
        self.styles[..half].fill(0);
    }

    // One contiguous glyph span, one packed style span. Preserve the
    // adjacent nibble at either boundary (including odd-width padding).
    fn fill_style(&mut self, row: usize, left: usize, right: usize, style: Style) {
        if left == right {
            return;
        }
        let base = row * self.style_stride();
        let code = style as u8;
        let mut left = left;
        let mut right = right;
        if !left.is_multiple_of(2) {
            self.set_style(row, left, style);
            left += 1;
        }
        if !right.is_multiple_of(2) && right > left {
            right -= 1;
            self.set_style(row, right, style);
        }
        self.styles[base + left / 2..base + right / 2].fill(code | code << 4);
    }

    // A continuation is never emitted as a byte. If an overwrite cuts
    // either half of a glyph, erase its outside partner before mutation.
    #[inline]
    fn split_wide(&mut self, row: usize, left: usize, right: usize) {
        if left == right || !self.wide_mode() {
            return;
        }
        let base = row * self.width;
        if left != 0 && self.glyphs[base + left] == CONTINUATION {
            self.glyphs[base + left - 1] = b' ';
            self.set_style(row, left - 1, Style::Normal);
            self.glyphs[base + left] = b' ';
            self.set_style(row, left, Style::Normal);
        }
        if right < self.width && self.glyphs[base + right] == CONTINUATION {
            self.glyphs[base + right - 1] = b' ';
            self.set_style(row, right - 1, Style::Normal);
            self.glyphs[base + right] = b' ';
            self.set_style(row, right, Style::Normal);
        }
    }

    fn wide_mode(&self) -> bool {
        self.unicode
            .as_ref()
            .is_some_and(|p| p.len() == WIDE_PALETTE_LEN || p.len() == self.glyphs.len() + 2)
    }

    fn split_wide_region(&mut self, top: usize, bottom: usize, left: usize, right: usize) {
        if self.wide_mode() {
            for row in top..bottom {
                self.split_wide(row, left, right);
            }
        }
    }

    pub(crate) fn put_span(&mut self, row: usize, col: usize, bytes: &[u8], style: Style) {
        debug_assert!(printable_ascii(bytes));
        debug_assert!(col + bytes.len() <= self.width);
        self.split_wide(row, col, col + bytes.len());
        let start = row * self.width + col;
        self.glyphs[start..start + bytes.len()].copy_from_slice(bytes);
        self.fill_style(row, col, col + bytes.len(), style);
    }

    /// Clipped row paint; non-ASCII and controls become visible placeholders.
    pub fn paint(&mut self, row: usize, col: usize, text: &str, style: Style) {
        let (width, rows) = self.size();
        if row >= rows || col >= width {
            return;
        }
        let count = text.len().min(width - col);
        let bytes = &text.as_bytes()[..count];
        if printable_ascii(bytes) {
            self.put_span(row, col, bytes, style);
            return;
        }
        if self.wide_mode() {
            let count = text.chars().take(width - col).count();
            self.split_wide(row, col, col + count);
        }
        let start = row * width + col;
        let mut count = 0;
        for c in text.chars().take(width - col) {
            self.glyphs[start + count] = if (' '..='~').contains(&c) {
                c as u8
            } else {
                b'?'
            };
            count += 1;
        }
        self.fill_style(row, col, col + count, style);
    }

    /// Paint an already admitted Unicode line. Unsupported scalars are
    /// rejected, rather than silently replaced or truncated.
    pub fn paint_exact(
        &mut self,
        row: usize,
        col: usize,
        text: &str,
        style: Style,
    ) -> io::Result<()> {
        let (w, h) = self.size();
        if row >= h || col > w {
            return Err(io::Error::other("line outside screen"));
        }
        let mut x = col;
        for c in text.chars() {
            let cells = native_cells(c);
            if cells == 0 || x + cells > w {
                return Err(io::Error::other("unsupported or oversized line"));
            }
            if cells == 2 {
                self.put_wide(row, x, c, style);
            } else {
                self.put_char(row, x, c, style);
            }
            x += cells;
        }
        Ok(())
    }

    /// Width of a scalar supported by the native terminal renderer.
    pub fn display_cells(c: char) -> usize {
        native_cells(c)
    }

    /// Quiet, trusted ASCII chrome. Never part of untrusted content parsing.
    pub fn horizontal_rule(&mut self, row: usize, left: usize, right: usize) {
        let (width, rows) = self.size();
        let left = left.min(width);
        let right = right.min(width);
        if row >= rows || left >= right {
            return;
        }
        self.split_wide(row, left, right);
        self.glyphs[row * width + left..row * width + right].fill(b'-');
        self.fill_style(row, left, right, Style::Divider);
    }

    pub fn vertical_rule(&mut self, col: usize, top: usize, bottom: usize) {
        let (width, rows) = self.size();
        if col >= width {
            return;
        }
        for row in top.min(rows)..bottom.min(rows) {
            self.put_ascii(row, col, b'|', Style::Divider);
        }
    }

    pub(crate) fn clear_rows(&mut self, top: usize, bottom: usize) {
        let start = top * self.width;
        let end = bottom * self.width;
        self.glyphs[start..end].fill(b' ');
        let stride = self.style_stride();
        self.styles[top * stride..bottom * stride].fill(0);
    }

    /// Clear a visible row; out-of-range coordinates are clipped.
    pub fn clear_row(&mut self, row: usize) {
        if row < self.size().1 {
            self.clear_rows(row, row + 1);
        }
    }

    pub(crate) fn clear_region_row(&mut self, row: usize, left: usize, right: usize) {
        self.split_wide(row, left, right);
        let start = row * self.width;
        self.glyphs[start + left..start + right].fill(b' ');
        let stride = self.style_stride();
        self.styles[row * stride + left / 2..row * stride + right.div_ceil(2)].fill(0);
    }

    /// Normalize a transient transcript ring once, without touching chrome
    /// or the last emitted plane. Three reversals rotate whole row spans.
    pub(crate) fn rotate_region(
        &mut self,
        top: usize,
        bottom: usize,
        left: usize,
        right: usize,
        offset: usize,
    ) {
        if offset == 0 {
            return;
        }
        let stride = self.style_stride();
        let width = self.width;
        if left == 0 && right == width {
            self.glyphs[top * width..bottom * width].rotate_left(offset * width);
            self.styles[top * stride..bottom * stride].rotate_left(offset * stride);
            if let Some(p) = self.unicode.as_deref_mut().and_then(dense_slice_mut) {
                p[top * width..bottom * width].rotate_left(offset * width);
            }
            return;
        }
        self.split_wide_region(top, bottom, left, right);
        for (mut a, mut b) in [(top, top + offset), (top + offset, bottom), (top, bottom)] {
            while a < b {
                b -= 1;
                if a >= b {
                    break;
                }
                let (x, y) = self.glyphs.split_at_mut(b * width);
                x[a * width + left..a * width + right].swap_with_slice(&mut y[left..right]);
                let (x, y) = self.styles.split_at_mut(b * stride);
                x[a * stride + left / 2..a * stride + right.div_ceil(2)]
                    .swap_with_slice(&mut y[left / 2..right.div_ceil(2)]);
                if let Some(p) = self.unicode.as_deref_mut().and_then(dense_slice_mut) {
                    let (x, y) = p.split_at_mut(b * width);
                    x[a * width + left..a * width + right].swap_with_slice(&mut y[left..right]);
                }
                a += 1;
            }
        }
    }

    /// Scroll the desired plane only, leaving the last emitted plane intact.
    /// The fixed transcript region is [top, bottom), with bottom exclusive.
    pub(crate) fn scroll_rows(&mut self, top: usize, bottom: usize) {
        let width = self.width;
        let start = top * width;
        let end = bottom * width;
        self.glyphs.copy_within(start + width..end, start);
        if let Some(plane) = self.unicode.as_deref_mut().and_then(dense_slice_mut) {
            plane.copy_within(start + width..end, start);
        }
        let stride = self.style_stride();
        self.styles
            .copy_within((top + 1) * stride..bottom * stride, top * stride);
        self.glyphs[end - width..end].fill(b' ');
        self.styles[(bottom - 1) * stride..bottom * stride].fill(0);
    }

    /// Scroll the left transcript region without touching the sidebar.
    /// The split is always even, so style bytes have no shared boundary.
    pub(crate) fn scroll_left(&mut self, top: usize, bottom: usize, edge: usize) {
        self.scroll_region(top, bottom, 0, edge);
    }

    pub(crate) fn scroll_region(&mut self, top: usize, bottom: usize, left: usize, right: usize) {
        if left == 0 && right == self.width {
            self.scroll_rows(top, bottom);
            return;
        }
        assert!(
            top < bottom
                && bottom <= self.size().1
                && left < right
                && right <= self.width
                && left.is_multiple_of(2)
                && (right == self.width || right.is_multiple_of(2))
        );
        let stride = self.style_stride();
        self.split_wide_region(top, bottom, left, right);
        let style_left = left / 2;
        let style_right = right.div_ceil(2);
        for row in top..bottom - 1 {
            let from = (row + 1) * self.width;
            self.glyphs
                .copy_within(from + left..from + right, row * self.width + left);
            if let Some(plane) = self.unicode.as_deref_mut().and_then(dense_slice_mut) {
                plane.copy_within(from + left..from + right, row * self.width + left);
            }
            let from = (row + 1) * stride;
            self.styles.copy_within(
                from + style_left..from + style_right,
                row * stride + style_left,
            );
        }
        let start = (bottom - 1) * self.width;
        self.glyphs[start + left..start + right].fill(b' ');
        let start = (bottom - 1) * stride;
        self.styles[start + style_left..start + style_right].fill(0);
    }

    pub(crate) fn put_ascii(&mut self, row: usize, col: usize, byte: u8, style: Style) {
        debug_assert!((b' '..=b'~').contains(&byte));
        self.split_wide(row, col, col + 1);
        let i = row * self.width + col;
        self.glyphs[i] = byte;
        self.set_style(row, col, style);
    }

    pub(crate) fn put_char(&mut self, row: usize, col: usize, c: char, style: Style) {
        self.put_char_encoded::<true>(row, col, c, style);
    }

    fn put_char_encoded<const INLINE: bool>(
        &mut self,
        row: usize,
        col: usize,
        c: char,
        style: Style,
    ) {
        self.put_char_sized::<INLINE, false>(row, col, c, style);
    }

    fn put_char_sized<const INLINE: bool, const WIDE: bool>(
        &mut self,
        row: usize,
        col: usize,
        c: char,
        style: Style,
    ) {
        if !WIDE && c.is_ascii() {
            self.put_ascii(row, col, c as u8, style);
            return;
        }
        debug_assert!(if WIDE { wide_cell(c) } else { single_cell(c) });
        self.split_wide(row, col, col + 1 + usize::from(WIDE));
        let i = row * self.width + col;
        if WIDE && !self.wide_mode() {
            let old = self.unicode.take();
            let len = old.as_ref().map_or(WIDE_PALETTE_LEN, |p| p.len() + 2);
            let mut plane = vec![0; len].into_boxed_slice();
            if let Some(old) = old {
                plane[..old.len()].copy_from_slice(&old);
            }
            self.unicode = Some(plane);
        }
        if INLINE && !WIDE {
            let code = match c {
                '↑' => UP,
                '↓' => DOWN,
                _ => UNICODE,
            };
            if code != UNICODE {
                self.glyphs[i] = code;
                self.set_style(row, col, style);
                return;
            }
        }
        let value = c as u32;
        if INLINE && self.unicode.as_deref().is_none_or(palette) {
            let p = self
                .unicode
                .get_or_insert_with(|| vec![0; PALETTE_LEN].into_boxed_slice());
            // Bounded open addressing. Once published a slot never changes.
            let mut slot = ((value.wrapping_mul(0x9e3779b9) >> 16) as usize) % PALETTE_LEN;
            for _ in 0..8 {
                if p[slot] == 0 || p[slot] == value {
                    p[slot] = value;
                    self.glyphs[i] = PALETTE_FIRST + slot as u8;
                    self.set_style(row, col, style);
                    if WIDE {
                        self.glyphs[i + 1] = CONTINUATION;
                        self.set_style(row, col + 1, style);
                    }
                    return;
                }
                slot += 1;
                if slot == PALETTE_LEN {
                    slot = 0;
                }
            }
        }
        let len = self.glyphs.len();
        let p = self
            .unicode
            .get_or_insert_with(|| vec![0; len].into_boxed_slice());
        if palette(p) {
            // Convert both snapshots before changing the representation.
            // A zero invalidation sentinel and fixed arrows are untouched.
            let mut expanded =
                vec![0; len + if p.len() == WIDE_PALETTE_LEN { 2 } else { 0 }].into_boxed_slice();
            for (g, scalar) in self.glyphs.iter_mut().zip(expanded.iter_mut()) {
                if *g >= PALETTE_FIRST {
                    *scalar = p[(*g - PALETTE_FIRST) as usize];
                    *g = UNICODE;
                }
            }
            *p = expanded;
        }
        p[i] = value;
        self.glyphs[i] = UNICODE;
        if WIDE {
            self.glyphs[i + 1] = CONTINUATION;
            p[i + 1] = 0;
            self.set_style(row, col + 1, style);
        }
        self.set_style(row, col, style);
    }

    pub(crate) fn put_wide(&mut self, row: usize, col: usize, c: char, style: Style) {
        assert!(col + 1 < self.width);
        self.put_char_sized::<true, true>(row, col, c, style);
    }

    pub(crate) fn cursor_at(&mut self, row: usize, col: usize) {
        self.set_style(row, col, Style::Cursor);
        let i = row * self.width + col;
        if col > 0 && self.glyphs[i] == CONTINUATION {
            self.set_style(row, col - 1, Style::Cursor);
        } else if col + 1 < self.width && self.glyphs[i + 1] == CONTINUATION {
            self.set_style(row, col + 1, Style::Cursor);
        }
    }

    /// Return the number of cells updated (a clear updates the whole grid).
    /// A stable frame writes nothing.
    /// The caller owns a reserved terminal surface and terminal modes.
    pub fn draw(&mut self, out: &mut impl Write) -> io::Result<usize> {
        self.draw_variant::<true>(out)
    }

    fn draw_variant<const DIFF: bool>(&mut self, out: &mut impl Write) -> io::Result<usize> {
        if self.unicode.as_deref().and_then(dense_slice).is_none() {
            self.draw_mixed::<DIFF, false>(out)
        } else {
            self.draw_mixed::<DIFF, true>(out)
        }
    }

    fn draw_mixed<const DIFF: bool, const MIXED: bool>(
        &mut self,
        out: &mut impl Write,
    ) -> io::Result<usize> {
        self.draw_encoded::<DIFF, MIXED, true>(out)
    }

    fn draw_encoded<const DIFF: bool, const MIXED: bool, const INLINE: bool>(
        &mut self,
        out: &mut impl Write,
    ) -> io::Result<usize> {
        self.draw_snapshot::<DIFF, MIXED, INLINE, true>(out)
    }

    fn draw_snapshot<const DIFF: bool, const MIXED: bool, const INLINE: bool, const ROWS: bool>(
        &mut self,
        out: &mut impl Write,
    ) -> io::Result<usize> {
        let n = self.cells();
        // Preserve the first old glyph on the stack, invalidate before I/O
        // (including panic), and compare all other old glyphs in place.
        let first = self.glyphs[n];
        self.glyphs[n] = 0;
        let (count, mut rows) = if INLINE && self.wide_mode() {
            self.emit::<DIFF, MIXED, INLINE, ROWS, true>(out, first)?
        } else {
            self.emit::<DIFF, MIXED, INLINE, ROWS, false>(out, first)?
        };
        if count != 0 {
            if ROWS && first != 0 {
                // Commit only after the entire ANSI frame has flushed.
                // Coalesce consecutive rows without a retained dirty map.
                while rows != 0 {
                    let start = rows.trailing_zeros() as usize;
                    let len = (rows >> start).trailing_ones() as usize;
                    self.copy_snapshot_rows(start, start + len);
                    rows &= !(((1u128 << len) - 1) << start);
                }
                // Row zero may not have changed. Restore the validity sentinel.
                self.glyphs[n] = self.glyphs[0];
            } else {
                self.copy_snapshot_rows(0, self.size().1);
            }
        } else {
            self.glyphs[n] = first;
        }
        Ok(count)
    }

    fn copy_snapshot_rows(&mut self, top: usize, bottom: usize) {
        let n = self.cells();
        let stride = self.style_stride();
        let start = top * self.width;
        let end = bottom * self.width;
        self.glyphs.copy_within(start..end, n + start);
        if let Some(plane) = self.unicode.as_deref_mut().and_then(dense_slice_mut) {
            plane.copy_within(start..end, n + start);
        }
        let half = self.styles.len() / 2;
        self.styles
            .copy_within(top * stride..bottom * stride, half + top * stride);
    }

    fn emit<
        const DIFF: bool,
        const MIXED: bool,
        const INLINE: bool,
        const ROWS: bool,
        const WIDE: bool,
    >(
        &self,
        out: &mut impl Write,
        first: u8,
    ) -> io::Result<(usize, u128)> {
        let (width, rows) = self.size();
        let mut changed_rows = 0u128;
        let n = self.cells();
        let (glyphs, previous_glyphs) = self.glyphs.split_at(n);
        let stride = self.style_stride();
        let (styles, previous_styles) = self.styles.split_at(self.styles.len() / 2);
        let dense = self.unicode.as_deref().and_then(dense_slice);
        let changed = |i: usize, row: usize, col: usize| {
            first == 0
                || glyphs[i] != if i == 0 { first } else { previous_glyphs[i] }
                || (glyphs[i] == UNICODE && dense.is_some_and(|p| p[i] != p[n + i]))
                || code_at(styles, stride, row, col) != code_at(previous_styles, stride, row, col)
        };
        let mut count = 0;
        let mut active = None;
        if first == 0 {
            out.write_all(b"\x1b[0m\x1b[2J")?;
        }
        for row in 0..rows {
            let start = row * width;
            let end = start + width;
            let style_start = row * stride;
            // After ED2, normal blank rows already match the terminal.
            if first == 0
                && glyphs[start..end].iter().all(|&b| b == b' ')
                && styles[style_start..style_start + stride]
                    .iter()
                    .all(|&s| s == 0)
            {
                continue;
            }
            // Skip a fully identical row without decoding individual styles.
            if first != 0
                && (row != 0 || glyphs[0] == first)
                && glyphs[start + usize::from(row == 0)..end]
                    == previous_glyphs[start + usize::from(row == 0)..end]
                && dense.is_none_or(|p| p[start..end] == p[n + start..n + end])
                && styles[style_start..style_start + stride]
                    == previous_styles[style_start..style_start + stride]
            {
                continue;
            }
            if ROWS && first != 0 {
                changed_rows |= 1u128 << row;
            }
            // Only rows containing a wide glyph in either snapshot need
            // atomic row repaint. Reuse the same style/run/ANSI renderer.
            let wide_row = WIDE
                && (glyphs[start..end].contains(&CONTINUATION)
                    || (first != 0 && previous_glyphs[start..end].contains(&CONTINUATION)));
            // Trim only default edges on a full redraw. Preserve internal
            // spaces and style runs; ED2 already paints the omitted edges.
            let (mut i, end) = if first == 0 {
                let nondefault = |col: usize| {
                    glyphs[start + col] != b' ' || code_at(styles, stride, row, col) != 0
                };
                let Some(left) = (0..width).find(|&col| nondefault(col)) else {
                    continue;
                };
                let right = (left..width)
                    .rfind(|&col| nondefault(col))
                    .expect("nonempty row")
                    + 1;
                (start + left, start + right)
            } else {
                (start, end)
            };
            while i < end {
                // Compare whole aligned eight-cell blocks before visiting
                // individual lanes; row equality above handles stable rows.
                if DIFF
                    && first != 0
                    && !wide_row
                    && (MIXED || dense.is_none())
                    && i != 0
                    && (i - start).is_multiple_of(8)
                    && end - i >= 8
                {
                    let s = style_start + (i - start) / 2;
                    let glyph_word = word8(&glyphs[i..i + 8]);
                    let delta = (glyph_word ^ word8(&previous_glyphs[i..i + 8]))
                        | u64::from(word4(&styles[s..s + 4]) ^ word4(&previous_styles[s..s + 4]));
                    if delta == 0
                        && (!MIXED
                            || glyph_word & 0x8080_8080_8080_8080 == 0
                            || dense.is_some_and(|p| p[i..i + 8] == p[n + i..n + i + 8]))
                    {
                        i += 8;
                        continue;
                    }
                }
                if !wide_row && !changed(i, row, i - row * width) {
                    i += 1;
                    continue;
                }
                let run_start = i;
                let style = code_at(styles, stride, row, i - row * width);
                i += 1;
                while i < end {
                    if DIFF && (i - start).is_multiple_of(8) && end - i >= 8 {
                        let s = style_start + (i - start) / 2;
                        let packed = u32::from(style) * 0x1111_1111;
                        if word4(&styles[s..s + 4]) == packed {
                            // A full frame writes every cell in its trimmed
                            // region. A diff may skip per-cell tests only
                            // when all eight glyphs or all eight styles differ.
                            let all_glyphs_differ = || {
                                let d =
                                    word8(&glyphs[i..i + 8]) ^ word8(&previous_glyphs[i..i + 8]);
                                (((d & 0x7f7f_7f7f_7f7f_7f7f) + 0x7f7f_7f7f_7f7f_7f7f) | d)
                                    & 0x8080_8080_8080_8080
                                    == 0x8080_8080_8080_8080
                            };
                            let all_styles_differ = || {
                                let d = word4(&previous_styles[s..s + 4]) ^ packed;
                                (((d & 0x7777_7777) + 0x7777_7777) | d) & 0x8888_8888 == 0x8888_8888
                            };
                            if first == 0 || wide_row || all_glyphs_differ() || all_styles_differ()
                            {
                                i += 8;
                                continue;
                            }
                        }
                    }
                    if (!wide_row && !changed(i, row, i - row * width))
                        || code_at(styles, stride, row, i - row * width) != style
                    {
                        break;
                    }
                    i += 1;
                }
                write!(out, "\x1b[{};{}H", row + 1, run_start % width + 1)?;
                if active != Some(style) {
                    out.write_all(style_sgr(style))?;
                    active = Some(style);
                }
                let run = &glyphs[run_start..i];
                // The trusted prompt marker occupies one ASCII plane cell.
                // Only these chrome styles substitute a fixed width-one glyph.
                // No Unicode plane allocation merely to display the prompt.
                if style == Style::SentArrow as u8 || style == Style::DraftArrow as u8 {
                    for (j, &b) in run.iter().enumerate() {
                        if wide_row && b == CONTINUATION {
                            continue;
                        } else if b == b'>' {
                            out.write_all("❯".as_bytes())?;
                        } else if INLINE && b >= UNICODE {
                            self.emit_glyph::<MIXED>(out, run_start + j, b)?;
                        } else {
                            out.write_all(&[b])?;
                        }
                    }
                } else if MIXED || (INLINE && !run.is_ascii()) {
                    let mut from = 0;
                    for (j, &b) in run.iter().enumerate() {
                        if b == UNICODE
                            || (INLINE && b >= UNICODE)
                            || (wide_row && b == CONTINUATION)
                        {
                            out.write_all(&run[from..j])?;
                            if wide_row && b == CONTINUATION {
                                // The preceding wide glyph occupies this cell.
                            } else if INLINE {
                                self.emit_glyph::<MIXED>(out, run_start + j, b)?;
                            } else {
                                let c =
                                    char::from_u32(dense.expect("Unicode plane")[run_start + j])
                                        .expect("valid Unicode glyph");
                                out.write_all(c.encode_utf8(&mut [0; 4]).as_bytes())?;
                            }
                            from = j + 1;
                        }
                    }
                    out.write_all(&run[from..])?;
                } else {
                    out.write_all(run)?;
                }
                count += i - run_start;
            }
        }
        if count != 0 || first == 0 {
            out.write_all(b"\x1b[0m")?;
            out.flush()?;
        }
        Ok((if first == 0 { n } else { count }, changed_rows))
    }

    fn emit_glyph<const MIXED: bool>(
        &self,
        out: &mut impl Write,
        index: usize,
        code: u8,
    ) -> io::Result<()> {
        match code {
            UP => out.write_all("↑".as_bytes()),
            DOWN => out.write_all("↓".as_bytes()),
            _ => {
                let p = self.unicode.as_ref().expect("Unicode plane");
                let scalar = if MIXED {
                    debug_assert_eq!(code, UNICODE);
                    p[index]
                } else {
                    debug_assert!(code >= PALETTE_FIRST);
                    p[(code - PALETTE_FIRST) as usize]
                };
                let c = char::from_u32(scalar).expect("valid Unicode glyph");
                out.write_all(c.encode_utf8(&mut [0; 4]).as_bytes())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn glyph_draw<const INLINE: bool>(r: &mut Screen, out: &mut impl Write) -> io::Result<usize> {
        if r.unicode.as_deref().and_then(dense_slice).is_none() {
            r.draw_encoded::<true, false, INLINE>(out)
        } else {
            r.draw_encoded::<true, true, INLINE>(out)
        }
    }

    fn glyph_frame<const INLINE: bool>(r: &mut Screen, case: usize, i: usize, dense: bool) {
        let (w, h) = r.size();
        let byte = if i.is_multiple_of(2) { b'a' } else { b'b' };
        if dense {
            for row in 0..h {
                r.put_span(row, 0, &[byte; MAX_WIDTH][..w], Style::Normal);
            }
        } else {
            r.put_ascii(0, 0, byte, Style::Normal);
            r.put_ascii(h - 1, w - 1, byte, Style::Muted);
        }
        if case != 0 {
            r.put_char_encoded::<INLINE>(
                h - 2,
                2,
                if i.is_multiple_of(2) { '↑' } else { '↓' },
                Style::Muted,
            );
            r.put_char_encoded::<INLINE>(h - 2, 8, '↓', Style::Muted);
        }
        if case == 2 {
            r.put_char_encoded::<INLINE>(
                1,
                3,
                if i.is_multiple_of(2) { 'Ж' } else { 'Я' },
                Style::Normal,
            );
        }
    }

    fn snapshot_draw<const ROWS: bool>(r: &mut Screen, out: &mut impl Write) -> io::Result<usize> {
        if r.unicode.as_deref().and_then(dense_slice).is_none() {
            r.draw_snapshot::<true, false, true, ROWS>(out)
        } else {
            r.draw_snapshot::<true, true, true, ROWS>(out)
        }
    }

    fn snapshot_fixture(w: usize, h: usize, unicode: bool) -> Screen {
        let mut r = Screen::new(w, h).unwrap();
        for row in 0..h {
            r.put_span(row, 0, &[b'x'; MAX_WIDTH][..w], Style::Normal);
            if unicode {
                r.put_char(row, 3, 'Ж', Style::Normal);
            }
            r.put_char(row, 5, '↑', Style::Muted);
        }
        r
    }

    fn snapshot_edit(r: &mut Screen, case: usize, i: usize, unicode: bool) {
        let (w, h) = r.size();
        let b = if i.is_multiple_of(2) { b'a' } else { b'b' };
        let c = if i.is_multiple_of(2) { 'Ж' } else { 'Я' };
        match case {
            0 => {}
            1 => {
                r.put_ascii(h - 2, w - 2, b, Style::Muted);
                if unicode {
                    r.put_char(h - 2, 3, c, Style::Normal);
                }
            }
            2 => {
                for row in [0, h / 2, h - 1] {
                    r.put_ascii(row, w - 2, b, Style::Muted);
                    if unicode {
                        r.put_char(row, 3, c, Style::Normal);
                    }
                }
            }
            3 => {
                for row in h / 3..2 * h / 3 {
                    r.put_span(row, 0, &[b; MAX_WIDTH][..w], Style::Normal);
                    if unicode {
                        r.put_char(row, 3, c, Style::Normal);
                    }
                }
            }
            _ => {
                for row in 0..h {
                    r.put_span(row, 0, &[b; MAX_WIDTH][..w], Style::Normal);
                    if unicode {
                        r.put_char(row, 3, c, Style::Normal);
                    }
                }
            }
        }
    }

    #[test]
    fn row_snapshot_matches_full_copy_and_recovers_after_io_failure() {
        struct Fail(bool);
        impl Write for Fail {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                if self.0 {
                    Ok(b.len())
                } else {
                    Err(io::Error::other("write fault"))
                }
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("flush fault"))
            }
        }
        for (w, h) in [(12, 3), (39, 7), (119, 39), (120, 40), (240, 80)] {
            for unicode in [false, true] {
                let mut a = snapshot_fixture(w, h, unicode);
                let mut b = snapshot_fixture(w, h, unicode);
                let (mut x, mut y) = (Vec::new(), Vec::new());
                for i in 0..64 {
                    snapshot_edit(&mut a, i % 5, i, unicode);
                    snapshot_edit(&mut b, i % 5, i, unicode);
                    if i % 7 == 0 {
                        a.scroll_rows(1, h);
                        b.scroll_rows(1, h);
                    }
                    if i % 11 == 0 {
                        a.rotate_region(0, h, 0, w, 1);
                        b.rotate_region(0, h, 0, w, 1);
                    }
                    if i % 13 == 0 {
                        a.invalidate();
                        b.invalidate();
                    }
                    if i == 17 || i == 39 {
                        a.put_ascii(0, 0, b'!', Style::Warning);
                        b.put_ascii(0, 0, b'!', Style::Warning);
                        assert!(snapshot_draw::<false>(&mut a, &mut Fail(i == 39)).is_err());
                        assert!(snapshot_draw::<true>(&mut b, &mut Fail(i == 39)).is_err());
                        assert_eq!(b.glyphs[b.cells()], 0);
                    }
                    x.clear();
                    y.clear();
                    assert_eq!(
                        snapshot_draw::<false>(&mut a, &mut x).unwrap(),
                        snapshot_draw::<true>(&mut b, &mut y).unwrap()
                    );
                    assert_eq!(x, y, "{w} {h} {unicode} {i}");
                    assert_eq!(a.glyphs, b.glyphs);
                    assert_eq!(a.styles, b.styles);
                    assert_eq!(a.unicode, b.unicode);
                    x.clear();
                    y.clear();
                    assert_eq!(snapshot_draw::<false>(&mut a, &mut x).unwrap(), 0);
                    assert_eq!(snapshot_draw::<true>(&mut b, &mut y).unwrap(), 0);
                    assert_eq!(x, y);
                }
            }
        }
    }

    #[test]
    #[ignore = "matched full versus row-level snapshot, exact ANSI"]
    fn row_snapshot_ab() {
        use std::time::Instant;
        fn arm<const ROWS: bool>(w: usize, h: usize, unicode: bool, case: usize) -> (u128, usize) {
            let mut r = snapshot_fixture(w, h, unicode);
            let mut wire = Vec::with_capacity(w * h * 16 + 1024);
            snapshot_draw::<ROWS>(&mut r, &mut wire).unwrap();
            let cap = wire.capacity();
            let mut ns = 0;
            let mut bytes = 0;
            for i in 0..2048 {
                snapshot_edit(&mut r, case, i, unicode);
                wire.clear();
                let start = Instant::now();
                std::hint::black_box(snapshot_draw::<ROWS>(&mut r, &mut wire).unwrap());
                ns += start.elapsed().as_nanos();
                bytes += std::hint::black_box(wire.len());
            }
            assert_eq!(wire.capacity(), cap);
            (ns, bytes)
        }
        for (w, h) in [(120, 40), (240, 80)] {
            for unicode in [false, true] {
                for case in 0..5 {
                    for round in 0..10 {
                        let mut expected = None;
                        for variant in [round % 2, 1 - round % 2] {
                            let (ns, bytes) = if variant == 0 {
                                arm::<false>(w, h, unicode, case)
                            } else {
                                arm::<true>(w, h, unicode, case)
                            };
                            if let Some(b) = expected {
                                assert_eq!(bytes, b)
                            } else {
                                expected = Some(bytes)
                            }
                            println!(
                                "snapshot-ab w={w} h={h} unicode={unicode} case={case} round={round} arm={variant} frames=2048 ns={ns} ansi={bytes}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn palette_promotion_matches_dense_across_snapshots_and_failed_output() {
        struct Fail;
        impl Write for Fail {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("write fault"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        for (w, h) in [(12, 4), (39, 7), (120, 40), (240, 80)] {
            for invalid in [false, true] {
                let (mut a, mut b) = (Screen::new(w, h).unwrap(), Screen::new(w, h).unwrap());
                let (mut x, mut y) = (Vec::new(), Vec::new());
                // Both snapshots contain stable palette codes before promotion.
                for (i, c) in ['Ж', 'ё', 'ñ', '’', '𐐀'].into_iter().enumerate() {
                    a.put_char_encoded::<false>(0, i, c, Style::Normal);
                    b.put_char(0, i, c, Style::Normal);
                    a.put_char_encoded::<false>(1, i, c, Style::Muted);
                    b.put_char(1, i, c, Style::Muted);
                }
                assert_eq!(b.unicode.as_ref().unwrap().len(), PALETTE_LEN);
                assert_eq!(a.draw(&mut x).unwrap(), b.draw(&mut y).unwrap());
                assert_eq!(x, y);
                if invalid {
                    a.put_ascii(0, 0, b'x', Style::Warning);
                    b.put_ascii(0, 0, b'x', Style::Warning);
                    assert!(a.draw(&mut Fail).is_err());
                    assert!(b.draw(&mut Fail).is_err());
                }
                // Fill more distinct scalars than the entire code space even
                // on a tiny screen, without drawing between mutations.
                for (i, c) in (0x100..0x180)
                    .chain(0x410..0x450)
                    .chain(0x10400..0x10450)
                    .filter_map(char::from_u32)
                    .filter(|&c| single_cell(c))
                    .enumerate()
                {
                    let row = 2 + i % (h - 2);
                    let col = (i / (h - 2)) % w;
                    a.put_char_encoded::<false>(row, col, c, Style::Normal);
                    b.put_char(row, col, c, Style::Normal);
                }
                assert_eq!(b.unicode.as_ref().unwrap().len(), 2 * w * h);
                for i in 0..12 {
                    if i % 3 == 0 {
                        a.scroll_region(1, h, 2, (w - 2) & !1);
                        b.scroll_region(1, h, 2, (w - 2) & !1);
                    }
                    if i % 5 == 0 {
                        a.rotate_region(0, h, 0, w, 1);
                        b.rotate_region(0, h, 0, w, 1);
                    }
                    x.clear();
                    y.clear();
                    assert_eq!(a.draw(&mut x).unwrap(), b.draw(&mut y).unwrap());
                    assert_eq!(x, y);
                    assert_eq!(b.draw(&mut Vec::new()).unwrap(), 0);
                }
                b.resize(w, h + usize::from(h < MAX_ROWS)).unwrap();
                if h < MAX_ROWS {
                    assert!(b.unicode.is_none());
                }
            }
        }
    }

    #[test]
    fn inline_arrow_matches_dense_unicode_and_preserves_plane_invariants() {
        assert!(single_cell('↑') && single_cell('↓'));
        for size in [(12, 4), (39, 7), (120, 40), (240, 80)] {
            let (w, h) = size;
            for case in 0..3 {
                let mut a = Screen::new(w, h).unwrap();
                let mut b = Screen::new(w, h).unwrap();
                for i in 0..48 {
                    glyph_frame::<false>(&mut a, case, i, i % 4 == 0);
                    glyph_frame::<true>(&mut b, case, i, i % 4 == 0);
                    if i % 7 == 0 {
                        a.scroll_rows(1, h - 1);
                        b.scroll_rows(1, h - 1);
                    }
                    if i % 11 == 0 {
                        a.rotate_region(1, h - 1, 0, w, 1);
                        b.rotate_region(1, h - 1, 0, w, 1);
                    }
                    if i % 13 == 0 {
                        a.invalidate();
                        b.invalidate();
                    }
                    let (mut x, mut y) = (Vec::new(), Vec::new());
                    assert_eq!(
                        glyph_draw::<false>(&mut a, &mut x).unwrap(),
                        glyph_draw::<true>(&mut b, &mut y).unwrap()
                    );
                    assert_eq!(x, y, "{size:?} {case} {i}");
                    assert!(std::str::from_utf8(&y).is_ok());
                    if case == 1 {
                        assert!(a.unicode.is_some());
                        assert!(b.unicode.is_none());
                    }
                    x.clear();
                    y.clear();
                    assert_eq!(glyph_draw::<false>(&mut a, &mut x).unwrap(), 0);
                    assert_eq!(glyph_draw::<true>(&mut b, &mut y).unwrap(), 0);
                    assert_eq!(x, y);
                }
            }
        }
        let mut screen = Screen::new(120, 40).unwrap();
        let mut transcript = crate::transcript::Transcript::default();
        for (kind, text) in [
            (crate::journal::Kind::TurnStarted, "hello"),
            (crate::journal::Kind::TextDelta, "world"),
            (crate::journal::Kind::TurnCompleted, "stats/1 1000 2 3"),
        ] {
            transcript.push_detail(
                &mut screen,
                (35, 120),
                kind,
                text,
                crate::transcript::Detail::Compact,
            );
        }
        assert!(screen.unicode.is_none());
        let mut wire = Vec::new();
        screen.draw(&mut wire).unwrap();
        let text = std::str::from_utf8(&wire).unwrap();
        assert!(text.contains('↑') && text.contains('↓'));
    }

    #[test]
    #[ignore = "matched glyph encoding and rendering, same ANSI bytes"]
    fn inline_arrow_ab() {
        use std::time::Instant;
        fn arm<const INLINE: bool>(
            w: usize,
            h: usize,
            case: usize,
            dense: bool,
        ) -> (u128, usize, usize) {
            let mut r = Screen::new(w, h).unwrap();
            let mut wire = Vec::with_capacity(w * h * 16 + 1024);
            glyph_frame::<INLINE>(&mut r, case, 0, true);
            glyph_draw::<INLINE>(&mut r, &mut wire).unwrap();
            let mut ns = 0;
            let mut bytes = 0;
            for i in 0..1024 {
                wire.clear();
                let start = Instant::now();
                glyph_frame::<INLINE>(&mut r, case, i, dense);
                glyph_draw::<INLINE>(&mut r, &mut wire).unwrap();
                ns += start.elapsed().as_nanos();
                bytes += std::hint::black_box(wire.len());
            }
            (ns, bytes, r.unicode.as_ref().map_or(0, |p| p.len() * 4))
        }
        for (w, h) in [(120, 40), (240, 80)] {
            for case in 0..3 {
                for dense in [false, true] {
                    for round in 0..10 {
                        let mut expected = None;
                        for variant in [round % 2, 1 - round % 2] {
                            let (ns, bytes, plane) = if variant == 0 {
                                arm::<false>(w, h, case, dense)
                            } else {
                                arm::<true>(w, h, case, dense)
                            };
                            if let Some(b) = expected {
                                assert_eq!(bytes, b)
                            } else {
                                expected = Some(bytes)
                            }
                            println!(
                                "glyph-ab w={w} h={h} case={case} dense={dense} round={round} arm={variant} frames=1024 ns={ns} ansi={bytes} plane={plane}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn printable_ascii_swar_matches_scalar_every_byte_and_lane() {
        for byte in 0..=255u8 {
            for lane in 0..19 {
                let mut bytes = [b' '; 19];
                bytes[lane] = byte;
                assert_eq!(printable_ascii(&bytes), (b' '..=b'~').contains(&byte));
            }
        }
        let mut seed = 0x1234_5678u64;
        let mut bytes = [0u8; 240];
        for len in 0..=240 {
            for b in &mut bytes {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                *b = (seed >> 32) as u8;
            }
            assert_eq!(
                printable_ascii(&bytes[..len]),
                bytes[..len].iter().all(|b| (b' '..=b'~').contains(b))
            );
        }
    }

    #[test]
    fn bulk_spans_preserve_packed_neighbors_at_every_alignment() {
        for width in [12, 13, 119, 120, 239, 240] {
            for left in 0..width {
                for len in [0, 1, 2, 3, 7, 8, 15, 16, width - left] {
                    let len = len.min(width - left);
                    let mut a = Screen::new(width, 3).unwrap();
                    let mut b = Screen::new(width, 3).unwrap();
                    for c in 0..width {
                        a.put_ascii(1, c, b'x', Style::Warning);
                        b.put_ascii(1, c, b'x', Style::Warning);
                    }
                    a.put_span(
                        1,
                        left,
                        &b"yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy"[..len.min(32)],
                        Style::Accent,
                    );
                    for c in left..left + len.min(32) {
                        b.put_ascii(1, c, b'y', Style::Accent);
                    }
                    assert_eq!(a.glyphs, b.glyphs);
                    assert_eq!(a.styles, b.styles);
                    a.horizontal_rule(1, left, left + len);
                    for c in left..left + len {
                        b.put_ascii(1, c, b'-', Style::Divider);
                    }
                    assert_eq!(a.glyphs, b.glyphs);
                    assert_eq!(a.styles, b.styles);
                }
            }
        }
    }

    #[test]
    fn prompt_chevrons_are_distinct_and_do_not_allocate_unicode_plane() {
        let mut screen = Screen::new(40, 12).unwrap();
        let mut transcript = crate::transcript::Transcript::default();
        transcript.push_detail(
            &mut screen,
            (7, 40),
            crate::journal::Kind::TurnStarted,
            "sent",
            crate::transcript::Detail::Compact,
        );
        let mut editor = crate::composer::Editor::default();
        editor.insert("draft").unwrap();
        editor.paint_mode(&mut screen, true);
        let top = crate::composer::top(12);
        let pad = crate::composer::padding(40);
        assert_eq!(screen.style_at(top, pad), Style::DraftArrow as u8);
        assert_eq!(screen.style_at(top, pad + 2), Style::Muted as u8);
        assert!(screen.unicode.is_none());
        let mut wire = Vec::new();
        screen.draw(&mut wire).unwrap();
        let s = std::str::from_utf8(&wire).unwrap();
        assert!(s.contains("\x1b[0;1;32m❯"));
        assert!(s.contains("\x1b[0;90m❯"));
        assert!(s.contains("draft"));
        assert_eq!(screen.draw(&mut Vec::new()).unwrap(), 0);
    }

    #[test]
    fn wide_palette_promotes_both_snapshots_without_changing_ansi() {
        let mut a = Screen::new(39, 7).unwrap();
        let mut b = Screen::new(39, 7).unwrap();
        // Force one dense reference, leave the candidate in the palette.
        a.put_char_encoded::<false>(0, 0, 'Ж', Style::Normal);
        b.put_char(0, 0, 'Ж', Style::Normal);
        for r in [&mut a, &mut b] {
            r.put_wide(0, 1, '界', Style::Heading);
            r.put_wide(1, 37, '한', Style::Muted);
        }
        assert_eq!(b.unicode.as_ref().unwrap().len(), WIDE_PALETTE_LEN);
        assert_eq!(a.unicode.as_ref().unwrap().len(), a.glyphs.len() + 2);
        let (mut aa, mut bb) = (Vec::new(), Vec::new());
        assert_eq!(a.draw(&mut aa).unwrap(), b.draw(&mut bb).unwrap());
        assert_eq!(aa, bb);
        for (i, c) in (0x100..0x180)
            .chain(0x410..0x450)
            .chain(0x10400..0x10450)
            .filter_map(char::from_u32)
            .filter(|&c| single_cell(c))
            .enumerate()
        {
            let row = 2 + i % 4;
            let col = (i / 4) % 39;
            a.put_char(row, col, c, Style::Normal);
            b.put_char(row, col, c, Style::Normal);
        }
        assert_eq!(b.unicode.as_ref().unwrap().len(), b.glyphs.len() + 2);
        assert!(b.wide_mode());
        aa.clear();
        bb.clear();
        assert_eq!(a.draw(&mut aa).unwrap(), b.draw(&mut bb).unwrap());
        assert_eq!(aa, bb);
        for r in [&mut a, &mut b] {
            r.scroll_rows(0, 7);
            r.rotate_region(0, 7, 0, 39, 2);
            r.put_wide(0, 1, '語', Style::Cursor);
            r.put_span(0, 2, b"new", Style::Normal);
        }
        aa.clear();
        bb.clear();
        assert_eq!(a.draw(&mut aa).unwrap(), b.draw(&mut bb).unwrap());
        assert_eq!(aa, bb);
        assert_eq!(b.draw(&mut bb).unwrap(), 0);
    }

    #[test]
    fn wide_cells_are_atomic_across_overwrite_scroll_and_failed_draw() {
        let mut r = Screen::new(13, 5).unwrap();
        r.put_char(0, 0, 'Ж', Style::Normal);
        r.put_wide(0, 1, '界', Style::Heading);
        r.put_wide(0, 11, '語', Style::Muted);
        assert!(r.wide_mode());
        assert_eq!(r.glyphs[2], CONTINUATION);
        assert_eq!(r.glyphs[12], CONTINUATION);
        let mut wire = Vec::new();
        assert_eq!(r.draw(&mut wire).unwrap(), 65);
        assert!(std::str::from_utf8(&wire).unwrap().contains('界'));
        assert!(std::str::from_utf8(&wire).unwrap().contains('語'));
        assert!(!wire.contains(&CONTINUATION));
        assert_eq!(r.draw(&mut Vec::new()).unwrap(), 0);
        r.put_ascii(0, 2, b'X', Style::Normal);
        assert_eq!(&r.glyphs[1..3], b" X");
        r.put_span(0, 10, b"ab", Style::Normal);
        assert_eq!(&r.glyphs[10..13], b"ab ");
        r.draw(&mut Vec::new()).unwrap();
        r.put_wide(1, 1, '漢', Style::Normal);
        r.put_wide(2, 7, '字', Style::Muted);
        r.scroll_region(1, 4, 2, 8);
        assert_eq!(&r.glyphs[14..16], b"  ");
        assert_eq!(r.glyphs[13 + 8], b' ');
        r.put_wide(2, 5, '한', Style::Normal);
        r.rotate_region(1, 4, 2, 8, 1);
        assert_eq!(r.glyphs[13 + 6], CONTINUATION);
        r.cursor_at(1, 5);
        assert_eq!(r.style_at(1, 5), Style::Cursor as u8);
        assert_eq!(r.style_at(1, 6), Style::Cursor as u8);
        struct Fault;
        impl Write for Fault {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("write fault"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        assert!(r.draw(&mut Fault).is_err());
        assert_eq!(r.glyphs[r.cells()], 0);
        wire.clear();
        assert_eq!(r.draw(&mut wire).unwrap(), 65);
        assert!(std::str::from_utf8(&wire).unwrap().contains('한'));
        assert_eq!(r.draw(&mut Vec::new()).unwrap(), 0);
        r.clear();
        r.draw(&mut Vec::new()).unwrap();
        assert_eq!(r.draw(&mut Vec::new()).unwrap(), 0);
        r.resize(12, 4).unwrap();
        assert!(!r.wide_mode());
        assert!(r.unicode.is_none());
        for c in ['界', '語', 'あ', 'カ', '한', '𠀀'] {
            assert!(wide_cell(c), "{c:?}");
        }
        for c in ['\u{301}', '\u{200d}', '\u{202e}', '\x1b', '😀', '🏽', 'ᄀ'] {
            assert!(!wide_cell(c), "{c:?}");
        }
    }

    #[test]
    fn unicode_single_cell_diff_scroll_and_controls() {
        let mut r = Screen::new(12, 4).unwrap();
        assert!(r.unicode.is_none());
        r.draw(&mut Vec::new()).unwrap();
        let mut wire = Vec::new();
        r.put_char(0, 0, 'Ж', Style::Normal);
        r.put_char(0, 1, '’', Style::Normal);
        assert_eq!(r.draw(&mut wire).unwrap(), 2);
        assert_eq!(
            std::str::from_utf8(&wire).unwrap(),
            "\x1b[1;1H\x1b[0mЖ’\x1b[0m"
        );
        wire.clear();
        assert_eq!(r.draw(&mut wire).unwrap(), 0);
        r.put_char(0, 0, 'Я', Style::Normal);
        assert_eq!(r.draw(&mut wire).unwrap(), 1);
        assert!(std::str::from_utf8(&wire).unwrap().contains('Я'));
        r.put_char(2, 2, 'é', Style::Normal);
        r.scroll_region(1, 4, 2, 10);
        wire.clear();
        r.draw(&mut wire).unwrap();
        assert!(std::str::from_utf8(&wire).unwrap().contains('é'));
        r.clear();
        r.draw(&mut Vec::new()).unwrap();
        assert_eq!(r.draw(&mut Vec::new()).unwrap(), 0);
        for c in ['\x1b', '\u{85}', '\u{202e}', '\u{301}', '界', '😀'] {
            assert!(!single_cell(c), "{c:?}");
        }
        let mut escaped = String::new();
        visible_chars("Привет — I’m \x1b[2J", |c| escaped.push(c));
        assert_eq!(escaped, "Привет — I’m \\u{1b}[2J");
    }

    #[test]
    fn full_clear_emits_only_nondefault_cells_and_styled_blanks() {
        let mut r = Screen::new(120, 40).unwrap();
        let mut wire = Vec::new();
        assert_eq!(r.draw(&mut wire).unwrap(), 4800);
        assert_eq!(wire, b"\x1b[0m\x1b[2J\x1b[0m");
        r.put_char(4, 4, 'Ж', Style::Normal);
        r.cursor_at(2, 3);
        r.paint(10, 6, "abc", Style::Accent);
        r.invalidate();
        wire.clear();
        assert_eq!(r.draw(&mut wire).unwrap(), 4800);
        let text = std::str::from_utf8(&wire).unwrap();
        assert!(text.contains("\x1b[3;4H\x1b[0;7m "));
        assert!(text.contains("\x1b[5;5H\x1b[0mЖ"));
        assert!(text.contains("\x1b[11;7H\x1b[0;1;36mabc"));
        assert!(wire.len() < 100);
        wire.clear();
        assert_eq!(r.draw(&mut wire).unwrap(), 0);
        assert!(wire.is_empty());
    }

    #[test]
    fn unchanged_frame_is_silent_and_changes_are_grouped() {
        let mut r = Screen::new(12, 3).unwrap();
        let mut wire = Vec::new();
        assert_eq!(r.draw(&mut wire).unwrap(), 36);
        wire.clear();
        assert_eq!(r.draw(&mut wire).unwrap(), 0);
        assert!(wire.is_empty());
        r.paint(1, 2, "abc", Style::Accent);
        assert_eq!(r.draw(&mut wire).unwrap(), 3);
        assert_eq!(wire, b"\x1b[2;3H\x1b[0;1;36mabc\x1b[0m");
        wire.clear();
        r.paint(1, 2, "abc", Style::Warning);
        assert_eq!(r.draw(&mut wire).unwrap(), 3);
        assert_eq!(wire, b"\x1b[2;3H\x1b[0;33mabc\x1b[0m");
    }

    #[test]
    fn clipping_and_clearing_have_no_cross_row_writes() {
        let mut r = Screen::new(12, 3).unwrap();
        r.paint(0, 10, "abcdef", Style::Normal);
        r.paint(1, 0, "\x1bЖ\n", Style::Muted);
        r.paint(3, 0, "outside", Style::Accent);
        assert_eq!(&r.glyphs[..12], b"          ab");
        assert_eq!(&r.glyphs[12..24], b"???         ");
        assert_eq!(&r.glyphs[24..36], b"            ");
        r.draw(&mut Vec::new()).unwrap();
        r.clear();
        let mut wire = Vec::new();
        assert_eq!(r.draw(&mut wire).unwrap(), 5);
        assert_eq!(wire, b"\x1b[1;11H\x1b[0m  \x1b[2;1H   \x1b[0m");
    }

    #[test]
    fn resize_and_write_error_invalidate_previous_snapshot() {
        struct Fail;
        impl Write for Fail {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("broken output"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut r = Screen::new(12, 3).unwrap();
        r.draw(&mut Vec::new()).unwrap();
        r.paint(0, 0, "x", Style::Normal);
        assert!(r.draw(&mut Fail).is_err());
        let mut wire = Vec::new();
        assert_eq!(r.draw(&mut wire).unwrap(), 36);
        assert!(wire.starts_with(b"\x1b[0m\x1b[2J"));
        assert!(r.resize(0, 3).is_err());
        assert_eq!(r.size(), (12, 3));
        r.resize(20, 4).unwrap();
        assert_eq!(r.draw(&mut Vec::new()).unwrap(), 80);
    }

    #[test]
    fn first_cell_comparison_and_explicit_invalidation() {
        let mut screen = Screen::new(12, 3).unwrap();
        screen.paint(0, 0, "x", Style::Normal);
        screen.draw(&mut Vec::new()).unwrap();
        assert_eq!(screen.draw(&mut Vec::new()).unwrap(), 0);
        screen.paint(0, 0, "y", Style::Normal);
        let mut out = Vec::new();
        assert_eq!(screen.draw(&mut out).unwrap(), 1);
        assert_eq!(out, b"\x1b[1;1H\x1b[0my\x1b[0m");
        screen.invalidate();
        assert_eq!(screen.draw(&mut Vec::new()).unwrap(), 36);
        assert_eq!(screen.draw(&mut Vec::new()).unwrap(), 0);
    }

    #[test]
    fn interrupted_output_cannot_leave_snapshot_valid() {
        struct Panic;
        impl Write for Panic {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                panic!("interrupted flush");
            }
        }
        let mut screen = Screen::new(12, 3).unwrap();
        screen.draw(&mut Vec::new()).unwrap();
        screen.paint(0, 0, "x", Style::Accent);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = screen.draw(&mut Panic);
            }))
            .is_err()
        );
        assert_eq!(screen.draw(&mut Vec::new()).unwrap(), 36);
        assert_eq!(screen.draw(&mut Vec::new()).unwrap(), 0);
    }

    #[test]
    fn direct_projection_matches_ring_and_preserves_chrome() {
        use crate::{
            journal::{Event, Kind},
            transcript::Transcript,
            viewport::Viewport,
        };
        for height in [3, 5, 24] {
            let width = 24;
            let mut s = Screen::new(width, height).unwrap();
            let mut transcript = Transcript::default();
            let mut oracle = Viewport::new(width, height - 2).unwrap();
            s.paint(0, 0, "HEADER", Style::Accent);
            s.paint(height - 1, 0, "FOOTER", Style::Muted);
            s.draw(&mut Vec::new()).unwrap();
            let n = s.cells();
            let old = s.glyphs[n..].to_vec();
            for (sequence, (kind, text)) in [
                (Kind::TurnStarted, "A long prompt wraps across several rows"),
                (Kind::TextDelta, "first"),
                (Kind::TextDelta, " second\x1b[2J Ж"),
                (Kind::ToolRequested, "mock.echo: {}"),
                (Kind::ToolDenied, ""),
                (Kind::TextDelta, "result"),
                (Kind::TurnCompleted, ""),
            ]
            .into_iter()
            .enumerate()
            {
                transcript.push(&mut s, kind, text);
                oracle.push(Event {
                    sequence: sequence as u64,
                    timestamp_ms: 0,
                    kind,
                    text,
                });
                let expected: Vec<_> = oracle.lines().collect();
                for (i, row) in s.glyphs[width..n - width].chunks_exact(width).enumerate() {
                    let actual = std::str::from_utf8(row).unwrap().trim_end();
                    assert_eq!(actual, expected.get(i).copied().unwrap_or(""));
                }
                assert_eq!(&s.glyphs[..6], b"HEADER");
                assert_eq!(&s.glyphs[n - width..n - width + 6], b"FOOTER");
                assert_eq!(&s.glyphs[n..], old.as_slice());
            }
            s.draw(&mut Vec::new()).unwrap();
            assert_eq!(s.draw(&mut Vec::new()).unwrap(), 0);
        }
    }

    #[test]
    fn markdown_source_is_highlighted_without_removing_markers_or_code() {
        use crate::{journal::Kind, transcript::Transcript};
        let mut screen = Screen::new(40, 12).unwrap();
        let mut transcript = Transcript::default();
        transcript.push(
            &mut screen,
            Kind::TextDelta,
            "# Heading\n- item\n\x60\x60\x60rust\nlet n = 1;\n# literal\n\x60\x60\x60\nplain\n",
        );
        transcript.push(&mut screen, Kind::TurnCompleted, "");
        let rows: Vec<_> = screen.glyphs[..screen.cells()]
            .as_chunks::<40>()
            .0
            .iter()
            .map(|r| std::str::from_utf8(r).unwrap().trim_end())
            .collect();
        assert_eq!(
            &rows[1..9],
            [
                "Agent: # Heading",
                "- item",
                "\x60\x60\x60rust",
                "let n = 1;",
                "# literal",
                "\x60\x60\x60",
                "plain",
                "+ Completed"
            ]
        );
        for (row, col, style) in [
            (1, 7, Style::Heading),
            (2, 0, Style::Muted),
            (2, 2, Style::Normal),
            (3, 0, Style::Code),
            (4, 0, Style::Code),
            (5, 0, Style::Code),
            (6, 2, Style::Code),
            (7, 0, Style::Normal),
            (8, 0, Style::Success),
        ] {
            assert!(
                screen.style_at(row, col) == style as u8,
                "row {row} col {col}"
            );
        }
    }

    #[test]
    fn markdown_projection_is_independent_of_stream_chunk_boundaries() {
        use crate::{journal::Kind, transcript::Transcript};
        let text = "# heading with wrapping\n- list\n\x60\x60\x60rust\nlet a = 1;\n# literal\n\x60\x60\x60\nnormal \x1b[2J Ж\n";
        for (width, height) in [(12, 3), (12, 8), (40, 24)] {
            let mut whole = Screen::new(width, height).unwrap();
            let mut state = Transcript::default();
            state.push(&mut whole, Kind::TextDelta, text);
            state.push(&mut whole, Kind::TurnCompleted, "");
            for cut in 0..=text.len() {
                if !text.is_char_boundary(cut) {
                    continue;
                }
                let mut split = Screen::new(width, height).unwrap();
                let mut state = Transcript::default();
                state.push(&mut split, Kind::TextDelta, &text[..cut]);
                state.push(&mut split, Kind::TextDelta, &text[cut..]);
                state.push(&mut split, Kind::TurnCompleted, "");
                assert_eq!(whole.glyphs, split.glyphs, "cut {cut}, {width}x{height}");
                assert!(
                    whole.styles == split.styles,
                    "style cut {cut}, {width}x{height}"
                );
            }
            let mut split = Screen::new(width, height).unwrap();
            let mut state = Transcript::default();
            for c in text.chars() {
                state.push(&mut split, Kind::TextDelta, c.encode_utf8(&mut [0; 4]));
            }
            state.push(&mut split, Kind::TurnCompleted, "");
            assert_eq!(whole.glyphs, split.glyphs);
            assert!(whole.styles == split.styles);
        }
    }

    #[test]
    fn tool_payload_remains_literal_and_fence_state_does_not_cross_events() {
        use crate::{journal::Kind, transcript::Transcript};
        let mut screen = Screen::new(80, 8).unwrap();
        let mut state = Transcript::default();
        state.push(&mut screen, Kind::TextDelta, "\x60\x60\x60\ncode");
        state.push(&mut screen, Kind::ToolRequested, "# tool\n\x1b[2J");
        state.push(&mut screen, Kind::TextDelta, "plain");
        let rows: Vec<_> = screen.glyphs[..screen.cells()]
            .as_chunks::<80>()
            .0
            .iter()
            .map(|r| std::str::from_utf8(r).unwrap().trim_end())
            .collect();
        assert_eq!(
            &rows[1..5],
            [
                "Agent: \x60\x60\x60",
                "code",
                "? Tool: # tool\\n\\u{1b}[2J",
                "Agent: plain"
            ]
        );
        assert!(screen.style_at(3, 8) == Style::Warning as u8);
        assert!(screen.style_at(4, 7) == Style::Normal as u8);
    }
    #[test]
    fn packed_styles_odd_width_preserve_neighbors_and_row_scroll() {
        let mut s = Screen::new(13, 5).unwrap();
        assert_eq!(s.glyphs.capacity(), 130);
        assert_eq!(s.styles.capacity(), 70);
        s.paint(1, 0, "a", Style::Accent);
        s.paint(1, 1, "b", Style::Warning);
        s.paint(2, 12, "c", Style::Code);
        s.paint(3, 0, "d", Style::Success);
        s.cursor_at(1, 1);
        assert_eq!(s.style_at(1, 0), Style::Accent as u8);
        assert_eq!(s.style_at(1, 1), Style::Cursor as u8);
        s.draw(&mut Vec::new()).unwrap();
        let old = s.styles[s.styles.len() / 2..].to_vec();
        s.scroll_rows(1, 4);
        assert_eq!(s.style_at(1, 12), Style::Code as u8);
        assert_eq!(s.style_at(2, 0), Style::Success as u8);
        assert_eq!(s.style_at(3, 0), Style::Normal as u8);
        assert_eq!(&s.styles[s.styles.len() / 2..], old.as_slice());
        s.clear_row(1);
        assert_eq!(s.style_at(1, 12), Style::Normal as u8);
        assert_eq!(s.style_at(2, 0), Style::Success as u8);
        s.draw(&mut Vec::new()).unwrap();
        assert_eq!(s.draw(&mut Vec::new()).unwrap(), 0);
    }
    #[test]
    fn right_region_scroll_preserves_left_panel_and_previous_plane() {
        let mut s = Screen::new(89, 14).unwrap();
        for row in 1..10 {
            s.paint(row, 0, "Sessions", Style::Accent);
            s.paint(row, 30, "Conversation", Style::Normal);
        }
        s.paint(2, 88, "X", Style::Code);
        s.draw(&mut Vec::new()).unwrap();
        let old = s.styles[s.styles.len() / 2..].to_vec();
        let glyphs = s.glyphs[s.glyphs.len() / 2..].to_vec();
        s.scroll_region(1, 10, 30, 89);
        for row in 1..10 {
            assert_eq!(s.style_at(row, 0), Style::Accent as u8);
            assert_eq!(&s.glyphs[row * 89..row * 89 + 8], b"Sessions");
        }
        assert_eq!(s.style_at(1, 88), Style::Code as u8);
        assert_eq!(s.glyphs[89 + 88], b'X');
        assert_eq!(s.style_at(9, 88), Style::Normal as u8);
        assert_eq!(&s.styles[s.styles.len() / 2..], old.as_slice());
        assert_eq!(&s.glyphs[s.glyphs.len() / 2..], glyphs.as_slice());
    }
    #[test]
    fn neutral_heading_and_selection_do_not_expand_packed_matrix() {
        let mut s = Screen::new(120, 40).unwrap();
        assert_eq!(s.glyphs.capacity() + s.styles.capacity(), 14400);
        s.draw(&mut Vec::new()).unwrap();
        s.paint(1, 2, "Heading", Style::Heading);
        s.paint(2, 2, "Choice", Style::Selected);
        let mut out = Vec::new();
        s.draw(&mut out).unwrap();
        assert!(out.windows(6).any(|w| w == b"\x1b[0;1m"));
        assert!(out.windows(6).any(|w| w == b"\x1b[0;7m"));
        assert_eq!(s.draw(&mut Vec::new()).unwrap(), 0);
    }
    #[test]
    fn compact_markdown_styles_and_literal_fallback() {
        use crate::{
            journal::Kind,
            transcript::{Detail, Transcript},
        };
        let mut screen = Screen::new(40, 24).unwrap();
        let mut t = Transcript::default();
        let source = "# Heading\nUse \x60x + 1\x60 here.\n* item\n12. ordered\n> quotation\n\x60\x60\x60rust\n    let n = 1;\n\x60\x60\x60\n#not-heading\nunmatched \x60tick\n\x60\x60\x60\x60\n";
        t.push_detail(
            &mut screen,
            (23, 40),
            Kind::TextDelta,
            source,
            Detail::Compact,
        );
        t.finish(&mut screen, (1, 23, 0, 40), Detail::Compact);
        let rows = screen.glyphs[..screen.cells()].as_chunks::<40>().0;
        let row = |i: usize| std::str::from_utf8(&rows[i]).unwrap().trim_end();
        assert_eq!((row(1), row(2)), ("Heading", "Use x + 1 here."));
        assert_eq!(
            (row(3), row(4), row(5)),
            ("- item", "12. ordered", "| quotation")
        );
        assert_eq!(
            (row(6), row(7), row(8)),
            ("Code | rust", "  |     let n = 1;", "#not-heading")
        );
        assert_eq!(row(9), "unmatched \x60tick");
        assert_eq!(row(10), "\x60\x60\x60\x60");
        for col in 0..7 {
            assert_eq!(screen.style_at(1, col), Style::Heading as u8);
        }
        for col in 4..9 {
            assert_eq!(screen.style_at(2, col), Style::InlineCode as u8);
        }
        assert_eq!(screen.style_at(2, 9), Style::Normal as u8);
        assert_eq!(screen.style_at(5, 0), Style::Muted as u8);
        assert_eq!(screen.style_at(7, 2), Style::Muted as u8);
        assert_eq!(screen.style_at(7, 8), Style::Code as u8);
        let mut wire = Vec::new();
        screen.draw(&mut wire).unwrap();
        assert!(wire.windows(6).any(|w| w == b"\x1b[0;4m"));
    }

    #[test]
    fn compact_wrapped_lists_quotes_and_code_keep_guides() {
        use crate::{
            journal::Kind,
            transcript::{Detail, Transcript},
        };
        let mut screen = Screen::new(16, 16).unwrap();
        let mut t = Transcript::default();
        t.push_detail(&mut screen,(15,16),Kind::TextDelta,"12. first second third\n> first second third\n\x60\x60\x60\nabcdefghijklmnopqr\n\n\x60\x60\x60\nlast",Detail::Compact);
        t.finish(&mut screen, (1, 15, 0, 16), Detail::Compact);
        let rows = screen.glyphs[..screen.cells()].as_chunks::<16>().0;
        let row = |i: usize| std::str::from_utf8(&rows[i]).unwrap().trim_end();
        assert_eq!(row(1), "12. first second");
        assert_eq!(row(2), "    third");
        assert_eq!(row(3), "| first second");
        assert_eq!(row(4), "| third");
        assert_eq!(row(5), "Code");
        assert_eq!(row(6), "  | abcdefghijkl");
        assert_eq!(row(7), "  | mnopqr");
        assert_eq!(row(8), "  |");
        assert_eq!(row(9), "last");
    }
    #[test]
    fn quiet_transcript_preserves_role_and_abnormal_outcomes() {
        use crate::{
            journal::Kind,
            transcript::{Detail, Transcript},
        };
        let mut screen = Screen::new(40, 24).unwrap();
        let mut t = Transcript::default();
        for (kind, text) in [
            (Kind::TurnStarted, "Review this"),
            (Kind::TextDelta, "Answer"),
            (Kind::TextDelta, " here."),
            (Kind::TurnCompleted, ""),
            (Kind::TurnStarted, "Try again"),
            (Kind::TextDelta, "Partial"),
            (Kind::TurnFailed, "network lost"),
        ] {
            t.push_detail(&mut screen, (23, 40), kind, text, Detail::Compact);
        }
        let rows = screen.glyphs[..screen.cells()].as_chunks::<40>().0;
        let row = |i: usize| std::str::from_utf8(&rows[i]).unwrap().trim_end();
        assert_eq!(row(1), "> Review this");
        assert_eq!(row(2), "");
        assert_eq!(row(3), "Answer here.");
        assert_eq!(row(4), "");
        assert_eq!(row(5), "> Try again");
        assert_eq!(row(6), "");
        assert_eq!(row(7), "Partial");
        assert!(row(8).contains("Failed"));
        assert!(row(8).contains("network lost"));
        assert!(
            !rows
                .iter()
                .any(|r| r.windows(11).any(|s| s == b"+ Completed"))
        );
        assert_eq!(screen.style_at(1, 0), Style::SentArrow as u8);
        for col in 1..13 {
            assert_eq!(screen.style_at(1, col), Style::Heading as u8);
        }
        assert_eq!(screen.style_at(3, 0), Style::Normal as u8);
        assert_eq!(screen.style_at(8, 0), Style::Warning as u8);
    }

    #[test]
    fn divider_cells_are_bounded_and_do_not_expand_packed_planes() {
        let mut screen = Screen::new(120, 40).unwrap();
        screen.horizontal_rule(35, 2, 118);
        screen.vertical_rule(30, 0, 35);
        assert_eq!(screen.glyphs.capacity() + screen.styles.capacity(), 14400);
        for col in 2..118 {
            assert_eq!(screen.glyphs[35 * 120 + col], b'-');
            assert_eq!(screen.style_at(35, col), Style::Divider as u8);
        }
        for row in 0..35 {
            assert_eq!(screen.glyphs[row * 120 + 30], b'|');
            assert_eq!(screen.style_at(row, 30), Style::Divider as u8);
        }
        assert_eq!(screen.glyphs[35 * 120], b' ');
        assert_eq!(screen.glyphs[36 * 120 + 30], b' ');
        let mut wire = Vec::new();
        screen.draw(&mut wire).unwrap();
        assert!(wire.windows(6).any(|w| w == b"\x1b[0;2m"));
        assert_eq!(screen.draw(&mut Vec::new()).unwrap(), 0);
    }
}

#[cfg(test)]
mod swar_ab {
    use super::*;
    use std::{hint::black_box, time::Instant};

    fn next(seed: &mut u64) -> usize {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (*seed >> 32) as usize
    }

    fn emit_variants(a: &mut Screen, b: &mut Screen, wire: &mut [Vec<u8>; 2]) {
        for w in wire.iter_mut() {
            w.clear();
        }
        assert_eq!(
            a.draw_variant::<false>(&mut wire[0]).unwrap(),
            b.draw_variant::<true>(&mut wire[1]).unwrap()
        );
        assert_eq!(wire[0], wire[1]);
        assert_eq!(a.glyphs, b.glyphs);
        assert_eq!(a.styles, b.styles);
        assert_eq!(a.unicode, b.unicode);
    }

    #[test]
    fn swar_matches_scalar_all_widths_and_mixed_frames() {
        let mut seed = 0x65ef4359;
        // Exact diff oracle at every supported width and cell boundary,
        // including the saved first cell, odd padding and style-only changes.
        for width in 12..=240 {
            let mut a = Screen::new(width, 3).unwrap();
            let mut b = Screen::new(width, 3).unwrap();
            let mut wire = std::array::from_fn(|_| Vec::new());
            emit_variants(&mut a, &mut b, &mut wire);
            for col in 0..width {
                for r in [&mut a, &mut b] {
                    r.put_ascii(0, col, b'x', Style::Normal);
                    r.cursor_at(1, col);
                }
                emit_variants(&mut a, &mut b, &mut wire);
                for r in [&mut a, &mut b] {
                    r.put_ascii(0, col, b' ', Style::Normal);
                    r.put_ascii(1, col, b' ', Style::Normal);
                }
                emit_variants(&mut a, &mut b, &mut wire);
            }
        }
        for (width, rows) in [
            (12, 3),
            (13, 5),
            (40, 12),
            (80, 24),
            (119, 39),
            (120, 40),
            (239, 79),
            (240, 80),
        ] {
            let mut a = Screen::new(width, rows).unwrap();
            let mut b = Screen::new(width, rows).unwrap();
            let mut wire = std::array::from_fn(|_| Vec::new());
            emit_variants(&mut a, &mut b, &mut wire);
            for step in 0..160 {
                let row = next(&mut seed) % rows;
                let col = next(&mut seed) % width;
                let style = [
                    Style::Normal,
                    Style::Cursor,
                    Style::Muted,
                    Style::Warning,
                    Style::DraftArrow,
                    Style::Heading,
                    Style::Code,
                ][next(&mut seed) % 7];
                let ch = b" x>Z"[next(&mut seed) % 4];
                for r in [&mut a, &mut b] {
                    if step % 11 == 0 {
                        r.invalidate();
                    }
                    if step % 17 == 0 {
                        r.clear();
                    }
                    if step % 19 == 0 {
                        r.scroll_rows(0, rows);
                    }
                    r.put_ascii(row, col, ch, style);
                    r.put_ascii(0, 0, ch, style);
                    if step >= 80 && step % 3 == 0 {
                        r.put_char(row, col, if step % 2 == 0 { 'Ж' } else { 'é' }, style);
                    }
                }
                emit_variants(&mut a, &mut b, &mut wire);
            }
        }
    }

    fn bench<const DIFF: bool>(
        width: usize,
        rows: usize,
        case: usize,
        iters: usize,
    ) -> (u128, usize) {
        let mut r = Screen::new(width, rows).unwrap();
        let mut wire = Vec::with_capacity(width * rows * 16 + 1024);
        let full = case < 2;
        if case == 1 || case == 3 {
            for row in 0..rows {
                r.paint(row, 0, &"x".repeat(width), Style::Normal);
            }
        } else {
            r.paint(0, 4, "ovvu session", Style::Heading);
            r.paint(rows - 4, 4, ">", Style::DraftArrow);
            r.cursor_at(rows - 4, 6);
            r.paint(rows - 1, 4, "Claude / mock", Style::Muted);
            r.paint(rows - 1, width - 17, "Ctrl+P Commands", Style::Muted);
        }
        r.draw_variant::<DIFF>(&mut wire).unwrap();
        let capacity = wire.capacity();
        let mut bytes = 0;
        let start = Instant::now();
        for i in 0..iters {
            if full {
                r.invalidate();
            } else if case == 2 {
                let byte = if i % 2 == 0 { b'x' } else { b'y' };
                r.put_ascii(0, 6, byte, Style::Heading);
                r.put_ascii(rows - 4, 8, byte, Style::Muted);
                r.put_ascii(rows - 1, width - 5, byte, Style::Muted);
            } else if case == 3 {
                let n = r.cells();
                r.glyphs[..n].fill(if i % 2 == 0 { b'y' } else { b'x' });
            }
            wire.clear();
            black_box(r.draw_variant::<DIFF>(&mut wire).unwrap());
            bytes += black_box(wire.len());
            black_box(&wire);
        }
        let elapsed = start.elapsed().as_nanos();
        assert_eq!(wire.capacity(), capacity);
        (elapsed, bytes)
    }

    fn mixed_fixture(w: usize, h: usize, case: usize) -> Screen {
        let mut r = Screen::new(w, h).unwrap();
        for row in 0..h {
            r.paint(row, 0, &"x".repeat(w), Style::Normal);
            if case == 1 || case == 2 {
                for col in (3..w).step_by(if case == 1 { 31 } else { 2 }) {
                    r.put_char(row, col, 'Ж', Style::Normal);
                }
            }
        }
        // Allocated unicode plane but no visible unicode is distinct from ASCII.
        if case == 3 {
            r.put_char(0, 0, 'Ж', Style::Normal);
            r.put_ascii(0, 0, b'x', Style::Normal);
        }
        r
    }

    fn mixed_change(r: &mut Screen, case: usize, i: usize, dense: bool) {
        let (w, h) = r.size();
        let byte = if i.is_multiple_of(2) { b'a' } else { b'b' };
        let ch = if i.is_multiple_of(2) { 'Я' } else { 'Ж' };
        if dense {
            for row in 0..h {
                for col in 0..w {
                    if case == 2 && col % 2 == 1 {
                        r.put_char(row, col, ch, Style::Normal);
                    } else {
                        r.put_ascii(row, col, byte, Style::Normal);
                    }
                }
            }
        } else {
            for row in [0, h / 2, h - 1] {
                r.put_ascii(row, w - 2, byte, Style::Muted);
                if case == 1 || case == 2 {
                    r.put_char(row, 3, ch, Style::Normal);
                }
            }
        }
    }

    #[test]
    fn mixed_block_diff_matches_original_bytes() {
        for (w, h) in [(12, 4), (119, 39), (120, 40), (240, 80)] {
            for case in 0..4 {
                let mut a = mixed_fixture(w, h, case);
                let mut b = mixed_fixture(w, h, case);
                for i in 0..12 {
                    let mut wires = [Vec::new(), Vec::new()];
                    if i == 7 {
                        a.invalidate();
                        b.invalidate();
                    }
                    if i != 0 && i != 11 {
                        mixed_change(&mut a, case, i, i % 4 == 0);
                        mixed_change(&mut b, case, i, i % 4 == 0);
                    }
                    assert_eq!(
                        a.draw_mixed::<true, false>(&mut wires[0]).unwrap(),
                        b.draw(&mut wires[1]).unwrap()
                    );
                    assert_eq!(wires[0], wires[1], "{w} {h} {case} {i}");
                }
            }
        }
    }

    fn mixed_bench<const MIXED: bool>(
        w: usize,
        h: usize,
        case: usize,
        dense: bool,
        iters: usize,
    ) -> (u128, usize) {
        let mut r = mixed_fixture(w, h, case);
        let mut wire = Vec::with_capacity(w * h * 16 + 1024);
        if MIXED {
            r.draw(&mut wire).unwrap()
        } else {
            r.draw_mixed::<true, false>(&mut wire).unwrap()
        };
        let capacity = wire.capacity();
        let mut bytes = 0;
        let mut elapsed = 0;
        for i in 0..iters {
            mixed_change(&mut r, case, i, dense);
            wire.clear();
            let start = Instant::now();
            black_box(if MIXED {
                r.draw(&mut wire).unwrap()
            } else {
                r.draw_mixed::<true, false>(&mut wire).unwrap()
            });
            elapsed += start.elapsed().as_nanos();
            bytes += black_box(wire.len());
        }
        assert_eq!(wire.capacity(), capacity);
        (elapsed, bytes)
    }

    #[test]
    #[ignore = "paired mixed Unicode block skip, frozen old path"]
    fn mixed_block_ab() {
        for (w, h) in [(119, 39), (120, 40), (240, 80)] {
            for case in 0..4 {
                for dense in [false, true] {
                    let iters = if dense { 200 } else { 2000 };
                    for round in 0..8 {
                        let mut expected = None;
                        for variant in [round % 2, 1 - round % 2] {
                            let (ns, bytes) = if variant == 0 {
                                mixed_bench::<false>(w, h, case, dense, iters)
                            } else {
                                mixed_bench::<true>(w, h, case, dense, iters)
                            };
                            if let Some(b) = expected {
                                assert_eq!(bytes, b);
                            } else {
                                expected = Some(bytes);
                            }
                            println!(
                                "mixed w={w} h={h} case={case} dense={dense} round={round} variant={variant} iters={iters} ns={ns} bytes={bytes}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "matched SWAR/GEN79 scalar full and incremental render cost"]
    fn screen_swar_ab() {
        const ITERS: usize = 2000;
        for (width, rows) in [(80, 24), (119, 39), (120, 40), (240, 80)] {
            for (case, name) in [
                "full_sparse",
                "full_dense",
                "diff_sparse",
                "diff_dense",
                "unchanged",
            ]
            .into_iter()
            .enumerate()
            {
                for round in 0..6 {
                    let mut expected = None;
                    for k in 0..2 {
                        let variant = (round + k) % 2;
                        let (ns, bytes) = if variant == 0 {
                            bench::<false>(width, rows, case, ITERS)
                        } else {
                            bench::<true>(width, rows, case, ITERS)
                        };
                        if let Some(b) = expected {
                            assert_eq!(bytes, b);
                        } else {
                            expected = Some(bytes);
                        }
                        println!(
                            "swar width={width} rows={rows} case={name} round={round} variant={variant} iters={ITERS} ns={ns} bytes={bytes}"
                        );
                    }
                }
            }
        }
    }
}
