//! Bounded UTF-8 editor with grapheme navigation and escaped ASCII projection.
//! No terminal cell-width assumptions.
use crate::matrix::{Screen, Style, native_cells, printable_ascii, wide_cell};
#[cfg(test)]
use crate::matrix::{glyph_cells, visible_chars};
use std::io;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

const MAX_DRAFT: usize = 4096;

#[derive(Default)]
pub struct Editor {
    text: String,
    cursor: usize,
}

/// One transcript row minimum, one header and footer. Three composer rows
/// on taller screens, one on compact screens. Geometry is never retained.
pub fn top(rows: usize) -> usize {
    assert!(rows >= 4);
    rows - 1 - if rows >= 8 { 3 } else { 1 }
}

/// Responsive outer gutter in even cells (packed style plane boundaries).
pub fn padding(width: usize) -> usize {
    match width {
        160.. => 6,
        120.. => 4,
        40.. => 2,
        _ => 0,
    }
}

/// One top margin and one gap below the header on roomy terminals.
pub fn conversation_top(rows: usize, quiet: bool) -> usize {
    if quiet && rows >= 24 { 3 } else { 1 }
}

/// The separator owns a row, not a row of transcript or trusted approval.
pub fn transcript_bottom(rows: usize) -> usize {
    top(rows) - usize::from(rows >= 8)
}

pub fn divider(screen: &mut Screen, label: &str) {
    let (width, rows) = screen.size();
    if rows < 8 {
        return;
    }
    let row = top(rows) - 1;
    let pad = padding(width);
    screen.clear_row(row);
    screen.horizontal_rule(row, pad, width - pad);
    if !label.is_empty() && label.len() + 4 <= width - 2 * pad {
        screen.paint(row, pad + 1, " ", Style::Normal);
        screen.paint(row, pad + 2, label, Style::Heading);
        screen.paint(row, pad + 2 + label.len(), " ", Style::Normal);
    }
}

