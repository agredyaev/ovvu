//! Opt-in GitHub OAuth/GitHub App Device Flow and offline Copilot Responses candidate.
//! Sign-in is not inference entitlement. No live Copilot endpoint is admitted.
use crate::provider_support::{Local, agent, body, now};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, Write},
    path::Path,
    time::{Duration, Instant},
};

const DEVICE: &str = "https://github.com/login/device/code";
const TOKEN: &str = "https://github.com/login/oauth/access_token";
const VERIFY: &str = "https://github.com/login/device";
const USER: &str = "https://api.github.com/user";
const GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const MAX: usize = crate::journal::MAX_PAYLOAD;
fn invalid(message: &'static str) -> io::Error {
    io::Error::other(message)
}
fn parse<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> io::Result<T> {
    if bytes.len() > MAX {
        return Err(invalid("Copilot payload exceeds budget"));
    }
    serde_json::from_slice(bytes).map_err(|_| invalid("invalid Copilot JSON"))
}
fn identifier(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(Deserialize)]
struct DeviceGrant {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: u64,
}
impl DeviceGrant {
    fn decode(bytes: &[u8]) -> io::Result<Self> {
        let d: Self = parse(bytes)?;
        if d.verification_uri != VERIFY
            || !identifier(&d.device_code, 256)
            || !identifier(&d.user_code, 32)
            || !(1..=900).contains(&d.expires_in)
            || !(1..=d.expires_in).contains(&d.interval)
        {
            return Err(invalid("invalid GitHub device grant"));
        }
        Ok(d)
    }
}

#[derive(Deserialize)]
struct TokenReply<'a> {
    access_token: Option<&'a str>,
    token_type: Option<&'a str>,
    scope: Option<&'a str>,
    expires_in: Option<u64>,
    error: Option<&'a str>,
    interval: Option<u64>,
}
#[derive(Serialize)]
struct Token<'a> {
    access_token: &'a str,
    scope: &'a str,
    expires_at: Option<u64>,
}
#[derive(Serialize)]
struct Profile<'a> {
    client_id: &'a str,
    user_id: u64,
    #[serde(flatten)]
    token: Token<'a>,
}
enum Poll<'a> {
    Wait(u64),
    Authorized(Token<'a>),
}
fn token_reply(bytes: &[u8], interval: u64, now: u64) -> io::Result<Poll<'_>> {
    let r: TokenReply<'_> = parse(bytes)?;
    if let Some(error) = r.error {
        if r.access_token.is_some() {
            return Err(invalid("conflicting GitHub OAuth result"));
        }
        return match error {
            "authorization_pending" => Ok(Poll::Wait(interval)),
            "slow_down" => Ok(Poll::Wait(
                interval
                    .checked_add(5)
                    .ok_or_else(|| invalid("invalid polling interval"))?
                    .max(r.interval.unwrap_or(0)),
            )),
            "access_denied" => Err(invalid("GitHub authorization declined")),
            "expired_token" | "token_expired" => Err(invalid("GitHub device grant expired")),
            _ => Err(invalid("GitHub device authorization rejected")),
        };
    }
    let token = r
        .access_token
        .filter(|s| {
            (s.starts_with("gho_") || s.starts_with("ghu_")) && s.len() > 4 && identifier(s, 8192)
        })
        .ok_or_else(|| invalid("invalid GitHub OAuth token"))?;
    if !r
        .token_type
        .is_some_and(|s| s.eq_ignore_ascii_case("bearer"))
    {
        return Err(invalid("unsupported GitHub OAuth token type"));
    }
    // No repo/write scopes requested. Unexpected scopes must not be persisted.
    if r.scope != Some("") {
        return Err(invalid("unexpected GitHub OAuth scope"));
    }
    let expires_at = r
        .expires_in
        .map(|n| {
            if n == 0 {
                return Err(invalid("expired GitHub OAuth token"));
            }
            now.checked_add(n)
                .ok_or_else(|| invalid("invalid token expiry"))
        })
        .transpose()?;
    Ok(Poll::Authorized(Token {
        access_token: token,
        scope: "",
        expires_at,
    }))
}

fn post(
    a: &ureq::Agent,
    url: &str,
    fields: &[(&str, &str)],
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    let form = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().copied())
        .finish();
    body(
        a.post(url)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("Accept", "application/json")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .send(form.as_bytes())
            .map_err(|_| invalid("GitHub OAuth HTTPS request failed"))?,
    )
}

