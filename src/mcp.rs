//! Sequential JSON-RPC boundary for modern MCP tools.
//! The caller owns endpoint identity, transport, permission and schema checks.
use crate::{
    catalog::{Catalog, EntryKind},
    journal::MAX_PAYLOAD,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use std::{borrow::Cow, io};

pub(crate) const MAX_MESSAGE: usize = MAX_PAYLOAD;
// The only extra retained framing byte is a possible trailing CR.
pub(crate) const MAX_WIRE_CAPACITY: usize = MAX_MESSAGE + 1;
const RETAIN: usize = 64 * 1024;
pub const PROTOCOL_VERSION: &str = "2026-07-28";
const MAX_PAGES: usize = 32;
const MAX_CURSOR: usize = 4096;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
/// Geometric growth, capped before allocating. Vec's reported capacity
/// is checked too; allocation failure is returned instead of aborting.
pub(crate) fn append_wire(wire: &mut Vec<u8>, bytes: &[u8], limit: usize) -> io::Result<()> {
    let needed = wire
        .len()
        .checked_add(bytes.len())
        .filter(|&n| n <= limit)
        .ok_or_else(|| invalid("wire budget exhausted"))?;
    if wire.capacity() > limit {
        return Err(invalid("wire capacity exceeds budget"));
    }
    if needed > wire.capacity() {
        let target = needed
            .max(wire.capacity().saturating_mul(2))
            .max(256)
            .min(limit);
        wire.try_reserve_exact(target - wire.len())
            .map_err(io::Error::other)?;
        if wire.capacity() > limit {
            *wire = Vec::new();
            return Err(invalid("allocator exceeded wire budget"));
        }
    }
    wire.extend_from_slice(bytes);
    Ok(())
}
struct CappedWriter<'a>(&'a mut Vec<u8>);
impl io::Write for CappedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        append_wire(self.0, bytes, MAX_MESSAGE)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn parse<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> io::Result<T> {
    serde_json::from_slice(bytes).map_err(|_| invalid("invalid JSON-RPC data"))
}
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<&'de RawValue>, D::Error> {
    <&RawValue>::deserialize(d).map(Some)
}
fn object(raw: &RawValue) -> bool {
    raw.get().starts_with('{')
}
fn valid_namespace(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(Serialize)]
struct Request<'a, P> {
    jsonrpc: &'static str,
    id: u64,
    method: &'a str,
    params: Params<P>,
}

#[derive(Serialize)]
struct Params<P> {
    #[serde(flatten)]
    fields: P,
    #[serde(rename = "_meta")]
    meta: Meta,
}

#[derive(Serialize)]
struct Meta {
    #[serde(rename = "io.modelcontextprotocol/protocolVersion")]
    version: &'static str,
    #[serde(rename = "io.modelcontextprotocol/clientInfo")]
    client: ClientInfo,
    #[serde(rename = "io.modelcontextprotocol/clientCapabilities")]
    capabilities: Empty,
}
#[derive(Serialize)]
struct ClientInfo {
    name: &'static str,
    version: &'static str,
}
#[derive(Serialize)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response<'a> {
    jsonrpc: &'a str,
    id: u64,
    #[serde(default, borrow, deserialize_with = "present")]
    result: Option<&'a RawValue>,
    #[serde(default, borrow, deserialize_with = "present")]
    error: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct RpcError<'a> {
    #[serde(rename = "code")]
    _code: i64,
    #[serde(rename = "message", borrow)]
    _message: Cow<'a, str>,
}

#[derive(Serialize)]
struct ListParams<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tool<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(default, borrow)]
    description: Cow<'a, str>,
    #[serde(borrow)]
    input_schema: &'a RawValue,
}

#[derive(Serialize)]
struct CallParams<'a> {
    name: &'a str,
    arguments: &'a RawValue,
}

#[derive(Deserialize)]
struct CallResult<'a> {
    #[serde(borrow, rename = "content")]
    content: &'a RawValue,
    #[serde(default, rename = "isError")]
    _is_error: bool,
}

/// One sequential exchange context for one configured endpoint. Two reusable
/// wire buffers and one request counter; no tool state or retained response tree.
/// Transport callbacks must enforce the response byte cap while reading and
/// must not retry an ambiguous call. This boundary also validates received size.
#[derive(Default)]
pub struct Rpc {
    request: Vec<u8>,
    response: Vec<u8>,
    next_id: u64,
}

impl Rpc {
    fn encode<P: Serialize>(&mut self, method: &str, params: P) -> io::Result<u64> {
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| invalid("request id exhausted"))?;
        let id = self.next_id;
        self.request.clear();
        self.response.clear();
        if self.request.capacity() > MAX_MESSAGE {
            self.request = Vec::new();
        }
        let encoded = serde_json::to_writer(
            CappedWriter(&mut self.request),
            &Request {
                jsonrpc: "2.0",
                id,
                method,
                params: Params {
                    fields: params,
                    meta: Meta {
                        version: PROTOCOL_VERSION,
                        client: ClientInfo {
                            name: "ovvu",
                            version: env!("CARGO_PKG_VERSION"),
                        },
                        capabilities: Empty {},
                    },
                },
            },
        )
        .map_err(|_| invalid("cannot encode JSON-RPC request within wire budget"));
        if encoded.is_err() {
            self.request.clear();
            if self.request.capacity() > RETAIN {
                self.request = Vec::new();
            }
            return Err(invalid("cannot encode JSON-RPC request within wire budget"));
        }
        Ok(id)
    }

    fn exchange<P: Serialize>(
        &mut self,
        method: &str,
        params: P,
        exchange: &mut impl FnMut(&[u8], &mut Vec<u8>) -> io::Result<()>,
    ) -> io::Result<&RawValue> {
        let id = self.encode(method, params)?;
        exchange(&self.request, &mut self.response)?;
        response_result(id, &self.response)
    }

    // An endpoint may outlive the caller's codec. Preserve monotonic wire
    // IDs across codec replacement without storing a second live counter.
    pub(crate) fn advance_floor(&mut self, last: u64) {
        self.next_id = self.next_id.max(last);
    }

    /// Return capacity only after a validated, committed exchange. Keep
    /// small scratch; never retain an oversized frame at idle.
    pub(crate) fn recycle_wire(&mut self, mut wire: Vec<u8>) {
        wire.clear();
        if self.request.capacity() > RETAIN {
            self.request = Vec::new();
        }
        if wire.capacity() <= RETAIN && wire.capacity() > self.request.capacity() {
            self.request = wire;
        }
    }

    /// Transfer the encoded request buffer to an independent transport job.
    /// No outstanding borrow of this codec, and no copy of the wire payload.
    /// The caller still owns endpoint identity and exact approval.
    pub fn prepare_call(
        &mut self,
        catalog: &Catalog,
        namespace: &str,
        action: &str,
    ) -> io::Result<PreparedCall> {
        let params = call_params(catalog, namespace, action)?;
        let id = self.encode("tools/call", params)?;
        Ok(PreparedCall {
            id,
            wire: std::mem::take(&mut self.request),
        })
    }
}
/// One owned encoded invocation. Not Clone: the transport owns one-shot work.
pub struct PreparedCall {
    id: u64,
    wire: Vec<u8>,
}
impl PreparedCall {
    pub(crate) fn capacity(&self) -> usize {
        self.wire.capacity()
    }
    pub(crate) fn id(&self) -> u64 {
        self.id
    }
    pub(crate) fn wire_mut(&mut self) -> &mut Vec<u8> {
        &mut self.wire
    }
    pub(crate) fn into_wire(self) -> Vec<u8> {
        self.wire
    }

