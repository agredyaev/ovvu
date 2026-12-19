//! Explicit, local, text-only SIWC smoke client. No Codex or provider CLI.
//! The default build does not link TLS, OAuth or JWT dependencies.
use super::{MODELS_URL, Message, PLAN_SCOPE, RESPONSES_URL, Role};
use crate::provider_wire::ModelChoices;
#[cfg(test)]
use crate::providers::support::opaque;
use crate::providers::support::{Local, agent, body, jwt_backend, now, random};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use ring::digest;
#[cfg(test)]
use ring::rand::SystemRandom;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const JWKS: &str = "https://auth.openai.com/.well-known/jwks.json";
const RESOURCE: &str = "https://api.openai.com/v1";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const CLIENT: &str = "dynamic_agent_client";
const CALLBACK: &str = "/auth/callback";
const USAGE: &str = "https://chatgpt.com/settings/usage";

fn error(s: &'static str) -> io::Error {
    io::Error::other(s)
}
fn host_id() -> io::Result<String> {
    let mut b = random::<16>()?;
    b[6] = (b[6] & 15) | 64;
    b[8] = (b[8] & 63) | 128;
    let mut s = String::from("urn:uuid:");
    use std::fmt::Write as _;
    for (i, x) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        write!(&mut s, "{x:02x}").expect("String");
    }
    Ok(s)
}
impl Local {
    fn host(&self) -> io::Result<String> {
        if let Some(b) = self.read(c"host")? {
            let s = String::from_utf8(b).map_err(|_| error("invalid host identifier"))?;
            if !s.starts_with("urn:uuid:") || s.len() != 45 {
                return Err(error("invalid host identifier"));
            }
            return Ok(s);
        }
        let s = host_id()?;
        self.write(c"host", s.as_bytes())?;
        Ok(s)
    }
    #[cfg(test)]
    fn profile(&self) -> io::Result<Option<Profile>> {
        self.read(c"connection.json")?
            .map(|b| serde_json::from_slice(&b).map_err(|_| error("invalid protected profile")))
            .transpose()
    }
    fn save<S: Serialize>(&self, p: &Profile<S>) -> io::Result<()> {
        self.write(
            c"connection.json",
            &serde_json::to_vec(p).map_err(|_| error("cannot encode protected profile"))?,
        )
    }
}

// One schema and one admission predicate; owned parsing is a test oracle.
#[derive(Serialize, Deserialize)]
struct Profile<S = String> {
    client_id: S,
    subject: S,
    host: S,
    expires_at: u64,
    tokens: Tokens<S>,
}
#[derive(Serialize, Deserialize)]
struct Tokens<S = String> {
    id_token: S,
    access_token: S,
    refresh_token: S,
    token_type: S,
    scope: S,
    expires_in: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct Borrowed<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>);
impl AsRef<str> for Borrowed<'_> {
    fn as_ref(&self) -> &str {
        self.0.as_ref()
    }
}
impl<S: AsRef<str>> Tokens<S> {
    fn enabled(&self) -> bool {
        self.scope
            .as_ref()
            .split_ascii_whitespace()
            .any(|s| s == PLAN_SCOPE)
    }
    fn usable(&self) -> bool {
        self.enabled() && self.well_formed()
    }
    fn well_formed(&self) -> bool {
        self.token_type.as_ref().eq_ignore_ascii_case("bearer")
            && !self.access_token.as_ref().is_empty()
            && self
                .access_token
                .as_ref()
                .bytes()
                .all(|b| b.is_ascii_graphic())
            && !self.refresh_token.as_ref().is_empty()
            && self.expires_in > 0
    }
}
#[derive(Deserialize)]
struct Identity {
    sub: String,
    nonce: Option<String>,
    aud: Audience,
    iat: u64,
    #[serde(default)]
    azp: Option<String>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}
// OAuth entropy is fixed-width; derive the textual wire form at use time.
// Existing base64 and ring implementations handle all cryptographic encoding.
fn encoded(bytes: &[u8]) -> [u8; 43] {
    let mut out = [0; 43];
    assert_eq!(
        URL_SAFE_NO_PAD
            .encode_slice(bytes, &mut out)
            .expect("32-byte encoding"),
        out.len()
    );
    out
}
fn ascii(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("ASCII protocol text")
}
struct Attempt {
    state: [u8; 32],
    nonce: [u8; 32],
    verifier: [u8; 32],
    port: u16,
}
impl Attempt {
    fn new(port: u16) -> io::Result<Self> {
        Ok(Self {
            state: random()?,
            nonce: random()?,
            verifier: random()?,
            port,
        })
    }
    fn redirect<'b>(&self, out: &'b mut [u8; 64]) -> &'b str {
        let mut tail = &mut out[..];
        write!(&mut tail, "http://127.0.0.1:{}{CALLBACK}", self.port).expect("bounded redirect");
        let n = 64 - tail.len();
        ascii(&out[..n])
    }
    fn url(&self, host: &str, client: &str) -> String {
        let state = encoded(&self.state);
        let nonce = encoded(&self.nonce);
        let verifier = encoded(&self.verifier);
        let challenge = encoded(digest::digest(&digest::SHA256, &verifier).as_ref());
        let mut redirect = [0; 64];
        let mut url = String::with_capacity(512);
        url.push_str(AUTHORIZE);
        url.push('?');
        let mut q = form_urlencoded::Serializer::for_suffix(url, AUTHORIZE.len() + 1);
        q.extend_pairs([
            ("client_id", client),
            ("ext_agent_host_id", host),
            ("response_type", "code"),
            ("redirect_uri", self.redirect(&mut redirect)),
            ("scope", SCOPES),
            ("resource", RESOURCE),
            ("state", ascii(&state)),
            ("nonce", ascii(&nonce)),
            ("code_challenge_method", "S256"),
            ("code_challenge", ascii(&challenge)),
        ]);
        if client == CLIENT {
            q.append_pair("agent_name_hint", "ovvu");
        }
        q.finish()
    }
    fn callback(&self, target: &str, previous: &str) -> io::Result<(String, String)> {
        let query = target
            .strip_prefix("/auth/callback?")
            .ok_or_else(|| error("invalid OAuth callback path"))?;
        let mut code = None;
        let mut state = None;
        let mut client = None;
        let mut denied = None;
        for (k, v) in form_urlencoded::parse(query.as_bytes()) {
            let dest = match k.as_ref() {
                "code" => &mut code,
                "state" => &mut state,
                "client_id" => &mut client,
                "error" => &mut denied,
                _ => continue,
            };
            if dest.replace(v).is_some() {
                return Err(error("duplicate OAuth callback field"));
            }
        }
        if state.as_deref() != Some(ascii(&encoded(&self.state))) {
            return Err(error("OAuth state mismatch"));
        }
        if denied.is_some() {
            return Err(error("OAuth permission declined"));
        }
        let client = match client {
            Some(c)
                if c.starts_with("oaiapp_")
                    && c.len() <= 256
                    && c.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    && (previous == CLIENT || c == previous) =>
            {
                c.into_owned()
            }
            None if previous != CLIENT => previous.to_owned(),
            _ => return Err(error("missing or mismatched OAuth client ID")),
        };
        let code = code
            .filter(|s| !s.is_empty() && s.len() <= 8192)
            .ok_or_else(|| error("missing OAuth code"))?;
        Ok((client, code.into_owned()))
    }
}
fn browser(url: &str) -> io::Result<()> {
    let program = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    let status = Command::new(program)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(error("could not open system browser"));
    }
    Ok(())
}
fn target(s: &mut TcpStream) -> io::Result<String> {
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut r = BufReader::new(s);
    let mut line = String::new();
    if (&mut r).take(16_385).read_line(&mut line)? == 0
        || line.len() > 16_384
        || !line.ends_with("\r\n")
    {
        return Err(error("invalid OAuth HTTP request"));
    }
    let mut fields = line.trim_end_matches("\r\n").split(' ');
    if fields.next() != Some("GET") {
        return Err(error("invalid OAuth HTTP method"));
    }
    let target = fields
        .next()
        .ok_or_else(|| error("missing callback target"))?
        .to_owned();
    if !matches!(fields.next(), Some("HTTP/1.1" | "HTTP/1.0")) || fields.next().is_some() {
        return Err(error("invalid OAuth HTTP version"));
    }
    Ok(target)
}
fn wait_callback(
    listener: TcpListener,
    attempt: &Attempt,
    client: &str,
) -> io::Result<(String, String)> {
    listener.set_nonblocking(true)?;
    let end = Instant::now() + Duration::from_secs(180);
    while Instant::now() < end {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let result = target(&mut stream).and_then(|t| attempt.callback(&t, client));
                let body = if result.is_ok() {
                    "Authorization received. Return to ovvu."
                } else {
                    "Authorization not accepted. Return to ovvu."
                };
                let status = if result.is_ok() {
                    "200 OK"
                } else {
                    "400 Bad Request"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                // Never accept another code after consuming the attempt.
                return result;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(e) => return Err(e),
        }
    }
    Err(error("OAuth callback timed out"))
}
fn get(a: &ureq::Agent, url: &str, token: Option<&str>) -> io::Result<Vec<u8>> {
    let mut q = a.get(url);
    if let Some(token) = token {
        q = q.header("Authorization", format!("Bearer {token}"));
    }
    body(q.call().map_err(|_| error("HTTPS GET failed"))?)
}
fn validate_identity(token: &str, jwks: &[u8], client: &str, nonce: &str) -> io::Result<Identity> {
    let claims = verified_identity(token, jwks, client)?;
    if claims.nonce.as_deref() != Some(nonce) {
        return Err(error("ID token identity or nonce invalid"));
    }
    Ok(claims)
}
fn verified_identity(token: &str, jwks: &[u8], client: &str) -> io::Result<Identity> {
    jwt_backend()?;
    let header = decode_header(token).map_err(|_| error("invalid ID token header"))?;
    if !matches!(header.alg, Algorithm::RS256 | Algorithm::ES256) {
        return Err(error("unsupported ID token algorithm"));
    }
    let kid = header.kid.ok_or_else(|| error("missing ID token key ID"))?;
    let keys: JwkSet = serde_json::from_slice(jwks).map_err(|_| error("invalid OpenAI JWKS"))?;
    let key = keys
        .find(&kid)
        .ok_or_else(|| error("unknown ID token signing key"))?;
    let key = DecodingKey::from_jwk(key).map_err(|_| error("invalid ID token signing key"))?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[ISSUER]);
    validation.set_audience(&[client]);
    validation.set_required_spec_claims(&["sub", "exp", "iss", "aud"]);
    validation.leeway = 5;
    validation.validate_nbf = true;
    let claims = decode::<Identity>(token, &key, &validation)
        .map_err(|_| error("ID token signature or claims invalid"))?
        .claims;
    let correct_audience = match &claims.aud {
        Audience::One(a) => a == client,
        Audience::Many(a) => {
            a.iter().any(|v| v == client) && (a.len() == 1 || claims.azp.as_deref() == Some(client))
        }
    };
    if claims.sub.is_empty()
        || !correct_audience
        || claims.iat > now()?.saturating_add(5)
        || claims.azp.as_deref().is_some_and(|azp| azp != client)
    {
        return Err(error("ID token identity or nonce invalid"));
    }
    Ok(claims)
}
pub fn login(dir: &Path) -> io::Result<()> {
    let local = Local::open(dir, true)?;
    let prior_bytes = local.read(c"connection.json")?;
    let prior = prior_bytes.as_deref().map(parse_profile).transpose()?;
    let host = local.host()?;
    if prior.as_ref().is_some_and(|p| p.host.as_ref() != host) {
        return Err(error("profile host mismatch"));
    }
    // Only the returning identity is needed during browser interaction.
    let prior = prior.map(|p| (p.client_id.0.into_owned(), p.subject.0.into_owned()));
    drop(prior_bytes);
    let previous = prior.as_ref().map_or(CLIENT, |p| p.0.as_str());
    // Bind before opening the browser. In a restricted host this fails
    // without initiating an authorization or sending credentials.
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let attempt = Attempt::new(listener.local_addr()?.port())?;
    println!("Continue with ChatGPT — ovvu requests optional ChatGPT plan usage.");
    browser(&attempt.url(&host, previous))?;
    let (client, code) = wait_callback(listener, &attempt, previous)?;
    let verifier = encoded(&attempt.verifier);
    let mut redirect = [0; 64];
    let form = form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "authorization_code"),
            ("client_id", &client),
            ("code", &code),
            ("code_verifier", ascii(&verifier)),
            ("redirect_uri", attempt.redirect(&mut redirect)),
            ("resource", RESOURCE),
        ])
        .finish();
    let a = agent();
    let response = a
        .post(TOKEN)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(form.as_bytes())
        .map_err(|_| error("OAuth code exchange failed; sign in again"))?;
    let response_body = body(response)?;
    let tokens: Tokens<Borrowed<'_>> = serde_json::from_slice(&response_body)
        .map_err(|_| error("invalid OAuth token response"))?;
    let identity = validate_identity(
        tokens.id_token.as_ref(),
        &get(&a, JWKS, None)?,
        &client,
        ascii(&encoded(&attempt.nonce)),
    )?;
    if prior
        .as_ref()
        .is_some_and(|p| p.1 != identity.sub || p.0 != client)
    {
        return Err(error("returning account identity mismatch"));
    }
    if !tokens.usable() {
        return Err(error(
            "ChatGPT plan usage not granted or token response invalid",
        ));
    }
    let expires_at = now()?
        .checked_add(tokens.expires_in)
        .ok_or_else(|| error("invalid OAuth expiry"))?;
    local.save(&Profile {
        client_id: Borrowed(client.into()),
        subject: Borrowed(identity.sub.into()),
        host: Borrowed(host.into()),
        expires_at,
        tokens,
    })?;
    println!("Connected. Using ChatGPT plan. Manage usage: {USAGE}");
    Ok(())
}
fn expires_soon(expires_at: u64) -> io::Result<bool> {
    Ok(now()?.saturating_add(30) >= expires_at)
}
fn parse_profile(bytes: &[u8]) -> io::Result<Profile<Borrowed<'_>>> {
    serde_json::from_slice(bytes).map_err(|_| error("invalid protected profile"))
}
fn connected_with(
    local: &Local,
    expected: Option<(&str, u64)>,
    renew: impl FnOnce(Profile<Borrowed<'_>>) -> io::Result<(Box<str>, u64)>,
) -> io::Result<(Box<str>, u64)> {
    let bytes = local
        .read(c"connection.json")?
        .ok_or_else(|| error("sign in with ChatGPT first"))?;
    let p = parse_profile(&bytes)?;
    if expected.is_some_and(|(token, expiry)| {
        p.tokens.access_token.as_ref() != token || p.expires_at != expiry
    }) {
        return Err(error("active profile credentials changed; reconnect"));
    }
    if p.host.as_ref() != local.host()? || !p.tokens.usable() {
        return Err(error(
            "connection invalid or plan usage not granted; sign in again",
        ));
    }
    if expires_soon(p.expires_at)? {
        return renew(p);
    }
    Ok(live_token(p))
}
fn live_token(p: Profile<Borrowed<'_>>) -> (Box<str>, u64) {
    // Only the live credential becomes owned; escaped strings use Serde's
    // normal Cow fallback. The full file buffer is dropped before networking.
    let token = match p.tokens.access_token.0 {
        std::borrow::Cow::Borrowed(s) => Box::<str>::from(s),
        std::borrow::Cow::Owned(s) => s.into_boxed_str(),
    };
    (token, p.expires_at)
}
// All refresh operations run under the existing exclusive Local lock. The
// rotating credential is replaced on disk before a live access token is exposed.
fn refresh_form(p: &Profile<Borrowed<'_>>) -> io::Result<String> {
    let client = p.client_id.as_ref();
    if !client.starts_with("oaiapp_")
        || client.len() <= 7
        || client.len() > 256
        || !client
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        || p.subject.as_ref().is_empty()
    {
        return Err(error("invalid saved OAuth registration"));
    }
    Ok(form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "refresh_token"),
            ("client_id", client),
            ("refresh_token", p.tokens.refresh_token.as_ref()),
            ("resource", RESOURCE),
        ])
        .finish())
}
fn refresh_result(
    local: &Local,
    mut p: Profile<Borrowed<'_>>,
    status: u16,
    bytes: &[u8],
    jwks: impl FnOnce() -> io::Result<Vec<u8>>,
) -> io::Result<(Box<str>, u64)> {
    if status != 200 {
        #[derive(Deserialize)]
        struct Failure<'a> {
            error: &'a str,
        }
        let code = serde_json::from_slice::<Failure<'_>>(bytes)
            .ok()
            .map(|f| f.error);
        if matches!(status, 400 | 401)
            && matches!(
                code,
                Some(
                    "invalid_grant"
                        | "invalid_refresh_token"
                        | "token_expired"
                        | "refresh_token_expired"
                        | "refresh_token_invalidated"
                        | "refresh_token_reused"
                )
            )
        {
            // Preserve the host and validated account/client mapping, not unusable tokens.
            let empty = || Borrowed("".into());
            p.tokens = Tokens {
                id_token: empty(),
                access_token: empty(),
                refresh_token: empty(),
                token_type: empty(),
                scope: empty(),
                expires_in: 0,
            };
            p.expires_at = 0;
            local.save(&p)?;
            return Err(error("refresh token no longer valid; sign in again"));
        }
        return Err(
            if matches!(status, 400 | 401) && code == Some("invalid_client") {
                error("OAuth client rejected; check registration")
            } else {
                error("OAuth refresh not confirmed; credentials preserved; no automatic retry")
            },
        );
    }
    let mut tokens: Tokens<Borrowed<'_>> = serde_json::from_slice(bytes)
        .map_err(|_| error("invalid refresh response; sign in again"))?;
    if !tokens.well_formed()
        || tokens.expires_in <= 30
        || tokens.refresh_token.as_ref() == p.tokens.refresh_token.as_ref()
    {
        return Err(error(
            "refresh response missing replacement credentials; sign in again",
        ));
    }
    let expires_at = now()?
        .checked_add(tokens.expires_in)
        .ok_or_else(|| error("invalid OAuth expiry"))?;
    let identity = verified_identity(tokens.id_token.as_ref(), &jwks()?, p.client_id.as_ref())?;
    if identity.sub != p.subject.as_ref() {
        return Err(error("refreshed account identity mismatch"));
    }
    // A refreshed ID token can omit nonce. If present, compare to the
    // original nonce in the already-validated protected sign-in token.
    if let Some(nonce) = identity.nonce.as_deref() {
        #[derive(Deserialize)]
        struct Original {
            nonce: String,
        }
        let payload = p
            .tokens
            .id_token
            .as_ref()
            .split('.')
            .nth(1)
            .ok_or_else(|| error("missing original ID token nonce"))?;
        let decoded = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| error("invalid original ID token payload"))?;
        let original: Original = serde_json::from_slice(&decoded)
            .map_err(|_| error("missing original ID token nonce"))?;
        if original.nonce != nonce {
            return Err(error("refreshed ID token nonce mismatch"));
        }
    } else {
        // Retain the original validated ID token for future nonce checks and
        // reauthorization hints, rather than adding a second stored field.
        tokens.id_token = p.tokens.id_token;
    }
    let replacement = Profile {
        client_id: p.client_id,
        subject: p.subject,
        host: p.host,
        expires_at,
        tokens,
    };
    local.save(&replacement)?;
    if !replacement.tokens.enabled() || expires_soon(expires_at)? {
        return Err(error(
            "renewed credentials not ready for ChatGPT plan usage; sign in again",
        ));
    }
    Ok(live_token(replacement))
}
fn connected(
    local: &Local,
    a: &ureq::Agent,
    expected: Option<(&str, u64)>,
) -> io::Result<(Box<str>, u64)> {
    connected_with(local, expected, |p| {
        let form = refresh_form(&p)?;
        let mut response = a
            .post(TOKEN)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .send(form.as_bytes())
            .map_err(|_| {
                error("OAuth refresh not confirmed; credentials preserved; no automatic retry")
            })?;
        drop(form);
        let status = response.status().as_u16();
        let bytes = if status == 200 {
            body(response)?
        } else {
            let mut bytes = Vec::new();
            response
                .body_mut()
                .as_reader()
                .take(16385)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 16384 {
                return Err(error("OAuth refresh error exceeds budget"));
            }
            bytes
        };
        refresh_result(local, p, status, &bytes, || get(a, JWKS, None))
    })
}
pub fn list(dir: &Path) -> io::Result<()> {
    let local = Local::open(dir, false)?;
    let a = agent();
    let (access_token, _) = connected(&local, &a, None)?;
    let b = get(&a, MODELS_URL, Some(&access_token))?;
    super::models(&b, |slug, name| {
        println!("{slug:?} {name:?}");
        Ok(())
    })
}
fn responses_media_type(headers: &ureq::http::HeaderMap) -> &'static str {
    let value = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(str::trim);
    match value {
        Some(v) if v.eq_ignore_ascii_case("text/event-stream") => "text/event-stream",
        Some(v) if v.eq_ignore_ascii_case("application/json") => "application/json",
        Some(v) if v.eq_ignore_ascii_case("text/html") => "text/html",
        Some(v) if v.eq_ignore_ascii_case("text/plain") => "text/plain",
        Some(_) => "other",
        None if !headers.contains_key("content-type") => "missing",
        None => "invalid",
    }
}
// Probe only a bounded prefix. Do not lose bytes or buffer the whole stream.
fn sse_prefix(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    [b"data:".as_slice(), b"event:", b":", b"id:", b"retry:"]
        .iter()
        .any(|prefix| bytes.starts_with(prefix))
}
fn body_shape(bytes: &[u8]) -> &'static str {
    if bytes.is_empty() {
        "empty/unavailable"
    } else if sse_prefix(bytes) {
        "sse-prefix"
    } else if bytes.starts_with(b"HTTP/") {
        "nested-http"
    } else if bytes.starts_with(&[0x1f, 0x8b]) {
        "gzip"
    } else if bytes.starts_with(b"<") {
        "markup"
    } else if bytes.starts_with(b"{") || bytes.starts_with(b"[") {
        "json-like"
    } else if std::str::from_utf8(bytes).is_ok() {
        "utf8-other"
    } else {
        "binary/partial-utf8"
    }
}
fn consume_smoke(
    reader: impl BufRead,
    delta: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    crate::provider_wire::nonempty::<false>(reader, delta, "Responses completed without text")
        .map(|_| ())
}