#[derive(Deserialize)]
struct Identity {
    id: u64,
}
fn user_id(bytes: &[u8]) -> io::Result<u64> {
    let identity: Identity = parse(bytes)?;
    if identity.id == 0 {
        return Err(invalid("invalid GitHub user identity"));
    }
    Ok(identity.id)
}
fn account(a: &ureq::Agent, token: &str) -> io::Result<u64> {
    let bytes = body(
        a.get(USER)
            .config()
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2026-03-10")
            .header("User-Agent", "ovvu")
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .map_err(|_| invalid("GitHub account verification failed"))?,
    )?;
    user_id(&bytes)
}

/// Explicit login with the caller's own registered OAuth or GitHub application.
/// Credentials are written to a new owner-only profile, never to the journal.
pub fn login(dir: &Path, client: &str) -> io::Result<()> {
    if !identifier(client, 256) {
        return Err(invalid(
            "provide your own registered GitHub OAuth client ID",
        ));
    }
    let local = Local::open(dir, true)?;
    if local.read(c"copilot.json")?.is_some() {
        return Err(invalid(
            "Copilot profile already exists; choose a new profile directory",
        ));
    }
    let a = agent();
    let started = Instant::now();
    let grant = DeviceGrant::decode(&post(
        &a,
        DEVICE,
        &[("client_id", client)],
        Duration::from_secs(30),
    )?)?;
    let end = started + Duration::from_secs(grant.expires_in);
    println!(
        "Authorize your OVVU GitHub application at {VERIFY}; code: {}",
        grant.user_code
    );
    io::stdout().flush()?;
    let mut interval = grant.interval;
    loop {
        let wait = Duration::from_secs(interval);
        let remaining = end.saturating_duration_since(Instant::now());
        if wait >= remaining {
            return Err(invalid("GitHub device grant expired"));
        }
        std::thread::sleep(wait);
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(invalid("GitHub device grant expired"));
        }
        let bytes = post(
            &a,
            TOKEN,
            &[
                ("client_id", client),
                ("device_code", &grant.device_code),
                ("grant_type", GRANT),
            ],
            remaining.min(Duration::from_secs(30)),
        )?;
        if Instant::now() >= end {
            return Err(invalid("GitHub device grant expired"));
        }
        match token_reply(&bytes, interval, now()?)? {
            Poll::Wait(next) => interval = next,
            Poll::Authorized(token) => {
                let user_id = account(&a, token.access_token)?;
                let current = now()?;
                if token.expires_at.is_some_and(|expiry| current >= expiry) {
                    return Err(invalid("GitHub access token expired"));
                }
                let profile = Profile {
                    client_id: client,
                    user_id,
                    token,
                };
                let wire = serde_json::to_vec(&profile)
                    .map_err(|_| invalid("cannot encode Copilot profile"))?;
                local.write(c"copilot.json", &wire)?;
                println!("GitHub OAuth authorized. Copilot inference entitlement not verified.");
                return Ok(());
            }
        }
    }
}