impl Editor {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    pub fn insert(&mut self, text: &str) -> io::Result<()> {
        if text.len() > MAX_DRAFT - self.text.len()
            || !text.chars().all(|c| c == '\n' || !c.is_control())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "draft exceeds UTF-8 fixture limits or contains controls",
            ));
        }
        self.text.insert_str(self.cursor, text);
        self.cursor = boundary_at_or_after(&self.text, self.cursor + text.len());
        Ok(())
    }

    /// Normalized mock editing commands, not physical key codes.
    pub fn edit(&mut self, command: &str) -> io::Result<()> {
        match command {
            "left" => self.cursor = previous_boundary(&self.text, self.cursor),
            "right" => self.cursor = next_boundary(&self.text, self.cursor),
            "up" | "down" => {
                let start = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
                let col = self.text[start..self.cursor].graphemes(true).count();
                if command == "up" && start != 0 {
                    let end = start - 1;
                    let previous = self.text[..end].rfind('\n').map_or(0, |i| i + 1);
                    self.cursor = previous + offset_at_column(&self.text[previous..end], col);
                } else if command == "down"
                    && let Some(n) = self.text[self.cursor..].find('\n')
                {
                    let next = self.cursor + n + 1;
                    let len = self.text[next..]
                        .find('\n')
                        .unwrap_or(self.text.len() - next);
                    self.cursor = next + offset_at_column(&self.text[next..next + len], col);
                }
            }
            "home" => {
                self.cursor = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
            }
            "end" => {
                self.cursor += self.text[self.cursor..]
                    .find('\n')
                    .unwrap_or(self.text.len() - self.cursor);
            }
            "backspace" if self.cursor > 0 => {
                let previous = previous_boundary(&self.text, self.cursor);
                self.text.replace_range(previous..self.cursor, "");
                self.cursor = boundary_at_or_after(&self.text, previous);
            }
            "delete" if self.cursor < self.text.len() => {
                let next = next_boundary(&self.text, self.cursor);
                self.text.replace_range(self.cursor..next, "");
                self.cursor = boundary_at_or_after(&self.text, self.cursor);
            }
            "backspace" | "delete" => {}
            "newline" => self.insert("\n")?,
            "clear" => self.clear(),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "unknown edit command",
                ));
            }
        }
        Ok(())
    }

    pub fn hide(&self, screen: &mut Screen) {
        let (_, rows) = screen.size();
        screen.clear_rows(top(rows), rows - 1);
    }

    /// Cursor-centered scrolling is derived from the draft and width. A
    /// bounded viewport scan paints only the visible rows directly into Screen.
    pub fn paint(&self, screen: &mut Screen) {
        self.paint_mode(screen, false);
    }

    #[cfg(test)]
    fn paint_reference(&self, screen: &mut Screen, quiet: bool) {
        let (width, rows) = screen.size();
        let top = top(rows);
        let height = rows - 1 - top;
        let pad = padding(width);
        let width = width - 2 - 2 * pad;
        if quiet && rows >= 8 {
            screen.clear_row(top - 1);
        } else {
            divider(screen, "");
        }
        let (mut cursor_row, mut cursor_col) = position(&self.text[..self.cursor], width);
        if cursor_col + 1 == width
            && self.text[self.cursor..]
                .chars()
                .next()
                .is_some_and(wide_cell)
        {
            cursor_row += 1;
            cursor_col = 0;
        }
        let first = cursor_row.saturating_sub(height - 1);
        screen.clear_rows(top, rows - 1);
        screen.paint(
            top,
            pad,
            "> ",
            if quiet {
                Style::DraftArrow
            } else {
                Style::Muted
            },
        );
        let draft_style = if quiet { Style::Muted } else { Style::Normal };
        let (mut row, mut col) = (0, 0);
        visible_chars(&self.text, |c| {
            if c == '\n' {
                row += 1;
                col = 0;
            } else {
                let cells = glyph_cells(c);
                if col + cells > width {
                    row += 1;
                    col = 0;
                }
                if (first..first + height).contains(&row) {
                    if cells == 2 {
                        screen.put_wide(top + row - first, col + 2 + pad, c, draft_style);
                    } else {
                        screen.put_char(top + row - first, col + 2 + pad, c, draft_style);
                    }
                }
                col += cells;
            }
        });
        // End of line or draft: the cursor may be on an unoccupied cell.
        // Set the style without replacing a glyph already drawn there.
        screen.cursor_at(top + cursor_row - first, cursor_col + 2 + pad);
    }

    /// Compact view uses whitespace in the existing separator row.
    pub fn paint_mode(&self, screen: &mut Screen, quiet: bool) {
        let (width, rows) = screen.size();
        let top = top(rows);
        let height = rows - 1 - top;
        let pad = padding(width);
        let width = width - 2 - 2 * pad;
        if quiet && rows >= 8 {
            screen.clear_row(top - 1);
        } else {
            divider(screen, "");
        }
        let ascii = self
            .text
            .split('\n')
            .all(|line| printable_ascii(line.as_bytes()));
        screen.clear_rows(top, rows - 1);
        screen.paint(
            top,
            pad,
            "> ",
            if quiet {
                Style::DraftArrow
            } else {
                Style::Muted
            },
        );
        let draft_style = if quiet { Style::Muted } else { Style::Normal };
        let (cursor_row, cursor_col) = if ascii {
            let (cursor_row, cursor_col) = ascii_position(&self.text[..self.cursor], width);
            let first = cursor_row.saturating_sub(height - 1);
            let mut row = 0;
            let end = first + height;
            for line in self.text.split('\n') {
                let count = line.len().div_ceil(width).max(1);
                if row + count > first {
                    let skip = first.saturating_sub(row);
                    for i in skip..count.min(end.saturating_sub(row)) {
                        let start = i * width;
                        let bytes = &line.as_bytes()[start..line.len().min(start + width)];
                        screen.put_span(top + row + i - first, 2 + pad, bytes, draft_style);
                    }
                }
                row += count;
                if row >= end {
                    break;
                }
            }
            (cursor_row - first, cursor_col)
        } else {
            let (start, mut skip, cursor_row, cursor_col) =
                unicode_view(&self.text, self.cursor, width, height);
            let (mut row, mut col) = (0, 0);
            for c in self.text[start..].chars() {
                let mut emit = |c, cells| {
                    if skip != 0 {
                        skip -= 1;
                    } else if c == '\n' {
                        row += 1;
                        col = 0;
                    } else {
                        if col + cells > width {
                            row += 1;
                            col = 0;
                        }
                        if row < height {
                            if cells == 2 {
                                screen.put_wide(top + row, col + 2 + pad, c, draft_style);
                            } else {
                                screen.put_char(top + row, col + 2 + pad, c, draft_style);
                            }
                        }
                        col += cells;
                    }
                };
                if c == '\n' {
                    emit(c, 0);
                } else {
                    let cells = native_cells(c);
                    if cells != 0 {
                        emit(c, cells);
                    } else {
                        c.escape_default().for_each(|c| emit(c, 1));
                    }
                }
                if row >= height || (row + 1 == height && col == width) {
                    break;
                }
            }
            (cursor_row, cursor_col)
        };
        // End of line or draft: the cursor may be on an unoccupied cell.
        // Set the style without replacing a glyph already drawn there.
        screen.cursor_at(top + cursor_row, cursor_col + 2 + pad);
    }
}

