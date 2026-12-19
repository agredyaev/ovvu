//! One bounded journal-backed JSON message projection for Responses and
//! Claude Messages. Envelope differences are outside the event hot loop.
use crate::{
    provider_wire::{Message, Role, Writer},
    runtime::Effort,
};
use serde::Serialize;
use std::io;

const MAX_EVENT: usize = crate::journal::MAX_PAYLOAD;
// Operation-local policy: cap complete recent pairs, including JSON escaping.
// The current prompt and fixed provider envelope have their own hard limits.
const RECENT_PAIRS: usize = 8;
const HISTORY_BYTES: usize = 16 * 1024;
const OMITTED: &str = "Older conversation turns are not in this request. If needed, use authorized memory tools when available or ask the user; do not assume missing facts.";

fn escaped_len(text: &str) -> usize {
    text.bytes()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 2,
            0..=31 => 6,
            _ => 1,
        })
        .sum()
}
fn invalid(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
#[derive(Clone, Copy)]
pub(crate) enum Format {
    Responses(Effort),
    #[cfg(all(unix, feature = "chatgpt-plan"))]
    ResponsesMemory(Effort, bool),
    #[cfg(all(unix, feature = "claude-api"))]
    Claude(u32),
}
impl Format {
    fn limit(self) -> usize {
        match self {
            #[cfg(all(unix, feature = "chatgpt-plan"))]
            Self::ResponsesMemory(..) => crate::chatgpt_memory::MAX_REQUEST,
            _ => MAX_EVENT,
        }
    }

    fn replay_error(self) -> &'static str {
        match self {
            Self::Responses(_) => "Responses request cannot encode",
            #[cfg(all(unix, feature = "chatgpt-plan"))]
            Self::ResponsesMemory(..) => "Responses memory request cannot encode",
            #[cfg(all(unix, feature = "claude-api"))]
            Self::Claude(_) => "Claude request cannot encode",
        }
    }
    fn encode_error(self) -> &'static str {
        match self {
            Self::Responses(_) => "Responses request exceeds budget or cannot encode",
            #[cfg(all(unix, feature = "chatgpt-plan"))]
            Self::ResponsesMemory(..) => "Responses memory request exceeds budget or cannot encode",
            #[cfg(all(unix, feature = "claude-api"))]
            Self::Claude(_) => "Claude request exceeds budget or cannot encode",
        }
    }
}

