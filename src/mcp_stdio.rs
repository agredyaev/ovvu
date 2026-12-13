//! Newline-delimited MCP stdio framing, exercised with in-memory streams.
//! The caller owns process lifetime, deadlines, endpoint trust and recovery.
//! No process launch, threads, queues or implicit retries here.
use crate::mcp::MAX_MESSAGE;
use std::io::{self, BufRead, Read, Write};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Exchange one compact JSON-RPC request and response on caller-owned streams.
/// A failed exchange may have reached the server: discard/reconcile the channel,
/// never retry automatically. This sequential subset expects a direct response,
/// not an interleaved notification or server request; Rpc validates its envelope.
/// A blocking physical pipe requires an external deadline/lifecycle boundary.
pub fn exchange(
    input: &mut impl BufRead,
    output: &mut impl Write,
    request: &[u8],
    response: &mut Vec<u8>,
) -> io::Result<()> {
    response.clear();
    if request.is_empty()
        || request.len() > MAX_MESSAGE
        || request.contains(&b'\n')
        || request.contains(&b'\r')
        || std::str::from_utf8(request).is_err()
    {
        return Err(invalid("invalid compact stdio request"));
    }
    output.write_all(request)?;
    output.write_all(b"\n")?;
    output.flush()?;
    let result = (|| {
        // At most payload + CRLF + one overflow sentinel, even without LF.
        (&mut *input)
            .take((MAX_MESSAGE + 3) as u64)
            .read_until(b'\n', response)?;
        if response.pop() != Some(b'\n') {
            return Err(invalid("incomplete or oversized stdio frame"));
        }
        if response.last() == Some(&b'\r') {
            response.pop();
        }
        if response.is_empty()
            || response.len() > MAX_MESSAGE
            || response.contains(&b'\r')
            || std::str::from_utf8(response).is_err()
        {
            return Err(invalid("invalid stdio response frame"));
        }
        Ok(())
    })();
    if result.is_err() {
        response.clear();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{catalog::Catalog, mcp::Rpc};
    use std::io::Cursor;

    #[test]
    fn in_memory_stdio_reuses_rpc_for_discovery_and_call() {
        let wire = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[{\"name\":\"echo\",\"inputSchema\":{\"type\":\"object\"}}]}}\r\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n"
        );
        let mut input = Cursor::new(wire.as_bytes());
        let mut output = Vec::new();
        let mut rpc = Rpc::default();
        let mut catalog = Catalog::default();
        assert_eq!(
            rpc.discover(&mut catalog, "mock", |q, r| exchange(
                &mut input,
                &mut output,
                q,
                r
            ))
            .unwrap(),
            1
        );
        let result = rpc
            .call(
                &catalog,
                "mock",
                r#"mock.echo: {"text":"hello"}"#,
                |q, r| exchange(&mut input, &mut output, q, r),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(result).unwrap()["content"][0]["text"],
            "hello"
        );
        let frames: Vec<_> = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
            .collect();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["method"], "tools/list");
        assert_eq!(frames[1]["method"], "tools/call");
        assert_eq!(frames[1]["params"]["arguments"]["text"], "hello");
        assert_eq!(input.position(), wire.len() as u64);
    }

    #[test]
    fn invalid_outgoing_frame_never_writes_or_reads() {
        for request in [b"".as_slice(), b"{\n}".as_slice(), b"{}\r", b"\xff"] {
            let mut input = Cursor::new(b"{}\n");
            let mut output = Vec::new();
            let mut response = vec![1];
            assert!(exchange(&mut input, &mut output, request, &mut response).is_err());
            assert!(output.is_empty());
            assert!(response.is_empty());
            assert_eq!(input.position(), 0);
        }
    }

    #[test]
    fn compact_request_delimiters_match_scalar_oracle() {
        for len in [1, 7, 8, 15, 16, 31, 32, 63, 64, 127, 128, 255, 256, 4096] {
            for pos in [0, len / 2, len - 1] {
                for byte in [b'x', b'\r', b'\n', 0xff] {
                    let mut request = vec![b'x'; len];
                    request[pos] = byte;
                    let expected = !request.iter().any(|b| matches!(b, b'\r' | b'\n'))
                        && std::str::from_utf8(&request).is_ok();
                    let mut input = Cursor::new(b"{}\r\n");
                    let mut output = Vec::new();
                    let mut response = vec![1];
                    assert_eq!(
                        exchange(&mut input, &mut output, &request, &mut response).is_ok(),
                        expected
                    );
                    if expected {
                        request.push(b'\n');
                        assert_eq!(output, request);
                        assert_eq!(response, b"{}");
                    } else {
                        assert!(output.is_empty());
                        assert!(response.is_empty());
                        assert_eq!(input.position(), 0);
                    }
                }
            }
        }
    }

    #[test]
    fn bounded_reads_and_eof_fail_closed() {
        let oversized = vec![b'x'; MAX_MESSAGE + 100];
        for wire in [
            b"".as_slice(),
            b"{}\r".as_slice(),
            b"\n",
            b"\xff\n",
            oversized.as_slice(),
        ] {
            let mut input = Cursor::new(wire);
            let mut output = Vec::new();
            let mut response = vec![1];
            assert!(exchange(&mut input, &mut output, b"{}", &mut response).is_err());
            assert!(response.is_empty());
            assert_eq!(output, b"{}\n");
            assert!(input.position() <= (MAX_MESSAGE + 3) as u64);
        }
    }

    #[test]
    fn wrong_id_is_rejected_without_retry() {
        let mut input = Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[]}}\n");
        let mut output = Vec::new();
        let mut rpc = Rpc::default();
        let mut catalog = Catalog::default();
        assert!(
            rpc.discover(&mut catalog, "mock", |q, r| exchange(
                &mut input,
                &mut output,
                q,
                r
            ))
            .is_err()
        );
        assert!(catalog.is_empty());
        assert_eq!(output.iter().filter(|&&b| b == b'\n').count(), 1);
    }
}
