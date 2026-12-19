//! Explicit metered Claude Messages API. No Claude subscription OAuth,
//! automatic credential import, fallback or tools. Explicitly selected history only.
use crate::provider_wire::ModelChoices;
use crate::providers::support::{Local, agent, body};
use crate::runtime::{Effort, Usage};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    io::{self, BufRead, BufReader, Write},
    ops::ControlFlow,
    path::Path,
    sync::Arc,
};

const MODELS: &str = "https://api.anthropic.com/v1/models?limit=1000";
const MESSAGES: &str = "https://api.anthropic.com/v1/messages";
const VERSION: &str = "2023-06-01";
const MAX: usize = crate::journal::MAX_PAYLOAD;
const OUTPUT_TOKENS: u32 = 128;
pub const TUI_OUTPUT_TOKENS: u32 = 4096;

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
pub fn valid_model(model: &str) -> bool {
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
// Same validated schema as listing; retain only packed IDs during the
// picker. Do not retain display names or expose a partial invalid catalog.
fn picker_choices(bytes: &[u8]) -> io::Result<ModelChoices> {
    #[derive(Deserialize)]
    struct PickerCatalog {
        #[serde(deserialize_with = "rows")]
        data: io::Result<ModelChoices>,
        has_more: bool,
    }
    fn rows<'de, D: serde::Deserializer<'de>>(d: D) -> Result<io::Result<ModelChoices>, D::Error> {
        struct Rows;
        impl<'de> serde::de::Visitor<'de> for Rows {
            type Value = io::Result<ModelChoices>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a Claude data array")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut choices = Ok(ModelChoices::default());
                while let Some(m) = seq.next_element::<Model<'de>>()? {
                    if let Ok(c) = &mut choices {
                        let added = if c.len() >= 1000 || !valid_model(m.id) {
                            Err(invalid("unsupported Claude model catalog"))
                        } else {
                            c.push(m.id)
                        };
                        if let Err(e) = added {
                            choices = Err(e);
                        }
                    }
                }
                Ok(choices)
            }
        }
        d.deserialize_seq(Rows)
    }
    if bytes.len() > MAX {
        return Err(invalid("Claude model catalog exceeds budget"));
    }
    let catalog: PickerCatalog =
        serde_json::from_slice(bytes).map_err(|_| invalid("invalid Claude model catalog"))?;
    if catalog.has_more {
        return Err(invalid("unsupported Claude model catalog"));
    }
    catalog.data
}

fn picker_member(choices: &ModelChoices, model: &str) -> io::Result<usize> {
    choices
        .iter()
        .position(|m| m == model)
        .ok_or_else(|| invalid("Claude model not in workspace catalog"))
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
    login_key(dir, value.as_bytes())
}

/// Explicit interactive or environment-supplied workspace key.
pub fn login_key(dir: &Path, value: &[u8]) -> io::Result<()> {
    let token = key(value)?;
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

/// Bounded, journal-backed Messages encoding. Same completed-pair selection,
/// failed-turn rollback and physical validation as the Responses adapter.
pub fn encode_history(
    model: &str,
    prompt: &str,
    out: &mut Vec<u8>,
    visit: impl FnMut(&mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>) -> io::Result<u64>,
) -> io::Result<()> {
    out.clear();
    if !valid_model(model) || prompt.trim().is_empty() {
        return Err(invalid("invalid Claude input"));
    }
    crate::providers::history::encode_history(
        model,
        prompt,
        crate::providers::history::Format::Claude(TUI_OUTPUT_TOKENS),
        out,
        visit,
    )
}

// Input accounting includes cached input categories. Message-delta counts
// are cumulative, not additions. Missing counts remain unknown.
#[derive(Default, Deserialize)]
struct Meter {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
}
impl Meter {
    fn update(&mut self, next: Self) {
        self.input_tokens = next.input_tokens.or(self.input_tokens);
        self.output_tokens = next.output_tokens.or(self.output_tokens);
        self.cache_creation_input_tokens = next
            .cache_creation_input_tokens
            .or(self.cache_creation_input_tokens);
        self.cache_read_input_tokens = next
            .cache_read_input_tokens
            .or(self.cache_read_input_tokens);
    }
    fn finish(self) -> io::Result<Option<Usage>> {
        let Some(input) = self.input_tokens else {
            return Ok(None);
        };
        let Some(output_tokens) = self.output_tokens else {
            return Ok(None);
        };
        let input_tokens = input
            .checked_add(self.cache_creation_input_tokens.unwrap_or(0))
            .and_then(|n| n.checked_add(self.cache_read_input_tokens.unwrap_or(0)))
            .ok_or_else(|| invalid("Claude usage overflow"))?;
        Ok(Some(Usage {
            input_tokens,
            output_tokens,
        }))
    }
}

#[derive(Deserialize)]
struct Start<'a> {
    role: &'a str,
    content: [serde::de::IgnoredAny; 0],
    usage: Option<Meter>,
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
    stop_reason: Option<&'a str>,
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
        usage: Option<Meter>,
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
    Ending,
    Terminal,
}