fn consume_smoke_usage(
    reader: impl BufRead,
    delta: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<Option<super::Usage>> {
    crate::provider_wire::nonempty::<true>(reader, delta, "Responses completed without text")
}

// Never emit arbitrary response text or credentials. Only bounded protocol
// identifiers, recognized body shape and status are reported.
fn response_diagnostic(
    status: u16,
    media: &str,
    request_id: Option<&str>,
    body: &[u8],
) -> io::Error {
    #[derive(Deserialize)]
    struct Failure<'a> {
        #[serde(borrow)]
        error: Option<FailureFields<'a>>,
        detail: Option<serde::de::IgnoredAny>,
    }
    #[derive(Deserialize)]
    struct FailureFields<'a> {
        code: Option<&'a str>,
        param: Option<&'a str>,
    }
    fn identifier(s: Option<&str>) -> &str {
        s.filter(|v| {
            !v.is_empty()
                && v.len() <= 100
                && v.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'[' | b']')
                })
        })
        .unwrap_or("-")
    }
    let parsed = serde_json::from_slice::<Failure<'_>>(body).ok();
    let (shape, code, param) = match parsed.as_ref() {
        Some(Failure {
            error: Some(fields),
            ..
        }) => ("error", identifier(fields.code), identifier(fields.param)),
        Some(Failure {
            detail: Some(_), ..
        }) => ("detail", "-", "-"),
        Some(_) => ("json-other", "-", "-"),
        None => (body_shape(body), "-", "-"),
    };
    io::Error::other(format!(
        "Responses HTTP {status}; content-type={media}; body={shape}; code={code}; param={param}; request-id={}; no automatic retry",
        identifier(request_id)
    ))
}
// Only the explicit diagnostic CLI supplies an observer. The body reader
// measures underlying HTTP/TLS reads, including any blocking and scheduling.
// These are client-observed intervals, not a server inference clock.
#[derive(Default)]
struct RoundIo {
    headers: std::cell::Cell<Duration>,
    reads: std::cell::Cell<Duration>,
    calls: std::cell::Cell<u64>,
    bytes: std::cell::Cell<u64>,
    drain: bool,
    tail_bytes: std::cell::Cell<u64>,
    tail_time: std::cell::Cell<Duration>,
}
struct ObservedRead<'a, R> {
    inner: R,
    timing: Option<&'a RoundIo>,
}
impl<R: Read> Read for ObservedRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(timing) = self.timing else {
            return self.inner.read(buf);
        };
        let start = Instant::now();
        let result = self.inner.read(buf);
        timing.reads.set(timing.reads.get() + start.elapsed());
        timing.calls.set(timing.calls.get() + 1);
        if let Ok(n) = result.as_ref() {
            timing.bytes.set(timing.bytes.get() + *n as u64);
        }
        result
    }
}
// Diagnostic only. Do not retain trailing body data or execute additional
// SSE events after the confirmed terminal response. EOF must be reached
// within the byte cap and the existing request timeout.
fn consume_response<T>(
    reader: &mut dyn BufRead,
    timing: Option<&RoundIo>,
    consume: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
) -> io::Result<T> {
    let result = consume(reader)?;
    if let Some(timing) = timing.filter(|t| t.drain) {
        let start = Instant::now();
        let drained = drain_tail(reader);
        timing.tail_time.set(start.elapsed());
        timing.tail_bytes.set(drained?);
    }
    Ok(result)
}
fn diagnostic_id(headers: &ureq::http::HeaderMap) -> Option<&str> {
    headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= 100)
}

// The old eager copy is retained only as a compile-time A/B arm. Production
// borrows the header on the exceptional paths; ordinary SSE does not inspect it.
fn consume_http<const EAGER: bool, T>(
    status: u16,
    headers: &ureq::http::HeaderMap,
    mut reader: impl BufRead,
    timing: Option<&RoundIo>,
    consume: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
) -> io::Result<T> {
    let media = responses_media_type(headers);
    let id = if EAGER {
        diagnostic_id(headers).map(str::to_owned)
    } else {
        None
    };
    let diagnostic = |bytes: &[u8]| {
        response_diagnostic(
            status,
            media,
            if EAGER {
                id.as_deref()
            } else {
                diagnostic_id(headers)
            },
            bytes,
        )
    };
    if status == 200 && media == "text/event-stream" {
        consume_response(&mut reader, timing, consume)
    } else if status == 200 && media == "missing" {
        let mut prefix = Vec::new();
        std::io::Read::take(&mut reader, 256).read_until(b'\n', &mut prefix)?;
        if !sse_prefix(&prefix) {
            return Err(diagnostic(&prefix));
        }
        let prefix = prefix.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&prefix);
        consume_response(
            &mut std::io::Cursor::new(prefix).chain(reader),
            timing,
            consume,
        )
    } else {
        let mut bytes = Vec::new();
        let _ = reader.take(16384).read_to_end(&mut bytes);
        Err(diagnostic(&bytes))
    }
}
fn drain_tail(reader: &mut dyn BufRead) -> io::Result<u64> {
    const LIMIT: u64 = 64 * 1024;
    let n = io::copy(&mut reader.take(LIMIT + 1), &mut io::sink())?;
    if n > LIMIT {
        return Err(error("diagnostic HTTP tail exceeds budget"));
    }
    Ok(n)
}
fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Validated, exclusively locked account and selected model. No credentials
/// leave this module; the caller explicitly supplies the text conversation.
pub struct Connection {
    local: Local,
    access_token: Box<str>,
    expires_at: u64,
    agent: ureq::Agent,
    model: std::sync::Arc<str>,
}

impl Connection {
    pub fn open(dir: &Path, model: &str) -> io::Result<Self> {
        Self::open_admitted(dir, model, |agent, token, model| {
            validate_model(agent, token, model)?;
            Ok(model.into())
        })
    }

    fn open_admitted(
        dir: &Path,
        model: &str,
        admit: impl FnOnce(&ureq::Agent, &str, &str) -> io::Result<std::sync::Arc<str>>,
    ) -> io::Result<Self> {
        if !super::valid_model_id(model) {
            return Err(error("invalid model identifier"));
        }
        Self::open_selected(dir, |agent, token| admit(agent, token, model).map(Some))?
            .ok_or_else(|| error("model selection cancelled"))
    }

    fn open_selected(
        dir: &Path,
        admit: impl FnOnce(&ureq::Agent, &str) -> io::Result<Option<std::sync::Arc<str>>>,
    ) -> io::Result<Option<Self>> {
        let local = Local::open(dir, false)?;
        let agent = agent();
        let (access_token, expires_at) = connected(&local, &agent, None)?;
        let Some(model) = admit(&agent, &access_token)? else {
            return Ok(None);
        };
        local.check()?;
        Ok(Some(Self {
            local,
            access_token,
            expires_at,
            agent,
            model,
        }))
    }

    /// Select the initial model from one authorized catalog without a
    /// guessed model ID. Cancellation releases the exclusive profile lock.
    pub fn open_initial_picker(
        dir: &Path,
        choose: impl FnOnce(&ModelChoices) -> io::Result<Option<usize>>,
    ) -> io::Result<Option<Self>> {
        Self::open_initial_with(dir, model_catalog, choose)
    }

    fn open_initial_with(
        dir: &Path,
        fetch: impl FnOnce(&ureq::Agent, &str) -> io::Result<Vec<u8>>,
        choose: impl FnOnce(&ModelChoices) -> io::Result<Option<usize>>,
    ) -> io::Result<Option<Self>> {
        Self::open_selected(dir, |agent, token| {
            let choices = super::picker_choices(&fetch(agent, token)?)?;
            choices.select(0, |choices, _| choose(choices), "invalid model selection")
        })
    }

