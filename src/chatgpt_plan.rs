//! Direct Responses API contract for ChatGPT plan usage (SIWC).
//! The codec itself has no credentials, sockets or authority.
//! The opt-in Unix live module implements the experimental authorized smoke path.
#[cfg(all(unix, feature = "chatgpt-plan"))]
#[path = "chatgpt_live.rs"]
pub mod live;

use serde::{Deserialize, Serialize};
use std::io::{self, BufRead};

pub const MODELS_URL: &str = "https://api.openai.com/v1/models";
pub const RESPONSES_URL: &str = "https://api.openai.com/v1/responses";
pub const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
pub fn valid_model_id(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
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

// Reuse serde_json escaping for adjacent validated UTF-8 fragments. Only
// the outer message writer emits the string delimiters.
struct Fragment;
impl serde_json::ser::Formatter for Fragment {
    fn begin_string<W: io::Write + ?Sized>(&mut self, _: &mut W) -> io::Result<()> {
        Ok(())
    }
    fn end_string<W: io::Write + ?Sized>(&mut self, _: &mut W) -> io::Result<()> {
        Ok(())
    }
}

/// Explicit request effort. Auto means omit the parameter, not a model claim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Effort {
    #[default]
    Auto,
    Low,
    Medium,
    High,
    XHigh,
    Max,
}
impl Effort {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::XHigh,
        Self::Max,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }
}

/// Encode one explicitly selected live text journal before dispatch.
/// The same locked, fully validating visitor may be replayed once if a
/// completed turn exceeded its speculative escaping budget. No cache.
pub fn encode_history(
    model: &str,
    prompt: &str,
    out: &mut Vec<u8>,
    visit: impl FnMut(&mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>) -> io::Result<u64>,
) -> io::Result<()> {
    encode_history_effort(model, prompt, Effort::Auto, out, visit)
}

pub fn encode_history_effort(
    model: &str,
    prompt: &str,
    effort: Effort,
    out: &mut Vec<u8>,
    mut visit: impl FnMut(
        &mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>,
    ) -> io::Result<u64>,
) -> io::Result<()> {
    // At most 255 completed pairs plus the new user message. This is
    // operation-local replay metadata, not a retained history index.
    let mut starts = [u64::MAX; 255];
    match encode_selected_history(
        model,
        prompt,
        effort,
        out,
        &mut visit,
        |_| true,
        Some(&mut starts),
    )? {
        Attempt::Complete => Ok(()),
        Attempt::Replay => replay_selected(model, prompt, effort, out, visit, &starts),
    }
}

enum Attempt {
    Complete,
    Replay,
}
impl Attempt {
    fn finish(self) -> io::Result<()> {
        match self {
            Self::Complete => Ok(()),
            Self::Replay => Err(invalid("Responses request cannot encode")),
        }
    }
}

