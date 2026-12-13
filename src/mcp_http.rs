//! Controlled loopback HTTP transport for the modern MCP codec.
//! No external URLs, redirects, proxy, credentials, or automatic call retries.
#[cfg(test)]
use crate::mcp::{ResultSpan, sse_response_span};
use crate::{
    catalog::Catalog,
    mcp::{DiscoveryPage, MAX_MESSAGE, PROTOCOL_VERSION, PageProgress, Rpc, response_span},
};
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

impl Routing<'_> {
    fn list() -> Self {
        Self {
            method: "tools/list",
            params: RouteParams { name: None },
        }
    }
}

fn decode_routing(request: &[u8]) -> io::Result<Routing<'_>> {
    if request.len() > MAX_MESSAGE {
        return Err(invalid("oversized request"));
    }
    serde_json::from_slice(request).map_err(|_| invalid("invalid request routing"))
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

    /// Discover with the method already fixed by Rpc::discover. Only this
    /// internally encoded wire may skip the raw request routing decoder.
    pub fn discover(
        &self,
        rpc: &mut Rpc,
        catalog: &mut Catalog,
        namespace: &str,
    ) -> io::Result<usize> {
        rpc.discover_pages(catalog, namespace, |id, request, response, page| {
            self.exchange_routed(request, response, Routing::list(), |frame, sse| {
                if sse {
                    decode_discovery_frame(page, id, frame)
                } else {
                    page.decode_json(id, frame).map(Some)
                }
            })
        })
    }

    /// Raw-byte callers still require independent routing validation.
    pub fn exchange(&self, request: &[u8], response: &mut Vec<u8>) -> io::Result<()> {
        let route = decode_routing(request).inspect_err(|_| response.clear())?;
        self.exchange_routed(request, response, route, |frame, sse| {
            if sse {
                raw_sse_frame(frame)
            } else {
                Ok(Some(()))
            }
        })
    }

    fn exchange_routed<T>(
        &self,
        request: &[u8],
        response: &mut Vec<u8>,
        route: Routing<'_>,
        classify: impl FnMut(&[u8], bool) -> io::Result<Option<T>>,
    ) -> io::Result<T> {
        response.clear();
        let result = self.exchange_inner(request, response, route, classify);
        if result.is_err() {
            response.clear();
        }
        result
    }

    fn exchange_inner<T>(
        &self,
        request: &[u8],
        response: &mut Vec<u8>,
        route: Routing<'_>,
        mut classify: impl FnMut(&[u8], bool) -> io::Result<Option<T>>,
    ) -> io::Result<T> {
        if request.len() > MAX_MESSAGE {
            return Err(invalid("oversized request"));
        }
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
            classify(response, false)?.ok_or_else(|| invalid("missing JSON response"))
        } else {
            read_sse_frames(BufReader::new(reader), response, |frame| {
                classify(frame, true)
            })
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

fn raw_sse_frame(frame: &[u8]) -> io::Result<Option<()>> {
    let m: Message<'_> =
        serde_json::from_slice(frame).map_err(|_| invalid("invalid SSE JSON-RPC message"))?;
    if m.jsonrpc != "2.0" {
        return Err(invalid("invalid SSE protocol"));
    }
    match (m.method, m.id) {
        (None, Some(_)) => Ok(Some(())),
        (Some(method), None) if method.starts_with("notifications/") => Ok(None),
        _ => Err(invalid("unsupported SSE message direction")),
    }
}

#[cfg(test)]
fn decoded_sse_frame(id: u64, frame: &[u8]) -> io::Result<Option<ResultSpan>> {
    // Common object frames (including notifications) are classified and
    // validated once. Preserve the raw boundary's legacy rejection and
    // sequence/ignored-value behavior on the exceptional path.
    if let Ok(decoded) = sse_response_span(id, frame) {
        return Ok(decoded);
    }
    match raw_sse_frame(frame)? {
        None => Ok(None),
        Some(()) => response_span(id, frame).map(Some),
    }
}

fn decode_discovery_frame(
    page: &mut DiscoveryPage<'_>,
    id: u64,
    frame: &[u8],
) -> io::Result<Option<bool>> {
    match page.try_direct(id, frame, true)? {
        Some(PageProgress::Notification) => Ok(None),
        Some(PageProgress::Complete) => Ok(Some(false)),
        Some(PageProgress::More) => Ok(Some(true)),
        None => match raw_sse_frame(frame)? {
            None => Ok(None),
            Some(()) => page.decode_span(frame, response_span(id, frame)?).map(Some),
        },
    }
}

// One framing implementation for both raw and internally decoded responses.
fn read_sse_line(
    reader: &mut impl BufRead,
    output: &mut Vec<u8>,
    total: &mut usize,
) -> io::Result<bool> {
    let mut prefix = [0u8; 8];
    let mut len = 0;
    while len < prefix.len() {
        let buf = match reader.fill_buf() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if buf.is_empty() {
            return Err(invalid(if len == 0 {
                "SSE ended without final response"
            } else {
                "unterminated SSE line"
            }));
        }
        let buf = &buf[..buf
            .len()
            .min(prefix.len() - len)
            .min(MAX_MESSAGE - *total + 1)];
        let n = buf
            .iter()
            .position(|&b| b == b'\n')
            .map_or(buf.len(), |i| i + 1);
        prefix[len..len + n].copy_from_slice(&buf[..n]);
        reader.consume(n);
        len += n;
        *total += n;
        if *total > MAX_MESSAGE {
            return Err(invalid("SSE exceeds wire budget"));
        }
        if prefix[len - 1] == b'\n' {
            let line = &prefix[..len - 1];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if let Some(data) = line.strip_prefix(b"data:") {
                output.extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                output.push(b'\n');
            } else if line == b"data" {
                output.push(b'\n');
            }
            return Ok(line.is_empty());
        }
    }

    if prefix.starts_with(b"data:") {
        let start = output.len();
        let data = &prefix[5..];
        output.extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
        let n = reader
            .take((MAX_MESSAGE - *total + 1) as u64)
            .read_until(b'\n', output)?;
        *total += n;
        if *total > MAX_MESSAGE {
            return Err(invalid("SSE exceeds wire budget"));
        }
        if n == 0 || output.last() != Some(&b'\n') {
            return Err(invalid("unterminated SSE line"));
        }
        let end = output.len();
        if end - start >= 2 && output[end - 2] == b'\r' {
            output[end - 2] = b'\n';
            output.pop();
        }
    } else {
        loop {
            let buf = match reader.fill_buf() {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            if buf.is_empty() {
                return Err(invalid("unterminated SSE line"));
            }
            let buf = &buf[..buf.len().min(MAX_MESSAGE - *total + 1)];
            let end = buf.chunks(256).position(|s| s.contains(&b'\n')).map(|i| {
                let at = i * 256;
                at + buf[at..(at + 256).min(buf.len())]
                    .iter()
                    .position(|&b| b == b'\n')
                    .expect("matching chunk")
                    + 1
            });
            let n = end.unwrap_or(buf.len());
            reader.consume(n);
            *total += n;
            if *total > MAX_MESSAGE {
                return Err(invalid("SSE exceeds wire budget"));
            }
            if end.is_some() {
                break;
            }
        }
    }
    Ok(false)
}

fn read_sse_frames<T>(
    mut reader: impl BufRead,
    output: &mut Vec<u8>,
    mut classify: impl FnMut(&[u8]) -> io::Result<Option<T>>,
) -> io::Result<T> {
    let mut total = 0;
    loop {
        let start = output.len();
        if read_sse_line(&mut reader, output, &mut total).inspect_err(|_| output.truncate(start))?
            && !output.is_empty()
        {
            output.pop();
            if let Some(result) = classify(output)? {
                return Ok(result);
            }
            output.clear();
        }
    }
}

#[cfg(test)]
fn read_sse(reader: impl BufRead, output: &mut Vec<u8>) -> io::Result<()> {
    read_sse_frames(reader, output, raw_sse_frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, io::Write, net::TcpListener, thread};

    // Independent old direction decoder + strict response decoder remain
    // the oracle. Compare accepted direction, exact raw result span and
    // rejection diagnostics for reordered/duplicate/invalid fields.
    #[test]
    fn decoded_sse_object_matches_raw_boundary() {
        fn compare(frame: &[u8]) {
            let expected = raw_sse_frame(frame).and_then(|kind| match kind {
                Some(()) => response_span(1, frame).map(Some),
                None => Ok(None),
            });
            let actual = decoded_sse_frame(1, frame);
            let normalize =
                |r: io::Result<Option<ResultSpan>>| r.map_err(|e| (e.kind(), e.to_string()));
            assert_eq!(
                normalize(actual),
                normalize(expected),
                "{:?}",
                String::from_utf8_lossy(frame)
            );
        }

        fn permute(fields: &mut [&str], i: usize, n: &mut usize) {
            if i == fields.len() {
                let frame = format!("{{{}}}", fields.join(","));
                compare(frame.as_bytes());
                *n += 1;
            } else {
                for j in i..fields.len() {
                    fields.swap(i, j);
                    permute(fields, i + 1, n);
                    fields.swap(i, j);
                }
            }
        }

        let mut n = 0;
        for mut fields in [
            vec![
                r#""jsonrpc":"2.0""#,
                r#""id":1"#,
                r#""result":{"tools":[]}"#,
            ],
            vec![r#""jsonrpc":"2.0""#, r#""id":1"#, r#""result":null"#],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""id":1"#,
                r#""error":{"code":-1,"message":"remote"}"#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""id":1"#,
                r#""result":null"#,
                r#""error":{"code":1,"message":"remote"}"#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""id":1"#,
                r#""result":{}"#,
                r#""other":null"#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""id":1"#,
                r#""result":{}"#,
                r#""method":null"#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""id":1"#,
                r#""result":{}"#,
                r#""result":null"#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""id":1"#,
                r#""result":{}"#,
                r#""id":2"#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""id":1"#,
                r#""result":{}"#,
                r#""jsonrpc":"1.0""#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""method":"notifications/progress""#,
                r#""params":{"progress":1}"#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""method":"notifications/progress""#,
                r#""id":null"#,
                r#""params":{"progress":1}"#,
                r#""result":null"#,
                r#""result":{}"#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""method":"notifications/progress""#,
                r#""id":1"#,
                r#""params":{}"#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""method":"notifications/progress""#,
                r#""id":null"#,
                r#""method":"notifications/other""#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""method":"notifications/progress""#,
                r#""id":null"#,
                r#""id":1"#,
            ],
            vec![
                r#""jsonrpc":"2.0""#,
                r#""method":"sampling/createMessage""#,
                r#""id":null"#,
            ],
            vec![
                r#""\u006asonrpc":"2.0""#,
                r#""\u0069d":1"#,
                r#""\u0072esult": {"tools":[]}"#,
            ],
        ] {
            permute(&mut fields, 0, &mut n);
        }
        assert!(n > 900);

        for frame in [
            br#"{"jsonrpc":"2.0","id":null,"result":{}}"#.as_slice(),
            br#"{"jsonrpc":"2.0","id":"1","result":{}}"#,
            br#"{"jsonrpc":"2.0","id":1.0,"result":{}}"#,
            br#"{"jsonrpc":"2.0","id":-1,"result":{}}"#,
            br#"{"jsonrpc":"2.0","id":18446744073709551616,"result":{}}"#,
            br#"{"jsonrpc":"2.0","id":true,"result":{}}"#,
            br#"{"jsonrpc":"2.0","id":2,"result":{}}"#,
            br#"{"jsonrpc":"2.0","id":1,"error":null}"#,
            br#"{"jsonrpc":"2.0","id":1,"error":{"code":"1","message":"x"}}"#,
            br#"{"jsonrpc":"2\u002e0","id":1,"result":{}}"#,
            br#"{"jsonrpc":"2.0","method":"notifications\u002fprogress"}"#,
            br#"{"jsonrpc":"2.0","id":1}"#,
            br#"{"id":1,"result":{}}"#,
            br#"{"jsonrpc":"2.0","result":{}}"#,
            br#"{"jsonrpc":"2.0","id":1,"result":{}} trailing"#,
            br#"{"jsonrpc":"2.0","id":1,"result":{]"#,
            br#"["2.0","notifications/progress",null]"#,
            br#"["2.0",null,1,{}]"#,
            br#"["2.0",1,{},null]"#,
            br#"null"#,
            br#"{}"#,
            b" \t\r\n{\"id\":1,\"result\": {\"tools\":[]},\"jsonrpc\":\"2.0\"}\n",
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":\"\xff\"}",
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"result\":\"\xff\"}",
        ] {
            compare(frame);
        }
    }

    #[test]
    fn decoded_sse_discovery_preserves_late_page_rollback() {
        use crate::catalog::EntryKind;
        for last in [
            r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"new2","inputSchema":{}}]}}"#,
            r#"{"jsonrpc":"2.0","id":3,"result":{"tools":[]}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"new2","inputSchema":{}},{"name":"bad","inputSchema":[]}]}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]},"method":null}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]},"result":null}"#,
        ] {
            for mode in 0..3 {
                let mut rpc = Rpc::default();
                let mut catalog = Catalog::default();
                catalog
                    .add(EntryKind::Tool, "local.keep", "", "{}")
                    .unwrap();
                let mut page = 0;
                let mut body = || {
                    page += 1;
                    if page == 1 {
                        b"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"id\":null}\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\":1,\"result\":{\"tools\":[{\"name\":\"new1\",\"inputSchema\":{}}],\"nextCursor\":\"next\"}}\r\n\r\n".to_vec()
                    } else {
                        format!("data: {last}\n\n").into_bytes()
                    }
                };
                let result = match mode {
                    0 => rpc.discover_decoded(&mut catalog, "local", |id, _, response| {
                        read_sse(Cursor::new(body()), response)?;
                        response_span(id, response)
                    }),
                    1 => rpc.discover_decoded(&mut catalog, "local", |id, _, response| {
                        read_sse_frames(Cursor::new(body()), response, |frame| {
                            decoded_sse_frame(id, frame)
                        })
                    }),
                    _ => rpc.discover_pages(&mut catalog, "local", |id, _, response, page| {
                        read_sse_frames(Cursor::new(body()), response, |frame| {
                            decode_discovery_frame(page, id, frame)
                        })
                    }),
                };
                assert_eq!(page, 2);
                if last.contains(r#""name":"new2","inputSchema":{}}]}}"#) {
                    assert_eq!(result.unwrap(), 2);
                    assert_eq!(catalog.name(2), Some("local.new2"));
                } else {
                    assert!(result.is_err(), "{last}");
                    assert_eq!(catalog.len(), 1);
                }
                assert_eq!(catalog.name(0), Some("local.keep"));
            }
        }
    }

    #[test]
    fn direct_sse_discovery_matches_span_oracle() {
        for prefix in [
            br#"{"jsonrpc":"2.0","method":"notifications/progress","params":{}}"#.as_slice(),
            br#"{"method":"notifications/progress","id":null,"jsonrpc":"2.0","result":{"tools":[{"name":"never","inputSchema":{}}]}}"#,
            br#"{"jsonrpc":"2.0","method":"notifications/progress","result":null,"result":{}}"#,
            br#"{"jsonrpc":"2.0","method":"notifications/progress","id":1}"#,
            br#"{"jsonrpc":"1.0","method":"notifications/progress"}"#,
            br#"{"jsonrpc":"2.0","method":"sampling/createMessage"}"#,
            br#"["2.0","notifications/progress",null]"#,
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":\"\xff\"}",
        ] {
            for terminal in [
                br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"new","inputSchema":{ "x": 1 }}]}}"#.as_slice(),
                br#"{"result":{"tools":[{"name":"new","inputSchema":{ "x": 1 }}]},"id":1,"jsonrpc":"2.0"}"#,
                br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#,
                br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]},"method":null}"#,
                br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]},"error":null}"#,
                br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"new","inputSchema":[]}]}}"#,
                br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}} trailing"#,
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[],\"ignored\":\"\xff\"}}",
            ] {
                let mut wire = b"data: ".to_vec();
                wire.extend_from_slice(prefix);
                wire.extend_from_slice(b"\r\n\r\ndata: ");
                wire.extend_from_slice(terminal);
                wire.extend_from_slice(b"\r\n\r\n");
                let run = |direct| {
                    let mut rpc = Rpc::default();
                    let mut c = Catalog::default();
                    c.add(crate::catalog::EntryKind::Tool,"local.keep","","{}").unwrap();
                    let result = if direct {
                        rpc.discover_pages(&mut c,"local",|id,_,response,page| {
                            read_sse_frames(Cursor::new(&wire),response,|frame|decode_discovery_frame(page,id,frame))
                        })
                    } else {
                        rpc.discover_decoded(&mut c,"local",|id,_,response| {
                            read_sse(Cursor::new(&wire),response)?;
                            response_span(id,response)
                        })
                    };
                    (result.map_err(|e|(e.kind(),e.to_string())), (0..c.len()).map(|i|(c.name(i).unwrap().to_owned(),c.detail(i).unwrap().to_owned())).collect::<Vec<_>>())
                };
                assert_eq!(run(true),run(false),"{:?}",String::from_utf8_lossy(&wire));
            }
        }
    }

    #[test]
    fn generated_discovery_route_matches_wire_for_every_page() {
        let mut rpc = Rpc::default();
        let mut catalog = Catalog::default();
        let mut page = 0;
        rpc.discover(&mut catalog, "local", |wire, response| {
            let from_wire = decode_routing(wire)?;
            let known = Routing::list();
            assert_eq!(from_wire.method, known.method);
            assert_eq!(from_wire.params.name, known.params.name);
            let request: serde_json::Value = serde_json::from_slice(wire).unwrap();
            page += 1;
            assert_eq!(request["id"], page);
            let result = if page == 1 {
                r#"{"tools":[],"nextCursor":"escaped\u0020cursor"}"#
            } else {
                assert_eq!(request["params"]["cursor"], "escaped cursor");
                r#"{"tools":[]}"#
            };
            write!(
                response,
                r#"{{"jsonrpc":"2.0","id":{page},"result":{result}}}"#
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(page, 2);
    }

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
            for i in 1..=3 {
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
                    (
                        "application/json",
                        r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[],"nextCursor":"next"}}"#
                            .to_owned(),
                    )
                } else if i == 2 {
                    assert!(lower.contains("mcp-method: tools/list\r\n"));
                    assert_eq!(req["params"]["cursor"], "next");
                    ("text/event-stream", "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}\r\n\r\ndata: {\"result\":{\"tools\":[{\"name\":\"echo\",\"inputSchema\":{\"type\":\"object\"}}]},\r\ndata: \"id\":2,\"jsonrpc\":\"2.0\"}\r\n\r\n".to_owned())
                } else {
                    assert!(lower.contains("mcp-method: tools/call\r\n"));
                    assert!(lower.contains("mcp-name: echo\r\n"));
                    assert_eq!(req["params"]["arguments"]["text"], "hello");
                    ("text/event-stream", "data: {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n\n".to_owned())
                };
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let http = LoopbackHttp::new(port, Duration::from_secs(3)).unwrap();
        let mut rpc = Rpc::default();
        let mut catalog = Catalog::default();
        assert_eq!(http.discover(&mut rpc, &mut catalog, "local").unwrap(), 1);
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

#[cfg(all(test, unix))]
mod routing_probe {
    use super::*;
    use crate::{
        catalog::{Catalog, EntryKind},
        mcp::Rpc,
        process::probe::snapshot,
    };
    use std::{hint::black_box, io::Write as _, time::Instant};

    // The adapter is the only A/B switch; same Rpc, payloads, response,
    // validation, timing and allocation oracle in both builds.
    fn list_route(_request: &[u8]) -> io::Result<Routing<'_>> {
        Ok(Routing::list())
    }

    fn digest(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf29ce484222325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
    }

    #[test]
    #[ignore = "isolated release routing A/B; no network"]
    fn routing_ab() {
        for cursor_len in [0, 64, 4096] {
            let cursor = "x".repeat(cursor_len);
            let mut rpc = Rpc::default();
            let mut catalog = Catalog::default();
            let mut id = 0u64;
            let probe = std::cell::Cell::new(true);
            let oracle = std::cell::Cell::new(0u64);
            let mut op = || {
                let mut page = 0;
                let rows = rpc.discover(&mut catalog, "local", |q, r| {
                    let route = list_route(black_box(q))?;
                    assert_eq!(route.method, "tools/list");
                    assert!(route.params.name.is_none());
                    black_box(route);
                    if probe.get() {
                        let decoded: serde_json::Value = serde_json::from_slice(q).unwrap();
                        assert_eq!(decoded["method"], "tools/list");
                        assert_eq!(decoded["params"]["cursor"].as_str(), (page == 1).then_some(cursor.as_str()));
                        oracle.set(oracle.get() ^ digest(q));
                    }
                    id += 1;
                    page += 1;
                    if cursor_len != 0 && page == 1 {
                        write!(r, r#"{{"jsonrpc":"2.0","id":{id},"result":{{"tools":[],"nextCursor":"{cursor}"}}}}"#)?;
                    } else {
                        write!(r, r#"{{"jsonrpc":"2.0","id":{id},"result":{{"tools":[]}}}}"#)?;
                    }
                    Ok(())
                }).unwrap();
                assert_eq!(rows, 0);
                assert_eq!(page, if cursor_len == 0 { 1 } else { 2 });
            };
            op();
            probe.set(false);
            let oracle = oracle.get();
            let mut samples = [0u128; 101];
            let before = snapshot();
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..128 {
                    op();
                }
                *sample = start.elapsed().as_nanos() / 128;
            }
            let after = snapshot();
            samples.sort_unstable();
            println!(
                "case=list-{cursor_len} p50={} p95={} p99={} alloc={} bytes={} wire={oracle:016x}",
                samples[50],
                samples[95],
                samples[99],
                after.0 - before.0,
                after.1 - before.1
            );
        }

        // Calls use the same public raw routing boundary. This diagnostic
        // isolates the cost of the skipped argument payload. No effect.
        let mut catalog = Catalog::default();
        catalog
            .add(EntryKind::Tool, "local.echo", "", "{}")
            .unwrap();
        for n in [0, 4096, 65536, 524288] {
            let action = format!("local.echo: {{\"text\":\"{}\"}}", "x".repeat(n));
            let mut rpc = Rpc::default();
            let prepared = rpc.prepare_call(&catalog, "local", &action).unwrap();
            let wire = prepared.wire();
            let mut samples = [0u128; 101];
            let batch = if n > 65536 { 8 } else { 128 };
            let before = snapshot();
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..batch {
                    let route = decode_routing(black_box(wire)).unwrap();
                    assert_eq!(route.method, "tools/call");
                    assert_eq!(route.params.name, Some("echo"));
                    black_box(route);
                }
                *sample = start.elapsed().as_nanos() / batch;
            }
            let after = snapshot();
            samples.sort_unstable();
            println!(
                "case=raw-call-{n} p50={} p95={} p99={} alloc={} bytes={} wire={:016x}",
                samples[50],
                samples[95],
                samples[99],
                after.0 - before.0,
                after.1 - before.1,
                digest(wire)
            );
        }
    }
}