    pub fn wire(&self) -> &[u8] {
        &self.wire
    }
    pub(crate) fn result<'a>(&self, response: &'a [u8]) -> io::Result<&'a str> {
        tool_result(response_result(self.id, response)?)
    }
}
fn response_result(id: u64, bytes: &[u8]) -> io::Result<&RawValue> {
    if bytes.len() > MAX_MESSAGE {
        return Err(invalid("response exceeds wire budget"));
    }
    validate_response(id, parse(bytes)?)
}

fn validate_response(id: u64, response: Response<'_>) -> io::Result<&RawValue> {
    if response.jsonrpc != "2.0" || response.id != id {
        return Err(invalid("mismatched JSON-RPC response"));
    }
    match (response.result, response.error) {
        (Some(result), None) => Ok(result),
        (None, Some(error)) => {
            let _: RpcError<'_> = parse(error.get().as_bytes())?;
            Err(io::Error::other("remote JSON-RPC error"))
        }
        _ => Err(invalid("expected exactly one result or error")),
    }
}
/// The exact result range of a strictly validated response. It is local to
/// the exchange owning these immutable wire bytes; no retained copy.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ResultSpan(std::ops::Range<usize>);

impl ResultSpan {
    fn new(bytes: &[u8], result: &RawValue) -> Self {
        let result = result.get();
        let start = result.as_ptr().addr() - bytes.as_ptr().addr();
        Self(start..start + result.len())
    }
}

pub(crate) fn response_span(id: u64, bytes: &[u8]) -> io::Result<ResultSpan> {
    Ok(ResultSpan::new(bytes, response_result(id, bytes)?))
}

// SSE may carry notifications as well as a strict response. Decode object
// fields once. Only notification direction permits unknown fields; duplicate
// response fields and an explicitly present method invalidate a response.
#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum SseField {
    Jsonrpc,
    Id,
    Method,
    Result,
    Error,
    #[serde(other)]
    Ignore,
}

#[cfg(test)]
enum SseFrame<'a> {
    Notification,
    Response(Response<'a>),
}
#[cfg(test)]
struct SseFields;

#[cfg(test)]
impl<'de> serde::de::Visitor<'de> for SseFields {
    type Value = SseFrame<'de>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON-RPC SSE object")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::{Error, IgnoredAny};
        let (mut version, mut id, mut method) = (None, None, None);
        let (mut result, mut error) = (None, None);
        let mut extra = false;
        while let Some(field) = map.next_key()? {
            match field {
                SseField::Jsonrpc => {
                    if version.is_some() {
                        return Err(A::Error::duplicate_field("jsonrpc"));
                    }
                    version = Some(map.next_value::<&str>()?);
                }
                SseField::Id => {
                    if id.is_some() {
                        return Err(A::Error::duplicate_field("id"));
                    }
                    id = Some(map.next_value::<Option<u64>>()?);
                }
                SseField::Method => {
                    if method.is_some() {
                        return Err(A::Error::duplicate_field("method"));
                    }
                    method = Some(map.next_value::<Option<&str>>()?);
                }
                SseField::Result if result.is_none() => result = Some(map.next_value()?),
                SseField::Error if error.is_none() => error = Some(map.next_value()?),
                _ => {
                    extra = true;
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        let jsonrpc = version.ok_or_else(|| A::Error::missing_field("jsonrpc"))?;
        match (method.flatten(), id.flatten()) {
            (Some(name), None) if jsonrpc == "2.0" && name.starts_with("notifications/") => {
                Ok(SseFrame::Notification)
            }
            (None, Some(id)) if method.is_none() && !extra => Ok(SseFrame::Response(Response {
                jsonrpc,
                id,
                result,
                error,
            })),
            _ => Err(A::Error::custom(
                "invalid SSE JSON-RPC direction or response fields",
            )),
        }
    }
}

#[cfg(test)]
pub(crate) fn sse_response_span(id: u64, bytes: &[u8]) -> io::Result<Option<ResultSpan>> {
    if bytes.len() > MAX_MESSAGE {
        return Err(invalid("response exceeds wire budget"));
    }
    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    let frame = decoder
        .deserialize_map(SseFields)
        .map_err(|_| invalid("invalid SSE JSON-RPC object"))?;
    decoder
        .end()
        .map_err(|_| invalid("invalid SSE JSON-RPC object"))?;
    match frame {
        SseFrame::Notification => Ok(None),
        SseFrame::Response(response) => Ok(Some(ResultSpan::new(
            bytes,
            validate_response(id, response)?,
        ))),
    }
}

// Decode directly into the exclusive discovery transaction. No row array
// or extra scan of tools. Malformed envelope, element, or later page
// rolls back every appended row before the caller can observe it.
struct ToolRows<'a> {
    catalog: &'a mut Catalog,
    namespace: &'a str,
    qualified: &'a mut String,
}
impl<'de> serde::de::Visitor<'de> for ToolRows<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a bounded tools array")
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        use serde::de::Error;
        while let Some(tool) = seq.next_element::<Tool<'de>>()? {
            if tool.name.is_empty() || !object(tool.input_schema) {
                return Err(A::Error::custom("invalid tool metadata"));
            }
            self.qualified.clear();
            self.qualified.push_str(self.namespace);
            self.qualified.push('.');
            self.qualified.push_str(&tool.name);
            self.catalog
                .add_discovered(
                    EntryKind::Tool,
                    self.qualified,
                    &tool.description,
                    tool.input_schema.get(),
                )
                .map_err(A::Error::custom)?;
        }
        Ok(())
    }
}

impl<'de> serde::de::DeserializeSeed<'de> for ToolRows<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "camelCase")]
enum PageField {
    Tools,
    NextCursor,
    #[serde(other)]
    Ignore,
}