fn replay_selected(
    model: &str,
    prompt: &str,
    effort: Effort,
    out: &mut Vec<u8>,
    visit: impl FnOnce(&mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    starts: &[u64; 255],
) -> io::Result<()> {
    let mut cursor = 0;
    encode_selected_history(
        model,
        prompt,
        effort,
        out,
        visit,
        |seq| {
            if starts.get(cursor) == Some(&seq) {
                cursor += 1;
                true
            } else {
                false
            }
        },
        None,
    )?
    .finish()
}

// Bound tentative expansion relative to raw bytes already admitted for
// this pair. Ordinary ASCII/Unicode and common escapes remain one-pass.
// Heavily escaped committed text gets one selected replay; discarded
// text never needs the rest encoded. The 1 MiB hard cap is unchanged.
fn pair_limit(speculative: bool, at: usize, raw: usize) -> usize {
    if speculative {
        (at + 2 * raw + 128).min(MAX_EVENT)
    } else {
        MAX_EVENT
    }
}

fn encode_selected_history(
    model: &str,
    prompt: &str,
    effort: Effort,
    out: &mut Vec<u8>,
    visit: impl FnOnce(&mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    mut selected: impl FnMut(u64) -> bool,
    mut completed: Option<&mut [u64; 255]>,
) -> io::Result<Attempt> {
    use crate::journal::Kind;
    use io::Write;

    out.clear();
    let speculative = completed.is_some();
    let result = (|| {
        let valid_model = !model.is_empty() && model.len() <= 256;
        let mut wire_ok = valid_model
            && (|| -> io::Result<()> {
                let mut w = Writer(out, MAX_EVENT);
                w.write_all(b"{\"model\":")?;
                serde_json::to_writer(&mut w, model).map_err(io::Error::other)?;
                w.write_all(b",\"input\":[")
            })()
            .is_ok();
        let mut messages = 0usize;
        let mut bytes = 0usize;
        // Byte cursor, raw cursor, prior encoding status, and start sequence.
        let mut pair = None;
        visit(&mut |event| {
            match event.kind {
                Kind::TurnStarted if pair.is_none() => {
                    if messages >= 512 || event.text.len() > MAX_EVENT.saturating_sub(bytes) {
                        return Err(invalid("conversation input exceeds budget"));
                    }
                    let at = out.len();
                    pair = Some((at, bytes, wire_ok, event.sequence));
                    bytes += event.text.len();
                    wire_ok &= selected(event.sequence);
                    if wire_ok {
                        wire_ok = (|| -> io::Result<()> {
                            let mut w = Writer(out, pair_limit(speculative, at, event.text.len()));
                            serde_json::to_writer(
                                &mut w,
                                &Message {
                                    role: Role::User,
                                    content: event.text,
                                },
                            )
                            .map_err(io::Error::other)?;
                            w.write_all(b",{\"role\":\"assistant\",\"content\":\"")
                        })()
                        .is_ok();
                    }
                }
                Kind::TextDelta => {
                    let (at, raw, _, _) = pair.ok_or_else(|| invalid("invalid live history"))?;
                    if event.text.len() > MAX_EVENT.saturating_sub(bytes) {
                        return Err(invalid("conversation input exceeds budget"));
                    }
                    bytes += event.text.len();
                    if wire_ok {
                        wire_ok = event
                            .text
                            .serialize(&mut serde_json::Serializer::with_formatter(
                                Writer(out, pair_limit(speculative, at, bytes - raw)),
                                Fragment,
                            ))
                            .is_ok();
                    }
                }
                Kind::TurnCompleted => {
                    let (_, _, _, start) =
                        pair.take().ok_or_else(|| invalid("invalid live history"))?;
                    if let Some(starts) = completed.as_mut()
                        && let Some(slot) = starts.get_mut(messages / 2)
                    {
                        *slot = start;
                    }
                    messages += 2;
                    if wire_ok {
                        wire_ok = Writer(out, MAX_EVENT).write_all(b"\"},").is_ok();
                    }
                }
                Kind::TurnCancelled | Kind::TurnFailed | Kind::TurnAbandoned => {
                    let (at, raw, prior_ok, _) =
                        pair.take().ok_or_else(|| invalid("invalid live history"))?;
                    bytes = raw;
                    // Never resurrect a prefix lost to allocation failure.
                    wire_ok = prior_ok && out.len() >= at;
                    out.truncate(at);
                }
                Kind::CancelRequested if pair.is_some() => {}
                _ => return Err(invalid("not a supported live text journal")),
            }
            Ok(())
        })?;
        if pair.is_some() || prompt.len() > MAX_EVENT.saturating_sub(bytes) || messages >= 512 {
            return Err(invalid(
                "conversation input exceeds budget or is unresolved",
            ));
        }
        if !wire_ok {
            if speculative && valid_model {
                return Ok(Attempt::Replay);
            }
            return Err(invalid("Responses request exceeds budget or cannot encode"));
        }
        let mut w = Writer(out, MAX_EVENT);
        serde_json::to_writer(
            &mut w,
            &Message {
                role: Role::User,
                content: prompt,
            },
        )
        .map_err(io::Error::other)?;
        w.write_all(b"],\"store\":false,\"stream\":true")?;
        if effort != Effort::Auto {
            w.write_all(b",\"reasoning\":{\"effort\":")?;
            serde_json::to_writer(&mut w, effort.label()).map_err(io::Error::other)?;
            w.write_all(b"}")?;
        }
        w.write_all(b"}")?;
        Ok(Attempt::Complete)
    })();
    if !matches!(result, Ok(Attempt::Complete)) {
        out.clear();
    }
    result
}

// Keep the full-row decoder only as the test oracle.
#[cfg(test)]
#[derive(Deserialize)]
struct Catalog<'a> {
    #[serde(borrow)]
    models: Vec<Model<'a>>,
}

// Atomic listing needs only the two display fields of visible rows.
// Validate each complete Model before discarding its visibility and
// any hidden row; do not call the consumer until the envelope is valid.
struct ListedRow<'a> {
    slug: std::borrow::Cow<'a, str>,
    display_name: std::borrow::Cow<'a, str>,
}