#[cfg(all(test, unix))]
mod sse_probe {
    use super::*;
    use crate::process::probe::snapshot;
    use std::{
        hint::black_box,
        io::{Cursor, Write as _},
        time::Instant,
    };

    fn discover_frame(rpc: &mut Rpc, catalog: &mut Catalog, wire: &[u8]) -> io::Result<usize> {
        rpc.discover_pages(catalog, "local", |id, _, response, page| {
            read_sse_frames(Cursor::new(wire), response, |frame| {
                decode_discovery_frame(page, id, frame)
            })
        })
    }

    fn digest(catalog: &Catalog) -> u64 {
        let mut h = 0xcbf29ce484222325u64;
        for i in 0..catalog.len() {
            for s in [catalog.name(i), catalog.description(i), catalog.detail(i)] {
                for b in s.unwrap().bytes().chain([0xff]) {
                    h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
                }
            }
        }
        h
    }

    #[test]
    #[ignore = "isolated release SSE discovery A/B; no network"]
    fn sse_ab() {
        for (rows, schema, notifications) in [
            (0, 0, 0),
            (1, 16, 0),
            (16, 64, 0),
            (64, 4096, 0),
            (16, 64, 1),
            (16, 64, 16),
            (16, 64, 128),
        ] {
            let mut wire = Vec::new();
            for _ in 0..notifications {
                wire.extend_from_slice(b"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progress\":1}}\n\n");
            }
            wire.extend_from_slice(b"data: {\"jsonrpc\":\"2.0\",\"id\":");
            let id_at = wire.len();
            wire.extend_from_slice(b"1000000001");
            wire.extend_from_slice(b",\"result\":{\"tools\":[");
            for i in 0..rows {
                if i != 0 {
                    wire.push(b',');
                }
                write!(wire, r#"{{"name":"tool{i:04}","description":"Example","inputSchema":{{"description":"{}"}}}}"#, "x".repeat(schema)).unwrap();
            }
            wire.extend_from_slice(b"]}}\n\n");
            let mut rpc = Rpc::default();
            rpc.advance_floor(1_000_000_000);
            let mut catalog = Catalog::default();
            let mut id = 1_000_000_001u64;
            let mut op = |verify| {
                write!(&mut wire[id_at..id_at + 10], "{id}").unwrap();
                id += 1;
                let n = discover_frame(&mut rpc, &mut catalog, black_box(&wire)).unwrap();
                assert_eq!(n, rows);
                let hash = if verify { digest(&catalog) } else { 0 };
                black_box(&catalog);
                catalog.truncate(0);
                hash
            };
            let oracle = op(true);
            let batch = if rows * schema > 65536 {
                4
            } else if notifications >= 16 {
                16
            } else {
                64
            };
            let mut samples = [0u128; 101];
            let before = snapshot();
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..batch {
                    op(false);
                }
                *sample = start.elapsed().as_nanos() / batch;
            }
            let after = snapshot();
            samples.sort_unstable();
            println!(
                "case={rows}-{schema}-{notifications} p50={} p95={} p99={} alloc={} bytes={} wire={oracle:016x} ops={}",
                samples[50],
                samples[95],
                samples[99],
                after.0 - before.0,
                after.1 - before.1,
                101 * batch
            );
        }
    }
}

