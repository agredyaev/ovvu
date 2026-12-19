//! Experimental, offline Quick text codec. No endpoints, login, device
//! identity, credentials or WebSocket transport. The chat envelope is an
//! unofficial observation, not a supported AWS API. Fail closed.
//! AWS binary framing: <https://smithy.io/2.0/aws/amazon-eventstream.html>
use crate::{journal::MAX_PAYLOAD, wire::crc32};
use base64::{Engine as _, engine::general_purpose::STANDARD, write::EncoderWriter};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    borrow::Cow,
    io::{self, Write},
};

// Conservative candidate budget for the complete inner JSON, including
// metadata and escaping; unofficial observations, not a certified limit.
const MAX_PROMPT: usize = 60 * 1024;
const MAX_HEADERS: usize = 128 * 1024;

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Fast,
    Balanced,
    Smart,
}

#[derive(Serialize)]
struct Message<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    payload: Prompt<'a>,
}

#[derive(Serialize)]
struct Prompt<'a> {
    thread_id: &'a str,
    message_id: &'a str,
    text: &'a str,
    agent_mode: Mode,
    user_timezone: &'a str,
    user_locale: &'a str,
}

fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn label(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_graphic())
}

// Enforce the serialized inner JSON limit before base64 allocation/growth.
// No second JSON buffer or silent history truncation.
struct Budget<W> {
    inner: W,
    left: usize,
}
impl<W: Write> Write for Budget<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.left {
            return Err(invalid("Quick serialized prompt exceeds budget"));
        }
        let n = self.inner.write(data)?;
        self.left -= n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Encodes the candidate text-only message for an already admitted session.
/// IDs must be supplied by the session owner. This does not open a session
/// or authorize a request. One reusable wire buffer; no intermediate JSON.
pub fn encode_text(
    out: &mut Vec<u8>,
    thread_id: &str,
    message_id: &str,
    text: &str,
    mode: Mode,
    timezone: &str,
    locale: &str,
) -> io::Result<()> {
    out.clear();
    if !uuid(thread_id)
        || !uuid(message_id)
        || thread_id == message_id
        || text.is_empty()
        || text.len() > MAX_PROMPT
        || !label(timezone)
        || !label(locale)
    {
        return Err(invalid("invalid Quick text request"));
    }
    let message = Message {
        kind: "user_message",
        payload: Prompt {
            thread_id,
            message_id,
            text,
            agent_mode: mode,
            user_timezone: timezone,
            user_locale: locale,
        },
    };
    let result = (|| {
        out.extend_from_slice(br#"{"eventType":"rawInputEvent","payload":{"payload":""#);
        {
            let mut writer = EncoderWriter::new(&mut *out, &STANDARD);
            serde_json::to_writer(
                Budget {
                    inner: &mut writer,
                    left: MAX_PROMPT,
                },
                &message,
            )
            .map_err(|_| invalid("Quick request encoding failed or exceeded budget"))?;
            writer.finish()?;
        }
        out.extend_from_slice(br#""}}"#);
        if out.len() > MAX_PAYLOAD {
            return Err(invalid("Quick request exceeds wire budget"));
        }
        Ok(())
    })();
    if result.is_err() {
        out.clear();
    }
    result
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    let (a, b) = input
        .split_at_checked(n)
        .ok_or_else(|| invalid("truncated EventStream field"))?;
    *input = b;
    Ok(a)
}

fn u32be(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().expect("checked four-byte field"))
}

/// Validate supported AWS header encodings and require an explicit event
/// message type. Other headers never confer authority.
fn event_headers(mut headers: &[u8]) -> io::Result<()> {
    let mut message_type = None;
    while !headers.is_empty() {
        let n = usize::from(take(&mut headers, 1)?[0]);
        if n == 0 {
            return Err(invalid("empty EventStream header name"));
        }
        let name = std::str::from_utf8(take(&mut headers, n)?)
            .map_err(|_| invalid("invalid EventStream header name"))?;
        let kind = take(&mut headers, 1)?[0];
        let size = match kind {
            0 | 1 => 0,
            2 => 1,
            3 => 2,
            4 => 4,
            5 | 8 => 8,
            6 | 7 => {
                let b = take(&mut headers, 2)?;
                usize::from(u16::from_be_bytes([b[0], b[1]]))
            }
            9 => 16,
            _ => return Err(invalid("unknown EventStream header type")),
        };
        let value = take(&mut headers, size)?;
        if kind == 7 {
            std::str::from_utf8(value).map_err(|_| invalid("invalid EventStream string header"))?;
        }
        if name == ":message-type" && (kind != 7 || message_type.replace(value).is_some()) {
            return Err(invalid("invalid EventStream message type"));
        }
    }
    if message_type != Some(b"event".as_slice()) {
        return Err(invalid("non-event or missing EventStream message type"));
    }
    Ok(())
}

/// One complete frame, borrowed directly from the received binary message.
/// Validate both CRCs before exposing payload. Never scan for a new frame
/// after corruption. Partial records are rejected by this message boundary.
fn frame<'a>(input: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let prelude = input
        .get(..12)
        .ok_or_else(|| invalid("truncated EventStream prelude"))?;
    if crc32(&prelude[..8], b"") != u32be(&prelude[8..]) {
        return Err(invalid("EventStream prelude CRC mismatch"));
    }
    let total = u32be(&prelude[..4]) as usize;
    let headers = u32be(&prelude[4..8]) as usize;
    if !(16..=MAX_PAYLOAD).contains(&total) || headers > MAX_HEADERS || headers > total - 16 {
        return Err(invalid("invalid EventStream lengths"));
    }
    let bytes = take(input, total)?;
    if crc32(&bytes[..total - 4], b"") != u32be(&bytes[total - 4..]) {
        return Err(invalid("EventStream message CRC mismatch"));
    }
    event_headers(&bytes[12..12 + headers])?;
    Ok(&bytes[12 + headers..total - 4])
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    payload: &'a RawValue,
}

