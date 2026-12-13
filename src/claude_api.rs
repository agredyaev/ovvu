//! Explicit metered Claude Messages API. No Claude subscription OAuth,
//! automatic credential import, fallback, tools, or history upload.
use crate::provider_support::{Local, agent, body};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    io::{self, BufRead, BufReader, Write},
    ops::ControlFlow,
    path::Path,
};

const MODELS: &str = "https://api.anthropic.com/v1/models?limit=1000";
const MESSAGES: &str = "https://api.anthropic.com/v1/messages";
const VERSION: &str = "2023-06-01";
const MAX: usize = crate::journal::MAX_PAYLOAD;
const OUTPUT_TOKENS: u32 = 128;

fn invalid(s: &'static str) -> io::Error {
    io::Error::other(s)
}

fn valid_key(key: &str) -> bool {
    key.starts_with("sk-ant-api")
        && (16..=8192).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
fn key(bytes: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(bytes)
        .ok()
        .filter(|s| valid_key(s))
        .ok_or_else(|| invalid("Claude workspace API key required"))
}

#[derive(Deserialize)]
struct Model<'a> {
    id: &'a str,
    #[serde(borrow)]
    display_name: Cow<'a, str>,
}
#[derive(Deserialize)]
struct Models<'a> {
    #[serde(borrow)]
    data: Vec<Model<'a>>,
    has_more: bool,
}
fn catalog(bytes: &[u8]) -> io::Result<Models<'_>> {
    if bytes.len() > MAX {
        return Err(invalid("Claude model catalog exceeds budget"));
    }
    let models: Models<'_> =
        serde_json::from_slice(bytes).map_err(|_| invalid("invalid Claude model catalog"))?;
    if models.has_more || models.data.len() > 1000 || models.data.iter().any(|m| !valid_model(m.id))
    {
        return Err(invalid("unsupported Claude model catalog"));
    }
    Ok(models)
}
fn fetch_models(a: &ureq::Agent, key: &str) -> io::Result<Vec<u8>> {
    body(
        a.get(MODELS)
            .header("x-api-key", key)
            .header("anthropic-version", VERSION)
            .header("Accept", "application/json")
            .call()
            .map_err(|_| invalid("Claude model catalog request failed"))?,
    )
}
fn open(dir: &Path) -> io::Result<(Local, Vec<u8>)> {
    let local = Local::open(dir, false)?;
    let bytes = local
        .read(c"claude.key")?
        .ok_or_else(|| invalid("run claude-login with an authorized workspace API key"))?;
    key(&bytes)?;
    Ok((local, bytes))
}