    /// Cold picker validates the initial model and selects from one catalog.
    pub fn open_picker(
        dir: &Path,
        model: &str,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self> {
        Self::open_picker_with(dir, model, model_catalog, choose)
    }

    fn open_picker_with(
        dir: &Path,
        model: &str,
        fetch: impl FnOnce(&ureq::Agent, &str) -> io::Result<Vec<u8>>,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<Self> {
        Self::open_admitted(dir, model, |agent, token, model| {
            let choices = super::picker_choices(&fetch(agent, token)?)?;
            let current = catalog_member(&choices, model)?;
            Ok(choices
                .select(current, choose, "invalid model selection")?
                .unwrap_or_else(|| model.into()))
        })
    }

    pub fn model(&self) -> std::sync::Arc<str> {
        self.model.clone()
    }

    /// The catalog exists only while the picker is open.
    pub fn choose_model(
        &mut self,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<()> {
        self.choose_model_with(
            |c| connected(&c.local, &c.agent, Some((&c.access_token, c.expires_at))),
            model_catalog,
            choose,
        )
    }

    fn choose_model_with(
        &mut self,
        renew: impl FnOnce(&Self) -> io::Result<(Box<str>, u64)>,
        mut fetch: impl FnMut(&ureq::Agent, &str) -> io::Result<Vec<u8>>,
        choose: impl FnOnce(&ModelChoices, usize) -> io::Result<Option<usize>>,
    ) -> io::Result<()> {
        let mut refreshed = None;
        self.renew_if_needed(|c| {
            let (token, expiry) = renew(c)?;
            let choices = super::picker_choices(&fetch(&c.agent, &token)?)?;
            catalog_member(&choices, &c.model)?;
            refreshed = Some(choices);
            Ok((token, expiry))
        })?;
        let choices = match refreshed {
            Some(choices) => choices,
            None => super::picker_choices(&fetch(&self.agent, &self.access_token)?)?,
        };
        let current = choices
            .iter()
            .position(|m| m == self.model.as_ref())
            .unwrap_or(0);
        if let Some(model) = choices.select(current, choose, "invalid model selection")? {
            self.model = model;
        }
        Ok(())
    }

    /// Close this selected account's transport scope, including blocked reads.
    /// The caller must persist cancellation intent first. This does not confirm
    /// a remote terminal outcome and the closed Agent must not be reused.
    #[cfg(test)]
    pub fn shutdown(&self) {
        self.agent.clone().shutdown();
    }

    fn renew_if_needed(
        &mut self,
        renew: impl FnOnce(&Self) -> io::Result<(Box<str>, u64)>,
    ) -> io::Result<()> {
        self.local.check()?;
        if expires_soon(self.expires_at)? {
            let (access_token, expires_at) = renew(self)?;
            self.local.check()?;
            if expires_soon(expires_at)? {
                return Err(error("renewed credentials expire too soon"));
            }
            self.access_token = access_token;
            self.expires_at = expires_at;
        }
        Ok(())
    }

    pub fn prepare(&mut self, input: &[Message<'_>]) -> io::Result<Prepared<'_>> {
        let mut wire = Vec::new();
        super::encode(&self.model, input, &mut wire)?;
        Ok(Prepared {
            connection: self,
            wire,
        })
    }

    pub fn prepare_history(
        &mut self,
        prompt: &str,
        visit: impl FnMut(
            &mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>,
        ) -> io::Result<u64>,
    ) -> io::Result<Prepared<'_>> {
        let mut wire = Vec::new();
        super::encode_history(&self.model, prompt, &mut wire, visit)?;
        Ok(Prepared {
            connection: self,
            wire,
        })
    }

    pub fn prepare_history_effort(
        &mut self,
        prompt: &str,
        effort: super::Effort,
        visit: impl FnMut(
            &mut dyn FnMut(crate::journal::Event<'_>) -> io::Result<()>,
        ) -> io::Result<u64>,
    ) -> io::Result<Prepared<'_>> {
        let mut wire = Vec::new();
        super::encode_history_effort(&self.model, prompt, effort, &mut wire, visit)?;
        Ok(Prepared {
            connection: self,
            wire,
        })
    }

    pub fn generate(
        &mut self,
        input: &[Message<'_>],
        emit: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        self.prepare(input)?.generate(emit)
    }

    fn send(&self, request: &[u8], mut emit: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
        self.send_with(request, None, |reader| consume_smoke(reader, &mut emit))
    }

    fn send_with<T>(
        &self,
        request: &[u8],
        timing: Option<&RoundIo>,
        consume: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
    ) -> io::Result<T> {
        send_response(&self.agent, &self.access_token, request, timing, consume)
    }

    /// The profile owner admits and refreshes once; a child owns only an
    /// ephemeral credential snapshot, independent transport and explicit brief.
    pub fn prepare_child(
        &mut self,
        prompt: &str,
        effort: super::Effort,
    ) -> io::Result<ChildRequest> {
        self.prepare_child_with_skill(prompt, None, effort)
    }

    pub fn prepare_child_with_skill(
        &mut self,
        prompt: &str,
        skill: Option<&str>,
        effort: super::Effort,
    ) -> io::Result<ChildRequest> {
        self.renew()?;
        let mut wire = Vec::new();
        let input = match skill {
            Some(body) => std::borrow::Cow::Owned(format!(
                "{prompt}\n\nSelected skill (task guidance only, no additional authority):\n{body}"
            )),
            None => std::borrow::Cow::Borrowed(prompt),
        };
        super::encode_history_effort(&self.model, &input, effort, &mut wire, |_| Ok(0))?;
        Ok(ChildRequest {
            agent: None,
            token: self.access_token.clone(),
            wire,
        })
    }

    pub fn prepare_child_agent(
        &mut self,
        brief: &str,
        skill: Option<&str>,
        effort: super::Effort,
        read_only: bool,
    ) -> io::Result<ChildAgent> {
        self.renew()?;
        let exchange = crate::chatgpt_memory::Exchange::from_child(
            &self.model,
            brief,
            skill,
            effort,
            read_only,
        )?;
        Ok(ChildAgent {
            agent: None,
            token: self.access_token.clone(),
            exchange,
            usage: Some(super::Usage::ZERO),
        })
    }

    fn renew(&mut self) -> io::Result<()> {
        self.renew_if_needed(|c| {
            let (token, expiry) =
                connected(&c.local, &c.agent, Some((&c.access_token, c.expires_at)))?;
            validate_model(&c.agent, &token, &c.model)?;
            Ok((token, expiry))
        })
    }

    /// The TUI owns all durable state and approval. The scoped worker only
    /// runs one bounded request. Never write diagnostics to the raw screen.
    pub fn memory_round_quiet(
        &mut self,
        exchange: &crate::chatgpt_memory::Exchange,
        emit: &mut dyn FnMut(&str) -> io::Result<()>,
    ) -> io::Result<(crate::chatgpt_memory::Round, Option<super::Usage>)> {
        self.renew()?;
        self.send_with(exchange.wire(), None, |reader| {
            crate::chatgpt_memory::stream_measured(reader, emit, || {}, exchange.agent())
        })
    }
    pub fn memory_interrupt(&self) -> impl FnMut() + use<> {
        let agent = self.agent.clone();
        move || agent.clone().shutdown()
    }

    fn memory_round(
        &mut self,
        exchange: &crate::chatgpt_memory::Exchange,
        emit: &mut dyn FnMut(&str) -> io::Result<()>,
    ) -> io::Result<crate::chatgpt_memory::Round> {
        use std::time::Instant;
        let renew = Instant::now();
        self.renew()?;
        eprintln!(
            "[perf] credential_check_ms={:.3}",
            renew.elapsed().as_secs_f64() * 1000.0
        );
        let start = Instant::now();
        let mut first_text = true;
        let timing = RoundIo::default();
        let mut emit_time = Duration::ZERO;
        let mut deltas = 0u64;
        let result = self.send_with(exchange.wire(), Some(&timing), |reader| {
            eprintln!(
                "[perf] response_ready_ms={:.3}",
                start.elapsed().as_secs_f64() * 1000.0
            );
            crate::chatgpt_memory::stream_observed(
                reader,
                |text| {
                    if first_text {
                        first_text = false;
                        eprintln!(
                            "[perf] first_text_ms={:.3}",
                            start.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    let start = Instant::now();
                    let result = emit(text);
                    emit_time += start.elapsed();
                    deltas += 1;
                    result
                },
                || {
                    eprintln!(
                        "[perf] first_sse_event_ms={:.3}",
                        start.elapsed().as_secs_f64() * 1000.0
                    );
                },
            )
        });
        let elapsed = start.elapsed();
        let headers = timing.headers.get();
        let reads = timing.reads.get();
        eprintln!(
            "\n[perf] provider_round_ms={:.3} request_bytes={} ok={}",
            ms(elapsed),
            exchange.wire().len(),
            result.is_ok()
        );
        eprintln!(
            "[perf] http_send_to_headers_ms={:.3} body_read_ms={:.3} emit_commit_display_ms={:.3} other_client_wall_ms={:.3} body_read_calls={} body_bytes={} text_deltas={deltas}",
            ms(headers),
            ms(reads),
            ms(emit_time),
            ms(elapsed.saturating_sub(headers + reads + emit_time)),
            timing.calls.get(),
            timing.bytes.get()
        );
        result
    }
}

/// Encoded request bound to the exact validated connection. Owned wire only;
/// no history copy or credentials leave the adapter.
// An independently interruptible operation, not a second profile owner.
pub struct ChildRequest {
    agent: Option<ureq::Agent>,
    token: Box<str>,
    wire: Vec<u8>,
}
/// Owned across rounds by exactly one child. Transfer it between the
/// worker and foreground on each tool receipt, without a second profile
/// owner or copies of the request/continuation.
pub struct ChildAgent {
    agent: Option<ureq::Agent>,
    token: Box<str>,
    exchange: crate::chatgpt_memory::Exchange,
    usage: Option<super::Usage>,
}
impl ChildAgent {
    /// Allocate the independent transport only when the child gets a worker.
    pub fn activate(&mut self) -> ChildInterrupt {
        ChildInterrupt(self.agent.get_or_insert_with(agent).clone())
    }
    /// Pending approvals do not occupy a transport or a live socket.
    pub fn park(&mut self) {
        self.agent.take();
    }
    pub fn exchange(&mut self) -> &mut crate::chatgpt_memory::Exchange {
        &mut self.exchange
    }
    pub fn usage(&self) -> Option<super::Usage> {
        self.usage
    }
    pub fn round(
        mut self,
        emit: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<(Self, crate::chatgpt_memory::Round)> {
        let (round, usage) = send_response(
            self.agent
                .as_ref()
                .ok_or_else(|| io::Error::other("child transport not active"))?,
            &self.token,
            self.exchange.wire(),
            None,
            |reader| crate::chatgpt_memory::stream_measured(reader, emit, || {}, true),
        )?;
        self.usage = super::Usage::sum(self.usage, usage);
        Ok((self, round))
    }
}
pub struct ChildInterrupt(ureq::Agent);
impl ChildInterrupt {
    pub fn stop(&self) {
        self.0.clone().shutdown();
    }
}
impl ChildRequest {
    pub fn activate(&mut self) -> ChildInterrupt {
        ChildInterrupt(self.agent.get_or_insert_with(agent).clone())
    }
    pub fn generate(
        self,
        emit: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<Option<super::Usage>> {
        send_response(
            self.agent
                .as_ref()
                .ok_or_else(|| io::Error::other("child transport not active"))?,
            &self.token,
            &self.wire,
            None,
            |reader| consume_smoke_usage(reader, emit),
        )
    }
}
fn send_response<T>(
    agent: &ureq::Agent,
    token: &str,
    request: &[u8],
    timing: Option<&RoundIo>,
    consume: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
) -> io::Result<T> {
    let started = timing.map(|_| Instant::now());
    let response = agent
        .post(RESPONSES_URL)
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream")
        .send(request);
    if let (Some(timing), Some(started)) = (timing, started) {
        timing.headers.set(started.elapsed());
    }
    let response = response.map_err(|_| error("Responses request failed; no automatic retry"))?;
    let (parts, mut body) = response.into_parts();
    let reader = BufReader::new(ObservedRead {
        inner: body.as_reader(),
        timing,
    });
    consume_http::<false, _>(
        parts.status.as_u16(),
        &parts.headers,
        reader,
        timing,
        consume,
    )
}

pub struct Prepared<'c> {
    connection: &'c mut Connection,
    wire: Vec<u8>,
}
fn model_catalog(a: &ureq::Agent, token: &str) -> io::Result<Vec<u8>> {
    get(a, MODELS_URL, Some(token))
}

#[cfg(test)]
fn legacy_catalog_choices(wire: &[u8]) -> io::Result<Vec<std::sync::Arc<str>>> {
    let mut choices = Vec::new();
    super::models(wire, |id, _| {
        if choices.len() >= 1024 || !super::valid_model_id(id) {
            return Err(error("invalid model choice catalog"));
        }
        choices.push(std::sync::Arc::<str>::from(id));
        Ok(())
    })?;
    if choices.is_empty() {
        return Err(error("empty model catalog"));
    }
    Ok(choices)
}

fn catalog_member(choices: &ModelChoices, model: &str) -> io::Result<usize> {
    choices
        .iter()
        .position(|m| m == model)
        .ok_or_else(|| error("model not in account catalog"))
}

fn validate_model(a: &ureq::Agent, token: &str, model: &str) -> io::Result<()> {
    if !super::contains_model(&model_catalog(a, token)?, model)? {
        return Err(error("model not in account catalog"));
    }
    Ok(())
}
impl Prepared<'_> {
    // The existing worker owns the mutable connection. A cancellation closure
    // retains only an Arc-backed Agent handle, not credentials or a new worker.
    pub fn interrupt(&self) -> impl FnMut() + use<> {
        let agent = self.connection.agent.clone();
        move || agent.clone().shutdown()
    }
    pub fn generate(self, emit: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
        self.connection.renew()?;
        self.connection.send(&self.wire, emit)
    }

    pub fn generate_usage(
        self,
        emit: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<Option<super::Usage>> {
        self.connection.renew()?;
        self.connection
            .send_with(&self.wire, None, |reader| consume_smoke_usage(reader, emit))
    }
}

pub fn test(dir: &Path, model: &str) -> io::Result<()> {
    let mut connection = Connection::open(dir, model)?;
    println!("Using ChatGPT plan. One explicit smoke request. Manage usage: {USAGE}");
    let mut out = io::stdout().lock();
    connection.generate(
        &[Message {
            role: Role::User,
            content: "Say exactly: Hello, world!",
        }],
        |text| {
            write!(out, "{}", text.escape_debug())?;
            out.flush()
        },
    )?;
    writeln!(out, "\nCompleted")?;
    Ok(())
}

/// Explicit transport A/B; only the fixed public smoke prompt is sent.
pub fn transport_bench(dir: &Path, model: &str, pairs: usize) -> io::Result<()> {
    if !(1..=20).contains(&pairs) {
        return Err(error("transport benchmark needs 1..20 pairs per arm"));
    }
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    use ureq::unversioned::{
        resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
        transport::{
            Buffers, ConnectionDetails, Connector, DefaultConnector, NextTimeout, Transport,
        },
    };

    #[derive(Debug, Default)]
    struct ConnectStats {
        calls: AtomicU64,
        ns: AtomicU64,
        dns_calls: AtomicU64,
        dns_ns: AtomicU64,
        write_calls: AtomicU64,
        write_ns: AtomicU64,
        read_calls: AtomicU64,
        read_ns: AtomicU64,
    }
    fn add_time(counter: &AtomicU64, start: Instant) {
        counter.fetch_add(
            start.elapsed().as_nanos().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
    }
    #[derive(Debug)]
    struct MeasuredResolver {
        inner: DefaultResolver,
        stats: Arc<ConnectStats>,
    }
    impl Resolver for MeasuredResolver {
        fn resolve(
            &self,
            uri: &ureq::http::Uri,
            config: &ureq::config::Config,
            timeout: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, ureq::Error> {
            self.stats.dns_calls.fetch_add(1, Ordering::Relaxed);
            let start = Instant::now();
            let result = self.inner.resolve(uri, config, timeout);
            add_time(&self.stats.dns_ns, start);
            result
        }
    }
    #[derive(Debug)]
    struct MeasuredTransport {
        inner: Box<dyn Transport>,
        stats: Arc<ConnectStats>,
    }
    impl Transport for MeasuredTransport {
        fn buffers(&mut self) -> &mut dyn Buffers {
            self.inner.buffers()
        }
        fn transmit_output(
            &mut self,
            amount: usize,
            timeout: NextTimeout,
        ) -> Result<(), ureq::Error> {
            self.stats.write_calls.fetch_add(1, Ordering::Relaxed);
            let start = Instant::now();
            let result = self.inner.transmit_output(amount, timeout);
            add_time(&self.stats.write_ns, start);
            result
        }
        fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
            self.stats.read_calls.fetch_add(1, Ordering::Relaxed);
            let start = Instant::now();
            let result = self.inner.await_input(timeout);
            add_time(&self.stats.read_ns, start);
            result
        }
        fn is_open(&mut self) -> bool {
            self.inner.is_open()
        }
        fn is_tls(&self) -> bool {
            self.inner.is_tls()
        }
    }
    impl ConnectStats {
        fn snapshot(&self) -> [u64; 8] {
            [
                &self.calls,
                &self.ns,
                &self.dns_calls,
                &self.dns_ns,
                &self.write_calls,
                &self.write_ns,
                &self.read_calls,
                &self.read_ns,
            ]
            .map(|v| v.load(Ordering::Relaxed))
        }
    }
    #[derive(Debug)]
    struct MeasuredConnector {
        inner: DefaultConnector,
        stats: Arc<ConnectStats>,
    }
    impl Connector for MeasuredConnector {
        type Out = Box<dyn Transport>;
        fn connect(
            &self,
            details: &ConnectionDetails,
            chained: Option<()>,
        ) -> Result<Option<Self::Out>, ureq::Error> {
            self.stats.calls.fetch_add(1, Ordering::Relaxed);
            let start = Instant::now();
            let result = self.inner.connect(details, chained);
            add_time(&self.stats.ns, start);
            result.map(|transport| {
                transport.map(|inner| {
                    Box::new(MeasuredTransport {
                        inner,
                        stats: self.stats.clone(),
                    }) as Box<dyn Transport>
                })
            })
        }
    }

    let start = Instant::now();
    let mut connection = Connection::open(dir, model)?;
    let config = connection.agent.config().clone();
    println!(
        "[ab] admission_ms={:.3} pairs_per_arm={pairs} requests={}",
        ms(start.elapsed()),
        pairs * 4
    );
    let mut wire = Vec::new();
    super::encode(
        model,
        &[Message {
            role: Role::User,
            content: "Say exactly: Hello, world!",
        }],
        &mut wire,
    )?;
    fn probe(
        c: &Connection,
        wire: &[u8],
        drain: bool,
        connects: &ConnectStats,
    ) -> io::Result<([f64; 4], u64)> {
        let before = connects.snapshot();
        let io = RoundIo {
            drain,
            ..Default::default()
        };
        let start = Instant::now();
        let mut first = None;
        let mut terminal = None;
        let mut output = String::new();
        let mut at_headers = before;
        let mut ready = Duration::ZERO;
        c.send_with(wire, Some(&io), |reader| {
            ready = start.elapsed();
            at_headers = connects.snapshot();
            consume_smoke(reader, |text| {
                if !text.is_empty() && first.is_none() {
                    first = Some(start.elapsed());
                }
                if output.len() + text.len() > 1024 {
                    return Err(error("benchmark text exceeds budget"));
                }
                output.push_str(text);
                Ok(())
            })?;
            terminal = Some(start.elapsed());
            Ok(())
        })?;
        if output.trim() != "Hello, world!" {
            return Err(error("benchmark response did not match fixed answer"));
        }
        let ttft = ms(first.ok_or_else(|| error("no benchmark text"))?);
        let completed = ms(terminal.ok_or_else(|| error("no benchmark terminal"))?);
        let total = ms(start.elapsed());
        let headers = ms(io.headers.get());
        let after = connects.snapshot();
        let new_connects = after[0] - before[0];
        let to_headers: [u64; 8] = std::array::from_fn(|i| at_headers[i] - before[i]);
        let rest: [u64; 8] = std::array::from_fn(|i| after[i] - at_headers[i]);
        let ns_ms = |ns: u64| ns as f64 / 1_000_000.0;
        let connector_ms = ns_ms(after[1] - before[1]);
        let measured_ms = ns_ms(to_headers[1] + to_headers[3] + to_headers[5] + to_headers[7]);
        println!(
            "[trace] before_sse_dns_calls={} dns_ms={:.3} tcp_tls_ms={:.3} tls_write_calls={} tls_write_ms={:.3} tls_read_calls={} tls_read_ms={:.3} pre_sse_other_ms={:.3} after_sse_tls_read_calls={} after_sse_tls_read_ms={:.3}",
            to_headers[2],
            ns_ms(to_headers[3]),
            ns_ms(to_headers[1]),
            to_headers[4],
            ns_ms(to_headers[5]),
            to_headers[6],
            ns_ms(to_headers[7]),
            (ms(ready) - measured_ms).max(0.0),
            rest[6],
            ns_ms(rest[7])
        );
        println!(
            "[ab] headers_ms={headers:.3} ttft_ms={ttft:.3} completed_ms={completed:.3} total_ms={total:.3} drain_ms={:.3} tail_bytes={} new_connector_calls={new_connects} connector_ms={connector_ms:.3}",
            ms(io.tail_time.get()),
            io.tail_bytes.get()
        );
        Ok(([headers, ttft, completed, total], new_connects))
    }
    let mut samples = [Vec::new(), Vec::new()];
    let mut probe_reused = [0usize; 2];
    let mut probe_connects = [0u64; 2];
    // AB/BA order reduces drift; each pair starts with a fresh transport.
    // Probe always stops at terminal, so only the preceding prime differs.
    for i in 0..pairs {
        for arm in [i % 2, 1 - i % 2] {
            connection.renew()?;
            let connects = Arc::new(ConnectStats::default());
            connection.agent = ureq::Agent::with_parts(
                config.clone(),
                MeasuredConnector {
                    inner: DefaultConnector::default(),
                    stats: connects.clone(),
                },
                MeasuredResolver {
                    inner: DefaultResolver::default(),
                    stats: connects.clone(),
                },
            );
            let label = if arm == 0 { "stop" } else { "drain" };
            println!("[ab] pair={} arm={label} phase=prime", i + 1);
            let (prime, prime_connects) = probe(&connection, &wire, arm == 1, &connects)?;
            if prime_connects == 0 {
                return Err(error("benchmark cold connection counter did not trigger"));
            }
            connection.local.check()?;
            if expires_soon(connection.expires_at)? {
                return Err(error(
                    "credentials near expiry; restart benchmark after renewal",
                ));
            }
            println!("[ab] pair={} arm={label} phase=probe", i + 1);
            let (next, new_connects) = probe(&connection, &wire, false, &connects)?;
            probe_reused[arm] += usize::from(new_connects == 0);
            probe_connects[arm] += new_connects;
            samples[arm].push((prime, next));
        }
    }
    for (arm, rows) in samples.iter().enumerate() {
        let label = if arm == 0 { "stop" } else { "drain" };
        println!(
            "[ab-summary] arm={label} probes={} probes_without_new_connector={} probe_new_connector_calls={}",
            rows.len(),
            probe_reused[arm],
            probe_connects[arm]
        );
        for (index, metric) in ["headers", "ttft", "completed", "total"]
            .into_iter()
            .enumerate()
        {
            for (phase, which) in [("prime", 0), ("probe", 1), ("pair_sum", 2)] {
                if which == 2 && index != 3 {
                    continue;
                }
                let mut values: Vec<f64> = rows
                    .iter()
                    .map(|(a, b)| match which {
                        0 => a[index],
                        1 => b[index],
                        _ => a[index] + b[index],
                    })
                    .collect();
                values.sort_by(f64::total_cmp);
                let quantile =
                    |q: f64| values[((values.len() as f64 * q).ceil() as usize).max(1) - 1];
                println!(
                    "[ab-summary] arm={label} phase={phase} metric={metric} n={} p50_ms={:.3} p95_ms={:.3}",
                    values.len(),
                    quantile(0.5),
                    quantile(0.95)
                );
            }
        }
    }
    Ok(())
}

/// Explicit single-turn, interactive memory qualification. The directory
/// and destination are selected locally before any tools are advertised.
/// The user may grant a bounded read-only scope for this turn or require each call's consent.
pub fn memory_test(journal: &Path, profile: &Path, model: &str, root: &Path) -> io::Result<()> {
    use crate::{chatgpt_memory, memory::Scope, runtime::Runtime};
    use std::{cell::Cell, io::IsTerminal, time::Instant};

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || !io::stderr().is_terminal() {
        return Err(error(
            "memory qualification requires an interactive terminal",
        ));
    }
    fn line(input: &mut impl BufRead, limit: usize) -> io::Result<String> {
        let mut line = String::new();
        (&mut *input)
            .take((limit + 1) as u64)
            .read_line(&mut line)?;
        if !line.ends_with('\n') || line.len() > limit {
            return Err(error("incomplete or oversized terminal input"));
        }
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
        Ok(line)
    }
    let scope_start = Instant::now();
    let scope = Scope::open(root)?;
    eprintln!(
        "[perf] scope_open_ms={:.3}",
        scope_start.elapsed().as_secs_f64() * 1000.0
    );
    eprintln!(
        "Memory scope: {:?}; destination: ChatGPT profile {:?}, model {:?}",
        root, profile, model
    );
    eprintln!(
        "One turn, at most four approved reads. Initial input contains no old journal contents."
    );
    eprint!("Prompt: ");
    io::stderr().flush()?;
    let mut input = io::stdin().lock();
    let input_start = Instant::now();
    let prompt = line(&mut input, chatgpt_memory::MAX_PROMPT)?;
    eprintln!(
        "[perf] prompt_input_ms={:.3}",
        input_start.elapsed().as_secs_f64() * 1000.0
    );
    if prompt.trim().is_empty() {
        return Err(error("empty memory prompt"));
    }

    eprintln!(
        "Authorize up to four memory tool calls in this scope and transmission of their results to the selected ChatGPT account for this turn only?"
    );
    eprint!("Type yes to grant this turn, ask to approve each call, anything else to cancel: ");
    io::stderr().flush()?;
    let consent_start = Instant::now();
    let grant = match line(&mut input, 32)?.as_str() {
        "yes" => true,
        "ask" => false,
        _ => return Err(error("memory scope not authorized")),
    };
    eprintln!(
        "[perf] consent_input_ms={:.3}",
        consent_start.elapsed().as_secs_f64() * 1000.0
    );
    let active_start = Instant::now();
    let mut connection = Connection::open(profile, model)?;
    eprintln!(
        "[perf] connection_open_ms={:.3}",
        active_start.elapsed().as_secs_f64() * 1000.0
    );
    let journal_start = Instant::now();
    let mut runtime = Runtime::default();
    let session = runtime.create(journal)?;
    eprintln!(
        "[perf] journal_create_ms={:.3}",
        journal_start.elapsed().as_secs_f64() * 1000.0
    );
    let mut out = io::stdout().lock();
    let local_start = Cell::new(None::<Instant>);
    let manual_wait = Cell::new(std::time::Duration::ZERO);
    let mut rounds = 0u32;
    let display = Cell::new(Duration::ZERO);
    let result = chatgpt_memory::run_turn(
        &mut runtime,
        (session, model, &prompt),
        &scope,
        (
            |exchange: &chatgpt_memory::Exchange, emit: &mut dyn FnMut(&str) -> io::Result<()>| {
                if let Some(start) = local_start.take() {
                    eprintln!(
                        "[perf] local_tool_transaction_ms={:.3}",
                        start.elapsed().as_secs_f64() * 1000.0
                    );
                }
                rounds += 1;
                eprintln!("[perf] round={rounds}");
                connection.memory_round(exchange, emit)
            },
            |shown: &str| {
                eprintln!("\nMemory request: {:?}", shown);
                if grant {
                    local_start.set(Some(Instant::now()));
                    return Ok(true);
                }
                eprintln!(
                    "Allow this scoped read and send the resulting text to the selected ChatGPT account?"
                );
                eprint!("Type yes to approve, anything else to deny: ");
                io::stderr().flush()?;
                let start = Instant::now();
                let allowed = line(&mut input, 32)? == "yes";
                let waited = start.elapsed();
                manual_wait.set(manual_wait.get() + waited);
                eprintln!(
                    "[perf] tool_consent_input_ms={:.3}",
                    waited.as_secs_f64() * 1000.0
                );
                local_start.set(Some(Instant::now()));
                Ok(allowed)
            },
            |text: &str| {
                let started = Instant::now();
                let result = (|| {
                    write!(out, "{}", text.escape_debug())?;
                    out.flush()
                })();
                display.set(display.get() + started.elapsed());
                result
            },
        ),
    );
    let closed = runtime.close(session);
    let elapsed = active_start.elapsed();
    eprintln!("[perf] terminal_display_total_ms={:.3}", ms(display.get()));
    eprintln!(
        "[perf] active_total_ms={:.3} excluding_tool_consent_ms={:.3} rounds={rounds} ok={}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.saturating_sub(manual_wait.get()).as_secs_f64() * 1000.0,
        result.is_ok() && closed.is_ok()
    );
    result?;
    closed?;
    writeln!(out, "\nCompleted")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
    };
    #[test]
    fn diagnostic_drain_is_bounded_and_only_after_success() {
        let timing = RoundIo {
            drain: true,
            ..Default::default()
        };
        let mut reader = std::io::Cursor::new(b"tail");
        assert_eq!(
            consume_response(&mut reader, Some(&timing), |_| Ok(42)).unwrap(),
            42
        );
        assert_eq!(timing.tail_bytes.get(), 4);
        assert_eq!(reader.position(), 4);
        let mut reader = std::io::Cursor::new(b"tail");
        assert!(
            consume_response::<()>(&mut reader, Some(&timing), |_| Err(error("bad terminal")))
                .is_err()
        );
        assert_eq!(reader.position(), 0);
        let mut reader = std::io::Cursor::new(vec![b'x'; 65537]);
        assert!(drain_tail(&mut reader).is_err());
        let mut reader = std::io::Cursor::new(b"tail");
        assert!(consume_response(&mut reader, None, |_| Ok(())).is_ok());
        assert_eq!(reader.position(), 0);
    }
    const RESPONSE_FIXTURE: &[u8] = b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello\"}\n\ndata: {\"type\":\"response.completed\"}\n\n";

    fn response_case<const EAGER: bool>(
        status: u16,
        headers: &ureq::http::HeaderMap,
        wire: &[u8],
    ) -> (io::Result<()>, u64, usize) {
        let mut reader = std::io::Cursor::new(wire);
        let mut bytes = 0usize;
        let result = consume_http::<EAGER, _>(status, headers, &mut reader, None, |r| {
            consume_smoke(r, |text| {
                bytes += text.len();
                std::hint::black_box(text);
                Ok(())
            })
        });
        (result, reader.position(), bytes)
    }

    #[test]
    fn diagnostic_header_lazy_matches_eager() {
        use ureq::http::{HeaderMap, HeaderValue};
        for id in ["", "req_fixture", "unsafe id", &"x".repeat(101)] {
            for (status, media, body) in [
                (200, Some("text/event-stream"), RESPONSE_FIXTURE),
                (200, None, RESPONSE_FIXTURE),
                (200, None, b"<html>not SSE".as_slice()),
                (
                    403,
                    Some("application/json"),
                    br#"{"error":{"code":"denied","param":"model","message":"secret"}}"#.as_slice(),
                ),
                (503, Some("text/plain"), b"secret".as_slice()),
                (200, Some("text/event-stream"), b"data: {}\n\n".as_slice()),
                (200, Some("text/html"), b"<html>secret".as_slice()),
            ] {
                let mut h = HeaderMap::new();
                h.insert("x-request-id", HeaderValue::from_str(id).unwrap());
                if let Some(media) = media {
                    h.insert("content-type", HeaderValue::from_str(media).unwrap());
                }
                let normalize = |(r, pos, n): (io::Result<()>, u64, usize)| {
                    (r.map_err(|e| (e.kind(), e.to_string())), pos, n)
                };
                assert_eq!(
                    normalize(response_case::<true>(status, &h, body)),
                    normalize(response_case::<false>(status, &h, body))
                );
            }
        }
        let mut h = HeaderMap::new();
        h.insert("x-request-id", HeaderValue::from_bytes(b"\xff").unwrap());
        assert_eq!(
            response_case::<true>(403, &h, b"{}")
                .0
                .unwrap_err()
                .to_string(),
            response_case::<false>(403, &h, b"{}")
                .0
                .unwrap_err()
                .to_string()
        );
    }

    #[test]
    #[ignore = "matched isolated response diagnostic A/B"]
    fn diagnostic_header_ab() {
        use crate::process::probe::snapshot;
        use std::hint::black_box;
        use ureq::http::{HeaderMap, HeaderValue};
        for (case, status, media, wire) in [
            ("sse", 200, Some("text/event-stream"), RESPONSE_FIXTURE),
            ("missing", 200, None, RESPONSE_FIXTURE),
            (
                "error",
                403,
                Some("application/json"),
                br#"{"error":{"code":"denied","param":"model","message":"secret"}}"#.as_slice(),
            ),
            ("missing-error", 200, None, b"<html>invalid".as_slice()),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(
                "x-request-id",
                HeaderValue::from_static("req_0123456789abcdef0123456789abcdef"),
            );
            if let Some(media) = media {
                headers.insert("content-type", HeaderValue::from_static(media));
            }
            let mut samples = [[0u128; 51]; 2];
            let mut counts = [(0u64, 0u64); 2];
            let [a, b] = &mut samples;
            for (round, (a, b)) in a.iter_mut().zip(b).enumerate() {
                let pair = [a, b];
                for arm in [round % 2, 1 - round % 2] {
                    let before = snapshot();
                    let t = Instant::now();
                    for _ in 0..256 {
                        let result = if arm == 0 {
                            response_case::<true>(status, black_box(&headers), black_box(wire))
                        } else {
                            response_case::<false>(status, black_box(&headers), black_box(wire))
                        };
                        assert_eq!(result.0.is_ok(), case == "sse" || case == "missing");
                        drop(black_box(result));
                    }
                    *pair[arm] = t.elapsed().as_nanos() / 256;
                    let after = snapshot();
                    counts[arm].0 += after.0 - before.0;
                    counts[arm].1 += after.1 - before.1;
                }
            }
            for arm in 0..2 {
                samples[arm].sort_unstable();
                println!(
                    "S3 case={case} arm={arm} p50_ns={} p95_ns={} alloc={} bytes={} ops={}",
                    samples[arm][25],
                    samples[arm][48],
                    counts[arm].0,
                    counts[arm].1,
                    51 * 256
                );
            }
        }
    }

    #[test]
    fn response_errors_are_bounded_and_do_not_echo_messages() {
        let diagnostic = response_diagnostic(403, "application/json", Some("req_fixture"), br#"{"error":{"code":"subscription_sharing_user_not_eligible","param":"model","message":"secret text"}}"#).to_string();
        assert!(diagnostic.contains("HTTP 403"));
        assert!(diagnostic.contains("code=subscription_sharing_user_not_eligible"));
        assert!(diagnostic.contains("param=model"));
        assert!(diagnostic.contains("request-id=req_fixture"));
        assert!(!diagnostic.contains("secret text"));
        let detail = response_diagnostic(
            503,
            "application/json",
            Some("bad\nheader"),
            br#"{"detail":"sensitive detail"}"#,
        )
        .to_string();
        assert!(detail.contains("body=detail"));
        assert!(!detail.contains("sensitive"));
        assert!(detail.contains("request-id=-"));
        assert!(
            response_diagnostic(200, "text/html", None, b"<html>secret</html>")
                .to_string()
                .contains("body=markup")
        );
    }
    #[test]
    fn missing_content_type_requires_sse_and_completed_text() {
        let wire = b"event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\"}\n\n";
        assert!(sse_prefix(wire));
        assert!(sse_prefix(b"data: {}"));
        assert!(!sse_prefix(b"<html>not an event stream"));
        assert!(!sse_prefix(b"HTTP/1.1 200 OK"));
        assert!(!sse_prefix(b"{\"type\":\"response.completed\"}"));
        let mut reader = std::io::Cursor::new(wire.as_slice());
        let mut prefix = Vec::new();
        std::io::Read::take(&mut reader, 256)
            .read_until(b'\n', &mut prefix)
            .unwrap();
        let mut output = String::new();
        consume_smoke(std::io::Cursor::new(prefix).chain(reader), |s| {
            output.push_str(s);
            Ok(())
        })
        .unwrap();
        assert_eq!(output, "Hello");
        assert!(
            consume_smoke(
                std::io::Cursor::new(b"data: {\"type\":\"response.completed\"}\n\n"),
                |_| Ok(())
            )
            .is_err()
        );
        assert!(
            consume_smoke(
                std::io::Cursor::new(
                    b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello\"}\n\n"
                ),
                |_| Ok(())
            )
            .is_err()
        );
    }
    #[test]
    fn registration_uses_fresh_pkce_and_own_identity() {
        let a = Attempt::new(1455).unwrap();
        let b = Attempt::new(1455).unwrap();
        assert_ne!(a.state, b.state);
        assert_ne!(a.nonce, b.nonce);
        assert_ne!(a.verifier, b.verifier);
        let host = host_id().unwrap();
        assert_eq!(host.len(), 45);
        let url = a.url(&host, CLIENT);
        let q: std::collections::HashMap<_, _> =
            form_urlencoded::parse(url.split_once('?').unwrap().1.as_bytes())
                .into_owned()
                .collect();
        assert_eq!(q["client_id"], CLIENT);
        assert_eq!(q["agent_name_hint"], "ovvu");
        assert_eq!(q["redirect_uri"], a.redirect(&mut [0; 64]));
        assert_eq!(q["resource"], RESOURCE);
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(
            q["code_challenge"],
            URL_SAFE_NO_PAD.encode(
                digest::digest(
                    &digest::SHA256,
                    URL_SAFE_NO_PAD.encode(a.verifier).as_bytes()
                )
                .as_ref()
            )
        );
        assert!(q["scope"].split_ascii_whitespace().any(|s| s == PLAN_SCOPE));
        assert!(!a.url(&host, "oaiapp_saved").contains("agent_name_hint"));
    }
    // Independent GEN97 URL construction, compiled only in tests.
    fn legacy_pkce_url(a: &Attempt, host: &str, client: &str) -> (String, usize, usize) {
        let state = URL_SAFE_NO_PAD.encode(a.state);
        let nonce = URL_SAFE_NO_PAD.encode(a.nonce);
        let verifier = URL_SAFE_NO_PAD.encode(a.verifier);
        let redirect = format!("http://127.0.0.1:{}{CALLBACK}", a.port);
        let challenge =
            URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()).as_ref());
        let mut q = form_urlencoded::Serializer::new(String::new());
        q.extend_pairs([
            ("client_id", client),
            ("ext_agent_host_id", host),
            ("response_type", "code"),
            ("redirect_uri", &redirect),
            ("scope", SCOPES),
            ("resource", RESOURCE),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge_method", "S256"),
            ("code_challenge", &challenge),
        ]);
        if client == CLIENT {
            q.append_pair("agent_name_hint", "ovvu");
        }
        let heap = state.capacity() + nonce.capacity() + verifier.capacity() + redirect.capacity();
        (
            format!("{AUTHORIZE}?{}", q.finish()),
            std::mem::size_of::<[String; 4]>(),
            heap,
        )
    }
    #[test]
    fn pkce_wire_is_identical_and_state_has_no_heap() {
        for port in [1, 1455, 65535] {
            let a = Attempt {
                state: [1; 32],
                nonce: [2; 32],
                verifier: [3; 32],
                port,
            };
            for client in [CLIENT, "oaiapp_fixture"] {
                let (reference, stack, heap) = legacy_pkce_url(&a, "urn:uuid:fixture", client);
                assert_eq!(a.url("urn:uuid:fixture", client), reference);
                assert!(std::mem::size_of::<Attempt>() < stack + heap);
            }
            let state = URL_SAFE_NO_PAD.encode(a.state);
            let valid = format!("{CALLBACK}?state={state}&client_id=oaiapp_test&code=a%2Bb");
            assert_eq!(
                a.callback(&valid, CLIENT).unwrap(),
                ("oaiapp_test".into(), "a+b".into())
            );
            assert!(a.callback(&format!("{valid}&code=again"), CLIENT).is_err());
        }
    }
    #[test]
    #[ignore = "isolated offline allocation comparison, same entropy and exact URL"]
    fn pkce_alloc_ab() {
        let a = Attempt {
            state: [1; 32],
            nonce: [2; 32],
            verifier: [3; 32],
            port: 1455,
        };
        let host = "urn:uuid:00000000-0000-4000-8000-000000000001";
        let (reference, old_stack, old_heap) = legacy_pkce_url(&a, host, CLIENT);
        assert_eq!(reference, a.url(host, CLIENT));
        for round in 0..6 {
            for mode in if round % 2 == 0 {
                ["old", "new"]
            } else {
                ["new", "old"]
            } {
                let before = crate::process::probe::snapshot();
                let start = Instant::now();
                for _ in 0..10000 {
                    let wire = if mode == "old" {
                        legacy_pkce_url(std::hint::black_box(&a), host, CLIENT).0
                    } else {
                        std::hint::black_box(&a).url(host, CLIENT)
                    };
                    assert_eq!(wire, reference);
                    std::hint::black_box(wire);
                }
                let elapsed = start.elapsed().as_nanos();
                let after = crate::process::probe::snapshot();
                let (stack, heap) = if mode == "old" {
                    (old_stack, old_heap)
                } else {
                    (std::mem::size_of::<Attempt>(), 0)
                };
                println!(
                    "pkce_ab round={round} mode={mode} stack_bytes={stack} retained_heap={heap} iterations=10000 calls={} requested_bytes={} ns={elapsed}",
                    after.0 - before.0,
                    after.1 - before.1
                );
            }
        }
    }

    #[test]
    fn callback_requires_exact_state_and_issued_client() {
        let a = Attempt::new(1455).unwrap();
        let valid = format!(
            "{CALLBACK}?state={}&client_id=oaiapp_test&code=sample",
            ascii(&encoded(&a.state))
        );
        assert_eq!(
            a.callback(&valid, CLIENT).unwrap(),
            ("oaiapp_test".into(), "sample".into())
        );
        assert!(a.callback(&valid, "oaiapp_other").is_err());
        assert!(
            a.callback(&format!("{valid}&state=duplicate"), CLIENT)
                .is_err()
        );
        assert!(
            a.callback(&valid.replace(ascii(&encoded(&a.state)), "bad"), CLIENT)
                .is_err()
        );
        assert!(
            a.callback(
                &format!("{CALLBACK}?state={}&code=sample", ascii(&encoded(&a.state))),
                CLIENT
            )
            .is_err()
        );
        assert!(
            a.callback(&format!("{valid}&error=access_denied"), CLIENT)
                .is_err()
        );
    }
    #[test]
    fn no_plan_without_granted_scope_and_valid_bearer() {
        let mut t: Tokens = Tokens {
            id_token: "dummy".into(),
            access_token: "dummy".into(),
            refresh_token: "dummy".into(),
            token_type: "Bearer".into(),
            scope: "openid".into(),
            expires_in: 3600,
        };
        assert!(!t.usable());
        t.scope = SCOPES.into();
        assert!(t.usable());
        t.access_token = "bad\nheader".into();
        assert!(!t.usable());
    }
    #[test]
    fn rejects_unsigned_or_unknown_key_id_tokens() {
        assert!(
            validate_identity("not-a-token", br#"{"keys":[]}"#, "oaiapp_test", "nonce").is_err()
        );
    }
    #[test]
    fn verifies_actual_signed_id_token_and_rejects_wrong_claims() {
        use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let signer =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                .unwrap();
        let public = signer.public_key().as_ref();
        assert_eq!(public.len(), 65);
        let jwks=serde_json::to_vec(&serde_json::json!({"keys":[{"kty":"EC","crv":"P-256","kid":"fixture","alg":"ES256","use":"sig","x":URL_SAFE_NO_PAD.encode(&public[1..33]),"y":URL_SAFE_NO_PAD.encode(&public[33..])}]})).unwrap();
        let t = now().unwrap();
        let good = serde_json::json!({"iss":ISSUER,"aud":["oaiapp_fixture"],"sub":"subject","nonce":"nonce","iat":t,"exp":t+300});
        let sign = |claims: &serde_json::Value| {
            let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"ES256","kid":"fixture","typ":"JWT"}"#);
            let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
            let data = format!("{header}.{payload}");
            let sig = signer.sign(&rng, data.as_bytes()).unwrap();
            format!("{data}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
        };
        let valid = sign(&good);
        // An octet JWK carrying the same public point must not be used as EC.
        let wrong_family = serde_json::to_vec(&serde_json::json!({"keys":[{"kty":"oct","kid":"fixture","k":URL_SAFE_NO_PAD.encode(public)}]})).unwrap();
        assert!(validate_identity(&valid, &wrong_family, "oaiapp_fixture", "nonce").is_err());
        assert_eq!(
            validate_identity(&valid, &jwks, "oaiapp_fixture", "nonce")
                .unwrap()
                .sub,
            "subject"
        );
        assert!(validate_identity(&valid, &jwks, "oaiapp_other", "nonce").is_err());
        assert!(validate_identity(&valid, &jwks, "oaiapp_fixture", "other").is_err());
        for (key, value) in [
            ("iss", serde_json::json!("https://example.invalid")),
            ("exp", serde_json::json!(t - 60)),
            ("iat", serde_json::json!(t + 60)),
            ("aud", serde_json::json!(["oaiapp_fixture", "oaiapp_other"])),
        ] {
            let mut bad = good.clone();
            bad[key] = value;
            assert!(validate_identity(&sign(&bad), &jwks, "oaiapp_fixture", "nonce").is_err());
        }
        // Reuse the same signed fixture for renewal, including the OIDC
        // refresh case where the new token omits the original browser nonce.
        let path = std::env::temp_dir().join(format!("ovvu-renewal-{}", opaque().unwrap()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        let local = Local::open(&path, true).unwrap();
        let mut p = fixture_profile(local.host().unwrap(), 2048);
        p.subject = "subject".into();
        p.tokens.id_token = valid.clone();
        p.tokens.refresh_token = "old+refresh&fixture".into();
        local.save(&p).unwrap();
        assert_eq!(
            connected_with(&local, None, |_| panic!("fresh profile must not renew"))
                .unwrap()
                .0
                .as_ref(),
            p.tokens.access_token
        );
        p.expires_at = t.saturating_sub(1);
        local.save(&p).unwrap();
        let prior = local.read(c"connection.json").unwrap().unwrap();
        let parsed = parse_profile(&prior).unwrap();
        let form = refresh_form(&parsed).unwrap();
        assert_eq!(
            form_urlencoded::parse(form.as_bytes()).collect::<Vec<_>>(),
            vec![
                ("grant_type".into(), "refresh_token".into()),
                ("client_id".into(), "oaiapp_fixture".into()),
                ("refresh_token".into(), "old+refresh&fixture".into()),
                ("resource".into(), RESOURCE.into()),
            ]
        );
        assert!(Local::open(&path, false).is_err());
        let response = |token: &str, scope: &str, refresh: &str, expires: u64| {
            serde_json::to_vec(&serde_json::json!({"id_token":token,"access_token":"new-access","refresh_token":refresh,"token_type":"Bearer","scope":scope,"expires_in":expires})).unwrap()
        };
        let apply = |status, bytes: &[u8]| {
            connected_with(&local, None, |profile| {
                refresh_result(&local, profile, status, bytes, || Ok(jwks.clone()))
            })
        };
        for (key, value) in [
            ("sub", serde_json::json!("different-subject")),
            ("aud", serde_json::json!("oaiapp_other")),
            ("nonce", serde_json::json!("wrong-nonce")),
            ("iss", serde_json::json!("https://example.invalid")),
        ] {
            let mut bad = good.clone();
            bad[key] = value;
            assert!(apply(200, &response(&sign(&bad), SCOPES, "new-refresh", 3600)).is_err());
            assert_eq!(local.read(c"connection.json").unwrap().unwrap(), prior);
        }
        for bad in [
            response(&valid, SCOPES, p.tokens.refresh_token.as_str(), 3600),
            response(&valid, SCOPES, "new-refresh", 30),
            response("invalid.jwt", SCOPES, "new-refresh", 3600),
            b"{}".to_vec(),
        ] {
            assert!(apply(200, &bad).is_err());
            assert_eq!(local.read(c"connection.json").unwrap().unwrap(), prior);
        }
        for (status, error) in [
            (503, "invalid_grant"),
            (429, "temporarily_unavailable"),
            (400, "invalid_client"),
            (401, "unknown_error"),
        ] {
            let body = serde_json::to_vec(&serde_json::json!({"error":error})).unwrap();
            assert!(apply(status, &body).is_err());
            assert_eq!(local.read(c"connection.json").unwrap().unwrap(), prior);
        }
        assert!(connected_with(&local, None, |_| Err(error("fixture network failure"))).is_err());
        assert_eq!(local.read(c"connection.json").unwrap().unwrap(), prior);
        let mut no_nonce = good.clone();
        no_nonce.as_object_mut().unwrap().remove("nonce");
        let renewed = sign(&no_nonce);
        assert!(validate_identity(&renewed, &jwks, "oaiapp_fixture", "nonce").is_err());
        let (access, expiry) =
            apply(200, &response(&renewed, SCOPES, "new-refresh", 3600)).unwrap();
        assert_eq!(access.as_ref(), "new-access");
        assert!(!expires_soon(expiry).unwrap());
        let saved = local.profile().unwrap().unwrap();
        assert_eq!(saved.tokens.refresh_token, "new-refresh");
        assert_eq!(saved.tokens.id_token, valid);
        assert_eq!(saved.expires_at, expiry);
        assert_eq!(fixture_connected(&local).unwrap().0.as_ref(), "new-access");
        // Scope reduction is durable but never permits inference or another refresh.
        local.write(c"connection.json", &prior).unwrap();
        assert!(apply(200, &response(&valid, "openid", "new-refresh", 3600)).is_err());
        let disabled = local.profile().unwrap().unwrap();
        assert_eq!(disabled.tokens.refresh_token, "new-refresh");
        assert!(!disabled.tokens.enabled());
        assert!(
            connected_with(&local, None, |_| panic!("disabled profile must not renew")).is_err()
        );
        // Known terminal refresh errors clear tokens and keep the registration.
        for code in [
            "invalid_grant",
            "invalid_refresh_token",
            "token_expired",
            "refresh_token_expired",
            "refresh_token_invalidated",
            "refresh_token_reused",
        ] {
            local.write(c"connection.json", &prior).unwrap();
            let body = serde_json::to_vec(&serde_json::json!({"error":code})).unwrap();
            assert!(apply(400, &body).is_err());
            let saved = local.profile().unwrap().unwrap();
            assert_eq!(saved.client_id, p.client_id);
            assert_eq!(saved.subject, p.subject);
            assert_eq!(saved.host, p.host);
            assert_eq!(saved.expires_at, 0);
            assert!(
                saved.tokens.access_token.is_empty()
                    && saved.tokens.refresh_token.is_empty()
                    && saved.tokens.id_token.is_empty()
            );
            assert!(
                connected_with(&local, None, |_| panic!("cleared profile must not renew")).is_err()
            );
        }
        let (prefix, signature) = valid.rsplit_once('.').unwrap();
        let mut bytes = URL_SAFE_NO_PAD.decode(signature).unwrap();
        bytes[0] ^= 1;
        assert!(
            validate_identity(
                &format!("{prefix}.{}", URL_SAFE_NO_PAD.encode(bytes)),
                &jwks,
                "oaiapp_fixture",
                "nonce"
            )
            .is_err()
        );
    }
    // Independently generated synthetic RSA-2048 fixture; no real token/key.
    fn rsa_fixture() -> (&'static str, Vec<u8>) {
        const N: &str = "33KM5OjMLUVKOq7j9nhBYpiurVkmxxYyktUpLicPNjIuRIfGTkhcFfMVJMYlt0-KWpbZ1FDDOqTc2ZhapmFzVAvhD5VmAAqH_olirmrScy2cG-fNcMD9ODbEB55PTAlimESrsU__ydHL-0ZdoMiCeYSFQvo4pCNmTYHPURBq8v1NjRO313stG3K_N67IUpTaewuJdvEZTEhe_XjH6vflGxYYM0r6gmPVxyFkwLzZXSnLXNrfMFl3xYoJmBnsQ4NvzRb9rmbHqJHbBw-Y0LUxsxj-8j1lPHMfFSzngAoJeUSh_5Mzsr1QOFGoBQ0gA7tnjn4IhoasEtxQLxS3sCZ9wQ";
        const TOKEN: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6InJzYS1maXh0dXJlIn0.eyJpc3MiOiJodHRwczovL2F1dGgub3BlbmFpLmNvbSIsImF1ZCI6Im9haWFwcF9maXh0dXJlIiwic3ViIjoic3ludGhldGljLXJzYSIsIm5vbmNlIjoibm9uY2UiLCJpYXQiOjE3MDAwMDAwMDAsImV4cCI6NDEwMjQ0NDgwMH0.wD2xxNA8zOuJS4RuxsjFONCvtbdhMVn0A86fo28ZwFPIBm6xS7fQtNPadY9YRxuK-XeImqwcpPSOoaxOkedmHNnzYR5aNFGbQP7wF5dU57HC9lsqeXJZMYl0PGSZLJKiJwP-LRZy0Qlx08YktRnXRNu0LcVmY6GMnbo6eroBTouUZUJgNyKp-v3CrmEgSqw5XcafKM_OT7YsWqXGcF-qSCHRrK9nbZ6fqnjVhiuLGThxhNfRK5jSEGLiLK0-mG23fdr50URiIBB79r_3ELArPHiNMy_vWj64sft4zzNat2dhke7PdLsTMkbkkcmeFAe2dzZul1N8V6yv7_xy6PeBMw";
        (TOKEN, serde_json::to_vec(&serde_json::json!({"keys":[{"kty":"RSA","kid":"rsa-fixture","alg":"RS256","use":"sig","n":N,"e":"AQAB"}]})).unwrap())
    }

    #[test]
    fn verifies_rs256_and_rejects_modified_signature_and_key() {
        let (token, jwks) = rsa_fixture();
        assert_eq!(
            validate_identity(token, &jwks, "oaiapp_fixture", "nonce")
                .unwrap()
                .sub,
            "synthetic-rsa"
        );
        let (prefix, sig) = token.rsplit_once('.').unwrap();
        let mut bytes = URL_SAFE_NO_PAD.decode(sig).unwrap();
        bytes[0] ^= 1;
        let bad = format!("{prefix}.{}", URL_SAFE_NO_PAD.encode(bytes));
        assert!(validate_identity(&bad, &jwks, "oaiapp_fixture", "nonce").is_err());
        let mut bad_keys: serde_json::Value = serde_json::from_slice(&jwks).unwrap();
        bad_keys["keys"][0]["n"] = serde_json::json!("AQ");
        assert!(
            validate_identity(
                token,
                &serde_json::to_vec(&bad_keys).unwrap(),
                "oaiapp_fixture",
                "nonce"
            )
            .is_err()
        );
        assert!(validate_identity(token, &jwks, "oaiapp_fixture", "wrong-nonce").is_err());
    }

    #[test]
    #[ignore = "explicit synthetic JWT verification benchmark"]
    fn rsa_verification_bench() {
        let (token, jwks) = rsa_fixture();
        for round in 0..6 {
            let start = Instant::now();
            for _ in 0..1000 {
                std::hint::black_box(
                    validate_identity(
                        std::hint::black_box(token),
                        std::hint::black_box(&jwks),
                        "oaiapp_fixture",
                        "nonce",
                    )
                    .unwrap(),
                );
            }
            println!(
                "round={round} rs256_1000_us={}",
                start.elapsed().as_micros()
            );
        }
    }

    // Historical path-based profile admission; test-only baseline, no live
    // credentials/network. Keep the old path+lock layout for existing probes.
    #[allow(dead_code)]
    struct PreviousLocal<'a> {
        dir: &'a Path,
        lock: std::fs::File,
    }
    impl<'a> PreviousLocal<'a> {
        fn open(dir: &'a Path) -> io::Result<Self> {
            use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
            let private = |meta: &fs::Metadata, directory| {
                (if directory {
                    meta.is_dir()
                } else {
                    meta.is_file()
                }) && meta.uid() == unsafe { libc::geteuid() }
                    && meta.permissions().mode() & 0o077 == 0
            };
            if !private(&fs::symlink_metadata(dir)?, true) {
                return Err(error("invalid baseline directory"));
            }
            let lock = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(dir.join("lock"))?;
            if !private(&lock.metadata()?, false)
                || unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
            {
                return Err(error("invalid baseline lock"));
            }
            Ok(Self { dir, lock })
        }
        fn read(&self, name: &str) -> io::Result<Vec<u8>> {
            use std::os::unix::fs::OpenOptionsExt;
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(self.dir.join(name))?;
            let meta = file.metadata()?;
            if !meta.is_file()
                || meta.uid() != unsafe { libc::geteuid() }
                || meta.permissions().mode() & 0o077 != 0
            {
                return Err(error("invalid baseline file"));
            }
            let mut bytes = Vec::new();
            file.take((crate::journal::MAX_PAYLOAD + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > crate::journal::MAX_PAYLOAD {
                return Err(error("baseline file exceeds budget"));
            }
            Ok(bytes)
        }
    }

    // Exact previously accepted Connection fields; offline fresh-profile A/B.
    #[allow(dead_code)]
    struct PreviousConnection<'a> {
        _lock: std::fs::File,
        access_token: Box<str>,
        expires_at: u64,
        agent: ureq::Agent,
        model: &'a str,
    }

    // Exact historical full-profile layout.
    #[allow(dead_code)]
    struct LegacyConnection<'a> {
        _local: PreviousLocal<'a>,
        profile: Profile,
        agent: ureq::Agent,
        model: &'a str,
    }

    fn fixture_profile(host: String, token_bytes: usize) -> Profile {
        Profile {
            client_id: "oaiapp_fixture".into(),
            subject: "synthetic-account".into(),
            host,
            expires_at: now().unwrap() + 3600,
            tokens: Tokens {
                id_token: "i".repeat(token_bytes),
                access_token: "a".repeat(2048),
                refresh_token: "r".repeat(token_bytes),
                token_type: "Bearer".into(),
                scope: SCOPES.into(),
                expires_in: 3600,
            },
        }
    }

    fn fixture_connected(local: &Local) -> io::Result<(Box<str>, u64)> {
        connected_with(local, None, |_| Err(error("expired fixture; no network")))
    }

    fn legacy_connected(local: &Local) -> io::Result<Profile> {
        let p = local
            .profile()?
            .ok_or_else(|| error("sign in with ChatGPT first"))?;
        if p.host != local.host()?
            || !p.tokens.usable()
            || now()?.saturating_add(30) >= p.expires_at
        {
            return Err(error(
                "connection expired or plan usage not granted; sign in again",
            ));
        }
        Ok(p)
    }

    fn profile_capacity(p: &Profile) -> usize {
        [
            &p.client_id,
            &p.subject,
            &p.host,
            &p.tokens.id_token,
            &p.tokens.access_token,
            &p.tokens.refresh_token,
            &p.tokens.token_type,
            &p.tokens.scope,
        ]
        .iter()
        .map(|s| s.capacity())
        .sum()
    }

    struct PickerFixture(std::path::PathBuf);
    impl PickerFixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("ovvu-picker-{}", opaque().unwrap()));
            let local = Local::open(&path, true).unwrap();
            local
                .save(&fixture_profile(local.host().unwrap(), 2048))
                .unwrap();
            Self(path)
        }
    }
    impl Drop for PickerFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn picker_wire(n: usize) -> Vec<u8> {
        let models = (0..n).map(|i| serde_json::json!({
            "slug":format!("fixture-{i}"),"display_name":format!("Fixture {i}"),"visibility":"list"
        })).collect::<Vec<_>>();
        serde_json::to_vec(&serde_json::json!({"models":models})).unwrap()
    }

    fn picker_ab<const SINGLE: bool>(
        path: &Path,
        wire: &[u8],
        selected: Option<usize>,
    ) -> (std::sync::Arc<str>, usize, usize) {
        use std::cell::Cell;
        let requests = Cell::new(0);
        let bytes = Cell::new(0);
        let fetch = |_: &ureq::Agent, token: &str| {
            assert_eq!(token.len(), 2048);
            requests.set(requests.get() + 1);
            bytes.set(bytes.get() + wire.len());
            Ok(wire.to_vec())
        };
        let choose = |choices: &ModelChoices, current: usize| {
            assert_eq!(current, 0);
            assert_eq!(choices.get(current), Some("fixture-0"));
            Ok(selected)
        };
        let c = if SINGLE {
            Connection::open_picker_with(path, "fixture-0", fetch, choose).unwrap()
        } else {
            // Frozen old cold picker: membership GET and then picker GET.
            let mut c = Connection::open_admitted(path, "fixture-0", |a, t, m| {
                assert!(super::super::contains_model(&fetch(a, t)?, m)?);
                Ok(m.into())
            })
            .unwrap();
            c.choose_model_with(|_| panic!("fresh"), fetch, choose)
                .unwrap();
            c
        };
        (c.model(), requests.get(), bytes.get())
    }

    #[test]
    fn compact_picker_matches_legacy_catalog() {
        let mut cases = vec![
            picker_wire(1),
            picker_wire(16),
            picker_wire(128),
            picker_wire(1024),
            picker_wire(1025),
        ];
        for bad in [
            r#"{}"#,
            r#"{"models":[]}"#,
            r#"{"models":null}"#,
            r#"{"models":[{"slug":"fixture-0","display_name":"Hidden","visibility":"hidden"}]}"#,
            r#"{"models":[{"slug":"x","display_name":"X","visibility":"list"},{"slug":"x","display_name":"Y","visibility":"list"}]}"#,
            r#"{"models":[{"slug":"bad id","display_name":"X","visibility":"list"},{}]}"#,
            r#"{"models":[{"slug":"bad id","display_name":"X","visibility":"list"}]}"#,
            r#"{"models":[{"slug":"bad id","display_name":"X","visibility":"hidden"},{"slug":"fixture-\u0030","display_name":"Y","visibility":"list"},{"slug":"","display_name":"","visibility":"list"}]}"#,
            r#"{"models":[{"slug":"x","display_name":"X","visibility":"list"}],"models":[]}"#,
            r#"[ [{"slug":"fixture-0","display_name":"X","visibility":"list"}] ]"#,
        ] {
            cases.push(bad.as_bytes().to_vec());
        }
        cases.push(vec![b' '; 1024 * 1024 + 1]);
        for wire in cases {
            let a = legacy_catalog_choices(&wire)
                .map(|choices| choices.iter().map(|m| m.to_string()).collect::<Vec<_>>())
                .map_err(|e| (e.kind(), e.to_string()));
            let b = super::super::picker_choices(&wire)
                .map(|choices| choices.iter().map(str::to_owned).collect::<Vec<_>>())
                .map_err(|e| (e.kind(), e.to_string()));
            assert_eq!(a, b);
        }
    }

    #[test]
    #[ignore = "matched compact picker versus legacy Arc catalog"]
    fn compact_chatgpt_picker_ab() {
        use std::hint::black_box;
        for n in [1, 16, 128, 1024] {
            let wire = picker_wire(n);
            let current = format!("fixture-{}", n / 2);
            let loops = if n >= 128 { 32 } else { 256 };
            crate::provider_wire::picker_probe::compare(
                "chatgpt",
                n,
                loops,
                || {
                    let choices = legacy_catalog_choices(black_box(&wire)).unwrap();
                    let current = choices.iter().position(|m| m.as_ref() == current).unwrap();
                    for label in &choices[current..(current + 5).min(choices.len())] {
                        black_box(label.as_ref());
                    }
                    choices[n - 1].clone()
                },
                || {
                    let choices = super::super::picker_choices(black_box(&wire)).unwrap();
                    let current = catalog_member(&choices, &current).unwrap();
                    for i in current..(current + 5).min(choices.len()) {
                        black_box(choices.get(i).unwrap());
                    }
                    choices
                        .select(current, |_, _| Ok(Some(n - 1)), "invalid model selection")
                        .unwrap()
                        .unwrap()
                },
            );
        }
    }

    #[test]
    fn initial_picker_without_seed_validates_and_releases_cancelled_owner() {
        let fixture = PickerFixture::new();
        let wire = picker_wire(16);
        let mut gets = 0;
        let c = Connection::open_initial_with(
            &fixture.0,
            |_, _| {
                gets += 1;
                Ok(wire.clone())
            },
            |choices| {
                assert_eq!(choices.len(), 16);
                assert_eq!(choices.get(15), Some("fixture-15"));
                Ok(Some(15))
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(gets, 1);
        assert_eq!(c.model().as_ref(), "fixture-15");
        assert!(
            Connection::open_initial_with(
                &fixture.0,
                |_, _| panic!("locked profile must not fetch"),
                |_| Ok(None)
            )
            .is_err()
        );
        drop(c);
        assert!(
            Connection::open_initial_with(&fixture.0, |_, _| Ok(wire.clone()), |_| Ok(None))
                .unwrap()
                .is_none()
        );
        assert!(
            Connection::open_initial_with(&fixture.0, |_, _| Ok(wire.clone()), |_| Ok(Some(16)))
                .is_err()
        );
        assert!(
            Connection::open_initial_with(
                &fixture.0,
                |_, _| Ok(b"{\"models\":[]}".to_vec()),
                |_| panic!("empty catalog")
            )
            .is_err()
        );
        assert!(
            Connection::open_initial_with(&fixture.0, |_, _| Ok(wire.clone()), |_| Ok(Some(0)))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    #[ignore = "matched initial profile/catalog admission vs seeded cold picker"]
    fn initial_chatgpt_picker_ab() {
        let fixture = PickerFixture::new();
        for n in [1, 16, 128, 1024] {
            let wire = picker_wire(n);
            let gets = std::cell::Cell::new(0);
            let fetch = |_: &ureq::Agent, _: &str| {
                gets.set(gets.get() + 1);
                Ok(wire.clone())
            };
            crate::provider_wire::picker_probe::compare(
                "shell-chatgpt",
                n,
                8,
                || {
                    let before = gets.get();
                    let c = Connection::open_picker_with(&fixture.0, "fixture-0", fetch, |_, _| {
                        Ok(Some(n - 1))
                    })
                    .unwrap();
                    assert_eq!(gets.get() - before, 1);
                    c.model()
                },
                || {
                    let before = gets.get();
                    let c = Connection::open_initial_with(&fixture.0, fetch, |_| Ok(Some(n - 1)))
                        .unwrap()
                        .unwrap();
                    assert_eq!(gets.get() - before, 1);
                    c.model()
                },
            );
        }
    }

    #[test]
    fn picker_single_catalog_preserves_admission_selection_and_cancellation() {
        let fixture = PickerFixture::new();
        let wire = picker_wire(16);
        for selected in [None, Some(0), Some(15)] {
            let a = picker_ab::<false>(&fixture.0, &wire, selected);
            let b = picker_ab::<true>(&fixture.0, &wire, selected);
            assert_eq!(a.0, b.0);
            assert_eq!((a.1, b.1), (2, 1));
            assert_eq!((a.2, b.2), (wire.len() * 2, wire.len()));
        }
        for bad in [
            b"{}".as_slice(),
            b"{\"models\":[]}",
            b"{\"models\":[{\"slug\":\"fixture-0\",\"display_name\":\"Hidden\",\"visibility\":\"hidden\"}]}",
            b"{\"models\":[{\"slug\":\"fixture-0\",\"display_name\":\"Fixture\",\"visibility\":\"list\"},{}]}",
        ] {
            assert!(Connection::open_picker_with(&fixture.0,"fixture-0",|_,_|Ok(bad.to_vec()),|_,_|panic!("invalid catalog must not reach picker")).is_err());
        }
        assert!(
            Connection::open_picker_with(
                &fixture.0,
                "missing",
                |_, _| Ok(wire.clone()),
                |_, _| panic!("missing model")
            )
            .is_err()
        );
        assert!(
            Connection::open_picker_with(
                &fixture.0,
                "fixture-0",
                |_, _| Ok(wire.clone()),
                |_, _| Ok(Some(16))
            )
            .is_err()
        );
        assert!(
            Connection::open_picker_with(
                &fixture.0,
                "fixture-0",
                |_, _| Ok(wire.clone()),
                |_, _| Err(error("cancelled UI"))
            )
            .is_err()
        );
        let mut c = Connection::open_picker_with(
            &fixture.0,
            "fixture-0",
            |_, _| Ok(wire.clone()),
            |_, _| Ok(None),
        )
        .unwrap();
        let mut calls = 0;
        c.choose_model_with(
            |_| panic!("fresh token"),
            |_, _| {
                calls += 1;
                Ok(wire.clone())
            },
            |_, _| Ok(Some(1)),
        )
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(c.model().as_ref(), "fixture-1");
        assert!(
            c.choose_model_with(
                |_| panic!("fresh token"),
                |_, _| Ok(wire.clone()),
                |_, _| Ok(Some(99))
            )
            .is_err()
        );
        assert_eq!(c.model().as_ref(), "fixture-1");

        // Simulate an actual bound profile rotation, with no live credentials.
        let mut p = c.local.profile().unwrap().unwrap();
        p.expires_at = now().unwrap();
        c.expires_at = p.expires_at;
        c.local.save(&p).unwrap();
        calls = 0;
        c.choose_model_with(
            |c| {
                connected_with(
                    &c.local,
                    Some((&c.access_token, c.expires_at)),
                    |mut old| {
                        old.tokens.access_token = Borrowed("rotated-picker".into());
                        old.expires_at = now()? + 3600;
                        c.local.save(&old)?;
                        Ok(live_token(old))
                    },
                )
            },
            |_, token| {
                assert_eq!(token, "rotated-picker");
                calls += 1;
                Ok(wire.clone())
            },
            |_, current| {
                assert_eq!(current, 1);
                Ok(Some(2))
            },
        )
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(c.model().as_ref(), "fixture-2");
        assert_eq!(c.access_token.as_ref(), "rotated-picker");
        assert_eq!(
            c.local.profile().unwrap().unwrap().tokens.access_token,
            "rotated-picker"
        );
    }

    #[test]
    #[ignore = "matched cold picker with synthetic account and counted catalog fetch"]
    fn picker_catalog_ab() {
        let fixture = PickerFixture::new();
        for n in [1, 16, 128, 1024] {
            let wire = picker_wire(n);
            for round in 0..12 {
                for arm in [round % 2, 1 - round % 2] {
                    let start = Instant::now();
                    let mut requests = 0;
                    let mut bytes = 0;
                    let iters = 32;
                    for _ in 0..iters {
                        let (model, gets, body) = if arm == 0 {
                            picker_ab::<false>(&fixture.0, &wire, Some(n - 1))
                        } else {
                            picker_ab::<true>(&fixture.0, &wire, Some(n - 1))
                        };
                        assert_eq!(model.as_ref(), format!("fixture-{}", n - 1));
                        requests += gets;
                        bytes += body;
                    }
                    println!(
                        "picker-ab n={n} round={round} arm={arm} iters={iters} requests={requests} bytes={bytes} ns={}",
                        start.elapsed().as_nanos()
                    );
                }
            }
        }
    }

    #[test]
    fn live_projection_preserves_admission_and_profile() {
        let path = std::env::temp_dir().join(format!("ovvu-projection-{}", opaque().unwrap()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        let local = Local::open(&path, true).unwrap();
        let host = local.host().unwrap();
        let mut p = fixture_profile(host.clone(), 2048);
        local.save(&p).unwrap();
        let bytes = local.read(c"connection.json").unwrap().unwrap();
        let full = legacy_connected(&local).unwrap();
        let (token, expiry) = fixture_connected(&local).unwrap();
        assert_eq!(token.as_ref(), full.tokens.access_token);
        assert_eq!(expiry, full.expires_at);
        assert_eq!(local.read(c"connection.json").unwrap().unwrap(), bytes);
        assert!(std::mem::size_of::<Connection>() < std::mem::size_of::<LegacyConnection>());
        assert_eq!(
            std::mem::size_of::<Option<Connection>>(),
            std::mem::size_of::<Connection>()
        );
        // Same model, token, expiry and Prepared boundary, no HTTP call.
        let mut connection = Connection {
            local,
            access_token: token,
            expires_at: expiry,
            agent: agent(),
            model: "fixture".into(),
        };
        let request = connection
            .prepare(&[Message {
                role: Role::User,
                content: "hello",
            }])
            .unwrap();
        let mut reference = Vec::new();
        super::super::encode(
            "fixture",
            &[Message {
                role: Role::User,
                content: "hello",
            }],
            &mut reference,
        )
        .unwrap();
        assert_eq!(request.wire, reference);
        drop(request);
        assert!(Local::open(&path, false).is_err());
        let mut selected = Some(connection);
        selected.as_ref().unwrap().shutdown();
        // Closing the transport is not yet a release of the profile lock.
        assert!(Local::open(&path, false).is_err());
        selected.take();
        assert!(selected.is_none());
        let local = Local::open(&path, false).unwrap();
        for case in 0..5 {
            p = fixture_profile(host.clone(), 2048);
            match case {
                0 => p.host = "wrong-host".into(),
                1 => p.expires_at = now().unwrap() + 29,
                2 => p.tokens.scope = "openid".into(),
                3 => p.tokens.access_token = "invalid\nheader".into(),
                _ => p.tokens.refresh_token.clear(),
            }
            local.save(&p).unwrap();
            assert!(legacy_connected(&local).is_err());
            assert!(fixture_connected(&local).is_err());
        }
    }

    #[test]
    fn borrowed_profile_preserves_schema_and_escaped_strings() {
        use std::borrow::Cow;
        let path = std::env::temp_dir().join(format!("ovvu-borrowed-{}", opaque().unwrap()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        let local = Local::open(&path, true).unwrap();
        let host = local.host().unwrap();
        let p = fixture_profile(host, 2048);
        let wire = serde_json::to_vec(&p).unwrap();
        let b = parse_profile(&wire).unwrap();
        assert_eq!(serde_json::to_vec(&b).unwrap(), wire);
        for field in [
            &b.client_id,
            &b.subject,
            &b.host,
            &b.tokens.id_token,
            &b.tokens.access_token,
            &b.tokens.refresh_token,
            &b.tokens.token_type,
            &b.tokens.scope,
        ] {
            assert!(matches!(field.0, Cow::Borrowed(_)));
        }
        let mut v = serde_json::to_value(&p).unwrap();
        v["subject"] = serde_json::json!("subject\n中");
        let escaped = serde_json::to_string(&v).unwrap().replace(
            &format!("\"{}\"", p.tokens.access_token),
            &format!("\"\\u0061{}\"", &p.tokens.access_token[1..]),
        );
        local.write(c"connection.json", escaped.as_bytes()).unwrap();
        let b: Profile<Borrowed<'_>> = serde_json::from_str(&escaped).unwrap();
        assert!(matches!(b.subject.0, Cow::Owned(_)));
        assert!(matches!(b.tokens.access_token.0, Cow::Owned(_)));
        assert_eq!(
            fixture_connected(&local).unwrap().0.as_ref(),
            p.tokens.access_token
        );
        // All fields required by the old schema remain required, including
        // fields not needed at inference time.
        for key in ["client_id", "subject", "host", "expires_at", "tokens"] {
            let mut bad = v.clone();
            bad.as_object_mut().unwrap().remove(key);
            local
                .write(c"connection.json", &serde_json::to_vec(&bad).unwrap())
                .unwrap();
            assert!(legacy_connected(&local).is_err());
            assert!(fixture_connected(&local).is_err());
        }
        for key in [
            "id_token",
            "access_token",
            "refresh_token",
            "token_type",
            "scope",
            "expires_in",
        ] {
            for invalid in [
                None,
                Some(serde_json::Value::Null),
                Some(serde_json::json!({})),
            ] {
                let mut bad = v.clone();
                let t = bad["tokens"].as_object_mut().unwrap();
                if let Some(value) = invalid {
                    t.insert(key.into(), value);
                } else {
                    t.remove(key);
                }
                local
                    .write(c"connection.json", &serde_json::to_vec(&bad).unwrap())
                    .unwrap();
                assert!(legacy_connected(&local).is_err());
                assert!(fixture_connected(&local).is_err());
            }
        }
        local
            .write(c"connection.json", b"{\"host\":\"x\",\"host\":\"y\"}")
            .unwrap();
        assert!(fixture_connected(&local).is_err());
    }

    fn report_profile(
        mode: &str,
        size: usize,
        retained: usize,
        start: Instant,
        before: (u64, u64),
        live_before: u64,
    ) {
        let elapsed = start.elapsed().as_nanos();
        let after = crate::process::probe::snapshot();
        let live = crate::process::probe::live_bytes();
        println!(
            "profile_probe mode={mode} size={size} retained_strings={retained} ns={elapsed} allocs={} requested_bytes={} live_bytes={}",
            after.0 - before.0,
            after.1 - before.1,
            live - live_before
        );
        io::stdout().flush().unwrap();
        let mut line = String::new();
        io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "done");
    }

    #[test]
    #[ignore = "physical offline profile-lifetime A/B; synthetic credentials only"]
    fn profile_retention_ab() {
        let mode = std::env::var("OVVU_PROFILE_MODE").unwrap();
        let token_bytes = std::env::var("OVVU_PROFILE_BYTES")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        assert!(matches!(token_bytes, 2048 | 65536));
        // Fixture is created in the external harness before process launch;
        // measuring a fresh reader avoids contaminating RSS with fixture writes.
        let path = std::path::PathBuf::from(std::env::var_os("OVVU_PROFILE_FIXTURE").unwrap());
        let before = crate::process::probe::snapshot();
        let live_before = crate::process::probe::live_bytes();
        let start = Instant::now();
        match mode.as_str() {
            "old" => {
                let local = PreviousLocal::open(&path).unwrap();
                let profile: Profile =
                    serde_json::from_slice(&local.read("connection.json").unwrap()).unwrap();
                assert_eq!(profile.host.as_bytes(), local.read("host").unwrap());
                assert!(profile.tokens.usable() && !expires_soon(profile.expires_at).unwrap());
                let c = LegacyConnection {
                    _local: local,
                    profile,
                    agent: agent(),
                    model: "fixture",
                };
                assert_eq!(c.profile.tokens.access_token.len(), 2048);
                println!(
                    "profile_probe mode={mode} size={} retained_strings={} ns={}",
                    std::mem::size_of_val(&c),
                    profile_capacity(&c.profile),
                    start.elapsed().as_nanos()
                );
                io::stdout().flush().unwrap();
                let mut line = String::new();
                io::stdin().read_line(&mut line).unwrap();
                assert_eq!(line.trim(), "done");
                std::hint::black_box(&c);
            }
            "gen97" => {
                let local = PreviousLocal::open(&path).unwrap();
                let p: Profile =
                    serde_json::from_slice(&local.read("connection.json").unwrap()).unwrap();
                assert_eq!(p.host.as_bytes(), local.read("host").unwrap());
                assert!(p.tokens.usable() && !expires_soon(p.expires_at).unwrap());
                // Exact GEN97 field set; only used in the test oracle.
                let c = (
                    local,
                    p.tokens.access_token,
                    p.expires_at,
                    agent(),
                    "fixture",
                );
                assert_eq!(c.1.len(), 2048);
                println!(
                    "profile_probe mode={mode} size={} retained_strings={} ns={}",
                    std::mem::size_of_val(&c),
                    c.1.capacity(),
                    start.elapsed().as_nanos()
                );
                io::stdout().flush().unwrap();
                let mut line = String::new();
                io::stdin().read_line(&mut line).unwrap();
                assert_eq!(line.trim(), "done");
                std::hint::black_box(&c);
            }
            "previous" => {
                let local = PreviousLocal::open(&path).unwrap();
                let a = agent();
                let (access_token, expires_at) = {
                    let bytes = local.read("connection.json").unwrap();
                    let p = parse_profile(&bytes).unwrap();
                    assert_eq!(p.host.as_ref().as_bytes(), local.read("host").unwrap());
                    assert!(p.tokens.usable() && !expires_soon(p.expires_at).unwrap());
                    live_token(p)
                };
                let c = PreviousConnection {
                    _lock: local.lock,
                    access_token,
                    expires_at,
                    agent: a,
                    model: "fixture",
                };
                assert_eq!(c.access_token.len(), 2048);
                report_profile(
                    &mode,
                    std::mem::size_of_val(&c),
                    c.access_token.len(),
                    start,
                    before,
                    live_before,
                );
                std::hint::black_box(&c);
            }
            "new" => {
                let local = Local::open(&path, false).unwrap();
                let a = agent();
                let (access_token, expires_at) = fixture_connected(&local).unwrap();
                let c = Connection {
                    local,
                    access_token,
                    expires_at,
                    agent: a,
                    model: "fixture".into(),
                };
                assert_eq!(c.access_token.len(), 2048);
                report_profile(
                    &mode,
                    std::mem::size_of_val(&c),
                    c.access_token.len(),
                    start,
                    before,
                    live_before,
                );
                std::hint::black_box(&c);
            }
            _ => panic!("unknown probe mode"),
        }
    }

    #[test]
    #[ignore = "matched offline hot credential admission A/B; no network"]
    fn active_admission_ab() {
        let path = std::env::temp_dir().join(format!("ovvu-admission-{}", opaque().unwrap()));
        let local = Local::open(&path, true).unwrap();
        let host = local.host().unwrap();
        let p = fixture_profile(host, 2048);
        local.save(&p).unwrap();
        let (access_token, expires_at) = fixture_connected(&local).unwrap();
        let mut c = Connection {
            local,
            access_token,
            expires_at,
            agent: agent(),
            model: "fixture".into(),
        };
        const N: usize = 10000;
        for round in 0..11 {
            for mode in if round % 2 == 0 {
                ["previous", "new"]
            } else {
                ["new", "previous"]
            } {
                let before = crate::process::probe::snapshot();
                let live = crate::process::probe::live_bytes();
                let start = Instant::now();
                for _ in 0..N {
                    if mode == "previous" {
                        assert!(!expires_soon(std::hint::black_box(c.expires_at)).unwrap());
                    } else {
                        std::hint::black_box(&mut c)
                            .renew_if_needed(|_| panic!("fresh fixture must not renew"))
                            .unwrap();
                    }
                }
                let ns = start.elapsed().as_nanos();
                let after = crate::process::probe::snapshot();
                assert_eq!(crate::process::probe::live_bytes(), live);
                println!(
                    "admission_ab round={round} mode={mode} iterations={N} ns={ns} allocs={} requested_bytes={}",
                    after.0 - before.0,
                    after.1 - before.1
                );
            }
        }
        drop(c);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn active_renewal_is_lazy_bound_and_fail_closed() {
        let path = std::env::temp_dir().join(format!("ovvu-active-{}", opaque().unwrap()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        let local = Local::open(&path, true).unwrap();
        let host = local.host().unwrap();
        let mut p = fixture_profile(host, 2048);
        local.save(&p).unwrap();
        let (access_token, expires_at) = fixture_connected(&local).unwrap();
        let mut c = Connection {
            local,
            access_token,
            expires_at,
            agent: agent(),
            model: "fixture".into(),
        };
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<Connection>(), 96);
        assert_eq!(
            std::mem::size_of::<Local>(),
            2 * std::mem::size_of::<std::fs::File>()
        );
        c.renew_if_needed(|_| panic!("fresh token must not renew"))
            .unwrap();
        assert_eq!(c.expires_at, expires_at);
        // Advance the synthetic expiry without sleeping or reading real credentials.
        p.expires_at = now().unwrap();
        c.expires_at = p.expires_at;
        c.local.save(&p).unwrap();
        p.tokens.access_token = "changed-access".into();
        c.local.save(&p).unwrap();
        assert!(
            c.renew_if_needed(|c| connected_with(
                &c.local,
                Some((&c.access_token, c.expires_at)),
                |_| panic!("changed credentials must not renew")
            ))
            .is_err()
        );
        assert_eq!(c.access_token.len(), 2048);
        p.tokens.access_token = c.access_token.to_string();
        c.local.save(&p).unwrap();
        assert!(
            c.renew_if_needed(|_| Err(error("fixture catalog denied")))
                .is_err()
        );
        assert!(c.renew_if_needed(|_| Ok(("expired".into(), 0))).is_err());
        assert_eq!(c.expires_at, p.expires_at);
        let replacement_expiry = now().unwrap() + 3600;
        c.renew_if_needed(|c| {
            connected_with(
                &c.local,
                Some((&c.access_token, c.expires_at)),
                |mut old| {
                    old.tokens.access_token = Borrowed("rotated-access".into());
                    old.tokens.refresh_token = Borrowed("rotated-refresh".into());
                    old.expires_at = replacement_expiry;
                    c.local.save(&old)?;
                    Ok(live_token(old))
                },
            )
        })
        .unwrap();
        assert_eq!(c.access_token.as_ref(), "rotated-access");
        assert_eq!(c.expires_at, replacement_expiry);
        assert_eq!(
            c.local.profile().unwrap().unwrap().tokens.refresh_token,
            "rotated-refresh"
        );
        c.renew_if_needed(|_| panic!("rotation must not repeat"))
            .unwrap();
        assert!(Local::open(&path, false).is_err());
        fs::rename(path.join("lock"), path.join("old-lock")).unwrap();
        fs::write(path.join("lock"), b"").unwrap();
        fs::set_permissions(path.join("lock"), fs::Permissions::from_mode(0o600)).unwrap();
        // Fresh access token is not sufficient when the held lock is detached.
        assert!(
            c.renew_if_needed(|_| panic!("detached lock must not renew"))
                .is_err()
        );
        assert!(
            c.generate(
                &[Message {
                    role: Role::User,
                    content: "fixture"
                }],
                |_| panic!("must not infer")
            )
            .is_err()
        );
    }

    #[test]
    fn descriptor_scope_survives_path_replacement_without_redirection() {
        let base = std::env::temp_dir().join(format!("ovvu-fd-{}", opaque().unwrap()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        fs::create_dir(&base).unwrap();
        let _cleanup = Cleanup(base.clone());
        let path = base.join("profile");
        let moved = base.join("moved");
        let local = Local::open(&path, true).unwrap();
        local.write(c"connection.json", b"old").unwrap();
        fs::rename(&path, &moved).unwrap();
        let other = Local::open(&path, true).unwrap();
        other.write(c"connection.json", b"other").unwrap();
        local.write(c"connection.json", b"rotated").unwrap();
        assert_eq!(local.read(c"connection.json").unwrap().unwrap(), b"rotated");
        assert_eq!(other.read(c"connection.json").unwrap().unwrap(), b"other");
        assert!(Local::open(&moved, false).is_err());
        for name in [
            c"",
            c".",
            c"..",
            c"../profile/connection.json",
            c"/tmp/file",
            c"lock",
        ] {
            assert!(local.write(name, b"bad").is_err());
        }
        let alias = moved.join("alias");
        fs::hard_link(moved.join("connection.json"), &alias).unwrap();
        assert!(local.read(c"connection.json").is_err());
        assert!(local.write(c"connection.json", b"bad").is_err());
        fs::remove_file(alias).unwrap();
        fs::remove_file(moved.join("connection.json")).unwrap();
        std::os::unix::fs::symlink(path.join("connection.json"), moved.join("connection.json"))
            .unwrap();
        assert!(local.write(c"connection.json", b"bad").is_err());
        assert_eq!(other.read(c"connection.json").unwrap().unwrap(), b"other");
        let symlink = base.join("symlink");
        std::os::unix::fs::symlink(&path, &symlink).unwrap();
        assert!(Local::open(&symlink, false).is_err());
        assert!(Local::open(&symlink.join("."), false).is_err());
        let trailing = std::path::PathBuf::from(format!("{}/", symlink.display()));
        assert!(Local::open(&trailing, false).is_err());
        fs::set_permissions(&moved, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(local.check().is_err());
        fs::set_permissions(&moved, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn protected_profile_uses_private_atomic_files_and_exclusive_lock() {
        let path = std::env::temp_dir().join(format!("ovvu-siwc-{}", opaque().unwrap()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        let local = Local::open(&path, true).unwrap();
        assert!(Local::open(&path, false).is_err());
        let host = local.host().unwrap();
        assert_eq!(local.host().unwrap(), host);
        local.write(c"connection.json", b"fixture-one").unwrap();
        local.write(c"connection.json", b"fixture-two").unwrap();
        assert_eq!(
            local.read(c"connection.json").unwrap().unwrap(),
            b"fixture-two"
        );
        assert_eq!(
            fs::metadata(path.join("connection.json")).unwrap().mode() & 0o777,
            0o600
        );
        fs::set_permissions(
            path.join("connection.json"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(local.read(c"connection.json").is_err());
        fs::remove_file(path.join("connection.json")).unwrap();
        std::os::unix::fs::symlink(path.join("host"), path.join("connection.json")).unwrap();
        assert!(local.read(c"connection.json").is_err());
        drop(local);
        assert_eq!(Local::open(&path, false).unwrap().host().unwrap(), host);
    }
}
