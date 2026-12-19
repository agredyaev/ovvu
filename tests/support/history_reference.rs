//! Original GEN95 history assembly, retained only as an independent test oracle.
use ovvu::{
    chatgpt_plan::Role,
    journal::{Kind, MAX_PAYLOAD},
    runtime::{Runtime, SessionId},
};
use std::io;

pub fn history_input(
    runtime: &mut Runtime,
    session: SessionId,
    prompt: &str,
) -> io::Result<Vec<(Role, String)>> {
    // Only completed pairs from this explicitly created live journal.
    // Temporary, bounded by the request budget; no retained history cache.
    let mut messages = Vec::new();
    let mut pair: Option<(String, String)> = None;
    let mut bytes = 0usize;
    runtime.visit(session, |e| {
        match e.kind {
            Kind::TurnStarted if pair.is_none() => {
                if messages.len() >= 512 || e.text.len() > MAX_PAYLOAD.saturating_sub(bytes) {
                    return Err(io::Error::other("conversation input exceeds budget"));
                }
                bytes += e.text.len();
                pair = Some((e.text.to_owned(), String::new()));
            }
            Kind::TextDelta => {
                let (_, response) = pair
                    .as_mut()
                    .ok_or_else(|| io::Error::other("invalid live history"))?;
                if e.text.len() > MAX_PAYLOAD.saturating_sub(bytes) {
                    return Err(io::Error::other("conversation input exceeds budget"));
                }
                bytes += e.text.len();
                response.push_str(e.text);
            }
            Kind::TurnCompleted => {
                let (user, assistant) = pair
                    .take()
                    .ok_or_else(|| io::Error::other("invalid live history"))?;
                messages.push((Role::User, user));
                messages.push((Role::Assistant, assistant));
            }
            Kind::TurnCancelled | Kind::TurnFailed | Kind::TurnAbandoned => {
                let (user, assistant) = pair
                    .take()
                    .ok_or_else(|| io::Error::other("invalid live history"))?;
                bytes -= user.len() + assistant.len();
            }
            Kind::CancelRequested if pair.is_some() => {}
            _ => return Err(io::Error::other("not a supported live text journal")),
        }
        Ok(())
    })?;
    if pair.is_some() || prompt.len() > MAX_PAYLOAD.saturating_sub(bytes) || messages.len() >= 512 {
        return Err(io::Error::other(
            "conversation input exceeds budget or is unresolved",
        ));
    }
    messages.push((Role::User, prompt.to_owned()));
    Ok(messages)
}
