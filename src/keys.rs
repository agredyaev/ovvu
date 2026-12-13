//! Bounded UTF-8 key decoder. Timeouts are distinct from EOF.
use std::io;
#[cfg(any(test, feature = "fixtures"))]
use std::io::Read;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Text(u8),
    Unicode,
    Paste,
    Enter,
    Newline,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    WheelUp,
    WheelDown,
    Latest,
    Details,
    ModelPicker,
    EffortPicker,
    Sessions,
    Delete,
    Backspace,
    Palette,
    Next,
    Prev,
    New,
    Open,
    Clear,
    Cancel,
    Quit,
    Ignore,
    Idle,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Byte {
    Data(u8),
    Timeout,
    Eof,
}

#[derive(Clone, Copy)]
pub enum Wait {
    Initial,
    Escape,
    Paste,
}

#[cfg(any(test, feature = "fixtures"))]
fn byte(input: &mut impl Read) -> io::Result<Byte> {
    let mut b = [0];
    loop {
        match input.read(&mut b) {
            Ok(0) => return Ok(Byte::Eof),
            Ok(_) => return Ok(Byte::Data(b[0])),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn required(next: &mut impl FnMut(Wait) -> io::Result<Byte>, wait: Wait) -> io::Result<u8> {
    match next(wait)? {
        Byte::Data(b) => Ok(b),
        Byte::Timeout | Byte::Eof => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete key sequence",
        )),
    }
}

// Consume an entire bounded paste before returning. A partial sequence is
// fatal, never reinterpreted as subsequent editor or approval commands.
fn paste(next: &mut impl FnMut(Wait) -> io::Result<Byte>, scratch: &mut String) -> io::Result<Key> {
    const END: &[u8] = b"\x1b[201~";
    let mut bytes = [0u8; 4096];
    let mut len = 0;
    let mut matched = 0;
    let mut valid = true;
    for _ in 0..4096 + END.len() {
        let b = required(next, Wait::Paste)?;
        if b == END[matched] {
            matched += 1;
            if matched == END.len() {
                if valid
                    && let Ok(text) = std::str::from_utf8(&bytes[..len])
                    && text.chars().all(|c| c == '\n' || !c.is_control())
                {
                    scratch.push_str(text);
                    return Ok(Key::Paste);
                }
                scratch.clear();
                return Ok(Key::Ignore);
            }
            continue;
        }
        if matched != 0 {
            valid = false;
            matched = usize::from(b == END[0]);
        } else {
            if len == bytes.len() {
                return Err(invalid("paste exceeds fixture budget"));
            }
            bytes[len] = b;
            len += 1;
        }
    }
    Err(invalid("paste exceeds fixture budget"))
}

#[cfg(any(test, feature = "fixtures"))]
pub fn read(input: &mut impl Read, scratch: &mut String) -> io::Result<Option<Key>> {
    read_with(&mut |_| byte(input), scratch)
}

/// Idle poll and standalone Escape are nonfatal. Timeout after the start
/// of a structured sequence is fatal, so its suffix cannot grant authority.
pub fn read_with(
    next: &mut impl FnMut(Wait) -> io::Result<Byte>,
    scratch: &mut String,
) -> io::Result<Option<Key>> {
    scratch.clear();
    let b = match next(Wait::Initial)? {
        Byte::Data(b) => b,
        Byte::Timeout => return Ok(Some(Key::Idle)),
        Byte::Eof => return Ok(None),
    };
    use Key::*;
    let key = match b {
        b'\r' => Enter,
        b'\n' => Newline,
        8 | 127 => Backspace,
        3 | 7 => Cancel,
        5 => EffortPicker,
        9 => Next,
        11 => ModelPicker,
        14 => New,
        15 => Open,
        16 => Palette,
        17 => Quit,
        19 => Sessions,
        20 => Details,
        21 => Clear,
        27 => {
            let prefix = match next(Wait::Escape)? {
                Byte::Data(b) => b,
                Byte::Timeout | Byte::Eof => return Ok(Some(Cancel)),
            };
            match prefix {
                b'O' => match required(next, Wait::Escape)? {
                    b'H' => Home,
                    b'F' => End,
                    _ => return Err(invalid("unsupported SS3 key")),
                },
                b'[' => {
                    let mut seq = [0; 16];
                    let mut len = 0;
                    loop {
                        if len == seq.len() {
                            return Err(invalid("oversized CSI"));
                        }
                        let b = required(next, Wait::Escape)?;
                        if !(0x20..=0x7e).contains(&b) {
                            return Err(invalid("malformed CSI"));
                        }
                        seq[len] = b;
                        len += 1;
                        if b >= 0x40 {
                            break;
                        }
                    }
                    match &seq[..len] {
                        b"A" => Up,
                        b"B" => Down,
                        b"C" => Right,
                        b"D" => Left,
                        b"H" | b"1~" => Home,
                        b"F" | b"4~" => End,
                        b"3~" => Delete,
                        b"5~" => PageUp,
                        b"6~" => PageDown,
                        b"1;5F" | b"4;5~" => Latest,
                        b"Z" => Prev,
                        b"200~" => paste(next, scratch)?,
                        mouse if mouse.starts_with(b"<") => sgr_mouse(mouse)?,
                        _ => return Err(invalid("unsupported CSI key")),
                    }
                }
                // Refuse control strings rather than letting their payload
                // become literal keys (including a possible approval key).
                b']' | b'P' | b'_' | b'^' | b'X' | 27 => {
                    return Err(invalid("unsupported control string"));
                }
                b' '..=b'~' => Ignore,
                _ => return Err(invalid("invalid escape prefix")),
            }
        }
        b' '..=b'~' => Text(b),
        // Preserve one complete UTF-8 scalar without treating it as an ASCII key.
        0xc2..=0xf4 => {
            let len = if b < 0xe0 {
                2
            } else if b < 0xf0 {
                3
            } else {
                4
            };
            let mut utf8 = [0; 4];
            utf8[0] = b;
            for x in &mut utf8[1..len] {
                *x = required(next, Wait::Escape)?;
            }
            let text =
                std::str::from_utf8(&utf8[..len]).map_err(|_| invalid("invalid UTF-8 input"))?;
            if text.chars().any(char::is_control) {
                Ignore
            } else {
                scratch.push_str(text);
                Unicode
            }
        }
        0x80..=0xff => return Err(invalid("unexpected terminal control byte")),
        _ => Ignore,
    };
    Ok(Some(key))
}

// SGR 1006 mouse reports are consumed atomically. Clicks and releases
// never become editor commands or approval keys.
fn sgr_mouse(seq: &[u8]) -> io::Result<Key> {
    let (&end, fields) = seq[1..]
        .split_last()
        .ok_or_else(|| invalid("invalid SGR mouse"))?;
    if !matches!(end, b'M' | b'm') {
        return Err(invalid("invalid SGR mouse"));
    }
    let mut fields = fields.split(|&b| b == b';');
    let mut number = || -> io::Result<u16> {
        let field = fields.next().ok_or_else(|| invalid("invalid SGR mouse"))?;
        if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
            return Err(invalid("invalid SGR mouse"));
        }
        std::str::from_utf8(field)
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| invalid("invalid SGR mouse"))
    };
    let (button, x, y) = (number()?, number()?, number()?);
    if x == 0 || y == 0 || fields.next().is_some() {
        return Err(invalid("invalid SGR mouse"));
    }
    Ok(match (end, button & !28) {
        (b'M', 64) => Key::WheelUp,
        (b'M', 65) => Key::WheelDown,
        _ => Key::Ignore,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sgr_mouse_is_atomic_and_wheel_is_not_editing() {
        let mut input = &b"\x1b[<64;120;40M\x1b[<65;1;1M\x1b[<0;2;3M\x1b[<64;1;1my"[..];
        let mut scratch = String::new();
        for key in [
            Key::WheelUp,
            Key::WheelDown,
            Key::Ignore,
            Key::Ignore,
            Key::Text(b'y'),
        ] {
            assert_eq!(read(&mut input, &mut scratch).unwrap(), Some(key));
            assert!(scratch.is_empty());
        }
        for bad in [
            b"\x1b[<64;0;1M".as_slice(),
            b"\x1b[<64;1M",
            b"\x1b[<64;1;1;2M",
            b"\x1b[<64;1;1",
        ] {
            assert!(read(&mut &bad[..], &mut scratch).is_err());
        }
    }

    #[test]
    fn normalized_keys_and_paste_are_distinct() {
        let mut input = &b"a\x1b[D\x1b[3~\x10\r\n\x1b[200~y\nn\x1b[201~\x11"[..];
        let mut scratch = String::new();
        for k in [
            Key::Text(b'a'),
            Key::Left,
            Key::Delete,
            Key::Palette,
            Key::Enter,
            Key::Newline,
            Key::Paste,
            Key::Quit,
        ] {
            assert_eq!(read(&mut input, &mut scratch).unwrap(), Some(k));
            if k == Key::Paste {
                assert_eq!(scratch, "y\nn");
            }
        }
        assert_eq!(read(&mut input, &mut scratch).unwrap(), None);
    }

    #[test]
    fn invalid_paste_consumes_payload_without_generating_commands() {
        let mut input = &b"\x1b[200~y\x10n\x1b[201~c"[..];
        let mut s = String::new();
        assert_eq!(read(&mut input, &mut s).unwrap(), Some(Key::Ignore));
        assert!(s.is_empty());
        assert_eq!(read(&mut input, &mut s).unwrap(), Some(Key::Text(b'c')));
        assert!(read(&mut &b"\x1b[200~y"[..], &mut s).is_err());
    }
    #[test]
    fn idle_escape_timeout_and_truncated_sequences_are_distinct() {
        let mut scratch = String::new();
        assert_eq!(
            read_with(&mut |_| Ok(Byte::Timeout), &mut scratch).unwrap(),
            Some(Key::Idle)
        );
        let mut escape = [Byte::Data(27), Byte::Timeout].into_iter();
        assert_eq!(
            read_with(&mut |_| Ok(escape.next().unwrap()), &mut scratch).unwrap(),
            Some(Key::Cancel)
        );
        let mut partial = [
            Byte::Data(27),
            Byte::Data(b'['),
            Byte::Timeout,
            Byte::Data(b'y'),
        ]
        .into_iter();
        assert!(read_with(&mut |_| Ok(partial.next().unwrap()), &mut scratch).is_err());
        assert_eq!(partial.next(), Some(Byte::Data(b'y')));
        for bytes in [
            b"\x1b]title;y\r".as_slice(),
            b"\x1b[Mabc",
            b"\x1b[\x1by",
            b"\x9by",
            b"\xc2y",
        ] {
            assert!(read(&mut &bytes[..], &mut scratch).is_err(), "{bytes:?}");
        }
        assert_eq!(
            read(&mut &"Ж".as_bytes()[..], &mut scratch).unwrap(),
            Some(Key::Unicode)
        );
        assert_eq!(
            read(&mut &b"\x1b"[..], &mut scratch).unwrap(),
            Some(Key::Cancel)
        );
    }
    #[test]
    fn unicode_paste_preserves_bytes_and_rejects_controls_atomically() {
        let mut s = String::new();
        let data = "\x1b[200~Hola, ñ\nПривет 👩\u{200d}💻\x1b[201~";
        assert_eq!(
            read(&mut data.as_bytes(), &mut s).unwrap(),
            Some(Key::Paste)
        );
        assert_eq!(s, "Hola, ñ\nПривет 👩\u{200d}💻");
        for bad in [
            b"\x1b[200~\xc2y\x1b[201~".as_slice(),
            b"\x1b[200~\xc2\x85y\x1b[201~",
        ] {
            assert_eq!(read(&mut &bad[..], &mut s).unwrap(), Some(Key::Ignore));
            assert!(s.is_empty());
        }
    }
}