// Derive boundaries from the canonical text, including context across edits.
// Adjacent ASCII scalars are separate graphemes except CRLF. This
// check is local even for a 4 KiB draft, and retains no cached flags.
fn ascii_boundary(text: &str, at: usize) -> bool {
    if at == 0 || at == text.len() {
        return true;
    }
    let bytes = text.as_bytes();
    bytes[at - 1].is_ascii() && bytes[at].is_ascii() && (bytes[at - 1], bytes[at]) != (b'\r', b'\n')
}
fn previous_boundary(text: &str, cursor: usize) -> usize {
    if cursor == 0 || ascii_boundary(text, cursor - 1) {
        return cursor.saturating_sub(1);
    }
    GraphemeCursor::new(cursor, text.len(), true)
        .prev_boundary(text, 0)
        .expect("complete UTF-8 draft")
        .unwrap_or(0)
}
fn next_boundary(text: &str, cursor: usize) -> usize {
    if cursor == text.len() || ascii_boundary(text, cursor + 1) {
        return (cursor + 1).min(text.len());
    }
    GraphemeCursor::new(cursor, text.len(), true)
        .next_boundary(text, 0)
        .expect("complete UTF-8 draft")
        .unwrap_or(text.len())
}
fn boundary_at_or_after(text: &str, cursor: usize) -> usize {
    if ascii_boundary(text, cursor) {
        return cursor;
    }
    let mut boundary = GraphemeCursor::new(cursor, text.len(), true);
    if boundary.is_boundary(text, 0).expect("complete UTF-8 draft") {
        cursor
    } else {
        boundary
            .next_boundary(text, 0)
            .expect("complete UTF-8 draft")
            .unwrap_or(text.len())
    }
}
fn offset_at_column(line: &str, col: usize) -> usize {
    if line.is_ascii() {
        return col.min(line.len());
    }
    line.grapheme_indices(true)
        .nth(col)
        .map_or(line.len(), |(i, _)| i)
}

// A terminated line consumes at least one row. An exact-width
// unterminated prefix leaves the cursor on the next (possibly empty) row.
fn ascii_position(text: &str, width: usize) -> (usize, usize) {
    let mut row = 0;
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        if lines.peek().is_none() {
            return (row + line.len() / width, line.len() % width);
        }
        row += line.len().div_ceil(width).max(1);
    }
    unreachable!("split always yields a line")
}

// Remember only the starts of the last three projected rows while scanning
// the prefix once. A row can begin inside an escaped scalar. No retained index.
fn unicode_view(
    text: &str,
    cursor: usize,
    width: usize,
    height: usize,
) -> (usize, usize, usize, usize) {
    // Each logical LF consumes at least one visual row. Earlier logical
    // lines cannot enter the viewport, regardless of scalar escape widths.
    let scan_start = if cursor > width * height {
        // Bound the lookback to one viewport of UTF-8 bytes. If it
        // contains too few LF boundaries, retain the original prefix scan.
        let tail = text.ceil_char_boundary(cursor.saturating_sub(4 * width * height));
        text[tail..cursor]
            .rmatch_indices('\n')
            .nth(height - 1)
            .map_or(0, |(at, _)| tail + at + 1)
    } else {
        0
    };
    let mut starts = [(scan_start, 0); 3];
    let (mut row, mut col) = (0, 0);
    for (offset, c) in text[scan_start..cursor].char_indices() {
        let at = scan_start + offset;
        if c == '\n' {
            row += 1;
            col = 0;
            starts[row % 3] = (at + 1, 0);
            continue;
        }
        let native = native_cells(c);
        let native_wide = native == 2;
        let cells = if native != 0 {
            native
        } else {
            c.escape_default().count()
        };
        // At least ten cells per composer row; an escaped scalar is at most ten.
        if col + cells > width {
            row += 1;
            if native_wide {
                starts[row % 3] = (at, 0);
                col = cells;
            } else {
                starts[row % 3] = (at, width - col);
                col = col + cells - width;
            }
        } else {
            col += cells;
        }
    }
    if col + 1 == width && text[cursor..].chars().next().is_some_and(wide_cell) {
        row += 1;
        col = 0;
        starts[row % 3] = (cursor, 0);
    } else if col == width {
        row += 1;
        col = 0;
        // An exact-width prefix places the cursor on the next row. If
        // followed by LF, that LF consumes the pending wrap, not another row.
        starts[row % 3] = (cursor + usize::from(text[cursor..].starts_with('\n')), 0);
    }
    let first = row.saturating_sub(height - 1);
    let (start, skip) = starts[first % 3];
    (start, skip, row - first, col)
}