fn decode_envelope(body: &[u8], scratch: &mut Vec<u8>) -> io::Result<()> {
    let outer: Envelope<'_> =
        serde_json::from_slice(body).map_err(|_| invalid("invalid Quick envelope"))?;
    let encoded = if outer.payload.get().starts_with('{') {
        let nested: Envelope<'_> = serde_json::from_str(outer.payload.get())
            .map_err(|_| invalid("invalid nested Quick envelope"))?;
        nested.payload
    } else {
        outer.payload
    };
    // Standard base64 is ASCII and never needs JSON escapes.
    let encoded: &str =
        serde_json::from_str(encoded.get()).map_err(|_| invalid("invalid Quick base64 string"))?;
    scratch.clear();
    STANDARD
        .decode_vec(encoded, scratch)
        .map_err(|_| invalid("invalid Quick base64"))?;
    Ok(())
}

#[derive(Deserialize)]
struct Inner<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Delta<'a> {
    #[serde(borrow)]
    delta: Cow<'a, str>,
}

#[derive(Deserialize)]
struct Usage<'a> {
    #[serde(borrow)]
    resolved_model_id: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct Completion<'a> {
    #[serde(default)]
    continuation_expected: bool,
    #[serde(default, borrow)]
    tool_calls: Option<&'a RawValue>,
}