// Candidate catalog projection based on publicly observable Copilot model
// metadata. These checks are necessary for routing, never proof of entitlement.
// Deserialize one model at a time; no owned catalog or persistent routing state.
#[derive(Deserialize)]
struct Row<'a> {
    id: &'a str,
    #[serde(default)]
    model_picker_enabled: bool,
    #[serde(default, borrow)]
    policy: Option<Policy<'a>>,
    #[serde(borrow)]
    capabilities: Capabilities<'a>,
    #[serde(
        default,
        rename = "supported_endpoints",
        deserialize_with = "responses_endpoint"
    )]
    responses: bool,
}
fn responses_endpoint<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    struct Endpoints;
    impl<'de> serde::de::Visitor<'de> for Endpoints {
        type Value = bool;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("endpoint names")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut a: A) -> Result<bool, A::Error> {
            let mut found = false;
            while let Some(endpoint) = a.next_element::<&str>()? {
                found |= endpoint == "/responses";
            }
            Ok(found)
        }
    }
    d.deserialize_seq(Endpoints)
}
#[derive(Deserialize)]
struct Policy<'a> {
    state: &'a str,
}
#[derive(Deserialize)]
struct Capabilities<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
}
struct Rows<'a>(&'a str);
impl<'de> serde::de::DeserializeSeed<'de> for Rows<'_> {
    type Value = bool;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        d.deserialize_seq(self)
    }
}
impl<'de> serde::de::Visitor<'de> for Rows<'_> {
    type Value = bool;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Copilot model rows")
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut a: A) -> Result<bool, A::Error> {
        let mut selected = None;
        while let Some(row) = a.next_element::<Row<'de>>()? {
            if row.id == self.0 {
                if selected.is_some() {
                    return Err(serde::de::Error::custom("duplicate selected model"));
                }
                selected = Some(
                    row.model_picker_enabled
                        && row.capabilities.kind == "chat"
                        && row.policy.is_none_or(|p| p.state == "enabled")
                        && row.responses,
                );
            }
        }
        Ok(selected.unwrap_or(false))
    }
}
#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum Field {
    Data,
    #[serde(other)]
    Other,
}
struct Catalog<'a>(&'a str);
impl<'de> serde::de::Visitor<'de> for Catalog<'_> {
    type Value = bool;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Copilot model catalog")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> Result<bool, A::Error> {
        let mut result = None;
        while let Some(key) = a.next_key::<Field>()? {
            if matches!(key, Field::Data) {
                if result.is_some() {
                    return Err(serde::de::Error::duplicate_field("data"));
                }
                result = Some(a.next_value_seed(Rows(self.0))?);
            } else {
                a.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        result.ok_or_else(|| serde::de::Error::missing_field("data"))
    }
}
/// Offline preparation for one explicitly selected model and text input.
/// No network dispatch or credential access.
pub fn prepare_responses(
    catalog: &[u8],
    model: &str,
    prompt: &str,
    out: &mut Vec<u8>,
) -> io::Result<()> {
    use serde::Deserializer as _;
    out.clear();
    if catalog.len() > MAX || model.is_empty() || model.len() > 256 || prompt.is_empty() {
        return Err(invalid("invalid Copilot request input"));
    }
    let mut d = serde_json::Deserializer::from_slice(catalog);
    let allowed = d
        .deserialize_map(Catalog(model))
        .map_err(|_| invalid("invalid Copilot model catalog"))?;
    d.end()
        .map_err(|_| invalid("invalid Copilot model catalog"))?;
    if !allowed {
        return Err(invalid(
            "model not eligible for Copilot Responses candidate",
        ));
    }
    crate::chatgpt_plan::encode(
        model,
        &[crate::chatgpt_plan::Message {
            role: crate::chatgpt_plan::Role::User,
            content: prompt,
        }],
        out,
    )
}