fn auto_route_note(text: &str) -> bool {
    let Some((route, class)) = text
        .strip_prefix("Auto ")
        .and_then(|note| note.rsplit_once(" / "))
    else {
        return false;
    };
    let Some((provider, model)) = route.split_once(" / ") else {
        return false;
    };
    matches!(provider, "chatgpt" | "claude")
        && matches!(class, "routine" | "analysis" | "tools" | "text")
        && crate::chatgpt_plan::valid_model_id(model)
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

struct CompletedPair {
    start: u64,
    end: u64,
    bytes: usize,
    has_reply: bool,
}

fn scan_history<const CHECK_REPLY: bool>(
    visit: &mut impl FnMut(
        &mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>,
    ) -> io::Result<u64>,
    mut terminal: impl FnMut(Option<CompletedPair>) -> io::Result<()>,
) -> io::Result<()> {
    use crate::{
        journal::Kind,
        runtime::{Phase, transition},
    };
    let mut active = None;
    let mut phase = Phase::Idle;
    visit(&mut |event| {
        phase = transition(phase, event.kind, event.text)?;
        match event.kind {
            Kind::TurnStarted => {
                active = Some((event.sequence, 80 + escaped_len(event.text), false));
            }
            Kind::TextDelta => {
                let (_, size, has_reply) = active
                    .as_mut()
                    .ok_or_else(|| invalid("invalid live history"))?;
                if *size <= HISTORY_BYTES {
                    *size = size.saturating_add(escaped_len(event.text));
                    if CHECK_REPLY {
                        *has_reply |= !event.text.trim().is_empty();
                    }
                }
            }
            Kind::TurnCompleted => {
                let (start, bytes, has_reply) = active
                    .take()
                    .ok_or_else(|| invalid("invalid live history"))?;
                terminal(Some(CompletedPair {
                    start,
                    end: event.sequence,
                    bytes,
                    has_reply,
                }))?;
            }
            Kind::TurnCancelled | Kind::TurnFailed | Kind::TurnAbandoned => {
                active = None;
                terminal(None)?;
            }
            Kind::CancelRequested
            | Kind::ToolRequested
            | Kind::ToolApproved
            | Kind::ToolDenied
            | Kind::ToolResult => {}
            Kind::Note if auto_route_note(event.text) => {}
            _ => return Err(invalid("not a supported live text journal")),
        }
        Ok(())
    })?;
    if active.is_some() || phase != Phase::Idle {
        return Err(invalid("conversation is unresolved"));
    }
    Ok(())
}

/// A nonempty reply from the immediately preceding turn will appear in the
/// bounded projection exactly when its complete pair fits the history budget.
pub(crate) fn previous_answer_visible(
    mut visit: impl FnMut(
        &mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>,
    ) -> io::Result<u64>,
) -> io::Result<bool> {
    let mut visible = false;
    scan_history::<true>(&mut visit, |pair| {
        visible = pair.is_some_and(|pair| pair.has_reply && pair.bytes <= HISTORY_BYTES);
        Ok(())
    })?;
    Ok(visible)
}

/// Encode one explicitly selected live text journal before dispatch.
/// The same locked visitor validates the entire history, then emits only
/// a bounded suffix of completed turns. No retained cache or index.
pub(crate) fn encode_history(
    model: &str,
    prompt: &str,
    format: Format,
    out: &mut Vec<u8>,
    mut visit: impl FnMut(
        &mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>,
    ) -> io::Result<u64>,
) -> io::Result<()> {
    out.clear();
    let mut recent = [(0u64, 0u64, 0usize); RECENT_PAIRS];
    let mut count = 0usize;
    scan_history::<false>(&mut visit, |pair| {
        if let Some(pair) = pair {
            recent[count % RECENT_PAIRS] = (pair.start, pair.end, pair.bytes);
            count = count
                .checked_add(1)
                .ok_or_else(|| invalid("history count overflow"))?;
        }
        Ok(())
    })?;
    let len = count.min(RECENT_PAIRS);
    if count > RECENT_PAIRS {
        recent.rotate_left(count % RECENT_PAIRS);
    }
    let mut left = HISTORY_BYTES;
    let mut first = len;
    while first > 0 && recent[first - 1].2 <= left {
        first -= 1;
        left -= recent[first].2;
    }
    let chosen = &recent[first..len];
    let omitted = count != chosen.len();
    encode_selected_history::<true>(
        model,
        prompt,
        (format, omitted),
        out,
        |emit| {
            let mut cursor = 0;
            visit(&mut |event| {
                while chosen.get(cursor).is_some_and(|p| event.sequence > p.1) {
                    cursor += 1;
                }
                if chosen.get(cursor).is_some_and(|p| event.sequence >= p.0) {
                    emit(event)?;
                }
                Ok(())
            })
        },
        |_| true,
        None,
    )?
    .finish(format)
}

// Independent full-history baseline used in matched tests.
#[cfg(test)]
fn encode_history_mode<const TOOLS: bool>(
    model: &str,
    prompt: &str,
    format: Format,
    out: &mut Vec<u8>,
    visit: impl FnMut(&mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>) -> io::Result<u64>,
) -> io::Result<()> {
    encode_history_projection::<TOOLS>(model, prompt, (format, false), out, visit)
}

#[cfg(test)]
fn encode_history_projection<const TOOLS: bool>(
    model: &str,
    prompt: &str,
    context: (Format, bool),
    out: &mut Vec<u8>,
    mut visit: impl FnMut(
        &mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>,
    ) -> io::Result<u64>,
) -> io::Result<()> {
    // At most 255 completed pairs plus the new user message. This is
    // operation-local replay metadata, not a retained history index.
    let mut starts = [u64::MAX; 255];
    match encode_selected_history::<TOOLS>(
        model,
        prompt,
        context,
        out,
        &mut visit,
        |_| true,
        Some(&mut starts),
    )? {
        Attempt::Complete => Ok(()),
        Attempt::Replay => replay_selected::<TOOLS>(model, prompt, context, out, visit, &starts),
    }
}

enum Attempt {
    Complete,
    Replay,
}
impl Attempt {
    fn finish(self, format: Format) -> io::Result<()> {
        match self {
            Self::Complete => Ok(()),
            Self::Replay => Err(invalid(format.replay_error())),
        }
    }
}

#[cfg(test)]
fn replay_selected<const TOOLS: bool>(
    model: &str,
    prompt: &str,
    context: (Format, bool),
    out: &mut Vec<u8>,
    visit: impl FnOnce(&mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    starts: &[u64; 255],
) -> io::Result<()> {
    let mut cursor = 0;
    encode_selected_history::<TOOLS>(
        model,
        prompt,
        context,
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
    .finish(context.0)
}

// Bound tentative expansion relative to raw bytes already admitted for
// this pair. Ordinary ASCII/Unicode and common escapes remain one-pass.
// Heavily escaped committed text gets one selected replay; discarded
// text never needs the rest encoded. The 1 MiB hard cap is unchanged.
fn pair_limit(speculative: bool, at: usize, raw: usize, limit: usize) -> usize {
    if speculative {
        (at + 2 * raw + 128).min(limit)
    } else {
        limit
    }
}

fn encode_selected_history<const TOOLS: bool>(
    model: &str,
    prompt: &str,
    context: (Format, bool),
    out: &mut Vec<u8>,
    visit: impl FnOnce(&mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    mut selected: impl FnMut(u64) -> bool,
    mut completed: Option<&mut [u64; 255]>,
) -> io::Result<Attempt> {
    use crate::journal::Kind;
    use io::Write;

    let (format, omitted) = context;
    let limit = format.limit();
    out.clear();
    let speculative = completed.is_some();
    let result = (|| {
        let valid_model = !model.is_empty() && model.len() <= 256;
        let mut wire_ok = valid_model
            && (|| -> io::Result<()> {
                let mut w = Writer(out, limit);
                w.write_all(b"{\"model\":")?;
                serde_json::to_writer(&mut w, model).map_err(io::Error::other)?;
                match format {
                    Format::Responses(_) => {
                        w.write_all(b",\"input\":[")?;
                        if omitted {
                            serde_json::to_writer(
                                &mut w,
                                &Message {
                                    role: Role::Developer,
                                    content: OMITTED,
                                },
                            )
                            .map_err(io::Error::other)?;
                            w.write_all(b",")?;
                        }
                        Ok(())
                    }
                    #[cfg(all(unix, feature = "chatgpt-plan"))]
                    Format::ResponsesMemory(effort, agent) => {
                        if effort != Effort::Auto {
                            w.write_all(b",\"reasoning\":{\"effort\":")?;
                            serde_json::to_writer(&mut w, effort.label())
                                .map_err(io::Error::other)?;
                            w.write_all(b"}")?;
                        }
                        w.write_all(b",\"input\":[")?;
                        serde_json::to_writer(
                            &mut w,
                            &Message {
                                role: Role::Developer,
                                content: crate::chatgpt_memory::INSTRUCTIONS,
                            },
                        )
                        .map_err(io::Error::other)?;
                        w.write_all(b",")?;
                        if omitted {
                            serde_json::to_writer(
                                &mut w,
                                &Message {
                                    role: Role::Developer,
                                    content: OMITTED,
                                },
                            )
                            .map_err(io::Error::other)?;
                            w.write_all(b",")?;
                        }
                        if agent {
                            serde_json::to_writer(
                                &mut w,
                                &Message {
                                    role: Role::Developer,
                                    content: crate::chatgpt_memory::AGENT_INSTRUCTIONS,
                                },
                            )
                            .map_err(io::Error::other)?;
                            w.write_all(b",")?;
                        }
                        Ok(())
                    }
                    #[cfg(all(unix, feature = "claude-api"))]
                    Format::Claude(max_tokens) => {
                        w.write_all(b",\"max_tokens\":")?;
                        serde_json::to_writer(&mut w, &max_tokens).map_err(io::Error::other)?;
                        if omitted {
                            w.write_all(b",\"system\":")?;
                            serde_json::to_writer(&mut w, OMITTED).map_err(io::Error::other)?;
                        }
                        w.write_all(b",\"messages\":[")
                    }
                }
            })()
            .is_ok();
        let mut messages = 0usize;
        let mut bytes = 0usize;
        // Byte cursor, raw cursor, prior encoding status, and start sequence.
        let mut pair = None;
        let mut phase = crate::runtime::Phase::Idle;
        visit(&mut |event| {
            if TOOLS {
                phase = crate::runtime::transition(phase, event.kind, event.text)?;
            }
            match event.kind {
                Kind::TurnStarted if pair.is_none() => {
                    if messages >= 512 || event.text.len() > limit.saturating_sub(bytes) {
                        return Err(invalid("conversation input exceeds budget"));
                    }
                    let at = out.len();
                    pair = Some((at, bytes, wire_ok, event.sequence));
                    bytes += event.text.len();
                    wire_ok &= selected(event.sequence);
                    if wire_ok {
                        wire_ok = (|| -> io::Result<()> {
                            let mut w =
                                Writer(out, pair_limit(speculative, at, event.text.len(), limit));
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
                    if event.text.len() > limit.saturating_sub(bytes) {
                        return Err(invalid("conversation input exceeds budget"));
                    }
                    bytes += event.text.len();
                    if wire_ok {
                        wire_ok = event
                            .text
                            .serialize(&mut serde_json::Serializer::with_formatter(
                                Writer(out, pair_limit(speculative, at, bytes - raw, limit)),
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
                        wire_ok = Writer(out, limit).write_all(b"\"},").is_ok();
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
                Kind::ToolRequested | Kind::ToolApproved | Kind::ToolDenied | Kind::ToolResult
                    if TOOLS && pair.is_some() => {}
                Kind::Note if pair.is_none() && auto_route_note(event.text) => {}
                _ => return Err(invalid("not a supported live text journal")),
            }
            Ok(())
        })?;
        if pair.is_some() || prompt.len() > limit.saturating_sub(bytes) || messages >= 512 {
            return Err(invalid(
                "conversation input exceeds budget or is unresolved",
            ));
        }
        if !wire_ok {
            if speculative && valid_model {
                return Ok(Attempt::Replay);
            }
            return Err(invalid(format.encode_error()));
        }
        let mut w = Writer(out, limit);
        serde_json::to_writer(
            &mut w,
            &Message {
                role: Role::User,
                content: prompt,
            },
        )
        .map_err(io::Error::other)?;
        match format {
            Format::Responses(effort) => {
                w.write_all(b"],\"store\":false,\"stream\":true")?;
                if effort != Effort::Auto {
                    w.write_all(b",\"reasoning\":{\"effort\":")?;
                    serde_json::to_writer(&mut w, effort.label()).map_err(io::Error::other)?;
                    w.write_all(b"}")?;
                }
            }
            #[cfg(all(unix, feature = "chatgpt-plan"))]
            Format::ResponsesMemory(_, agent) => {
                crate::chatgpt_memory::write_suffix(&mut w, agent)?;
                return Ok(Attempt::Complete);
            }
            #[cfg(all(unix, feature = "claude-api"))]
            Format::Claude(_) => w.write_all(b"],\"stream\":true")?,
        }
        w.write_all(b"}")?;
        Ok(Attempt::Complete)
    })();
    if !matches!(result, Ok(Attempt::Complete)) {
        out.clear();
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        journal::{Event, Kind},
        process::probe::snapshot,
    };
    use std::{hint::black_box, time::Instant};

    fn fixture(
        turns: usize,
        deltas: usize,
        visit: &mut dyn FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<u64> {
        let mut sequence = 0;
        for _ in 0..turns {
            for (kind, text) in std::iter::once((Kind::TurnStarted, "fixture user"))
                .chain(std::iter::repeat_n(
                    (
                        Kind::TextDelta,
                        "ordinary text with \u{0444} and \\\" escaped\n",
                    ),
                    deltas,
                ))
                .chain(std::iter::once((Kind::TurnCompleted, "stats/1 120 10 20")))
            {
                visit(Event {
                    sequence,
                    timestamp_ms: sequence,
                    kind,
                    text,
                })?;
                sequence += 1;
            }
        }
        Ok(sequence)
    }
    #[test]
    #[ignore = "matched old text-only history projection versus tool-aware validation"]
    fn tool_history_ab() {
        for (turns, deltas, loops) in [(0, 0, 512), (8, 16, 128), (64, 16, 32)] {
            let mut rows = [[0u128; 51]; 2];
            let mut counts = [(0u64, 0u64); 2];
            let [a, b] = &mut rows;
            for (round, (a, b)) in a.iter_mut().zip(b).enumerate() {
                let pair = [a, b];
                let mut evidence = [Vec::new(), Vec::new()];
                for arm in [round % 2, 1 - round % 2] {
                    let before = snapshot();
                    let t = Instant::now();
                    let wire = &mut evidence[arm];
                    for _ in 0..loops {
                        if arm == 0 {
                            encode_history_mode::<false>(
                                "fixture",
                                "next",
                                Format::Responses(Effort::High),
                                wire,
                                |v| fixture(turns, deltas, v),
                            )
                            .unwrap();
                        } else {
                            encode_history_mode::<true>(
                                "fixture",
                                "next",
                                Format::Responses(Effort::High),
                                wire,
                                |v| fixture(turns, deltas, v),
                            )
                            .unwrap();
                        }
                        black_box(&wire);
                    }
                    *pair[arm] = t.elapsed().as_nanos() / loops;
                    let after = snapshot();
                    counts[arm].0 += after.0 - before.0;
                    counts[arm].1 += after.1 - before.1;
                }
                assert_eq!(evidence[0], evidence[1]);
            }
            for (arm, samples) in rows.iter_mut().enumerate() {
                samples.sort_unstable();
                println!(
                    "C-history turns={turns} deltas={deltas} arm={arm} p50_ns={} p95_ns={} alloc={} bytes={} ops={}",
                    samples[25],
                    samples[48],
                    counts[arm].0,
                    counts[arm].1,
                    51 * loops
                );
            }
        }
    }

    fn numbered(
        turns: usize,
        delta: &str,
        visit: &mut dyn FnMut(Event<'_>) -> io::Result<()>,
    ) -> io::Result<u64> {
        let mut seq = 0;
        for i in 0..turns {
            let question = format!("question-{i}");
            for (kind, text) in [
                (Kind::TurnStarted, question.as_str()),
                (Kind::TextDelta, delta),
                (Kind::TurnCompleted, ""),
            ] {
                visit(Event {
                    sequence: seq,
                    timestamp_ms: seq,
                    kind,
                    text,
                })?;
                seq += 1;
            }
        }
        Ok(seq)
    }

    #[test]
    fn bounded_context_preserves_recent_pairs_and_prompt() {
        let mut wire = Vec::new();
        for turns in [0, 1, 8, 9, 64, 255, 256, 512] {
            encode_history(
                "fixture",
                "next",
                Format::Responses(Effort::Auto),
                &mut wire,
                |v| numbered(turns, "answer", v),
            )
            .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&wire).unwrap();
            let messages = value["input"].as_array().unwrap();
            let start = usize::from(turns > RECENT_PAIRS);
            assert_eq!(messages.len(), start + 2 * turns.min(RECENT_PAIRS) + 1);
            if start == 1 {
                assert_eq!(messages[0]["content"], OMITTED);
            }
            for (i, pair) in messages[start..messages.len() - 1]
                .as_chunks::<2>()
                .0
                .iter()
                .enumerate()
            {
                assert_eq!(
                    pair[0]["content"],
                    format!("question-{}", turns.saturating_sub(RECENT_PAIRS) + i)
                );
                assert_eq!(pair[1]["content"], "answer");
            }
            assert_eq!(messages.last().unwrap()["content"], "next");
        }
    }

    #[test]
    fn bounded_context_escaped_budget_and_full_validation() {
        let mut wire = Vec::new();
        let delta = "\u{0000}".repeat(600);
        // 600 control characters serialize to 3600 bytes, so four fit.
        encode_history(
            "fixture",
            "next",
            Format::Responses(Effort::Auto),
            &mut wire,
            |v| numbered(12, &delta, v),
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        let messages = value["input"].as_array().unwrap();
        assert_eq!(messages.len(), 10);
        assert!(wire.len() < HISTORY_BYTES + 512);
        assert_eq!(messages[1]["content"], "question-8");
        assert_eq!(messages[2]["content"], delta);
        let invalid = |v: &mut dyn FnMut(Event<'_>) -> io::Result<()>| {
            v(Event {
                sequence: 0,
                timestamp_ms: 0,
                kind: Kind::ToolResult,
                text: "invalid prefix",
            })?;
            numbered(40, "answer", v)
        };
        assert!(
            encode_history(
                "fixture",
                "next",
                Format::Responses(Effort::Auto),
                &mut wire,
                invalid
            )
            .is_err()
        );
        assert!(wire.is_empty());
    }

    #[test]
    #[ignore = "matched full history versus bounded recent window (synthetic)"]
    fn bounded_context_ab() {
        for (turns, loops) in [(1, 512u128), (8, 128), (64, 64), (255, 16)] {
            let mut rows = [[0u128; 31]; 2];
            let mut bytes = [0; 2];
            let mut alloc = [(0u64, 0u64); 2];
            let [a, b] = &mut rows;
            for (round, (a, b)) in a.iter_mut().zip(b.iter_mut()).enumerate() {
                let pair = [a, b];
                for arm in [round % 2, 1 - round % 2] {
                    let mut wire = Vec::new();
                    let before = snapshot();
                    let t = Instant::now();
                    for _ in 0..loops {
                        let visit =
                            |v: &mut dyn FnMut(Event<'_>) -> io::Result<()>| fixture(turns, 16, v);
                        if arm == 0 {
                            encode_history_mode::<true>(
                                "fixture",
                                "next",
                                Format::Responses(Effort::Auto),
                                &mut wire,
                                visit,
                            )
                            .unwrap();
                        } else {
                            encode_history(
                                "fixture",
                                "next",
                                Format::Responses(Effort::Auto),
                                &mut wire,
                                visit,
                            )
                            .unwrap();
                        }
                        black_box(&wire);
                    }
                    *pair[arm] = t.elapsed().as_nanos() / loops;
                    let after = snapshot();
                    alloc[arm].0 += after.0 - before.0;
                    alloc[arm].1 += after.1 - before.1;
                    bytes[arm] = wire.len();
                }
            }
            for arm in 0..2 {
                rows[arm].sort_unstable();
                println!(
                    "window turns={turns} arm={arm} wire={} p50_ns={} p95_ns={} alloc={} alloc_bytes={} ops={}",
                    bytes[arm],
                    rows[arm][15],
                    rows[arm][29],
                    alloc[arm].0,
                    alloc[arm].1,
                    loops * 31
                );
            }
        }
    }

    #[test]
    fn tool_metadata_is_not_transmitted_and_invalid_order_rejected() {
        let mut wire = Vec::new();
        let events = [
            (Kind::TurnStarted, "old question"),
            (Kind::ToolRequested, "secret query"),
            (Kind::ToolApproved, ""),
            (Kind::ToolResult, "secret local data"),
            (Kind::TextDelta, "old answer"),
            (Kind::TurnCompleted, ""),
        ];
        let project = |events: &[(Kind, &str)], wire: &mut Vec<u8>| {
            encode_history(
                "fixture",
                "next",
                Format::Responses(Effort::Auto),
                wire,
                |v| {
                    for (i, &(kind, text)) in events.iter().enumerate() {
                        v(Event {
                            sequence: i as u64,
                            timestamp_ms: i as u64,
                            kind,
                            text,
                        })?;
                    }
                    Ok(events.len() as u64)
                },
            )
        };
        project(&events, &mut wire).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        assert_eq!(
            value["input"],
            serde_json::json!([{"role":"user","content":"old question"},{"role":"assistant","content":"old answer"},{"role":"user","content":"next"}])
        );
        let mut bad = events;
        bad.swap(2, 3);
        assert!(project(&bad, &mut wire).is_err());
        assert!(wire.is_empty());
    }
}
