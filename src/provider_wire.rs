//! Shared bounded wire primitives and Responses codec. No account, endpoint,
//! entitlement, billing, transport execution or implicit fallback.
use crate::runtime::Usage;
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead};

const MAX_EVENT: usize = crate::journal::MAX_PAYLOAD;
fn invalid(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}

// Only text for the initial experiment. No implicit tool execution or
// historic conversation upload. The caller must explicitly select input.
#[derive(Serialize)]
pub struct Message<'a> {
    pub role: Role,
    pub content: &'a str,
}
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    Developer,
}
#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    input: &'a [Message<'a>],
    store: bool,
    stream: bool,
}
pub fn encode(model: &str, input: &[Message<'_>], out: &mut Vec<u8>) -> io::Result<()> {
    out.clear();
    if model.is_empty() || model.len() > 256 || input.is_empty() {
        return Err(invalid("invalid Responses input"));
    }
    if serde_json::to_writer(
        Writer(out, MAX_EVENT),
        &Request {
            model,
            input,
            store: false,
            stream: true,
        },
    )
    .is_err()
    {
        out.clear();
        return Err(invalid("Responses request exceeds budget or cannot encode"));
    }
    Ok(())
}

// Shared bounded writer for both ordinary and journal-backed requests.
pub(crate) struct Writer<'a>(pub(crate) &'a mut Vec<u8>, pub(crate) usize);
impl io::Write for Writer<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.1 < MAX_EVENT && bytes.len() > self.1.saturating_sub(self.0.len()) {
            return Err(invalid("speculative request budget"));
        }
        crate::mcp::append_wire(self.0, bytes, MAX_EVENT)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Serde's direct Cow borrow support does not apply through Option<Cow>.
// A transparent one-field wrapper borrows plain JSON strings and owns only
// text that requires unescaping. No retained allocation or additional field.
#[derive(Deserialize)]
#[serde(transparent)]
pub(crate) struct Text<'a>(#[serde(borrow)] pub(crate) std::borrow::Cow<'a, str>);

#[derive(Deserialize)]
pub(crate) struct Event<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(default, borrow)]
    pub(crate) delta: Option<Text<'a>>,
}
/// Decode one response stream, delivering text only. No success without
/// the explicit completed event. Unknown nonterminal events are ignored;
/// the text-only adapter refuses tool calls rather than executing them.
pub fn stream(reader: impl BufRead, delta: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
    stream_mode::<false>(reader, delta).map(|_| ())
}