fn text_completion(payload: Option<&RawValue>) -> io::Result<()> {
    // Older synthetic fixtures have no payload. An explicit object may
    // announce another model segment or tools; neither is a text terminal.
    let Some(payload) = payload else {
        return Ok(());
    };
    let status: Completion<'_> = serde_json::from_str(payload.get())
        .map_err(|_| invalid("invalid Quick completion payload"))?;
    if status.continuation_expected
        || status.tool_calls.is_some_and(|calls| {
            serde_json::from_str::<[serde::de::IgnoredAny; 0]>(calls.get()).is_err()
        })
    {
        return Err(invalid("Quick completion is not a text-only terminal"));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum Turn {
    #[default]
    AwaitingStart,
    Started,
    Text,
    Complete,
    Failed,
}

pub enum Event<'a> {
    Text(&'a str),
    ResolvedModel(&'a str),
}

impl Turn {
    /// Accept a complete binary WebSocket message containing one or more
    /// AWS records. Transport fragmentation must be assembled by the
    /// caller. The caller owns a single reusable base64 decode buffer.
    /// Completion is visible only after the whole message validates.
    pub fn consume(
        &mut self,
        mut bytes: &[u8],
        scratch: &mut Vec<u8>,
        mut emit: impl FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        scratch.clear();
        let result = (|| {
            if *self == Self::Failed || bytes.is_empty() || bytes.len() > MAX_PAYLOAD {
                return Err(invalid("invalid Quick binary message"));
            }
            while !bytes.is_empty() {
                decode_envelope(frame(&mut bytes)?, scratch)?;
                self.event(scratch, &mut emit)?;
            }
            Ok(())
        })();
        scratch.clear();
        if result.is_err() {
            *self = Self::Failed;
        }
        result
    }

    fn event(
        &mut self,
        bytes: &[u8],
        emit: &mut impl FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        let event: Inner<'_> =
            serde_json::from_slice(bytes).map_err(|_| invalid("invalid Quick inner event"))?;
        let active = matches!(self, Self::Started | Self::Text);
        match event.kind {
            "message_start" if *self == Self::AwaitingStart => *self = Self::Started,
            "text_delta" if active => {
                let delta: Delta<'_> = serde_json::from_str(
                    event
                        .payload
                        .ok_or_else(|| invalid("missing text payload"))?
                        .get(),
                )
                .map_err(|_| invalid("invalid text delta"))?;
                if !delta.delta.is_empty() {
                    emit(Event::Text(&delta.delta))?;
                    *self = Self::Text;
                }
            }
            "thinking_delta" if active => {}
            "turn_usage" if active => {
                let usage: Usage<'_> = serde_json::from_str(
                    event
                        .payload
                        .ok_or_else(|| invalid("missing usage payload"))?
                        .get(),
                )
                .map_err(|_| invalid("invalid usage payload"))?;
                if let Some(model) = usage.resolved_model_id {
                    if model.is_empty()
                        || model.len() > 512
                        || !model.bytes().all(|b| b.is_ascii_graphic())
                    {
                        return Err(invalid("invalid resolved model label"));
                    }
                    emit(Event::ResolvedModel(&model))?;
                }
            }
            "message_complete" if *self == Self::Text => {
                text_completion(event.payload)?;
                *self = Self::Complete;
            }
            "keepalive" => {}
            // Text-only candidate: no remote/local tools, attachments,
            // session setup, unknown events, errors or guardrail recovery.
            _ => return Err(invalid("unsupported or out-of-order Quick event")),
        }
        Ok(())
    }

    /// EOF or disconnect is not a successful completion.
    pub fn finish(self) -> io::Result<()> {
        if self == Self::Complete {
            Ok(())
        } else {
            Err(invalid("Quick turn not completed"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn framed(body: &[u8], message_type: &[u8]) -> Vec<u8> {
        let mut h = vec![13];
        h.extend_from_slice(b":message-type");
        h.push(7);
        h.extend_from_slice(&(message_type.len() as u16).to_be_bytes());
        h.extend_from_slice(message_type);
        let mut b = Vec::new();
        b.extend_from_slice(&((16 + h.len() + body.len()) as u32).to_be_bytes());
        b.extend_from_slice(&(h.len() as u32).to_be_bytes());
        b.extend_from_slice(&crc32(&b, b"").to_be_bytes());
        b.extend_from_slice(&h);
        b.extend_from_slice(body);
        b.extend_from_slice(&crc32(&b, b"").to_be_bytes());
        b
    }

    fn event(kind: &str, payload: Value, nested: bool) -> Vec<u8> {
        let encoded = STANDARD.encode(json!({"type":kind,"payload":payload}).to_string());
        let outer = if nested {
            json!({"eventType":"example","payload":{"payload":encoded}})
        } else {
            json!({"payload":encoded})
        };
        framed(outer.to_string().as_bytes(), b"event")
    }

    fn consume(turn: &mut Turn, data: &[u8]) -> io::Result<()> {
        turn.consume(data, &mut Vec::new(), |_| Ok(()))
    }

    #[test]
    fn text_request_encodes_unicode_and_mode_without_intermediate_json() {
        let mut out = vec![0; 20];
        let thread = "11223344-5566-7788-99aa-bbccddeeff00";
        let message = "00112233-4455-6677-8899-aabbccddeeff";
        encode_text(
            &mut out,
            thread,
            message,
            "hola \"ñ\"\n中",
            Mode::Smart,
            "Europe/Madrid",
            "es-ES",
        )
        .unwrap();
        let mut decoded = Vec::new();
        decode_envelope(&out, &mut decoded).unwrap();
        let inner: Value = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(inner["type"], "user_message");
        assert_eq!(inner["payload"]["thread_id"], thread);
        assert_eq!(inner["payload"]["message_id"], message);
        assert_eq!(inner["payload"]["agent_mode"], "smart");
        assert_eq!(inner["payload"]["text"], "hola \"ñ\"\n中");
        assert!(
            encode_text(
                &mut out,
                thread,
                thread,
                "x",
                Mode::Fast,
                "Europe/Madrid",
                "es-ES"
            )
            .is_err()
        );
        assert!(out.is_empty());
        assert!(
            encode_text(
                &mut out,
                thread,
                message,
                &"x".repeat(MAX_PROMPT + 1),
                Mode::Balanced,
                "Europe/Madrid",
                "es-ES"
            )
            .is_err()
        );
        assert!(out.is_empty());
        assert!(
            encode_text(
                &mut out,
                thread,
                message,
                &"\0".repeat(MAX_PROMPT / 2),
                Mode::Fast,
                "Europe/Madrid",
                "es-ES",
            )
            .is_err()
        );
        assert!(out.is_empty());

        // Compute exact metadata overhead; test one byte below/at/above
        // the complete serialized request boundary, not a raw text limit.
        encode_text(
            &mut out,
            thread,
            message,
            "x",
            Mode::Fast,
            "Europe/Madrid",
            "es-ES",
        )
        .unwrap();
        decode_envelope(&out, &mut decoded).unwrap();
        let overhead = decoded.len() - 1;
        for n in [MAX_PROMPT - overhead - 1, MAX_PROMPT - overhead] {
            encode_text(
                &mut out,
                thread,
                message,
                &"x".repeat(n),
                Mode::Fast,
                "Europe/Madrid",
                "es-ES",
            )
            .unwrap();
            decode_envelope(&out, &mut decoded).unwrap();
            assert_eq!(decoded.len(), n + overhead);
        }
        assert!(
            encode_text(
                &mut out,
                thread,
                message,
                &"x".repeat(MAX_PROMPT - overhead + 1),
                Mode::Fast,
                "Europe/Madrid",
                "es-ES"
            )
            .is_err()
        );
        assert!(out.is_empty());
    }

    #[test]
    fn text_turn_multiple_frames_and_borrowed_callbacks() {
        let mut frames = event("message_start", Value::Null, false);
        frames.extend(event(
            "thinking_delta",
            json!({"delta":"not displayed"}),
            false,
        ));
        frames.extend(event("text_delta", json!({"delta":"Hi "}), false));
        frames.extend(event("text_delta", json!({"delta":"ñ\n中"}), true));
        frames.extend(event(
            "turn_usage",
            json!({"resolved_model_id":"model.example"}),
            false,
        ));
        frames.extend(event("message_complete", Value::Null, false));
        frames.extend(event("keepalive", Value::Null, false));
        let mut turn = Turn::default();
        let mut scratch = Vec::new();
        let mut text = String::new();
        let mut model = String::new();
        turn.consume(&frames, &mut scratch, |e| {
            match e {
                Event::Text(v) => text.push_str(v),
                Event::ResolvedModel(v) => model.push_str(v),
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(text, "Hi ñ\n中");
        assert_eq!(model, "model.example");
        assert_eq!(turn, Turn::Complete);
        assert!(turn.finish().is_ok());
        assert!(scratch.is_empty());
        assert_eq!(std::mem::size_of::<Turn>(), 1);
    }

    #[test]
    fn crc_and_truncation_fail_closed() {
        let bytes = event("message_start", Value::Null, false);
        for n in 0..bytes.len() {
            let mut turn = Turn::default();
            assert!(consume(&mut turn, &bytes[..n]).is_err(), "prefix {n}");
            assert_eq!(turn, Turn::Failed);
        }
        for i in 0..bytes.len() {
            let mut corrupt = bytes.clone();
            corrupt[i] ^= 1;
            let mut turn = Turn::default();
            assert!(consume(&mut turn, &corrupt).is_err(), "corruption {i}");
            assert_eq!(turn, Turn::Failed);
        }
        let mut turn = Turn::default();
        assert!(consume(&mut turn, &framed(b"{}", b"exception")).is_err());
    }

    #[test]
    fn valid_crc_does_not_authorize_malformed_header_or_lengths() {
        let good = event("message_start", Value::Null, false);
        for (offset, value) in [(0, 15u32), (0, (MAX_PAYLOAD + 1) as u32), (4, u32::MAX)] {
            let mut bad = good.clone();
            bad[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
            let crc = crc32(&bad[..8], b"");
            bad[8..12].copy_from_slice(&crc.to_be_bytes());
            let end = bad.len() - 4;
            let crc = crc32(&bad[..end], b"");
            bad[end..].copy_from_slice(&crc.to_be_bytes());
            let mut turn = Turn::default();
            assert!(consume(&mut turn, &bad).is_err());
            assert_eq!(turn, Turn::Failed);
        }
        let mut bad = good.clone();
        bad[12] = 255; // header name extends beyond header section
        let end = bad.len() - 4;
        let crc = crc32(&bad[..end], b"");
        bad[end..].copy_from_slice(&crc.to_be_bytes());
        assert!(consume(&mut Turn::default(), &bad).is_err());
        assert!(event_headers(b"").is_err());
        let header = b"\x0d:message-type\x07\x00\x05event";
        let mut duplicate = header.to_vec();
        duplicate.extend_from_slice(header);
        assert!(event_headers(&duplicate).is_err());
    }

    #[test]
    fn rejects_incomplete_duplicate_or_unsupported_turns() {
        let start = event("message_start", Value::Null, false);
        let delta = event("text_delta", json!({"delta":"x"}), false);
        let complete = event("message_complete", Value::Null, false);
        let mut turn = Turn::default();
        assert!(consume(&mut turn, &delta).is_err());
        assert!(consume(&mut turn, &start).is_err());
        for kind in ["tool_start", "error", "guardrail_blocked", "unknown"] {
            let mut turn = Turn::default();
            consume(&mut turn, &start).unwrap();
            assert!(consume(&mut turn, &event(kind, Value::Null, false)).is_err());
            assert!(turn.finish().is_err());
        }
        let mut turn = Turn::default();
        consume(&mut turn, &start).unwrap();
        assert!(turn.finish().is_err());
        assert!(consume(&mut turn, &complete).is_err());
        let mut turn = Turn::default();
        consume(&mut turn, &start).unwrap();
        consume(&mut turn, &delta).unwrap();
        assert!(turn.finish().is_err());
        let mut bad = complete.clone();
        bad.push(0);
        assert!(consume(&mut turn, &bad).is_err());
        assert!(turn.finish().is_err());
        let mut turn = Turn::default();
        consume(&mut turn, &start).unwrap();
        consume(&mut turn, &delta).unwrap();
        consume(&mut turn, &complete).unwrap();
        assert!(consume(&mut turn, &complete).is_err());
    }

    #[test]
    fn completion_with_continuation_or_tools_cannot_succeed() {
        for payload in [
            json!({"continuation_expected":true}),
            json!({"tool_calls":[{"id":"call"}]}),
            json!({"continuation_expected":"false"}),
            json!({"tool_calls":{}}),
            json!({"tool_calls":[null]}),
            json!("invalid"),
        ] {
            let mut turn = Turn::default();
            consume(&mut turn, &event("message_start", Value::Null, false)).unwrap();
            consume(&mut turn, &event("text_delta", json!({"delta":"x"}), false)).unwrap();
            assert!(consume(&mut turn, &event("message_complete", payload, false)).is_err());
            assert_eq!(turn, Turn::Failed);
            assert!(turn.finish().is_err());
        }
        let mut turn = Turn::default();
        consume(&mut turn, &event("message_start", Value::Null, false)).unwrap();
        consume(&mut turn, &event("text_delta", json!({"delta":"x"}), false)).unwrap();
        consume(
            &mut turn,
            &event(
                "message_complete",
                json!({"continuation_expected":false,"tool_calls":[]}),
                false,
            ),
        )
        .unwrap();
        assert!(turn.finish().is_ok());
    }

    #[test]
    fn malformed_payload_and_callback_failure_poison_turn() {
        for body in [
            b"{}".as_slice(),
            b"{\"payload\":\"?\"}",
            b"{\"payload\":\"eA==\"}",
        ] {
            let mut turn = Turn::default();
            assert!(consume(&mut turn, &framed(body, b"event")).is_err());
        }
        let mut turn = Turn::default();
        consume(&mut turn, &event("message_start", Value::Null, false)).unwrap();
        let mut scratch = Vec::new();
        assert!(
            turn.consume(
                &event("text_delta", json!({"delta":"x"}), false),
                &mut scratch,
                |_| Err(io::Error::other("sink failed"))
            )
            .is_err()
        );
        assert_eq!(turn, Turn::Failed);
        assert!(scratch.is_empty());
    }
}