#[derive(Deserialize)]
struct ListedCatalog<'a> {
    #[serde(borrow, deserialize_with = "listed_rows")]
    models: Vec<ListedRow<'a>>,
}

fn listed_rows<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<ListedRow<'de>>, D::Error> {
    struct Rows;
    impl<'de> serde::de::Visitor<'de> for Rows {
        type Value = Vec<ListedRow<'de>>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a models array")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut rows = Vec::new();
            while let Some(m) = seq.next_element::<Model<'de>>()? {
                if m.visibility == "list" && !m.slug.is_empty() {
                    rows.push(ListedRow {
                        slug: m.slug,
                        display_name: m.display_name,
                    });
                }
            }
            Ok(rows)
        }
    }
    d.deserialize_seq(Rows)
}
#[derive(Deserialize)]
struct Model<'a> {
    #[serde(borrow)]
    slug: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    display_name: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    visibility: std::borrow::Cow<'a, str>,
}
pub fn models(bytes: &[u8], mut visit: impl FnMut(&str, &str) -> io::Result<()>) -> io::Result<()> {
    if bytes.len() > MAX_EVENT {
        return Err(invalid("model catalog exceeds budget"));
    }
    let c: ListedCatalog<'_> =
        serde_json::from_slice(bytes).map_err(|_| invalid("invalid model catalog"))?;
    for m in c.models {
        visit(&m.slug, &m.display_name)?;
    }
    Ok(())
}

// Membership is a validation-only operation: no list of decoded rows
// and no externally visible callback before the entire catalog is valid.
// Keep models()'s validation-before-callback contract for CLI listing.
struct MatchRows<'a>(&'a str);
impl<'de> serde::de::DeserializeSeed<'de> for MatchRows<'_> {
    type Value = bool;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        d.deserialize_seq(self)
    }
}
impl<'de> serde::de::Visitor<'de> for MatchRows<'_> {
    type Value = bool;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a models array")
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
        let mut found = false;
        while let Some(m) = seq.next_element::<Model<'de>>()? {
            found |= m.visibility == "list" && !m.slug.is_empty() && m.slug == self.0;
        }
        Ok(found)
    }
}
struct MatchCatalog<'a>(&'a str);
impl<'de> serde::de::Visitor<'de> for MatchCatalog<'_> {
    type Value = bool;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a model catalog")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
        use serde::de::Error;
        let mut found = None;
        while let Some(key) = map.next_key::<Text<'de>>()? {
            if key.0 == "models" {
                if found.is_some() {
                    return Err(A::Error::duplicate_field("models"));
                }
                found = Some(map.next_value_seed(MatchRows(self.0))?);
            } else {
                map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        found.ok_or_else(|| A::Error::missing_field("models"))
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
        use serde::de::Error;
        seq.next_element_seed(MatchRows(self.0))?
            .ok_or_else(|| A::Error::invalid_length(0, &"one catalog field"))
    }
}
/// Check account catalog membership in one pass, validating every row,
/// even after a match. No intermediate model array is retained.
pub fn contains_model(bytes: &[u8], model: &str) -> io::Result<bool> {
    use serde::Deserializer;
    if bytes.len() > MAX_EVENT {
        return Err(invalid("model catalog exceeds budget"));
    }
    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    let found = decoder
        .deserialize_struct("Catalog", &["models"], MatchCatalog(model))
        .map_err(|_| invalid("invalid model catalog"))?;
    decoder
        .end()
        .map_err(|_| invalid("invalid model catalog"))?;
    Ok(found)
}

// Serde's direct Cow borrow support does not apply through Option<Cow>.
// A transparent one-field wrapper borrows plain JSON strings and owns only
// text that requires unescaping. No retained allocation or additional field.
#[derive(Deserialize)]
#[serde(transparent)]
struct Text<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>);

#[derive(Deserialize)]
struct Event<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(default, borrow)]
    delta: Option<Text<'a>>,
}
/// Decode one response stream, delivering text only. No success without
/// the explicit completed event. Unknown nonterminal events are ignored;
/// the text-only adapter refuses tool calls rather than executing them.
pub fn stream(reader: impl BufRead, delta: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
    stream_usage(reader, delta).map(|_| ())
}