#[cfg(all(test, unix))]
mod sse_buffer_probe {
    use super::*;
    use crate::process::probe::snapshot;
    use std::{
        hint::black_box,
        io::{Cursor, Seek},
        time::Instant,
    };

    #[test]
    #[ignore = "isolated release SSE line-buffer A/B"]
    fn buffers_ab() {
        for (size, capacity, lines, ignored) in [
            (32, 8192, 1, 0),
            (4096, 8192, 1, 0),
            (65536, 8192, 1, 0),
            (524288, 8192, 1, 0),
            (65536, 8192, 128, 0),
            (128, 3, 4, 0),
            (32, 8192, 1, 524288),
            (32, 8192, 128, 0),
        ] {
            let mut wire = Vec::new();
            if ignored > 0 {
                wire.push(b':');
                wire.resize(ignored, b'x');
                wire.extend_from_slice(b"\r\n");
            }
            for _ in 0..lines {
                wire.extend_from_slice(b"data: ");
                wire.resize(wire.len() + size / lines, b'x');
                wire.extend_from_slice(b"\r\n");
            }
            wire.extend_from_slice(b"\r\ntrailing");
            let mut reader = BufReader::with_capacity(capacity, Cursor::new(wire.as_slice()));
            let mut output = Vec::new();
            let mut op = |verify: bool| {
                let position = reader.stream_position().unwrap();
                reader.seek_relative(-(position as i64)).unwrap();
                output.clear();
                let result = read_sse_frames(&mut reader, &mut output, |frame| {
                    black_box(frame);
                    Ok(Some(if verify {
                        frame.iter().fold(0xcbf29ce484222325u64, |h, &b| {
                            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
                        })
                    } else {
                        0
                    }))
                })
                .unwrap();
                assert_eq!(output.len(), size / lines * lines + lines - 1);
                result
            };
            let oracle = op(true);
            let batch = if size.max(ignored) >= 524288 {
                4
            } else if size >= 65536 {
                16
            } else {
                128
            };
            let mut samples = [0u128; 101];
            let before = snapshot();
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..batch {
                    black_box(op(false));
                }
                *sample = start.elapsed().as_nanos() / batch;
            }
            let after = snapshot();
            samples.sort_unstable();
            println!(
                "case={size}-{capacity}-{lines}-{ignored} p50={} p95={} p99={} alloc={} bytes={} wire={oracle:016x} ops={}",
                samples[50],
                samples[95],
                samples[99],
                after.0 - before.0,
                after.1 - before.1,
                101 * batch
            );
        }
    }
}

