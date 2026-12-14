//! One bounded journal-backed JSON message projection for Responses and
//! Claude Messages. Envelope differences are outside the event hot loop.
use crate::{
    provider_wire::{Message, Role, Writer},
    runtime::Effort,
};
use serde::Serialize;
use std::io;

const MAX_EVENT: usize = crate::journal::MAX_PAYLOAD;
fn invalid(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
#[derive(Clone, Copy)]
pub(crate) enum Format {
    Responses(Effort),
    #[cfg(all(unix, feature = "claude-api"))]
    Claude(u32),
}
impl Format {
    fn replay_error(self) -> &'static str {
        match self {
            Self::Responses(_) => "Responses request cannot encode",
            #[cfg(all(unix, feature = "claude-api"))]
            Self::Claude(_) => "Claude request cannot encode",
        }
    }
    fn encode_error(self) -> &'static str {
        match self {
            Self::Responses(_) => "Responses request exceeds budget or cannot encode",
            #[cfg(all(unix, feature = "claude-api"))]
            Self::Claude(_) => "Claude request exceeds budget or cannot encode",
        }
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

/// Encode one explicitly selected live text journal before dispatch.
/// The same locked, fully validating visitor may be replayed once if a
/// completed turn exceeded its speculative escaping budget. No cache.
pub(crate) fn encode_history(
    model: &str,
    prompt: &str,
    format: Format,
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
        format,
        out,
        &mut visit,
        |_| true,
        Some(&mut starts),
    )? {
        Attempt::Complete => Ok(()),
        Attempt::Replay => replay_selected(model, prompt, format, out, visit, &starts),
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

fn replay_selected(
    model: &str,
    prompt: &str,
    format: Format,
    out: &mut Vec<u8>,
    visit: impl FnOnce(&mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>) -> io::Result<u64>,
    starts: &[u64; 255],
) -> io::Result<()> {
    let mut cursor = 0;
    encode_selected_history(
        model,
        prompt,
        format,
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
    .finish(format)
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
    format: Format,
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
                match format {
                    Format::Responses(_) => w.write_all(b",\"input\":["),
                    #[cfg(all(unix, feature = "claude-api"))]
                    Format::Claude(max_tokens) => {
                        w.write_all(b",\"max_tokens\":")?;
                        serde_json::to_writer(&mut w, &max_tokens).map_err(io::Error::other)?;
                        w.write_all(b",\"messages\":[")
                    }
                }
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
            return Err(invalid(format.encode_error()));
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
        match format {
            Format::Responses(effort) => {
                w.write_all(b"],\"store\":false,\"stream\":true")?;
                if effort != Effort::Auto {
                    w.write_all(b",\"reasoning\":{\"effort\":")?;
                    serde_json::to_writer(&mut w, effort.label()).map_err(io::Error::other)?;
                    w.write_all(b"}")?;
                }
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