struct PageRows<'a>(ToolRows<'a>);
impl<'de> serde::de::Visitor<'de> for PageRows<'_> {
    type Value = Option<Cow<'de, str>>;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a tool discovery page")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error;
        let mut tools = Some(self.0);
        let mut cursor = None;
        while let Some(field) = map.next_key()? {
            match field {
                PageField::Tools => map.next_value_seed(
                    tools
                        .take()
                        .ok_or_else(|| A::Error::duplicate_field("tools"))?,
                )?,
                PageField::NextCursor => {
                    if cursor.is_some() {
                        return Err(A::Error::duplicate_field("nextCursor"));
                    }
                    cursor = Some(map.next_value()?);
                }
                PageField::Ignore => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        if tools.is_some() {
            return Err(A::Error::missing_field("tools"));
        }
        Ok(cursor.flatten())
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        use serde::de::Error;
        seq.next_element_seed(self.0)?
            .ok_or_else(|| A::Error::invalid_length(0, &"two page fields"))?;
        seq.next_element()?
            .ok_or_else(|| A::Error::invalid_length(1, &"two page fields"))
    }
}

impl<'de> serde::de::DeserializeSeed<'de> for PageRows<'_> {
    type Value = Option<Cow<'de, str>>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_struct("ListPage", &["tools", "nextCursor"], self)
    }
}

// One exclusive page transaction. It borrows the existing catalog and
// pagination scratch, and never survives an exchange.
pub(crate) struct DiscoveryPage<'a> {
    rows: ToolRows<'a>,
    cursor: &'a mut String,
}
enum PageResult<'de> {
    Parsed(Option<Cow<'de, str>>),
    Raw(&'de RawValue),
}
enum DirectPage<'de> {
    Notification,
    Response(PageResult<'de>),
}
struct PageEnvelope<'a> {
    id: u64,
    rows: ToolRows<'a>,
}
impl<'de> serde::de::Visitor<'de> for PageEnvelope<'_> {
    type Value = DirectPage<'de>;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a discovery envelope")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        use serde::de::{Error, IgnoredAny};
        let (mut version, mut id, mut method) = (None, None, None);
        let mut result = None;
        let mut rows = Some(self.rows);
        let mut extra = false;
        while let Some(field) = map.next_key()? {
            match field {
                SseField::Jsonrpc if version.is_none() => version = Some(map.next_value::<&str>()?),
                SseField::Id if id.is_none() => id = Some(map.next_value::<Option<u64>>()?),
                SseField::Method if method.is_none() => {
                    method = Some(map.next_value::<Option<&str>>()?)
                }
                SseField::Result if result.is_none() => {
                    // Only write rows once the matching version and id are
                    // known. Reordered envelopes keep the borrowed raw value
                    // until all header fields have been validated.
                    result = Some(
                        if version == Some("2.0")
                            && id == Some(Some(self.id))
                            && method.is_none()
                            && !extra
                        {
                            PageResult::Parsed(
                                map.next_value_seed(PageRows(rows.take().expect("single result")))?,
                            )
                        } else {
                            PageResult::Raw(map.next_value()?)
                        },
                    );
                }
                SseField::Error | SseField::Ignore => {
                    extra = true;
                    map.next_value::<IgnoredAny>()?;
                }
                _ => return Err(A::Error::custom("duplicate discovery envelope field")),
            }
        }
        match (version, method.flatten(), id.flatten(), result) {
            (Some("2.0"), Some(name), None, _) if name.starts_with("notifications/") => {
                Ok(DirectPage::Notification)
            }
            (Some("2.0"), None, Some(id), Some(result))
                if id == self.id && method.is_none() && !extra =>
            {
                Ok(DirectPage::Response(result))
            }
            _ => Err(A::Error::custom("invalid discovery envelope")),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum PageProgress {
    Notification,
    Complete,
    More,
}

impl DiscoveryPage<'_> {
    fn reborrow_rows(&mut self) -> ToolRows<'_> {
        ToolRows {
            catalog: self.rows.catalog,
            namespace: self.rows.namespace,
            qualified: self.rows.qualified,
        }
    }

    fn decode_rows<'de>(&mut self, bytes: &'de [u8]) -> io::Result<Option<Cow<'de, str>>> {
        let mut decoder = serde_json::Deserializer::from_slice(bytes);
        let next = decoder
            .deserialize_struct(
                "ListPage",
                &["tools", "nextCursor"],
                PageRows(self.reborrow_rows()),
            )
            .map_err(|_| invalid("invalid tool discovery page"))?;
        decoder
            .end()
            .map_err(|_| invalid("invalid tool discovery page"))?;
        Ok(next)
    }

    fn advance(&mut self, next: Option<Cow<'_, str>>) -> io::Result<bool> {
        let Some(next) = next else {
            return Ok(false);
        };
        if next.is_empty() || next.len() > MAX_CURSOR || self.cursor == next.as_ref() {
            return Err(invalid("invalid or repeated cursor"));
        }
        match next {
            Cow::Borrowed(value) => {
                self.cursor.clear();
                self.cursor.push_str(value);
            }
            Cow::Owned(value) => *self.cursor = value,
        }
        Ok(true)
    }

    pub(crate) fn decode_span(&mut self, bytes: &[u8], span: ResultSpan) -> io::Result<bool> {
        let result = bytes
            .get(span.0)
            .ok_or_else(|| invalid("invalid response result span"))?;
        let next = self.decode_rows(result)?;
        self.advance(next)
    }

    // The old RawValue parser validates UTF-8 of the entire result, even
    // values the typed page ignores. Do not lose that check. Exceptional
    // shapes/errors use the original decoder to preserve exact semantics.
    pub(crate) fn try_direct(
        &mut self,
        id: u64,
        bytes: &[u8],
        sse: bool,
    ) -> io::Result<Option<PageProgress>> {
        if bytes.len() > MAX_MESSAGE {
            return Ok(None);
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Ok(None);
        };
        let start = self.rows.catalog.len();
        let mut decoder = serde_json::Deserializer::from_str(text);
        let frame = decoder
            .deserialize_map(PageEnvelope {
                id,
                rows: self.reborrow_rows(),
            })
            .and_then(|frame| {
                decoder.end()?;
                Ok(frame)
            });
        match frame {
            Ok(DirectPage::Notification) if sse => {
                self.rows.catalog.truncate(start);
                Ok(Some(PageProgress::Notification))
            }
            Ok(DirectPage::Response(result)) => {
                let next = match result {
                    PageResult::Parsed(next) => next,
                    PageResult::Raw(raw) => self.decode_rows(raw.get().as_bytes())?,
                };
                Ok(Some(if self.advance(next)? {
                    PageProgress::More
                } else {
                    PageProgress::Complete
                }))
            }
            _ => {
                self.rows.catalog.truncate(start);
                Ok(None)
            }
        }
    }

    pub(crate) fn decode_json(&mut self, id: u64, bytes: &[u8]) -> io::Result<bool> {
        match self.try_direct(id, bytes, false)? {
            Some(PageProgress::More) => Ok(true),
            Some(PageProgress::Complete) => Ok(false),
            Some(PageProgress::Notification) => unreachable!("JSON is not SSE"),
            None => self.decode_span(bytes, response_span(id, bytes)?),
        }
    }
}