#[cfg(test)]
fn position(text: &str, width: usize) -> (usize, usize) {
    let (mut row, mut col) = (0, 0);
    visible_chars(text, |c| {
        if c == '\n' {
            row += 1;
            col = 0;
        } else {
            let cells = glyph_cells(c);
            if col + cells > width {
                row += 1;
                col = 0;
            }
            col += cells;
        }
    });
    if col == width {
        (row + 1, 0)
    } else {
        (row, col)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bulk_ascii_paint_matches_reference_at_every_cursor() {
        for (w, h) in [(12, 4), (13, 8), (40, 12), (120, 40), (240, 80)] {
            let width = w - 2 - 2 * padding(w);
            let drafts = [
                String::new(),
                "a".repeat(width * 4 + 1),
                format!(
                    "{}\\n{}\\n\\n{}",
                    "x".repeat(width),
                    "y".repeat(width * 2),
                    "z".repeat(width + 1)
                ),
                "abc\\nПривет 👋\\nxyz".into(),
                format!("{}Ж\n{}\nЖ", "x".repeat(width - 1), "x".repeat(width)),
                format!(
                    "{}👩\u{200d}💻\n\n{}",
                    "x".repeat(width - 1),
                    "Ж".repeat(width + 1)
                ),
                "e\u{301}👩\u{200d}💻🇪🇸\u{10ffff}\n".repeat(4),
                format!(
                    "{}界語あカ한𠀀\n{}界\n末尾",
                    "x".repeat(width - 1),
                    "x".repeat(width - 1)
                ),
                "漢字かなカナ한국어 Latin русский e\u{301}\n".repeat(8),
                format!("{}\n\n{}", "Ж".repeat(width * 3), "Ж".repeat(width * 2)),
            ];
            for text in drafts {
                let text = text.replace("\\n", "\n");
                let mut e = Editor::default();
                e.insert(&text).unwrap();
                for quiet in [false, true] {
                    let mut a = Screen::new(w, h).unwrap();
                    let mut b = Screen::new(w, h).unwrap();
                    let mut x = Vec::new();
                    let mut y = Vec::new();
                    for cursor in text
                        .char_indices()
                        .map(|(i, _)| i)
                        .chain(std::iter::once(text.len()))
                    {
                        e.cursor = cursor;
                        e.paint_reference(&mut a, quiet);
                        e.paint_mode(&mut b, quiet);
                        x.clear();
                        y.clear();
                        a.draw(&mut x).unwrap();
                        b.draw(&mut y).unwrap();
                        assert_eq!(
                            x,
                            y,
                            "{w}x{h} quiet={quiet} cursor={cursor} bytes={}",
                            text.len()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn cursor_boundaries_match_full_segmentation() {
        for text in [
            "",
            "abc\nxyz",
            "a\r\nb",
            "\u{600}a",
            "Привет e\u{301}",
            "🇪🇸🇷🇺🇬🇧🇦",
            "👩\u{200d}💻👨🏽\u{200d}👩🏻\u{200d}👧",
            "क्\u{200d}ष",
            "a\u{301}\u{302}b",
            "\u{600}a\u{301}z",
            "a\n\u{301}b",
        ] {
            let boundaries: Vec<_> = text
                .grapheme_indices(true)
                .map(|(i, _)| i)
                .chain(std::iter::once(text.len()))
                .collect();
            for cursor in text
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(text.len()))
            {
                assert_eq!(
                    previous_boundary(text, cursor),
                    boundaries
                        .iter()
                        .copied()
                        .rfind(|&i| i < cursor)
                        .unwrap_or(0),
                    "previous: {text:?} at {cursor}"
                );
                assert_eq!(
                    next_boundary(text, cursor),
                    boundaries
                        .iter()
                        .copied()
                        .find(|&i| i > cursor)
                        .unwrap_or(text.len()),
                    "next: {text:?} at {cursor}"
                );
                assert_eq!(
                    boundary_at_or_after(text, cursor),
                    boundaries
                        .iter()
                        .copied()
                        .find(|&i| i >= cursor)
                        .unwrap_or(text.len()),
                    "at or after: {text:?} at {cursor}"
                );
            }
        }
    }

    #[test]
    fn editing_preserves_exact_multiline_draft() {
        let mut e = Editor::default();
        e.insert("abc").unwrap();
        e.edit("left").unwrap();
        e.insert("X").unwrap();
        e.edit("delete").unwrap();
        e.edit("newline").unwrap();
        e.insert("next").unwrap();
        e.edit("home").unwrap();
        e.edit("backspace").unwrap();
        e.edit("end").unwrap();
        assert_eq!(e.text(), "abXnext");
        e.edit("home").unwrap();
        e.edit("left").unwrap();
        e.edit("delete").unwrap();
        assert_eq!(e.text(), "bXnext");
        e.clear();
        assert!(e.text().is_empty());
        assert_eq!(e.cursor, 0);
    }

    #[test]
    fn rejected_insert_is_atomic() {
        let mut e = Editor::default();
        e.insert("ok").unwrap();
        for bad in ["\x1b[2J", "\u{85}", "\r", "\t", &"x".repeat(MAX_DRAFT)] {
            assert!(e.insert(bad).is_err());
            assert_eq!(e.text(), "ok");
            assert_eq!(e.cursor, 2);
        }
        e.insert(&"x".repeat(MAX_DRAFT - 2)).unwrap();
        assert!(e.insert("x").is_err());
        assert_eq!(e.text().len(), MAX_DRAFT);
    }

    #[test]
    fn cursor_wrap_and_newline_are_consistent() {
        assert_eq!(position("1234", 4), (1, 0));
        assert_eq!(position("1234\n", 4), (1, 0));
        assert_eq!(position("12345", 4), (1, 1));
        assert_eq!(position("1234\n\n", 4), (2, 0));
        assert_eq!(top(4), 2);
        assert_eq!(top(8), 4);
    }

    #[test]
    fn narrow_cursor_alone_does_not_reduce_aligned_editor() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<Editor>(), 32);
            assert_eq!(std::mem::size_of::<(String, u16)>(), 32);
        }
    }
    #[test]
    fn vertical_motion_derives_column_without_metadata() {
        let mut e = Editor::default();
        e.insert("abcd\nx\n1234").unwrap();
        e.edit("home").unwrap();
        e.edit("right").unwrap();
        e.edit("up").unwrap();
        assert_eq!(e.cursor, 6);
        e.edit("up").unwrap();
        assert_eq!(e.cursor, 1);
        e.edit("down").unwrap();
        assert_eq!(e.cursor, 6);
        e.edit("down").unwrap();
        assert_eq!(e.cursor, 8);
    }
    #[test]
    fn unicode_edits_whole_graphemes_and_preserves_bytes() {
        let mut e = Editor::default();
        e.insert("Привет e\u{301}👩\u{200d}💻").unwrap();
        e.edit("left").unwrap();
        assert_eq!(&e.text[e.cursor..], "👩\u{200d}💻");
        e.edit("backspace").unwrap();
        assert_eq!(e.text(), "Привет 👩\u{200d}💻");
        e.edit("delete").unwrap();
        assert_eq!(e.text(), "Привет ");
        e.insert("ñ").unwrap();
        assert_eq!(e.text(), "Привет ñ");
        e.clear();
        e.insert("👩💻").unwrap();
        e.edit("left").unwrap();
        e.insert("\u{200d}").unwrap();
        assert_eq!(e.cursor, e.text.len());
        e.edit("backspace").unwrap();
        assert!(e.text().is_empty());
        assert_eq!(position("Ж", 12), (0, 1));
        assert_eq!(position("é", 12), (0, 1));
        assert_eq!(position("I’m", 12), (0, 3));
        assert_eq!(position("—", 12), (0, 1));
    }
}