/// Explicit import of an authorized, workspace-scoped API key. The
/// environment is consulted only for this command, never as a fallback.
pub fn login(dir: &Path) -> io::Result<()> {
    let value = std::env::var("ANTHROPIC_API_KEY")
        .map_err(|_| invalid("set ANTHROPIC_API_KEY explicitly before claude-login"))?;
    let token = key(value.as_bytes())?;
    let local = Local::open(dir, true)?;
    if local.read(c"claude.key")?.is_some() {
        return Err(invalid(
            "Claude profile already exists; choose a new directory",
        ));
    }
    let bytes = fetch_models(&agent(), token)?;
    if catalog(&bytes)?.data.is_empty() {
        return Err(invalid("no Claude models available"));
    }
    local.write(c"claude.key", token.as_bytes())?;
    println!("Claude workspace API key verified and stored. Inference uses metered API billing.");
    Ok(())
}
pub fn models(dir: &Path) -> io::Result<()> {
    let (_local, bytes) = open(dir)?;
    let wire = fetch_models(&agent(), key(&bytes)?)?;
    let mut out = io::stdout().lock();
    for m in catalog(&wire)?.data {
        writeln!(out, "{}\t{}", m.id, m.display_name.escape_debug())?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    max_tokens: u32,
    messages: [crate::provider_wire::Message<'a>; 1],
    stream: bool,
}
fn encode(model: &str, prompt: &str, out: &mut Vec<u8>) -> io::Result<()> {
    out.clear();
    if !valid_model(model) || prompt.is_empty() || prompt.len() > MAX {
        return Err(invalid("invalid Claude input"));
    }
    if serde_json::to_writer(
        crate::provider_wire::Writer(out, MAX),
        &Request {
            model,
            max_tokens: OUTPUT_TOKENS,
            messages: [crate::provider_wire::Message {
                role: crate::provider_wire::Role::User,
                content: prompt,
            }],
            stream: true,
        },
    )
    .is_err()
    {
        out.clear();
        return Err(invalid("Claude request exceeds budget or cannot encode"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct Start<'a> {
    role: &'a str,
    content: [serde::de::IgnoredAny; 0],
}
#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    text: Cow<'a, str>,
}
#[derive(Deserialize)]
struct Terminal<'a> {
    stop_reason: &'a str,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event<'a> {
    MessageStart {
        #[serde(borrow)]
        message: Start<'a>,
    },
    ContentBlockStart {
        index: u32,
        #[serde(borrow)]
        content_block: Block<'a>,
    },
    ContentBlockDelta {
        index: u32,
        #[serde(borrow)]
        delta: Block<'a>,
    },
    ContentBlockStop {
        index: u32,
    },
    MessageDelta {
        #[serde(borrow)]
        delta: Terminal<'a>,
    },
    MessageStop,
    Ping,
    Error,
}
#[derive(Clone, Copy)]
enum Phase {
    Start,
    Between(u32),
    Text(u32),
    Terminal,
}

/// Text-only Messages streaming. Reject tools/thinking, unexpected sequence,
/// truncated streams, and non-end_turn termination rather than claim success.
fn stream(reader: impl BufRead, mut emit: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
    let mut phase = Phase::Start;
    let mut text = false;
    crate::sse::read(reader, |frame| {
        let event: Event<'_> =
            serde_json::from_slice(frame).map_err(|_| invalid("invalid Claude stream event"))?;
        match (phase, event) {
            (_, Event::Ping) => {}
            (_, Event::Error) => return Err(invalid("Claude stream reported an error")),
            (Phase::Start, Event::MessageStart { message })
                if message.role == "assistant" && message.content.is_empty() =>
            {
                phase = Phase::Between(0);
            }
            (
                Phase::Between(next),
                Event::ContentBlockStart {
                    index,
                    content_block,
                },
            ) if index == next && content_block.kind == "text" => {
                if !content_block.text.is_empty() {
                    emit(&content_block.text)?;
                    text = true;
                }
                phase = Phase::Text(index);
            }
            (Phase::Text(active), Event::ContentBlockDelta { index, delta })
                if index == active && delta.kind == "text_delta" =>
            {
                if !delta.text.is_empty() {
                    emit(&delta.text)?;
                    text = true;
                }
            }
            (Phase::Text(active), Event::ContentBlockStop { index }) if index == active => {
                phase = Phase::Between(
                    index
                        .checked_add(1)
                        .ok_or_else(|| invalid("invalid Claude content block index"))?,
                );
            }
            (Phase::Between(n), Event::MessageDelta { delta })
                if n != 0 && text && delta.stop_reason == "end_turn" =>
            {
                phase = Phase::Terminal;
            }
            (Phase::Terminal, Event::MessageStop) => return Ok(ControlFlow::Break(())),
            _ => return Err(invalid("unsupported or incomplete Claude text stream")),
        }
        Ok(ControlFlow::Continue(()))
    })
}

/// One explicit bounded smoke request. No API billing until this command.
pub fn test(dir: &Path, model: &str) -> io::Result<()> {
    if !valid_model(model) {
        return Err(invalid("invalid Claude model ID"));
    }
    let (local, bytes) = open(dir)?;
    let token = key(&bytes)?;
    let a = agent();
    let wire = fetch_models(&a, token)?;
    if !catalog(&wire)?.data.iter().any(|m| m.id == model) {
        return Err(invalid("Claude model not in workspace catalog"));
    }
    drop(wire);
    let mut request = Vec::new();
    encode(model, "Say exactly: Hello, world!", &mut request)?;
    local.check()?;
    println!(
        "Using Claude metered API. One explicit request, up to {OUTPUT_TOKENS} output tokens."
    );
    let mut r = a
        .post(MESSAGES)
        .header("x-api-key", token)
        .header("anthropic-version", VERSION)
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream")
        .send(&request)
        .map_err(|_| invalid("Claude request failed; no automatic retry"))?;
    let status = r.status().as_u16();
    if status != 200 {
        return Err(io::Error::other(format!(
            "Claude HTTP {status}; no automatic retry"
        )));
    }
    let media = r
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(str::trim);
    if media != Some("text/event-stream") {
        return Err(invalid("expected Claude SSE content type"));
    }
    let mut out = io::stdout().lock();
    stream(BufReader::new(r.body_mut().as_reader()), |s| {
        write!(out, "{}", s.escape_debug())?;
        out.flush()
    })?;
    writeln!(out, "\nCompleted")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    const START: &str = r#"data: {"type":"message_start","message":{"role":"assistant","content":[]}}

"#;
    const BLOCK: &str = r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

"#;
    const DELTA: &str = r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello, \u4e16\u754c"}}

"#;
    const STOP: &str = r#"data: {"type":"content_block_stop","index":0}

"#;
    const END: &str = r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"}}

"#;
    const DONE: &str = r#"data: {"type":"message_stop"}

"#;
    #[test]
    fn exact_request_and_budget() {
        let mut out = Vec::new();
        encode("claude-test", "Hi\n世界", &mut out).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out).unwrap(),
            serde_json::json!({"model":"claude-test","max_tokens":128,
                "messages":[{"role":"user","content":"Hi\n世界"}],"stream":true})
        );
        assert!(encode("claude-test", &"\0".repeat(MAX / 2), &mut out).is_err());
        assert!(out.is_empty());
        assert!(encode("bad\nmodel", "hello", &mut out).is_err());
    }
    #[test]
    fn exact_stream_and_negative_terminal_cases() {
        let wire = [START, BLOCK, DELTA, STOP, END, DONE].concat();
        for cap in [1, 7, 8192] {
            let mut out = String::new();
            stream(BufReader::with_capacity(cap, Cursor::new(&wire)), |s| {
                out.push_str(s);
                Ok(())
            })
            .unwrap();
            assert_eq!(out, "Hello, 世界");
        }
        for bad in [
            [START, BLOCK, DELTA, STOP, END].concat(),
            [START, BLOCK, STOP, END, DONE].concat(),
            [START, BLOCK, DELTA, END, DONE].concat(),
            [START, DELTA, STOP, END, DONE].concat(),
            wire.replace("end_turn", "max_tokens"),
            wire.replace("text_delta", "input_json_delta"),
            wire.replace("\"index\":0,\"delta\"", "\"index\":1,\"delta\""),
            wire.replace(DONE, "data: {\"type\":\"error\"}\n\n"),
            DONE.into(),
        ] {
            assert!(stream(Cursor::new(bad), |_| Ok(())).is_err());
        }
    }
    #[test]
    fn credential_and_catalog_boundaries() {
        assert!(valid_key("sk-ant-api03-SYNTHETIC"));
        for bad in [
            "sk-ant-oat01-synthetic",
            "sk-ant-admin01-synthetic",
            "sk-ant-api03-invalid\nkey",
            "",
        ] {
            assert!(!valid_key(bad));
        }
        let wire = br#"{"data":[{"id":"claude-test","display_name":"Test"}],"has_more":false}"#;
        assert_eq!(catalog(wire).unwrap().data[0].id, "claude-test");
        for bad in [
            br#"{"data":[],"has_more":true}"#.as_slice(),
            br#"{"data":[{"id":"bad\nmodel","display_name":"Test"}],"has_more":false}"#,
            br#"{"data":[{"id":"claude-test"}],"has_more":false}"#,
        ] {
            assert!(catalog(bad).is_err());
        }
    }
}