/// Actual provider-reported counts (output includes reasoning tokens).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

pub fn stream_usage(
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
                usage = serde_json::from_slice::<Completed>(frame)
                    .ok()
                    .and_then(|e| e.response)
                    .and_then(|r| r.usage);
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
    #[test]
    fn plain_text_and_catalog_borrow_escaped_text_owns() {
        use std::borrow::Cow;
        let plain: Event<'_> =
            serde_json::from_slice(br#"{"type":"response.output_text.delta","delta":"plain"}"#)
                .unwrap();
        assert!(matches!(plain.delta.unwrap().0, Cow::Borrowed("plain")));
        let escaped: Event<'_> = serde_json::from_slice(
            br#"{"type":"response.output_text.delta","delta":"line\nnext"}"#,
        )
        .unwrap();
        assert!(matches!(escaped.delta.unwrap().0, Cow::Owned(s) if s == "line\nnext"));
        let catalog: Catalog<'_> = serde_json::from_slice(
            br#"{"models":[{"slug":"m","display_name":"Escaped\u0020Name","visibility":"list"}]}"#,
        )
        .unwrap();
        assert!(matches!(catalog.models[0].slug, Cow::Borrowed("m")));
        assert!(matches!(
            catalog.models[0].visibility,
            Cow::Borrowed("list")
        ));
        assert!(matches!(&catalog.models[0].display_name, Cow::Owned(s) if s == "Escaped Name"));
    }
    #[test]
    fn effort_and_reported_usage_are_explicit() {
        let mut wire = Vec::new();
        for effort in Effort::ALL {
            encode_history_effort("fixture", "hello", effort, &mut wire, |_| Ok(0)).unwrap();
            let request: serde_json::Value = serde_json::from_slice(&wire).unwrap();
            if effort == Effort::Auto {
                assert!(request.get("reasoning").is_none());
            } else {
                assert_eq!(request["reasoning"]["effort"], effort.label());
            }
        }
        let delta = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n";
        for (usage, expected) in [
            (
                r#"{"input_tokens":1200,"output_tokens":134}"#,
                Some(Usage {
                    input_tokens: 1200,
                    output_tokens: 134,
                }),
            ),
            (
                r#"{"input_tokens":0,"output_tokens":0}"#,
                Some(Usage {
                    input_tokens: 0,
                    output_tokens: 0,
                }),
            ),
            ("null", None),
            (r#"{"input_tokens":-1,"output_tokens":134}"#, None),
            (r#"{"input_tokens":4}"#, None),
        ] {
            let frame = format!(
                "{delta}data: {{\"type\":\"response.completed\",\"response\":{{\"usage\":{usage}}}}}\n\n"
            );
            let mut answer = String::new();
            assert_eq!(
                stream_usage(Cursor::new(frame), |s| {
                    answer.push_str(s);
                    Ok(())
                })
                .unwrap(),
                expected
            );
            assert_eq!(answer, "hello");
        }
        assert!(stream_usage(Cursor::new(delta), |_| Ok(())).is_err());
    }

    #[test]
    fn exact_preview_request() {
        let mut bytes = Vec::new();
        encode(
            "model-from-catalog",
            &[Message {
                role: Role::User,
                content: "hello",
            }],
            &mut bytes,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"model":"model-from-catalog","input":[{"role":"user","content":"hello"}],"store":false,"stream":true})
        );
    }
    #[test]
    fn catalog_keeps_visible_order() {
        let mut rows = Vec::new();
        models(br#"{"models":[{"slug":"b","display_name":"B","visibility":"list"},{"slug":"x","display_name":"X","visibility":"hidden"},{"slug":"a","display_name":"A","visibility":"list"}]}"#,|slug,name|{rows.push((slug.to_owned(),name.to_owned()));Ok(())}).unwrap();
        assert_eq!(rows, [("b".into(), "B".into()), ("a".into(), "A".into())]);
    }
    #[test]
    fn membership_matches_validating_list_and_rejects_late_malformed_rows() {
        for bytes in [
            r#"{"models":[{"slug":"m","display_name":"M","visibility":"list"}]}"#,
            r#"{"models":[{"slug":"m","display_name":"M","visibility":"hidden"}]}"#,
            r#"{"mo\u0064els":[{"slug":"\u006d","display_name":"\u004d","visibility":"list"}],"extra":null}"#,
            r#"{"models":[["m","M","list"]]}"#,
            r#"[[["m","M","list"]]]"#,
            r#"{"models":[]}"#,
            r#"{"models":[{"slug":"m","display_name":"M","visibility":"list"},{"slug":"x","visibility":"list"}]}"#,
            r#"{"models":[{"slug":"m","display_name":"M","visibility":"list"}],"models":[]}"#,
            r#"{"models":null}"#,
            r#"{"models":[]} trailing"#,
            r#"{}"#,
            r#"{"models":[{"slug":"m","display_name":5,"visibility":"list"}]}"#,
            r#"[[],[]]"#,
        ] {
            for model in ["m", "x", ""] {
                let mut expected = false;
                let old = models(bytes.as_bytes(), |slug, _| {
                    expected |= slug == model;
                    Ok(())
                })
                .map(|_| expected);
                let new = contains_model(bytes.as_bytes(), model);
                assert_eq!(old.ok(), new.ok(), "{bytes} / {model}");
            }
        }
    }

    #[test]
    fn sse_text_and_terminal() {
        let bytes=b":keepalive\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hel\"}\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\ndata: \"delta\":\"lo\"}\n\ndata: {\"type\":\"response.completed\"}\n\n";
        let mut out = String::new();
        stream(Cursor::new(bytes), |s| {
            out.push_str(s);
            Ok(())
        })
        .unwrap();
        assert_eq!(out, "hello");
    }
    #[test]
    fn no_success_on_truncated_failed_incomplete_or_tool_stream() {
        for wire in [
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
            "data: {\"type\":\"response.failed\"}\n\n",
            "data: {\"type\":\"response.incomplete\"}\n\n",
            "data: {\"type\":\"error\"}\n\n",
            "data: {\"type\":\"response.completed\"}\n",
            "data: {\"type\":\"response.function_call_arguments.delta\"}\n\n",
        ] {
            assert!(stream(Cursor::new(wire), |_| Ok(())).is_err());
        }
    }
    #[test]
    fn limits_fail_closed() {
        let mut out = Vec::new();
        let text = "x".repeat(MAX_EVENT);
        assert!(
            encode(
                "m",
                &[Message {
                    role: Role::User,
                    content: &text
                }],
                &mut out
            )
            .is_err()
        );
        assert!(out.is_empty());
        assert!(stream(Cursor::new(text), |_| panic!("oversized data delivered")).is_err());
    }
}

