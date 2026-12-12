//! Controlled loopback HTTP transport for the modern MCP codec.
//! No external URLs, redirects, proxy, credentials, or automatic call retries.
use crate::mcp::{MAX_MESSAGE, PROTOCOL_VERSION};
use serde::Deserialize;
use std::{
    io::{self, BufRead, BufReader, Read},
    time::Duration,
};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Deserialize)]
struct Routing<'a> {
    method: &'a str,
    #[serde(borrow)]
    params: RouteParams<'a>,
}
#[derive(Deserialize)]
struct RouteParams<'a> {
    name: Option<&'a str>,
}

/// One explicitly configured local endpoint. Not an authenticated remote client.
pub struct LoopbackHttp {
    agent: ureq::Agent,
    url: String,
}

impl LoopbackHttp {
    pub fn new(port: u16, timeout: Duration) -> io::Result<Self> {
        if port == 0 || timeout.is_zero() {
            return Err(invalid("invalid loopback endpoint or timeout"));
        }
        let config = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .max_idle_connections(0)
            .timeout_global(Some(timeout))
            .build();
        Ok(Self {
            agent: config.into(),
            url: format!("http://127.0.0.1:{port}/mcp"),
        })
    }

    pub fn exchange(&self, request: &[u8], response: &mut Vec<u8>) -> io::Result<()> {
        response.clear();
        let result = self.exchange_inner(request, response);
        if result.is_err() {
            response.clear();
        }
        result
    }

    fn exchange_inner(&self, request: &[u8], response: &mut Vec<u8>) -> io::Result<()> {
        if request.len() > MAX_MESSAGE {
            return Err(invalid("oversized request"));
        }
        let route: Routing<'_> =
            serde_json::from_slice(request).map_err(|_| invalid("invalid request routing"))?;
        let mut post = self
            .agent
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", PROTOCOL_VERSION)
            .header("Mcp-Method", route.method);
        match route.method {
            "tools/list" if route.params.name.is_none() => {}
            "tools/call" => {
                let name = route
                    .params
                    .name
                    .ok_or_else(|| invalid("missing tool name"))?;
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                {
                    return Err(invalid("unsupported routing name"));
                }
                post = post.header("Mcp-Name", name);
            }
            _ => return Err(invalid("unsupported MCP method")),
        }
        let mut res = post
            .send(request)
            .map_err(|_| io::Error::other("MCP HTTP exchange failed"))?;
        if res.status().as_u16() != 200 {
            return Err(invalid("unexpected HTTP status"));
        }
        let content_type = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| invalid("missing response content type"))?;
        let kind = match content_type.split(';').next().unwrap_or("").trim() {
            "application/json" => 0,
            "text/event-stream" => 1,
            _ => return Err(invalid("unsupported response content type")),
        };
        let reader = res.body_mut().as_reader();
        if kind == 0 {
            reader
                .take((MAX_MESSAGE + 1) as u64)
                .read_to_end(response)?;
            if response.len() > MAX_MESSAGE {
                return Err(invalid("HTTP response exceeds budget"));
            }
            Ok(())
        } else {
            read_sse(BufReader::new(reader), response)
        }
    }
}

#[derive(Deserialize)]
struct Message<'a> {
    jsonrpc: &'a str,
    #[serde(default)]
    method: Option<&'a str>,
    #[serde(default, borrow)]
    id: Option<&'a serde_json::value::RawValue>,
}