pub fn stream_usage(
    reader: impl BufRead,
    delta: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Option<Usage>> {
    stream_mode::<true>(reader, delta)
}

#[cfg(all(unix, any(feature = "chatgpt-plan", feature = "copilot-direct")))]
pub(crate) fn nonempty<const USAGE: bool>(
    reader: impl BufRead,
    mut delta: impl FnMut(&str) -> io::Result<()>,
    missing: &'static str,
) -> io::Result<Option<Usage>> {
    let mut has_text = false;
    let usage = stream_mode::<USAGE>(reader, |text| {
        has_text |= !text.is_empty();
        delta(text)
    })?;
    if !has_text {
        return Err(io::Error::other(missing));
    }
    Ok(usage)
}

fn stream_mode<const USAGE: bool>(
    reader: impl BufRead,
    mut delta: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Option<Usage>> {
    use std::ops::ControlFlow;
    #[derive(Deserialize)]
    struct Completed {
        response: Option<CompletedResponse>,
    }
    #[derive(Deserialize)]
    struct CompletedResponse {
        usage: Option<Usage>,
    }
    let mut usage = None;
    crate::sse::read(reader, |frame| {
        let e: Event<'_> =
            serde_json::from_slice(frame).map_err(|_| invalid("invalid Responses event"))?;
        match e.kind {
            "response.output_text.delta" => delta(
                e.delta
                    .as_ref()
                    .map(|text| text.0.as_ref())
                    .ok_or_else(|| invalid("missing text delta"))?,
            )?,
            "response.completed" => {
                // Optional metadata cannot fabricate usage or invalidate
                // the existing text completion contract.
                if USAGE {
                    usage = serde_json::from_slice::<Completed>(frame)
                        .ok()
                        .and_then(|e| e.response)
                        .and_then(|r| r.usage);
                }
                return Ok(ControlFlow::Break(()));
            }
            "response.failed" | "response.incomplete" | "error" => {
                return Err(invalid("Responses stream failed"));
            }
            // No tools are included in the initial request; never dispatch.
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                return Err(invalid("tool calls not supported"));
            }
            _ => {}
        }
        Ok(ControlFlow::Continue(()))
    })?;
    Ok(usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn fixture(case: usize, deltas: usize) -> Vec<u8> {
        let mut wire = Vec::new();
        for _ in 0..deltas {
            wire.extend_from_slice(
                b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"word \"}\n\n",
            );
        }
        let terminal = match case {
            0 => r#"{"type":"response.completed"}"#,
            1 => {
                r#"{"type":"response.completed","response":{"usage":{"input_tokens":1234,"output_tokens":567}}}"#
            }
            2 => {
                r#"{"type":"response.completed","response":{"usage":{"input_tokens":"bad","output_tokens":1}}}"#
            }
            _ => unreachable!(),
        };
        wire.extend_from_slice(b"data: ");
        wire.extend_from_slice(terminal.as_bytes());
        wire.extend_from_slice(b"\n\n");
        wire
    }

    #[test]
    fn text_only_and_measured_contracts_agree() {
        for case in 0..3 {
            for n in [0, 1, 16, 128] {
                let wire = fixture(case, n);
                let mut a = String::new();
                let mut b = String::new();
                let usage = stream_usage(Cursor::new(&wire), |text| {
                    a.push_str(text);
                    Ok(())
                })
                .unwrap();
                stream(Cursor::new(&wire), |text| {
                    b.push_str(text);
                    Ok(())
                })
                .unwrap();
                assert_eq!(a, b);
                assert_eq!(a, "word ".repeat(n));
                assert_eq!(
                    usage,
                    if case == 1 {
                        Some(Usage {
                            input_tokens: 1234,
                            output_tokens: 567,
                        })
                    } else {
                        None
                    }
                );
            }
        }
        for wire in [
            b"data: {\"type\":\"response.failed\"}\n\n".as_slice(),
            b"data: {\"type\":\"response.incomplete\"}\n\n",
            b"data: {\"type\":\"response.function_call_arguments.delta\"}\n\n",
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
            b"data: invalid\n\n",
        ] {
            let a = stream_usage(Cursor::new(wire), |_| Ok(())).unwrap_err();
            let b = stream(Cursor::new(wire), |_| Ok(())).unwrap_err();
            assert_eq!(a.kind(), b.kind());
            assert_eq!(a.to_string(), b.to_string());
        }
        assert_eq!(std::mem::size_of::<Usage>(), 16);
        assert_eq!(std::mem::size_of::<crate::runtime::Effort>(), 1);
    }

    #[test]
    #[ignore = "matched text-only stream decoder vs decoding unused usage"]
    fn text_only_usage_ab() {
        use std::{hint::black_box, time::Instant};
        for case in 0..3 {
            for n in [1, 16, 128] {
                let wire = fixture(case, n);
                let iters = if n == 128 { 512 } else { 4096 };
                for round in 0..10 {
                    for arm in [round % 2, 1 - round % 2] {
                        let mut total = 0;
                        let start = Instant::now();
                        for _ in 0..iters {
                            let mut emit = |text: &str| {
                                total += black_box(text.len());
                                Ok(())
                            };
                            if arm == 0 {
                                stream_usage(Cursor::new(black_box(&wire)), &mut emit)
                                    .map(|_| ())
                                    .unwrap();
                            } else {
                                stream(Cursor::new(black_box(&wire)), &mut emit).unwrap();
                            }
                        }
                        assert_eq!(total, n * 5 * iters);
                        println!(
                            "provider-ab case={case} deltas={n} round={round} arm={arm} iters={iters} ns={} text={total}",
                            start.elapsed().as_nanos()
                        );
                    }
                }
            }
        }
    }
}