#[cfg(test)]
mod sse_line_equivalence {
    use super::*;
    use std::io::{self, Read};

    struct Chunks<'a> {
        bytes: &'a [u8],
        pos: usize,
        chunk: usize,
        fault: Option<usize>,
        interrupt: bool,
    }

    impl Read for Chunks<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let buf = self.fill_buf()?;
            let n = out.len().min(buf.len());
            out[..n].copy_from_slice(&buf[..n]);
            self.consume(n);
            Ok(n)
        }
    }

    impl BufRead for Chunks<'_> {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            if let Some(at) = self.fault
                && self.pos >= at
            {
                if self.interrupt {
                    self.interrupt = false;
                    self.fault = None;
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                return Err(io::Error::other("injected read fault"));
            }
            let end = (self.pos + self.chunk)
                .min(self.bytes.len())
                .min(self.fault.unwrap_or(usize::MAX));
            Ok(&self.bytes[self.pos..end])
        }

        fn consume(&mut self, n: usize) {
            self.pos += n;
        }
    }

    #[test]
    fn exact_sse_line_equivalence() {
        fn check(bytes: &[u8], chunk: usize, fault: Option<usize>, interrupt: bool) {
            let run = |candidate: bool| {
                let mut reader = Chunks {
                    bytes,
                    pos: 0,
                    chunk,
                    fault,
                    interrupt,
                };
                let mut output = Vec::new();
                let mut frames = Vec::new();
                let classify = |data: &[u8]| {
                    frames.push(data.to_vec());
                    match data {
                        b"done" => Ok(Some(7)),
                        b"bad" => Err(invalid("classifier rejected")),
                        _ => Ok(None),
                    }
                };
                let result = if candidate {
                    read_sse_frames(&mut reader, &mut output, classify)
                } else {
                    reference(&mut reader, &mut output, classify)
                }
                .map_err(|e| (e.kind(), e.to_string()));
                (result, output, frames, reader.pos)
            };
            assert_eq!(
                run(false),
                run(true),
                "len={} chunk={chunk} fault={fault:?} interrupt={interrupt}",
                bytes.len()
            );
        }
        let lines: &[&[u8]] = &[
            b"",
            b"\n",
            b"\r\n",
            b"data\n",
            b"data\r\n",
            b"data:\n",
            b"data:\r\n",
            b"data: \r\n",
            b"data: x\n",
            b"data:\r\r\n",
            b"data:  x\r\n",
            b"data:\xff\n",
            b"data: a:b\n",
            b"data : x\n",
            b"datax\n",
            b":ignored\n",
            b"event: msg\n",
            b"unknown\r\n",
            b"data: bad\n\n",
        ];
        for a in lines {
            for b in lines {
                let mut wire = [*a, *b, b"\r\ndata: done\r\n\r\ntrailing"].concat();
                for chunk in [1, 2, 3, 6, 7, 16, 8192] {
                    check(&wire, chunk, None, false);
                }
                wire.truncate(wire.len() / 2);
                check(&wire, 3, None, false);
            }
        }
        let wire = b"data: first\r\n:ignored\r\ndata: second\n\n data: x\ndata: done\n\ntrailing";
        for pos in 0..wire.len() {
            for interrupt in [false, true] {
                check(wire, 7, Some(pos), interrupt);
            }
            check(&wire[..pos], 3, None, false);
        }
        for size in [
            MAX_MESSAGE - 1,
            MAX_MESSAGE,
            MAX_MESSAGE + 1,
            MAX_MESSAGE + 2,
        ] {
            for prefix in [b"data: ".as_slice(), b":".as_slice()] {
                let mut wire = prefix.to_vec();
                wire.resize(size - 2, b'x');
                wire.extend_from_slice(b"\n\n");
                for chunk in [7, 8192] {
                    check(&wire, chunk, None, false);
                }
            }
        }
    }

    fn reference<T>(
        mut reader: impl BufRead,
        output: &mut Vec<u8>,
        mut classify: impl FnMut(&[u8]) -> io::Result<Option<T>>,
    ) -> io::Result<T> {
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
                if let Some(result) = classify(output)? {
                    return Ok(result);
                }
                output.clear();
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
}
