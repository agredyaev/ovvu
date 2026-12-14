//! Bounded SSE data framing. Protocol decoders own terminal semantics.
use std::{
    io::{self, BufRead},
    ops::ControlFlow,
};

const MAX_EVENT: usize = crate::journal::MAX_PAYLOAD;
const MAX_STREAM: usize = 16 * MAX_EVENT;

fn invalid(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}

/// Borrow each complete data frame until the decoder explicitly stops.
/// EOF, partial frames, and budget exhaustion are never completion.
/// Unknown SSE fields and comments do not contribute to the data payload.
pub(crate) fn read(
    mut reader: impl BufRead,
    mut event: impl FnMut(&[u8]) -> io::Result<ControlFlow<()>>,
) -> io::Result<()> {
    let mut line = Vec::new();
    let mut frame = Vec::new();
    let mut total = 0usize;
    loop {
        line.clear();
        // Bound each line and the entire stream even on missing delimiters.
        let limit = (MAX_EVENT + 1).min(MAX_STREAM.saturating_sub(total) + 1);
        let n = std::io::Read::take(&mut reader, limit as u64).read_until(b'\n', &mut line)?;
        total += n;
        if n == 0 || total > MAX_STREAM || n > MAX_EVENT || line.last() != Some(&b'\n') {
            return Err(invalid("incomplete or oversized SSE stream"));
        }
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.is_empty() {
            if frame.is_empty() {
                continue;
            }
            frame.pop();
            if event(&frame)?.is_break() {
                return Ok(());
            }
            frame.clear();
        } else if let Some(data) = line.strip_prefix(b"data:") {
            crate::wire::append_wire(
                &mut frame,
                data.strip_prefix(b" ").unwrap_or(data),
                MAX_EVENT,
            )?;
            crate::wire::append_wire(&mut frame, b"\n", MAX_EVENT)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    #[test]
    fn complete_data_frames_and_protocol_owned_stop() {
        let wire = b":comment\r\n\r\nevent: message\r\nid: 7\r\ndata: first\r\ndata:second\r\n\r\ndata:\n\ndata: [DONE]\n\ntrailing";
        for capacity in [1, 2, 7, 8192] {
            let mut n = 0;
            read(
                BufReader::with_capacity(capacity, Cursor::new(wire)),
                |data| {
                    let expected: &[u8] = match n {
                        0 => b"first\nsecond",
                        1 => b"",
                        2 => b"[DONE]",
                        _ => panic!("read past terminal"),
                    };
                    assert_eq!(data, expected);
                    n += 1;
                    Ok(if n == 3 {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    })
                },
            )
            .unwrap();
            assert_eq!(n, 3);
        }
    }

    #[test]
    fn framing_never_interprets_a_terminal_or_swallows_decoder_error() {
        for wire in [
            b"data: [DONE]\n\n".as_slice(),
            b"data: incomplete\n",
            b"data: no-newline",
            b": heartbeat\n\n",
        ] {
            assert!(read(Cursor::new(wire), |_| Ok(ControlFlow::Continue(()))).is_err());
        }
        let err = read(Cursor::new(b"data: x\n\n"), |_| {
            Err(io::Error::other("decoder rejected"))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "decoder rejected");
    }

    #[test]
    fn bounded_line_frame_and_stream_reject_before_delivery() {
        let mut wire = vec![b'x'; MAX_EVENT + 1];
        wire.push(b'\n');
        assert!(read(Cursor::new(&wire), |_| panic!("oversized line delivered")).is_err());
        wire.clear();
        for _ in 0..2 {
            wire.extend_from_slice(b"data:");
            wire.resize(wire.len() + MAX_EVENT / 2, b'x');
            wire.push(b'\n');
        }
        wire.push(b'\n');
        assert!(read(Cursor::new(&wire), |_| panic!("oversized frame delivered")).is_err());
        wire.clear();
        let line = b": heartbeat\n";
        while wire.len() <= MAX_STREAM {
            wire.extend_from_slice(line);
        }
        wire.extend_from_slice(b"data: [DONE]\n\n");
        assert!(read(Cursor::new(&wire), |_| panic!("stream budget exceeded")).is_err());
    }
}