impl Rpc {
    /// Build catalog rows directly from bounded pages. Namespace is an
    /// immutable caller-assigned endpoint alias, not authority. Names are
    /// stored once as namespace.tool and split back at call time.
    /// On any failure restore the original logical catalog rows.
    pub fn discover(
        &mut self,
        catalog: &mut Catalog,
        namespace: &str,
        mut exchange: impl FnMut(&[u8], &mut Vec<u8>) -> io::Result<()>,
    ) -> io::Result<usize> {
        self.discover_pages(catalog, namespace, |id, request, response, page| {
            exchange(request, response)?;
            page.decode_json(id, response)
        })
    }

    // Keep the previous two-stage decoder as a differential test oracle.
    #[cfg(test)]
    pub(crate) fn discover_decoded(
        &mut self,
        catalog: &mut Catalog,
        namespace: &str,
        mut exchange: impl FnMut(u64, &[u8], &mut Vec<u8>) -> io::Result<ResultSpan>,
    ) -> io::Result<usize> {
        self.discover_pages(catalog, namespace, |id, request, response, page| {
            let span = exchange(id, request, response)?;
            page.decode_span(response, span)
        })
    }

    pub(crate) fn discover_pages(
        &mut self,
        catalog: &mut Catalog,
        namespace: &str,
        mut exchange: impl FnMut(u64, &[u8], &mut Vec<u8>, &mut DiscoveryPage<'_>) -> io::Result<bool>,
    ) -> io::Result<usize> {
        if !valid_namespace(namespace) {
            return Err(invalid("invalid endpoint namespace"));
        }
        let start = catalog.len();
        let result = (|| {
            let mut cursor = String::new();
            let mut qualified = String::new();
            for _ in 0..MAX_PAGES {
                let id = self.encode(
                    "tools/list",
                    ListParams {
                        cursor: (!cursor.is_empty()).then_some(cursor.as_str()),
                    },
                )?;
                let mut page = DiscoveryPage {
                    rows: ToolRows {
                        catalog,
                        namespace,
                        qualified: &mut qualified,
                    },
                    cursor: &mut cursor,
                };
                if !exchange(id, &self.request, &mut self.response, &mut page)? {
                    catalog.validate_discovered().map_err(io::Error::other)?;
                    return Ok(catalog.len() - start);
                }
            }
            Err(invalid("discovery page budget exhausted"))
        })();
        if result.is_err() {
            catalog.truncate(start);
        }
        result
    }

    /// Invoke only after trusted approval of the exact action and live endpoint
    /// authorization. Arguments must be a JSON object; full JSON Schema,
    /// duplicate argument keys, and real endpoint authorization are adapter
    /// gates, not implemented here. Never use this directly for live effects yet.
    /// Result remains borrowed from the response buffer until the next exchange.
    pub fn call(
        &mut self,
        catalog: &Catalog,
        namespace: &str,
        action: &str,
        mut exchange: impl FnMut(&[u8], &mut Vec<u8>) -> io::Result<()>,
    ) -> io::Result<&str> {
        let params = call_params(catalog, namespace, action)?;
        let result = self.exchange("tools/call", params, &mut exchange)?;
        tool_result(result)
    }
}
fn call_params<'a>(
    catalog: &'a Catalog,
    namespace: &str,
    action: &'a str,
) -> io::Result<CallParams<'a>> {
    if action.len() > MAX_MESSAGE || !valid_namespace(namespace) {
        return Err(invalid("invalid action or endpoint namespace"));
    }
    let (_, qualified, arguments) = catalog
        .resolve_named_action(action)
        .ok_or_else(|| invalid("unknown tool"))?;
    let (server, name) = qualified
        .split_once('.')
        .ok_or_else(|| invalid("unqualified tool"))?;
    if server != namespace || name.is_empty() {
        return Err(invalid("tool does not belong to endpoint"));
    }
    let arguments: &RawValue = parse(arguments.as_bytes())?;
    if !object(arguments) {
        return Err(invalid("tool arguments must be a JSON object"));
    }
    Ok(CallParams { name, arguments })
}
fn tool_result(result: &RawValue) -> io::Result<&str> {
    let shape: CallResult<'_> = parse(result.get().as_bytes())?;
    if !shape.content.get().starts_with('[') {
        return Err(invalid("tool content must be an array"));
    }
    Ok(result.get())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn reply(request: &[u8], response: &mut Vec<u8>, result: Value) -> io::Result<()> {
        let v: Value = serde_json::from_slice(request).unwrap();
        serde_json::to_writer(
            response,
            &json!({"jsonrpc":"2.0","id":v["id"],"result":result}),
        )
        .unwrap();
        Ok(())
    }

    #[test]
    fn bounded_action_resolution_matches_previous_decoder() {
        let mut catalog = Catalog::default();
        for name in [
            "local.echo",
            "local.echo.more",
            "local.",
            ".echo",
            "echo",
            "other.echo",
        ] {
            catalog.add(EntryKind::Tool, name, "", "{}").unwrap();
        }
        catalog.add(EntryKind::Skill, "echo", "", "").unwrap();
        catalog.add(EntryKind::Skill, "skill-only", "", "").unwrap();
        let longest = format!("local.{}", "x".repeat(122));
        catalog.add(EntryKind::Tool, &longest, "", "{}").unwrap();

        // Independent pre-optimization resolution and call-parameter path.
        fn old<'a>(c: &'a Catalog, namespace: &str, action: &'a str) -> io::Result<CallParams<'a>> {
            if action.len() > MAX_MESSAGE || !valid_namespace(namespace) {
                return Err(invalid("invalid action or endpoint namespace"));
            }
            let (index, arguments) = action
                .split_once(": ")
                .and_then(|(name, args)| Some((c.find(EntryKind::Tool, name)?, args)))
                .ok_or_else(|| invalid("unknown tool"))?;
            let (server, name) = c
                .name(index)
                .and_then(|n| n.split_once('.'))
                .ok_or_else(|| invalid("unqualified tool"))?;
            if server != namespace || name.is_empty() {
                return Err(invalid("tool does not belong to endpoint"));
            }
            let arguments: &RawValue = parse(arguments.as_bytes())?;
            if !object(arguments) {
                return Err(invalid("tool arguments must be a JSON object"));
            }
            Ok(CallParams { name, arguments })
        }
        fn normalize(
            r: io::Result<CallParams<'_>>,
        ) -> Result<(String, String), (io::ErrorKind, String)> {
            r.map(|p| (p.name.to_owned(), p.arguments.get().to_owned()))
                .map_err(|e| (e.kind(), e.to_string()))
        }
        let mut names = [
            "local.echo",
            "local.echo.more",
            "local.",
            ".echo",
            "echo",
            "other.echo",
            "skill-only",
            "",
            "LOCAL.echo",
            "local.missing",
            " local.echo",
            "local.écho",
            "local.echo:bad",
            "local.echo:",
            "local.echo\n",
        ]
        .map(str::to_owned)
        .to_vec();
        names.extend([
            longest.clone(),
            format!("{longest}x"),
            "é".repeat(64),
            "x".repeat(4096),
        ]);
        for name in &names {
            for delimiter in [": ", ":", " : ", ":  ", "", ":: ", ":\t"] {
                for args in ["{}", r#"{"x":"a: b","u":"é"}"#, "[]", "null", "{", "{}", ""] {
                    let action = format!("{name}{delimiter}{args}");
                    let expected = action.split_once(": ").and_then(|(name, args)| {
                        Some((catalog.find(EntryKind::Tool, name)?, args))
                    });
                    assert_eq!(catalog.resolve_action(&action), expected, "{action:?}");
                    for namespace in ["local", "other", "", "bad.dot"] {
                        assert_eq!(
                            normalize(call_params(&catalog, namespace, &action)),
                            normalize(old(&catalog, namespace, &action)),
                            "{namespace} {action:?}"
                        );
                    }
                }
            }
        }
        for action in [
            "x".repeat(MAX_MESSAGE + 1),
            format!("{longest}: {{\"x\":\"{}\"}}", "x".repeat(MAX_MESSAGE - 200)),
        ] {
            assert_eq!(
                normalize(call_params(&catalog, "local", &action)),
                normalize(old(&catalog, "local", &action))
            );
        }
    }

    #[test]
    fn direct_page_matches_raw_oracle() {
        fn compare(bytes: &[u8]) {
            use std::hint::black_box;
            let run = |direct| {
                let mut rpc = Rpc::default();
                let mut c = Catalog::default();
                c.add(EntryKind::Tool, "local.keep", "existing", "{}")
                    .unwrap();
                let mut calls = 0;
                let mut exchange = |_: &[u8], r: &mut Vec<u8>| {
                    calls += 1;
                    if calls == 1 {
                        r.extend_from_slice(black_box(bytes));
                    } else {
                        r.extend_from_slice(br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#);
                    }
                    Ok(())
                };
                let result = if direct {
                    rpc.discover(&mut c, "local", &mut exchange)
                } else {
                    rpc.discover_decoded(&mut c, "local", |id, q, r| {
                        exchange(q, r)?;
                        response_span(id, r)
                    })
                };
                let result = result.map_err(|e| (e.kind(), e.to_string()));
                let rows = (0..c.len())
                    .map(|i| {
                        (
                            c.name(i).unwrap().to_owned(),
                            c.description(i).unwrap().to_owned(),
                            c.detail(i).unwrap().to_owned(),
                        )
                    })
                    .collect::<Vec<_>>();
                (result, rows, calls, rpc.next_id)
            };
            assert_eq!(
                run(true),
                run(false),
                "{:?}",
                String::from_utf8_lossy(bytes)
            );
        }
        fn permute(fields: &mut [&str], i: usize, n: &mut usize) {
            if i == fields.len() {
                compare(format!("{{{}}}", fields.join(",")).as_bytes());
                *n += 1;
            } else {
                for j in i..fields.len() {
                    fields.swap(i, j);
                    permute(fields, i + 1, n);
                    fields.swap(i, j);
                }
            }
        }
        let mut n = 0;
        for result in [
            r#"{"tools":[]}"#,
            r#"{"tools":[{"name":"new","description":"A\u0020B\nC","inputSchema":{ "x": [ 1, 2 ] }}]}"#,
            r#"{"tools":[{"name":"new","inputSchema":{}},{"name":"bad","inputSchema":[]}]}"#,
            r#"{"tools":[{"name":"keep","inputSchema":{}}]}"#,
            r#"{"tools":[],"nextCursor":"\u006eext"}"#,
            r#"{"tools":[],"nextCursor":""}"#,
            r#"{"tools":[],"nextCursor":null}"#,
            r#"{"tools":[],"nextCursor":null,"nextCursor":null}"#,
            r#"{"tools":[],"tools":[]}"#,
            r#"{"tools":[],"ignored":"\uD800"}"#,
            r#"{"tools":[],"ignored":1e9999}"#,
            r#"[[],null]"#,
            r#"null"#,
        ] {
            let r = format!("\"result\":{result}");
            for extra in [
                None,
                Some(r#""other":null"#),
                Some(r#""method":null"#),
                Some(r#""error":{"code":-1,"message":"remote"}"#),
                Some(r#""result":null"#),
                Some(r#""id":2"#),
            ] {
                let mut fields = vec![r#""jsonrpc":"2.0""#, r#""id":1"#, &r];
                if let Some(extra) = extra {
                    fields.push(extra);
                }
                permute(&mut fields, 0, &mut n);
            }
        }
        assert_eq!(n, 1638);
        for bytes in [
            br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}} trailing"#.as_slice(),
            br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"new","inputSchema":{}}]},"error":null}"#,
            br#"{"jsonrpc":"2.0","id":1,"error":{"code":1,"message":"remote"}}"#,
            br#"{"jsonrpc":"1.0","id":1,"result":{"tools":[]}}"#,
            br#"{"jsonrpc":"2.0","id":"1","result":{"tools":[]}}"#,
            br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#,
            br#"{"jsonrpc":"2.0","method":"notifications/progress","params":{}}"#,
            br#"["2.0",1,{"tools":[]},null]"#,
            br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[],"ignored":"\q"}}"#,
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[],\"ignored\":\"\xff\"}}",
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[{\"name\":\"new\",\"inputSchema\":{\"ignored\":\"\xff\"}}]}}",
            br#"{"\u006asonrpc":"2.0","\u0069d":1,"\u0072esult":{"tools":[]}}"#,
        ] {
            compare(bytes);
        }
        for depth in [1, 64, 124, 125, 126, 127, 128, 129, 256] {
            let wire = format!(
                r#"{{"jsonrpc":"2.0","id":1,"result":{{"tools":[{{"name":"new","inputSchema":{{"nested":{}0{}}}}}]}}}}"#,
                "[".repeat(depth),
                "]".repeat(depth)
            );
            compare(wire.as_bytes());
        }
    }

    #[test]
    fn streaming_discovery_rolls_back_partial_rows_and_duplicate_envelope() {
        for tools in [
            r#"[{"name":"new","inputSchema":{}},{"name":"bad","inputSchema":[] }]"#,
            r#"[{"name":"new","inputSchema":{}},{"name":"bad"}]"#,
            r#"[{"name":"new","inputSchema":{}},{"name":"existing","inputSchema":{}}]"#,
            r#"{"name":"new","inputSchema":{}}"#,
        ] {
            let mut catalog = Catalog::default();
            catalog
                .add(EntryKind::Tool, "local.existing", "", "{}")
                .unwrap();
            let wire = format!(r#"{{"jsonrpc":"2.0","id":1,"result":{{"tools":{tools}}}}}"#);
            assert!(
                Rpc::default()
                    .discover(&mut catalog, "local", |_, r| {
                        r.extend_from_slice(wire.as_bytes());
                        Ok(())
                    })
                    .is_err()
            );
            assert_eq!(catalog.len(), 1);
            assert_eq!(catalog.name(0), Some("local.existing"));
        }
        let mut catalog = Catalog::default();
        assert!(
            Rpc::default()
                .discover(&mut catalog, "local", |_, r| {
                    r.extend_from_slice(
                        br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[],"tools":[]}}"#,
                    );
                    Ok(())
                })
                .is_err()
        );
        assert!(catalog.is_empty());
    }

    #[test]
    fn paginated_discovery_and_exact_namespace_call() {
        let mut rpc = Rpc::default();
        let mut c = Catalog::default();
        let mut pages = 0;
        assert_eq!(rpc.discover(&mut c, "mock", |req, resp| {
            let v: Value = serde_json::from_slice(req).unwrap();
            assert_eq!(v["method"], "tools/list");
            pages += 1;
            assert_eq!(v["id"], pages);
            if pages == 1 {
                assert!(v["params"].get("cursor").is_none());
                reply(req, resp, json!({"tools":[{"name":"echo","description":"Echo","inputSchema":{"type":"object"}}],"nextCursor":"next"}))
            } else {
                assert_eq!(v["params"]["cursor"], "next");
                reply(req, resp, json!({"tools":[{"name":"read.file","inputSchema":{"type":"object"}}]}))
            }
        }).unwrap(), 2);
        assert_eq!(c.name(1), Some("mock.read.file"));
        let result = rpc
            .call(
                &c,
                "mock",
                r#"mock.read.file: {"path":"a"}"#,
                |req, resp| {
                    let v: Value = serde_json::from_slice(req).unwrap();
                    assert_eq!(v["id"], 3);
                    assert_eq!(v["method"], "tools/call");
                    assert_eq!(v["params"]["name"], "read.file");
                    assert_eq!(v["params"]["arguments"], json!({"path":"a"}));
                    assert_eq!(
                        v["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
                        PROTOCOL_VERSION
                    );
                    reply(req, resp, json!({"content":[{"type":"text","text":"ok"}]}))
                },
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(result).unwrap()["content"][0]["text"],
            "ok"
        );
    }

    #[test]
    fn invalid_envelopes_fail_without_catalog_changes() {
        for response in [
            r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#,
            r#"{"jsonrpc":"1.0","id":1,"result":{"tools":[]}}"#,
            r#"{"jsonrpc":"2.0","id":1,"id":1,"result":{"tools":[]}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":null,"error":{"code":-1,"message":"error"}}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"error"}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"x","inputSchema":[]}]}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}} trailing"#,
        ] {
            let mut rpc = Rpc::default();
            let mut c = Catalog::default();
            assert!(
                rpc.discover(&mut c, "mock", |_, resp| {
                    resp.extend_from_slice(response.as_bytes());
                    Ok(())
                })
                .is_err(),
                "{response}"
            );
            assert!(c.is_empty());
        }
    }

    #[test]
    fn later_page_error_rolls_back_existing_rows_remain() {
        let mut rpc = Rpc::default();
        let mut c = Catalog::default();
        c.add(EntryKind::Skill, "keep", "Existing", "").unwrap();
        let mut calls = 0;
        assert!(
            rpc.discover(&mut c, "mock", |req, resp| {
                calls += 1;
                reply(
                    req,
                    resp,
                    json!({"tools":[{"name":"echo","inputSchema":{}}],"nextCursor":"same"}),
                )
            })
            .is_err()
        );
        assert_eq!(calls, 2);
        assert_eq!(c.len(), 1);
        assert_eq!(c.name(0), Some("keep"));
    }

    #[test]
    fn budgets_and_cycles_are_bounded() {
        let mut rpc = Rpc::default();
        let mut c = Catalog::default();
        assert!(
            rpc.discover(&mut c, "mock", |_, resp| {
                resp.resize(MAX_MESSAGE + 1, b' ');
                Ok(())
            })
            .is_err()
        );
        let mut calls = 0;
        assert!(
            rpc.discover(&mut c, "mock", |req, resp| {
                calls += 1;
                reply(
                    req,
                    resp,
                    json!({"tools":[],"nextCursor":format!("c{calls}")}),
                )
            })
            .is_err()
        );
        assert_eq!(calls, MAX_PAGES);
    }

    #[test]
    fn unknown_wrong_endpoint_and_nonobject_arguments_never_dispatch() {
        let mut rpc = Rpc::default();
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "mock.echo", "", "{}").unwrap();
        for (ns, action) in [
            ("other", "mock.echo: {}"),
            ("mock", "mock.unknown: {}"),
            ("mock", "mock.echo: []"),
            ("mock", "mock.echo: {bad}"),
            ("mock", "mock.echo: null"),
        ] {
            assert!(
                rpc.call(&c, ns, action, |_, _| panic!("unexpected dispatch"))
                    .is_err()
            );
        }
    }

    #[test]
    fn uncertain_transport_failure_is_not_retried() {
        let mut rpc = Rpc::default();
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "mock.echo", "", "{}").unwrap();
        let mut calls = 0;
        assert!(
            rpc.call(&c, "mock", "mock.echo: {}", |_, _| {
                calls += 1;
                Err(io::Error::other("lost response"))
            })
            .is_err()
        );
        assert_eq!(calls, 1);
    }

    #[test]
    fn runtime_commits_approval_before_rpc_and_result_before_delivery() {
        use crate::runtime::{Outcome, ProviderEvent, Runtime};
        let path = std::env::temp_dir().join(format!("ovvu-rpc-{}.bin", std::process::id()));
        let mut r = Runtime::default();
        let s = r.create(&path).unwrap();
        let mut rpc = Rpc::default();
        let mut c = Catalog::default();
        rpc.discover(&mut c, "mock", |req, resp| {
            reply(
                req,
                resp,
                json!({"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}),
            )
        })
        .unwrap();
        let t = r.submit(s, 1, "synthetic", |_, _| Ok(())).unwrap();
        let action = r#"mock.echo: {"text":"hello"}"#;
        let call = r
            .receive(t, 2, ProviderEvent::ToolRequest(action))
            .unwrap()
            .unwrap();
        let shown = r.pending_action(call).unwrap();
        let mut result = String::new();
        r.approve_tool(call, 3, &shown, |_, action| {
            let text = rpc.call(&c, "mock", action, |req, resp| {
                let bytes = std::fs::read(&path).unwrap();
                let end = bytes.len() - 32;
                assert_eq!(u16::from_le_bytes([bytes[end + 4], bytes[end + 5]]), 12);
                reply(
                    req,
                    resp,
                    json!({"content":[{"type":"text","text":"hello"}]}),
                )
            })?;
            result.push_str(text);
            Ok(())
        })
        .unwrap();
        r.tool_result(call, 4, &result, |_, text| {
            let bytes = std::fs::read(&path).unwrap();
            let start = bytes.len() - 32 - text.len();
            assert_eq!(u16::from_le_bytes([bytes[start + 4], bytes[start + 5]]), 14);
            assert_eq!(&bytes[start + 28..start + 28 + text.len()], text.as_bytes());
            Ok(())
        })
        .unwrap();
        r.receive(t, 5, ProviderEvent::Terminal(Outcome::Completed))
            .unwrap();
        r.close(s).unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn raw_content_shape_preserves_existing_validation_without_vector() {
        let mut catalog = Catalog::default();
        catalog.add(EntryKind::Tool, "mock.echo", "", "{}").unwrap();
        for (result, valid) in [
            (r#"{"content":[]}"#, true),
            (r#"{"content":[null,1,{},[],"x"],"isError":true}"#, true),
            (r#"{"content": [ {"type":"text","text":"ok"} ]}"#, true),
            (r#"{"content":null}"#, false),
            (r#"{"content":{}}"#, false),
            (r#"{"content":"[]"}"#, false),
            (r#"{}"#, false),
            (r#"{"content":[],"content":[]}"#, false),
            (r#"{"content":[],"isError":"false"}"#, false),
        ] {
            let mut rpc = Rpc::default();
            let out = rpc.call(&catalog, "mock", "mock.echo: {}", |_, response| {
                response.extend_from_slice(
                    format!(r#"{{"jsonrpc":"2.0","id":1,"result":{result}}}"#).as_bytes(),
                );
                Ok(())
            });
            assert_eq!(out.is_ok(), valid, "{result}");
            if valid {
                assert_eq!(out.unwrap(), result);
            }
        }
    }

    #[test]
    fn discovery_preserves_borrowed_and_escaped_cursor_values() {
        let mut rpc = Rpc::default();
        let mut c = Catalog::default();
        let mut page = 0;
        rpc.discover(&mut c, "mock", |req, response| {
            page += 1;
            let q: Value = serde_json::from_slice(req).unwrap();
            let (expected, raw) = match page {
                1 => (None, r#"{"tools":[],"nextCursor":"first"}"#),
                2 => (
                    Some("first"),
                    r#"{"tools":[],"nextCursor":"second\u0020escaped"}"#,
                ),
                3 => (
                    Some("second escaped"),
                    r#"{"tools":[],"nextCursor":"third"}"#,
                ),
                4 => (Some("third"), r#"{"tools":[]}"#),
                _ => panic!("unexpected extra page"),
            };
            assert_eq!(q["params"]["cursor"].as_str(), expected);
            response.extend_from_slice(
                format!(r#"{{"jsonrpc":"2.0","id":{page},"result":{raw}}}"#).as_bytes(),
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(page, 4);
    }
    #[test]
    fn recycled_wire_capacity_is_bounded_and_not_a_second_copy() {
        let mut rpc = Rpc::default();
        let mut wire = Vec::with_capacity(4096);
        wire.extend_from_slice(b"old response");
        let ptr = wire.as_ptr();
        rpc.recycle_wire(wire);
        assert!(rpc.request.is_empty());
        assert_eq!(rpc.request.as_ptr(), ptr);
        let capacity = rpc.request.capacity();
        rpc.recycle_wire(Vec::with_capacity(128 * 1024));
        assert_eq!(rpc.request.capacity(), capacity);
        assert_eq!(rpc.request.as_ptr(), ptr);
    }
    #[test]
    fn bounded_growth_preserves_bytes_and_never_overshoots() {
        let mut wire = Vec::new();
        // Non-power-of-two budget exercises the final growth step.
        let limit = MAX_WIRE_CAPACITY;
        let part = [b'x'; 8192];
        while wire.len() < limit {
            let n = (limit - wire.len()).min(part.len());
            append_wire(&mut wire, &part[..n], limit).unwrap();
            assert!(wire.capacity() <= limit);
        }
        let cap = wire.capacity();
        assert!(append_wire(&mut wire, b"x", limit).is_err());
        assert_eq!(wire.len(), limit);
        assert_eq!(wire.capacity(), cap);
        assert!(wire.iter().all(|&b| b == b'x'));
    }
    #[test]
    fn request_envelope_overflow_fails_before_deferred_admission() {
        let mut c = Catalog::default();
        c.add(EntryKind::Tool, "mock.echo", "echo", r#"{"type":"object"}"#)
            .unwrap();
        let mut rpc = Rpc::default();
        let prefix = r#"mock.echo: {"text":""#;
        let suffix = r#""}"#;
        let action = format!(
            "{prefix}{}{suffix}",
            "x".repeat(MAX_MESSAGE - prefix.len() - suffix.len())
        );
        assert_eq!(action.len(), MAX_MESSAGE);
        assert!(rpc.prepare_call(&c, "mock", &action).is_err());
        assert!(rpc.request.is_empty());
        assert!(rpc.request.capacity() <= RETAIN);
        assert!(
            rpc.prepare_call(&c, "mock", r#"mock.echo: {"text":"ok"}"#)
                .is_ok()
        );
    }
    #[test]
    #[ignore = "explicit matched bounded append benchmark"]
    fn bounded_append_ab() {
        use std::{hint::black_box, io::Write, time::Instant};
        for (size, n) in [(256, 50000), (16384, 10000), (MAX_MESSAGE, 200)] {
            let data = vec![b'x'; size];
            let mut rows = [Vec::new(), Vec::new()];
            for batch in 0..8 {
                for j in 0..2 {
                    let bounded = (batch + j) % 2 == 1;
                    let mut wire = Vec::new();
                    let start = Instant::now();
                    for _ in 0..n {
                        wire.clear();
                        // Small writes model JSON fragments, long chunks model I/O.
                        for chunk in data.chunks(if size == 256 { 8 } else { 8192 }) {
                            if bounded {
                                CappedWriter(&mut wire).write_all(chunk).unwrap();
                            } else {
                                wire.write_all(chunk).unwrap();
                            }
                        }
                        assert_eq!(wire.len(), data.len());
                        black_box(&wire);
                    }
                    assert_eq!(wire, data);
                    let ns = start.elapsed().as_nanos();
                    println!(
                        "size={size} batch={batch} bounded={bounded} ns={ns} capacity={}",
                        wire.capacity()
                    );
                    if batch > 0 {
                        rows[usize::from(bounded)].push(ns);
                    }
                }
            }
            for row in &mut rows {
                row.sort_unstable();
            }
            println!(
                "MEDIAN size={size} n={n} direct_ns={} bounded_ns={}",
                rows[0][3], rows[1][3]
            );
        }
    }
}

#[cfg(all(test, unix))]
mod discovery_probe {
    use super::*;
    use crate::process::probe::snapshot;
    use std::{hint::black_box, io::Write as _, time::Instant};

    fn digest(catalog: &Catalog) -> u64 {
        let mut h = 0xcbf29ce484222325u64;
        for i in 0..catalog.len() {
            for s in [catalog.name(i), catalog.description(i), catalog.detail(i)] {
                for b in s.unwrap().bytes().chain([0xff]) {
                    h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
                }
            }
        }
        h
    }

    #[test]
    #[ignore = "isolated release JSON discovery A/B"]
    fn discovery_ab() {
        for (rows, schema, escaped) in [
            (0, 0, false),
            (1, 16, false),
            (16, 64, false),
            (64, 4096, false),
            (256, 64, false),
            (1024, 16, false),
            (64, 64, true),
        ] {
            let mut wire = b"{\"jsonrpc\":\"2.0\",\"id\":".to_vec();
            let id_at = wire.len();
            wire.extend_from_slice(b"1000000001");
            wire.extend_from_slice(b",\"result\":{\"tools\":[");
            for i in 0..rows {
                if i != 0 {
                    wire.push(b',');
                }
                let description = if escaped {
                    r#"A \u0020 B\n C"#
                } else {
                    "Example"
                };
                write!(wire, r#"{{"name":"tool{i:04}","description":"{description}","inputSchema":{{"description":"{}"}}}}"#, "x".repeat(schema)).unwrap();
            }
            wire.extend_from_slice(b"]}}");
            let mut rpc = Rpc::default();
            rpc.advance_floor(1_000_000_000);
            let mut catalog = Catalog::default();
            let mut id = 1_000_000_001u64;
            let mut op = |verify| {
                write!(&mut wire[id_at..id_at + 10], "{id}").unwrap();
                id += 1;
                let n = rpc
                    .discover(&mut catalog, "local", |_, response| {
                        response.extend_from_slice(black_box(&wire));
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(n, rows);
                let hash = if verify { digest(&catalog) } else { 0 };
                black_box(&catalog);
                catalog.truncate(0);
                hash
            };
            let oracle = op(true);
            let batch = if rows * schema > 65536 || rows >= 1024 {
                4
            } else if rows >= 64 {
                16
            } else {
                64
            };
            let mut samples = [0u128; 101];
            let before = snapshot();
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..batch {
                    op(false);
                }
                *sample = start.elapsed().as_nanos() / batch;
            }
            let after = snapshot();
            samples.sort_unstable();
            println!(
                "case={rows}-{schema}-{escaped} p50={} p95={} p99={} alloc={} bytes={} wire={oracle:016x} ops={}",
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

#[cfg(all(test, unix))]
mod lookup_probe {
    use super::*;
    use crate::process::probe::snapshot;
    use std::{hint::black_box, time::Instant};

    #[test]
    #[ignore = "isolated release catalog lookup A/B"]
    fn lookup_ab() {
        for (rows, pos, mixed, long) in [
            (1, 0, false, false),
            (16, 0, false, false),
            (16, 15, false, false),
            (128, 127, false, false),
            (1024, 1023, false, false),
            (1024, 1024, false, false),
            (1024, 1023, true, false),
            (1024, 1024, true, false),
            (1024, 1023, false, true),
            (1024, 1024, false, true),
        ] {
            let name = |i| {
                if mixed && i % 2 == 0 {
                    format!("skill{i:04}")
                } else if long {
                    format!("local.{}.{i:04}", "x".repeat(90))
                } else {
                    format!("local.tool{i:04}")
                }
            };
            let mut catalog = Catalog::default();
            for i in 0..rows {
                let kind = if mixed && i % 2 == 0 {
                    EntryKind::Skill
                } else {
                    EntryKind::Tool
                };
                catalog
                    .add_discovered(
                        kind,
                        &name(i),
                        "",
                        if kind == EntryKind::Tool { "{}" } else { "" },
                    )
                    .unwrap();
            }
            catalog.validate_discovered().unwrap();
            let query = if pos == rows && mixed {
                "local.missing".to_owned()
            } else {
                name(pos)
            };
            let action = format!("{query}: {{\"x\":1}}");
            for mode in ["find", "call"] {
                let op = || -> u64 {
                    if mode == "find" {
                        catalog
                            .find(EntryKind::Tool, black_box(query.as_str()))
                            .map_or(0, |i| i as u64 + 1)
                    } else {
                        call_params(black_box(&catalog), "local", black_box(action.as_str()))
                            .map_or(0, |p| {
                                black_box(p.arguments);
                                p.name.len() as u64
                            })
                    }
                };
                let expected = if pos == rows {
                    0
                } else if mode == "find" {
                    pos as u64 + 1
                } else {
                    query.len() as u64 - 6
                };
                assert_eq!(op(), expected);
                let batch = if rows >= 128 && pos != 0 { 128 } else { 1024 };
                let mut samples = [0u128; 101];
                let before = snapshot();
                for sample in &mut samples {
                    let start = Instant::now();
                    for _ in 0..batch {
                        black_box(op());
                    }
                    *sample = start.elapsed().as_nanos() / batch;
                }
                let after = snapshot();
                samples.sort_unstable();
                println!(
                    "case={mode}-{rows}-{pos}-{mixed}-{long} p50={} p95={} p99={} alloc={} bytes={} wire={expected:016x} ops={}",
                    samples[50],
                    samples[95],
                    samples[99],
                    after.0 - before.0,
                    after.1 - before.1,
                    101 * batch
                );
            }
        }
        let mut c = Catalog::default();
        for i in 0..1024 {
            c.add_discovered(EntryKind::Tool, &format!("other.tool{i:04}"), "", "{}")
                .unwrap();
        }
        let action = "other.tool1023: {}";
        let long = "x".repeat(4096);
        for (case, input) in [
            ("wrong-namespace", action),
            ("invalid-separator", "other.tool1023:{}"),
            ("long-no-separator", long.as_str()),
        ] {
            let mut samples = [0u128; 101];
            let before = snapshot();
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..128 {
                    let e = call_params(black_box(&c), "local", black_box(input))
                        .err()
                        .unwrap();
                    black_box(e);
                }
                *sample = start.elapsed().as_nanos() / 128;
            }
            let after = snapshot();
            samples.sort_unstable();
            println!(
                "case={case} p50={} p95={} p99={} alloc={} bytes={} wire=0 ops={}",
                samples[50],
                samples[95],
                samples[99],
                after.0 - before.0,
                after.1 - before.1,
                101 * 128
            );
        }
    }
}