#[cfg(all(test, unix))]
mod model_listing_probe {
    use super::*;
    use crate::process::probe::snapshot;
    use std::{fmt::Write as _, hint::black_box, time::Instant};

    fn fixture(rows: usize, visible_every: usize, escaped: bool, late_invalid: bool) -> Vec<u8> {
        let mut wire = String::from("{\"models\":[");
        for i in 0..rows {
            if i != 0 {
                wire.push(',');
            }
            let visibility = if visible_every != 0 && i % visible_every == 0 {
                "list"
            } else {
                "hidden"
            };
            let name = if escaped {
                r#"Model\u0020Name \u00e9"#
            } else {
                "Model Name"
            };
            write!(wire, r#"{{"slug":"m{i:05}","display_name":"{name}","visibility":"{visibility}","extra":{{"n":{i}}}}}"#).unwrap();
        }
        if late_invalid {
            wire.push_str(r#",{"slug":"late","visibility":"list"}"#);
        }
        wire.push_str("],\"extra\":null}");
        assert!(wire.len() <= MAX_EVENT);
        wire.into_bytes()
    }

    fn reference_models(
        bytes: &[u8],
        mut visit: impl FnMut(&str, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        if bytes.len() > MAX_EVENT {
            return Err(invalid("model catalog exceeds budget"));
        }
        let c: Catalog<'_> =
            serde_json::from_slice(bytes).map_err(|_| invalid("invalid model catalog"))?;
        for m in c.models {
            if m.visibility == "list" && !m.slug.is_empty() {
                visit(&m.slug, &m.display_name)?;
            }
        }
        Ok(())
    }

    #[test]
    fn listing_matches_original_atomically() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<Model<'_>>(), 72);
            assert_eq!(std::mem::size_of::<ListedRow<'_>>(), 48);
        }
        fn compare(bytes: &[u8]) {
            for fail_after in [0, 1, 2, usize::MAX] {
                let run = |candidate: bool| {
                    let mut rows = Vec::new();
                    let callback = |slug: &str, name: &str| {
                        if rows.len() == fail_after {
                            return Err(io::Error::other("callback fault"));
                        }
                        rows.push((slug.to_owned(), name.to_owned()));
                        Ok(())
                    };
                    let r = if candidate {
                        models(bytes, callback)
                    } else {
                        reference_models(bytes, callback)
                    };
                    (r.map_err(|e| (e.kind(), e.to_string())), rows)
                };
                assert_eq!(run(false), run(true), "input length {}", bytes.len());
            }
        }
        for bytes in [
            r#"{"models":[]}"#,
            r#"{"models":[{"slug":"a","display_name":"A","visibility":"list"},{"slug":"x","display_name":"X","visibility":"hidden"},{"slug":"b","display_name":"B","visibility":"list"}]}"#,
            r#"{"models":[{"slug":"a","display_name":"A","visibility":"list"},{"slug":"a","display_name":"A2","visibility":"list"},{"slug":"","display_name":"","visibility":"list"}]}"#,
            r#"{"mo\u0064els":[{"slug":"\u006d","display_name":"\u004d","visibility":"l\u0069st"}],"extra":null}"#,
            r#"{"models":[["m","M","list"]]}"#,
            r#"[[["m","M","list"]]]"#,
            r#"{"models":[["m","M","list"],["x","X","hidden","extra"]]}"#,
            r#"{"models":[{"slug":"m","display_name":"M","visibility":"list"},{"slug":"x","visibility":"hidden"}]}"#,
            r#"{"models":[{"slug":"m","display_name":"M","visibility":"list"}],"models":[]}"#,
            r#"{"models":[{"slug":"m","slug":"n","display_name":"M","visibility":"list"}]}"#,
            r#"{"models":null}"#,
            r#"{"models":[["m","M","list"]]} trailing"#,
            r#"{"models":[["m","M","list"]],"extra":[1,]}"#,
            r#"{}"#,
            r#"[[],[]]"#,
            r#"{"models":[{"slug":"m","display_name":5,"visibility":"list"}]}"#,
        ] {
            compare(bytes.as_bytes());
        }
        for (rows, visible, escaped, bad) in [
            (16, 1, false, false),
            (16, 2, true, false),
            (16, 0, true, false),
            (128, 1, false, true),
            (128, 2, true, true),
        ] {
            let bytes = fixture(rows, visible, escaped, bad);
            compare(&bytes);
            for end in (0..bytes.len()).step_by(31) {
                compare(&bytes[..end]);
            }
        }
        compare(&vec![b' '; MAX_EVENT + 1]);
        compare(b"{\"models\":[[\"m\",\"M\",\"list\"]],\"extra\":\"\xff\"}");
    }

    #[test]
    #[ignore = "isolated model listing A/B"]
    fn listing_ab() {
        println!("model_row_bytes={}", std::mem::size_of::<Model<'_>>());
        for (rows, visible, escaped, bad) in [
            (0, 1, false, false),
            (1, 1, false, false),
            (16, 1, false, false),
            (128, 1, false, false),
            (128, 2, false, false),
            (128, 0, false, false),
            (1024, 1, false, false),
            (1024, 4, false, false),
            (4096, 0, false, false),
            (1024, 2, true, false),
            (1024, 1, true, true),
        ] {
            let bytes = fixture(rows, visible, escaped, bad);
            let op = || {
                let mut digest = 0xcbf29ce484222325u64;
                let mut n = 0usize;
                let r = models(black_box(&bytes), |slug, name| {
                    n += 1;
                    for &b in slug.as_bytes().iter().chain(name.as_bytes()) {
                        digest = (digest ^ u64::from(b)).wrapping_mul(0x100000001b3);
                    }
                    Ok(())
                });
                assert_eq!(r.is_err(), bad);
                if bad {
                    assert_eq!(n, 0);
                }
                black_box((digest, n))
            };
            let (digest, n) = op();
            let batch = if rows >= 1024 {
                8
            } else if rows >= 128 {
                32
            } else {
                128
            };
            let mut samples = [0u128; 101];
            let before = snapshot();
            for s in &mut samples {
                let start = Instant::now();
                for _ in 0..batch {
                    black_box(op());
                }
                *s = start.elapsed().as_nanos() / batch;
            }
            let after = snapshot();
            samples.sort_unstable();
            println!(
                "case={rows}-{visible}-{escaped}-{bad} p50={} p95={} p99={} alloc={} bytes={} wire={digest:016x}-{n} ops={}",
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