/// Same bounded Responses stream codec as ChatGPT. No tool dispatch.
pub fn read_responses(
    reader: impl BufRead,
    mut delta: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    let mut nonempty = false;
    crate::chatgpt_plan::stream(reader, |text| {
        nonempty |= !text.is_empty();
        delta(text)
    })?;
    if !nonempty {
        return Err(invalid("Copilot response contains no text"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    #[test]
    fn device_grant_validates_origin_and_budget() {
        let wire = serde_json::json!({"device_code":"test_device","user_code":"ABCD-1234","verification_uri":VERIFY,"expires_in":900,"interval":5});
        assert!(DeviceGrant::decode(&serde_json::to_vec(&wire).unwrap()).is_ok());
        for (field, value) in [
            ("verification_uri", serde_json::json!("https://example.com")),
            ("user_code", serde_json::json!("\u{001b}[2J")),
            ("interval", serde_json::json!(0)),
            ("expires_in", serde_json::json!(901)),
        ] {
            let mut bad = wire.clone();
            bad[field] = value;
            assert!(DeviceGrant::decode(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
    }
    #[test]
    fn polling_protocol() {
        assert!(matches!(
            token_reply(br#"{"error":"authorization_pending"}"#, 5, 0),
            Ok(Poll::Wait(5))
        ));
        assert!(matches!(
            token_reply(br#"{"error":"slow_down","interval":20}"#, 5, 0),
            Ok(Poll::Wait(20))
        ));
        assert!(matches!(
            token_reply(br#"{"error":"slow_down","interval":1}"#, 5, 0),
            Ok(Poll::Wait(10))
        ));
        for bytes in [
            br#"{"error":"access_denied"}"#.as_slice(),
            br#"{"error":"expired_token"}"#,
            br#"{"error":"unknown"}"#,
            br#"{"error":"authorization_pending","access_token":"gho_test"}"#,
            br#"{"access_token":"gho_test","token_type":"bearer","scope":"repo"}"#,
            br#"{"access_token":"ghp_test","token_type":"bearer","scope":""}"#,
            br#"{"access_token":"gho_test","token_type":"bearer","scope":"","expires_in":0}"#,
        ] {
            assert!(token_reply(bytes, 5, 0).is_err());
        }
        let Poll::Authorized(p) = token_reply(
            br#"{"access_token":"gho_test","token_type":"bearer","scope":"","expires_in":100}"#,
            5,
            50,
        )
        .unwrap() else {
            panic!("no token")
        };
        assert_eq!(p.access_token, "gho_test");
        assert_eq!(p.expires_at, Some(150));
        let Poll::Authorized(app) = token_reply(
            br#"{"access_token":"ghu_test","token_type":"bearer","scope":"","expires_in":28800}"#,
            5,
            50,
        )
        .unwrap() else {
            panic!("no app token")
        };
        assert_eq!(app.expires_at, Some(28850));
        assert_eq!(app.access_token, "ghu_test");
        let profile = Profile {
            client_id: "own_app",
            user_id: user_id(br#"{"id":42}"#).unwrap(),
            token: app,
        };
        assert_eq!(
            serde_json::to_value(profile).unwrap(),
            serde_json::json!({"client_id":"own_app","user_id":42,"access_token":"ghu_test","scope":"","expires_at":28850})
        );
        for bytes in [
            br#"{"id":0}"#.as_slice(),
            br#"{}"#,
            br#"{"id":"42"}"#,
            br#"{"id":42,"id":43}"#,
        ] {
            assert!(user_id(bytes).is_err());
        }
    }
    #[test]
    fn candidate_admission_and_shared_codec() {
        let row = serde_json::json!({"id":"test-model","model_picker_enabled":true,"capabilities":{"type":"chat"},"policy":{"state":"enabled"},"supported_endpoints":["/responses"]});
        let mut out = Vec::new();
        let catalog = |rows| serde_json::to_vec(&serde_json::json!({"data":rows})).unwrap();
        prepare_responses(&catalog(vec![row.clone()]), "test-model", "hello", &mut out).unwrap();
        let mut oracle = Vec::new();
        crate::chatgpt_plan::encode(
            "test-model",
            &[crate::chatgpt_plan::Message {
                role: crate::chatgpt_plan::Role::User,
                content: "hello",
            }],
            &mut oracle,
        )
        .unwrap();
        assert_eq!(out, oracle);
        for (field, value) in [
            ("model_picker_enabled", serde_json::json!(false)),
            ("policy", serde_json::json!({"state":"disabled"})),
            ("capabilities", serde_json::json!({"type":"embedding"})),
            (
                "supported_endpoints",
                serde_json::json!(["/chat/completions"]),
            ),
        ] {
            let mut bad = row.clone();
            bad[field] = value;
            assert!(
                prepare_responses(&catalog(vec![bad]), "test-model", "hello", &mut out).is_err()
            );
            assert!(out.is_empty());
        }
        for rows in [
            vec![row.clone(), row.clone()],
            vec![row.clone(), serde_json::json!(7)],
            vec![],
        ] {
            assert!(prepare_responses(&catalog(rows), "test-model", "hello", &mut out).is_err());
        }
        let mut wire = catalog(vec![row]);
        wire.extend_from_slice(b" trailing");
        assert!(prepare_responses(&wire, "test-model", "hello", &mut out).is_err());
    }
    #[test]
    fn streaming_requires_text_and_completed() {
        let delta = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n";
        let done = "data: {\"type\":\"response.completed\"}\n\n";
        let mut text = String::new();
        read_responses(Cursor::new(format!("{delta}{done}")), |s| {
            text.push_str(s);
            Ok(())
        })
        .unwrap();
        assert_eq!(text, "hello");
        for wire in [
            delta,
            done,
            "data: [DONE]\n\n",
            "data: {\"type\":\"response.failed\"}\n\n",
        ] {
            assert!(read_responses(Cursor::new(wire), |_| Ok(())).is_err());
        }
    }
}