/// Text-only Messages streaming. Reject tools/thinking, unexpected sequence,
/// truncated streams, and non-end_turn termination rather than claim success.
fn stream(
    reader: impl BufRead,
    mut emit: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Option<Usage>> {
    let mut phase = Phase::Start;
    let mut text = false;
    let mut meter = Meter::default();
    crate::sse::read(reader, |frame| {
        let event: Event<'_> =
            serde_json::from_slice(frame).map_err(|_| invalid("invalid Claude stream event"))?;
        match (phase, event) {
            (_, Event::Ping) => {}
            (_, Event::Error) => return Err(invalid("Claude stream reported an error")),
            (Phase::Start, Event::MessageStart { message })
                if message.role == "assistant" && message.content.is_empty() =>
            {
                if let Some(usage) = message.usage {
                    meter.update(usage);
                }
                // Initial output is not the final cumulative output count.
                meter.output_tokens = None;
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
            (Phase::Between(1..), Event::MessageDelta { delta, usage })
            | (Phase::Ending, Event::MessageDelta { delta, usage })
                if text =>
            {
                if let Some(usage) = usage {
                    meter.update(usage);
                }
                phase = match delta.stop_reason {
                    None => Phase::Ending,
                    Some("end_turn") => Phase::Terminal,
                    _ => return Err(invalid("unsupported Claude stop reason")),
                };
            }
            (Phase::Terminal, Event::MessageDelta { delta, usage })
                if delta.stop_reason.is_none() =>
            {
                if let Some(usage) = usage {
                    meter.update(usage);
                }
            }
            (Phase::Terminal, Event::MessageStop) => return Ok(ControlFlow::Break(())),
            _ => return Err(invalid("unsupported or incomplete Claude text stream")),
        }
        Ok(ControlFlow::Continue(()))
    })?;
    meter.finish()
}

/// One admitted workspace profile and selected model. Catalog data is
/// transient; the HTTP agent and lock remain owned by this connection.
pub struct Connection {
    local: Local,
    bytes: Vec<u8>,
    agent: ureq::Agent,
    model: Arc<str>,
}

impl Connection {
    pub fn open(dir: &Path, model: &str) -> io::Result<Self> {
        Self::open_with(dir, model, fetch_models, |wire, model| {
            member(&catalog(wire)?, model)?;
            Ok(model.into())
        })
    }

    fn open_with(
        dir: &Path,
        model: &str,
        fetch: impl FnOnce(&ureq::Agent, &str) -> io::Result<Vec<u8>>,
        select: impl FnOnce(&[u8], &str) -> io::Result<Arc<str>>,
    ) -> io::Result<Self> {
        if !valid_model(model) {
            return Err(invalid("invalid Claude model ID"));
        }
        Self::open_selected(dir, fetch, |wire| select(wire, model).map(Some))?
            .ok_or_else(|| invalid("Claude model selection cancelled"))
    }

    fn open_selected(
        dir: &Path,
        fetch: impl FnOnce(&ureq::Agent, &str) -> io::Result<Vec<u8>>,
        select: impl FnOnce(&[u8]) -> io::Result<Option<Arc<str>>>,
    ) -> io::Result<Option<Self>> {
        let (local, bytes) = open(dir)?;
        let agent = agent();
        let wire = fetch(&agent, key(&bytes)?)?;
        let Some(model) = select(&wire)? else {
            return Ok(None);
        };
        local.check()?;
        Ok(Some(Self {
            local,
            bytes,
            agent,
            model,
        }))
    }

    pub fn open_initial_picker(
        dir: &Path,
        choose: impl FnOnce(&ModelChoices) -> io::Result<Option<usize>>,
    ) -> io::Result<Option<Self>> {
        Self::open_initial_with(dir, fetch_models, choose)
    }

    fn open_initial_with(
        dir: &Path,
        fetch: impl FnOnce(&ureq::Agent, &str) -> io::Result<Vec<u8>>,
        choose: impl FnOnce(&ModelChoices) -> io::Result<Option<usize>>,
    ) -> io::Result<Option<Self>> {
        Self::open_selected(dir, fetch, |wire| {
            let choices = picker_choices(wire)?;
            if choices.is_empty() {
                return Err(invalid("no Claude models available"));
            }
            choices.select(
                0,
                |choices, _| choose(choices),
                "invalid Claude model selection",
            )
        })
    }

    pub fn open_picker(
        dir: &Path,
        model: &str,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self> {
        Self::open_with(dir, model, fetch_models, |wire, model| {
            let choices = picker_choices(wire)?;
            let current = picker_member(&choices, model)?;
            Ok(choices
                .select(current, choose, "invalid Claude model selection")?
                .unwrap_or_else(|| model.into()))
        })
    }

    pub fn choose_model(
        &mut self,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<()> {
        self.choose_with(fetch_models, choose)
    }

    fn choose_with(
        &mut self,
        fetch: impl FnOnce(&ureq::Agent, &str) -> io::Result<Vec<u8>>,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<()> {
        self.local.check()?;
        let wire = fetch(&self.agent, key(&self.bytes)?)?;
        let choices = picker_choices(&wire)?;
        let current = picker_member(&choices, &self.model)?;
        if let Some(model) = choices.select(current, choose, "invalid Claude model selection")? {
            self.local.check()?;
            self.model = model;
        }
        Ok(())
    }

    pub fn model(&self) -> Arc<str> {
        self.model.clone()
    }

    pub fn prepare_history(
        &mut self,
        prompt: &str,
        effort: Effort,
        visit: impl FnMut(
            &mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>,
        ) -> io::Result<u64>,
    ) -> io::Result<Prepared<'_>> {
        if effort != Effort::Auto {
            return Err(invalid("Claude explicit effort not qualified"));
        }
        self.local.check()?;
        let mut wire = Vec::new();
        encode_history(&self.model, prompt, &mut wire, visit)?;
        Ok(Prepared {
            connection: self,
            wire,
        })
    }

    fn send(
        &self,
        wire: &[u8],
        emit: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<Option<Usage>> {
        self.local.check()?;
        let r = self
            .agent
            .post(MESSAGES)
            .header("x-api-key", key(&self.bytes)?)
            .header("anthropic-version", VERSION)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .send(wire)
            .map_err(|_| invalid("Claude request failed; no automatic retry"))?;
        consume_response(r, emit)
    }
}

fn consume_response(
    mut r: ureq::http::Response<ureq::Body>,
    emit: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Option<Usage>> {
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
    stream(BufReader::new(r.body_mut().as_reader()), emit)
}

fn member(models: &Models<'_>, model: &str) -> io::Result<usize> {
    models
        .data
        .iter()
        .position(|m| m.id == model)
        .ok_or_else(|| invalid("Claude model not in workspace catalog"))
}

pub struct Prepared<'a> {
    connection: &'a mut Connection,
    wire: Vec<u8>,
}
impl Prepared<'_> {
    pub fn interrupt(&self) -> impl FnMut() + use<> {
        let agent = self.connection.agent.clone();
        move || agent.clone().shutdown()
    }
    pub fn generate_usage(
        self,
        emit: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<Option<Usage>> {
        self.connection.send(&self.wire, emit)
    }
}

/// One explicit bounded smoke request. No API billing until inference.
pub fn test(dir: &Path, model: &str) -> io::Result<()> {
    let connection = Connection::open(dir, model)?;
    let mut request = Vec::new();
    encode(model, "Say exactly: Hello, world!", &mut request)?;
    println!(
        "Using Claude metered API. One explicit request, up to {OUTPUT_TOKENS} output tokens."
    );
    let mut out = io::stdout().lock();
    connection.send(&request, |s| {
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
    const FIXTURE_MODELS: &[u8] = br#"{"data":[{"id":"claude-a","display_name":"A"},{"id":"claude-b","display_name":"B"}],"has_more":false}"#;

    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let name = format!(
                "ovvu-claude18-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            std::fs::DirBuilder::new().create(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fixture_response(status: u16, media: &str, data: &str) -> ureq::http::Response<ureq::Body> {
        ureq::http::Response::builder()
            .status(status)
            .header("content-type", media)
            .body(ureq::Body::builder().data(data.as_bytes().to_vec()))
            .unwrap()
    }

    fn usage_wire() -> String {
        let start = START.replace(r#""content":[]"#, r#""content":[],"usage":{"input_tokens":11,"cache_read_input_tokens":7,"cache_creation_input_tokens":2,"output_tokens":1}"#);
        let interim = concat!(
            r#"data: {"type":"message_delta","delta":{"stop_reason":null},"usage":{"output_tokens":3}}"#,
            "\n\n"
        );
        let end = concat!(
            r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":8}}"#,
            "\n\n"
        );
        [start.as_str(), BLOCK, DELTA, STOP, interim, end, DONE].concat()
    }

    #[test]
    fn native_claude_response_usage_and_terminal_gate() {
        let wire = usage_wire();
        let mut text = String::new();
        let usage = consume_response(
            fixture_response(200, "text/event-stream; charset=utf-8", &wire),
            |s| {
                text.push_str(s);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(text, "Hello, 世界");
        assert_eq!(
            usage,
            Some(Usage {
                input_tokens: 20,
                output_tokens: 8
            })
        );
        let legacy = [START, BLOCK, DELTA, STOP, END, DONE].concat();
        assert_eq!(stream(Cursor::new(legacy), |_| Ok(())).unwrap(), None);
        for bad in [
            wire.replace("end_turn", "tool_use"),
            wire.replace("end_turn", "max_tokens"),
            wire.replace(DONE, ""),
            wire.replace(
                r#""input_tokens":11"#,
                r#""input_tokens":18446744073709551615"#,
            ),
            wire.replace(r#""output_tokens":8"#, r#""output_tokens":-1"#),
            wire.replace("\"text_delta\"", "\"thinking_delta\""),
        ] {
            assert!(
                consume_response(fixture_response(200, "text/event-stream", &bad), |_| Ok(()))
                    .is_err()
            );
        }
        for (status, media) in [
            (401, "text/event-stream"),
            (429, "text/event-stream"),
            (529, "text/event-stream"),
            (200, "application/json"),
            (302, "text/event-stream"),
        ] {
            assert!(
                consume_response(fixture_response(status, media, &wire), |_| panic!(
                    "unexpected response must not emit"
                ))
                .is_err()
            );
        }
        assert!(
            consume_response(fixture_response(200, "text/event-stream", &wire), |_| Err(
                invalid("local sink failed")
            ))
            .is_err()
        );
    }

    #[test]
    fn native_claude_connection_history_and_profile_lock() {
        use crate::{
            journal::Kind,
            runtime::{Outcome, Phase, ProviderEvent, Runtime},
        };
        let tmp = Scratch::new();
        let profile = tmp.0.join("profile");
        let local = Local::open(&profile, true).unwrap();
        local
            .write(c"claude.key", b"sk-ant-api03-SYNTHETIC")
            .unwrap();
        drop(local);
        let fetch = |_: &ureq::Agent, token: &str| {
            assert_eq!(token, "sk-ant-api03-SYNTHETIC");
            Ok(FIXTURE_MODELS.to_vec())
        };
        let select = |wire: &[u8], model: &str| {
            member(&catalog(wire)?, model)?;
            Ok(Arc::<str>::from(model))
        };
        assert!(Connection::open_with(&profile, "missing", fetch, select).is_err());
        let mut c = Connection::open_with(&profile, "claude-a", fetch, select).unwrap();
        assert!(
            Connection::open_with(
                &profile,
                "claude-a",
                |_, _| panic!("profile lock must precede catalog"),
                select
            )
            .is_err()
        );
        assert!(c.choose_with(fetch, |_, _| Ok(Some(99))).is_err());
        assert_eq!(c.model().as_ref(), "claude-a");
        c.choose_with(fetch, |choices, current| {
            assert_eq!(current, 0);
            assert_eq!(choices.len(), 2);
            Ok(Some(1))
        })
        .unwrap();
        assert_eq!(c.model().as_ref(), "claude-b");
        let path = tmp.0.join("journal");
        let other_path = tmp.0.join("other");
        let mut runtime = Runtime::default();
        let s = runtime.create(&path).unwrap();
        let other = runtime.create(&other_path).unwrap();
        let t = runtime
            .submit(other, 1, "other private journal", |_, _| Ok(()))
            .unwrap();
        runtime
            .receive(t, 2, ProviderEvent::Terminal(Outcome::Completed))
            .unwrap();
        let t = runtime
            .submit(s, 1, "first русский", |_, _| Ok(()))
            .unwrap();
        runtime
            .receive(t, 2, ProviderEvent::Delta("réponse "))
            .unwrap();
        runtime.receive(t, 3, ProviderEvent::Delta("世界")).unwrap();
        runtime
            .receive(t, 4, ProviderEvent::Terminal(Outcome::Completed))
            .unwrap();
        let t = runtime.submit(s, 5, "discard me", |_, _| Ok(())).unwrap();
        runtime
            .receive(t, 6, ProviderEvent::Delta("discard this"))
            .unwrap();
        runtime
            .receive(t, 7, ProviderEvent::Terminal(Outcome::Failed))
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(
            c.prepare_history("next", Effort::High, |_| panic!("unsupported effort"))
                .is_err()
        );
        let prepared = c
            .prepare_history("next", Effort::Auto, |v| runtime.visit(s, v))
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(runtime.phase(s).unwrap(), Phase::Idle);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&prepared.wire).unwrap(),
            serde_json::json!({
                "model":"claude-b","max_tokens":4096,"messages":[
                    {"role":"user","content":"first русский"},{"role":"assistant","content":"réponse 世界"},
                    {"role":"user","content":"next"}
                ],"stream":true
            })
        );
        let turn = runtime.submit(s, 8, "next", |_, _| Ok(())).unwrap();
        assert_eq!(runtime.phase(s).unwrap(), Phase::Running);
        // No real HTTP request: the prepared wire and the actual response
        // decoder are independently exercised around the durable boundary.
        let usage = consume_response(
            fixture_response(200, "text/event-stream", &usage_wire()),
            |text| {
                runtime
                    .receive(turn, 9, ProviderEvent::Delta(text))
                    .map(|_| ())
            },
        )
        .unwrap()
        .unwrap();
        drop(prepared);
        runtime
            .complete_with_stats(
                turn,
                10,
                crate::journal::TurnStats {
                    elapsed_ms: 1,
                    tokens: Some((usage.input_tokens, usage.output_tokens)),
                },
            )
            .unwrap();
        assert_eq!(runtime.phase(s).unwrap(), Phase::Idle);
        let mut completed = 0;
        runtime
            .visit(s, |event| {
                if event.kind == Kind::TurnCompleted {
                    completed += 1;
                }
                assert!(!event.text.contains("other private"));
                Ok(())
            })
            .unwrap();
        assert_eq!(completed, 2);
        // A replaced lock must fail before another preparation or send.
        std::fs::rename(profile.join("lock"), profile.join("old-lock")).unwrap();
        std::fs::write(profile.join("lock"), b"").unwrap();
        assert!(
            c.prepare_history("next", Effort::Auto, |_| panic!("changed profile"))
                .is_err()
        );
        runtime.close(s).unwrap();
        runtime.close(other).unwrap();
    }

    #[test]
    fn claude_history_bounds_and_failed_turn_rollback() {
        use crate::journal::{Event, Kind};
        let huge = "\0".repeat(MAX / 2);
        let events = [
            (Kind::TurnStarted, "discard"),
            (Kind::TextDelta, huge.as_str()),
            (Kind::TurnFailed, ""),
        ];
        let mut out = Vec::new();
        let visit = |v: &mut dyn FnMut(Event<'_>) -> io::Result<()>| {
            for (i, (kind, text)) in events.into_iter().enumerate() {
                v(Event {
                    sequence: i as u64,
                    timestamp_ms: i as u64,
                    kind,
                    text,
                })?;
            }
            Ok(events.len() as u64)
        };
        encode_history("claude-a", "next", &mut out, visit).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out).unwrap(),
            serde_json::json!({
                "model":"claude-a","max_tokens":4096,"messages":[{"role":"user","content":"next"}],"stream":true
            })
        );
        let error = encode_history("claude-a", "next", &mut out, |v| {
            for (i, (kind, text)) in events.into_iter().enumerate() {
                v(Event {
                    sequence: i as u64,
                    timestamp_ms: i as u64,
                    kind: if kind == Kind::TurnFailed {
                        Kind::TurnCompleted
                    } else {
                        kind
                    },
                    text,
                })?;
            }
            Ok(3)
        });
        // Oversized completed turns remain in the journal and are omitted
        // from the bounded replay, not an error on the next prompt.
        error.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([{"role":"user","content":"next"}])
        );
        assert!(
            value["system"]
                .as_str()
                .unwrap()
                .contains("Older conversation")
        );
        assert!(
            encode_history("claude-a", "next", &mut out, |_| Err(invalid(
                "corrupt journal"
            )))
            .is_err()
        );
        assert!(out.is_empty());
    }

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
    fn legacy_choices(wire: &[u8]) -> io::Result<Vec<Arc<str>>> {
        Ok(catalog(wire)?
            .data
            .iter()
            .map(|m| Arc::from(m.id))
            .collect())
    }

    fn picker_fixture(n: usize) -> Vec<u8> {
        let data=(0..n).map(|i| serde_json::json!({"id":format!("claude-{i}"),"display_name":format!("Claude {i}")})).collect::<Vec<_>>();
        serde_json::to_vec(&serde_json::json!({"data":data,"has_more":false})).unwrap()
    }

    #[test]
    fn compact_claude_picker_matches_legacy_catalog() {
        let mut cases = vec![
            picker_fixture(0),
            picker_fixture(1),
            picker_fixture(16),
            picker_fixture(128),
            picker_fixture(1000),
            picker_fixture(1024),
        ];
        for bad in [
            r#"{}"#,
            r#"{"data":[]}"#,
            r#"{"data":[],"has_more":true}"#,
            r#"{"data":[{"id":"bad id","display_name":"X"},{}],"has_more":false}"#,
            r#"{"data":[{"id":"bad id","display_name":"X"}],"has_more":false}"#,
            r#"{"data":[{"id":"x","display_name":"X"},{"id":"x","display_name":"Y"}],"has_more":false}"#,
            r#"{"data":[{"id":"x","display_name":"Escaped\u0020X"}],"has_more":false}"#,
            r#"{"data":[{"id":"\u0078","display_name":"X"}],"has_more":false}"#,
            r#"{"data":[],"data":[],"has_more":false}"#,
            r#"[ [{"id":"x","display_name":"X"}],false ]"#,
        ] {
            cases.push(bad.as_bytes().to_vec());
        }
        cases.push(vec![b' '; MAX + 1]);
        for wire in cases {
            let a = legacy_choices(&wire)
                .map(|choices| choices.iter().map(|m| m.to_string()).collect::<Vec<_>>())
                .map_err(|e| (e.kind(), e.to_string()));
            let b = picker_choices(&wire)
                .map(|choices| choices.iter().map(str::to_owned).collect::<Vec<_>>())
                .map_err(|e| (e.kind(), e.to_string()));
            assert_eq!(a, b);
        }
    }

    #[test]
    #[ignore = "matched compact picker versus legacy Arc catalog"]
    fn compact_claude_picker_ab() {
        use std::hint::black_box;
        for n in [1, 16, 128, 1000] {
            let wire = picker_fixture(n);
            let model = format!("claude-{}", n / 2);
            let loops = if n >= 128 { 32 } else { 256 };
            crate::provider_wire::picker_probe::compare(
                "claude",
                n,
                loops,
                || {
                    let choices = legacy_choices(black_box(&wire)).unwrap();
                    let current = choices.iter().position(|m| m.as_ref() == model).unwrap();
                    for label in &choices[current..(current + 5).min(choices.len())] {
                        black_box(label.as_ref());
                    }
                    choices[n - 1].clone()
                },
                || {
                    let choices = picker_choices(black_box(&wire)).unwrap();
                    let current = picker_member(&choices, &model).unwrap();
                    for i in current..(current + 5).min(choices.len()) {
                        black_box(choices.get(i).unwrap());
                    }
                    choices
                        .select(
                            current,
                            |_, _| Ok(Some(n - 1)),
                            "invalid Claude model selection",
                        )
                        .unwrap()
                        .unwrap()
                },
            );
        }
    }

    #[test]
    fn initial_claude_picker_requires_valid_catalog_and_releases_cancelled_owner() {
        let tmp = Scratch::new();
        let profile = tmp.0.join("profile");
        let local = Local::open(&profile, true).unwrap();
        local
            .write(c"claude.key", b"sk-ant-api03-SYNTHETIC")
            .unwrap();
        drop(local);
        let wire = picker_fixture(16);
        let mut gets = 0;
        let c = Connection::open_initial_with(
            &profile,
            |_, _| {
                gets += 1;
                Ok(wire.clone())
            },
            |choices| {
                assert_eq!(choices.get(15), Some("claude-15"));
                Ok(Some(15))
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(gets, 1);
        assert_eq!(c.model().as_ref(), "claude-15");
        assert!(
            Connection::open_initial_with(
                &profile,
                |_, _| panic!("profile lock must precede catalog"),
                |_| Ok(None)
            )
            .is_err()
        );
        drop(c);
        assert!(
            Connection::open_initial_with(&profile, |_, _| Ok(wire.clone()), |_| Ok(None))
                .unwrap()
                .is_none()
        );
        assert!(
            Connection::open_initial_with(&profile, |_, _| Ok(wire.clone()), |_| Ok(Some(16)))
                .is_err()
        );
        assert!(
            Connection::open_initial_with(
                &profile,
                |_, _| Ok(picker_fixture(0)),
                |_| panic!("empty catalog")
            )
            .is_err()
        );
        assert!(
            Connection::open_initial_with(&profile, |_, _| Ok(wire.clone()), |_| Ok(Some(0)))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    #[ignore = "matched initial profile/catalog admission vs seeded cold picker"]
    fn initial_claude_picker_ab() {
        let tmp = Scratch::new();
        let profile = tmp.0.join("profile");
        let local = Local::open(&profile, true).unwrap();
        local
            .write(c"claude.key", b"sk-ant-api03-SYNTHETIC")
            .unwrap();
        drop(local);
        for n in [1, 16, 128, 1000] {
            let wire = picker_fixture(n);
            let gets = std::cell::Cell::new(0);
            let fetch = |_: &ureq::Agent, _: &str| {
                gets.set(gets.get() + 1);
                Ok(wire.clone())
            };
            crate::provider_wire::picker_probe::compare(
                "shell-claude",
                n,
                8,
                || {
                    let before = gets.get();
                    let c = Connection::open_with(&profile, "claude-0", fetch, |wire, model| {
                        let choices = picker_choices(wire)?;
                        let current = picker_member(&choices, model)?;
                        Ok(choices
                            .select(
                                current,
                                |_, _| Ok(Some(n - 1)),
                                "invalid Claude model selection",
                            )?
                            .unwrap())
                    })
                    .unwrap();
                    assert_eq!(gets.get() - before, 1);
                    c.model()
                },
                || {
                    let before = gets.get();
                    let c = Connection::open_initial_with(&profile, fetch, |_| Ok(Some(n - 1)))
                        .unwrap()
                        .unwrap();
                    assert_eq!(gets.get() - before, 1);
                    c.model()
                },
            );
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