// Only request-scoped notifications and one final response are supported.
// Return the raw response event, leaving exact ID/envelope checks to Rpc.
fn read_sse(mut reader: impl BufRead, output: &mut Vec<u8>) -> io::Result<()> {
    let mut line = Vec::new();
    let mut total = 0usize;
    loop {
        line.clear();
        let n = (&mut reader)
            .take((MAX_MESSAGE - total + 1) as u64)
            .read_until(b'\n', &mut line)?;
        total += n;
        if total > MAX_MESSAGE {
            return Err(invalid("SSE exceeds wire budget"));
        }
        if n == 0 {
            return Err(invalid("SSE ended without final response"));
        }
        if line.last() != Some(&b'\n') {
            return Err(invalid("unterminated SSE line"));
        }
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.is_empty() {
            if output.is_empty() {
                continue;
            }
            output.pop(); // SSE joins data lines with LF, removes final LF.
            let m: Message<'_> = serde_json::from_slice(output)
                .map_err(|_| invalid("invalid SSE JSON-RPC message"))?;
            if m.jsonrpc != "2.0" {
                return Err(invalid("invalid SSE protocol"));
            }
            match (m.method, m.id) {
                (None, Some(_)) => return Ok(()),
                (Some(method), None) if method.starts_with("notifications/") => output.clear(),
                _ => return Err(invalid("unsupported SSE message direction")),
            }
            continue;
        }
        if line.starts_with(b":") {
            continue;
        }
        let (field, value) = match line.iter().position(|b| *b == b':') {
            Some(i) => (&line[..i], &line[i + 1..]),
            None => (line.as_slice(), &[][..]),
        };
        if field == b"data" {
            output.extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
            output.push(b'\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, io::Write, net::TcpListener, thread};

    #[test]
    fn sse_handles_comments_notifications_multiline_data_and_missing_terminal() {
        let wire = b": keepalive\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\":1,\"result\":{}}\r\n\r\n";
        let mut out = Vec::new();
        read_sse(Cursor::new(wire), &mut out).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out).unwrap()["id"],
            1
        );
        for bad in [
            b"data: {}\n\n".as_slice(),
            b"data: {\"jsonrpc\":\"2.0\",\"method\":\"sampling/createMessage\",\"id\":1}\n\n",
            b": eof\n",
        ] {
            out.clear();
            assert!(read_sse(Cursor::new(bad), &mut out).is_err());
        }
    }

    #[test]
    fn sse_rejects_oversized_unterminated_line_and_invalid_routing() {
        let wire = vec![b'x'; MAX_MESSAGE + 100];
        let mut reader = Cursor::new(wire);
        let mut out = Vec::new();
        assert!(read_sse(&mut reader, &mut out).is_err());
        assert_eq!(reader.position(), (MAX_MESSAGE + 1) as u64);
        let http = LoopbackHttp::new(1, Duration::from_secs(1)).unwrap();
        for request in [
            br#"{"method":"tools/call","params":{"name":"bad\r\nInjected"}} "#.as_slice(),
            br#"{"method":"sampling/createMessage","params":{}}"#,
            br#"{"method":"tools/call","params":{}}"#,
        ] {
            out.extend_from_slice(b"stale");
            assert!(http.exchange(request, &mut out).is_err());
            assert!(out.is_empty());
        }
    }

    #[test]
    #[ignore = "requires permission to bind a loopback TCP listener; run explicitly in network-enabled CI"]
    fn loopback_json_and_sse_use_actual_http_and_existing_rpc() {
        use crate::{catalog::Catalog, mcp::Rpc};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            for i in 1..=2 {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    headers.push_str(&line);
                }
                let lower = headers.to_ascii_lowercase();
                assert!(lower.starts_with("post /mcp http/1.1\r\n"));
                assert!(lower.contains("mcp-protocol-version: 2026-07-28\r\n"));
                assert!(lower.contains("accept: application/json, text/event-stream\r\n"));
                let length: usize = lower
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let req: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(req["id"], i);
                assert_eq!(
                    req["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
                    PROTOCOL_VERSION
                );
                let (mime, body) = if i == 1 {
                    assert!(lower.contains("mcp-method: tools/list\r\n"));
                    ("application/json", r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}"#.to_owned())
                } else {
                    assert!(lower.contains("mcp-method: tools/call\r\n"));
                    assert!(lower.contains("mcp-name: echo\r\n"));
                    assert_eq!(req["params"]["arguments"]["text"], "hello");
                    ("text/event-stream", "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n\n".to_owned())
                };
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let http = LoopbackHttp::new(port, Duration::from_secs(3)).unwrap();
        let mut rpc = Rpc::default();
        let mut catalog = Catalog::default();
        assert_eq!(
            rpc.discover(&mut catalog, "local", |q, r| http.exchange(q, r))
                .unwrap(),
            1
        );
        let result = rpc
            .call(
                &catalog,
                "local",
                r#"local.echo: {"text":"hello"}"#,
                |q, r| http.exchange(q, r),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(result).unwrap()["content"][0]["text"],
            "hello"
        );
        server.join().unwrap();
    }
}
