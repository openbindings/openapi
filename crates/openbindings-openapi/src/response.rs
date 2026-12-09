//! Reading a received response. The received response decides: the description's
//! response declarations never change how a response is read.
//!
//! A final response counts only with complete evidence: dispatched with no execution error
//! and no cancellation, a complete body, and header delivery `Complete` with nothing
//! omitted; anything less is an exchange failure. Its content then becomes at most one
//! value: a 204, a 304, a response to HEAD and any other response whose content is zero
//! octets emit none; content on a 205 cannot become a value. Otherwise the `Content-Type` decides:
//! JSON media become the JSON value, text a string, and anything else, including no
//! `Content-Type`, a Base64 string of the octets. Nothing from a header reaches the value.
use crate::{
    Message, Remedy,
    analysis::Profile,
    security::{Family, credential_pointer},
};
use dynamic_openapi_client::{
    Header, Limits, Outcome,
    transport::{HeaderDelivery, PreparedRequest, Provenance},
};
use openbindings::{InputErrorKind, JsonKind, JsonLimits, JsonMember, JsonRef, JsonValue};
use openbindings_invocation::InvocationError;
use std::{borrow::Cow, collections::BTreeSet};

const BYTE_ORDER_MARK: &[u8] = b"\xEF\xBB\xBF";

/// The status of a complete final response, or how the exchange failed.
pub(crate) fn complete(outcome: &Outcome) -> Result<u16, (&'static str, Remedy)> {
    // The invocation has already checked cancellation, dispatch and transport failures.
    let status = outcome.status().ok_or_else(|| {
        (
            "The transport supplied no response status.",
            Remedy::implementation("response status delivery"),
        )
    })?;
    if status == 101 {
        return Err((
            "The service answered with status 101 to a request for an ordinary HTTP response (OA31-117).",
            Remedy::service("the unexpected 101 response"),
        ));
    }
    if outcome.header_delivery() != Some(HeaderDelivery::Complete)
        || outcome.omitted_header_lines() != Some(0)
    {
        return Err((
            "The transport delivered an incomplete response header section.",
            Remedy::implementation("complete response headers"),
        ));
    }
    Ok(status)
}

pub(crate) fn status_guidance(
    outcome: &Outcome,
    status: u16,
    head: bool,
    sent: &PreparedRequest,
    profile: Option<&Profile>,
) -> Unread {
    if status == 403
        && let [first, others @ ..] = sent.credential_schemes()
        && bearer_challenge_has_error(
            outcome
                .headers()
                .into_iter()
                .flatten()
                .filter(|field| field.name().eq_ignore_ascii_case("www-authenticate"))
                .map(|field| field.value()),
            b"insufficient_scope",
        )
        && let Ok(url) = url::Url::parse(sent.target())
    {
        // A Bearer challenge refers to the token when the request also carried an API key.
        let scheme = if others.is_empty() {
            first
        } else {
            profile
                .into_iter()
                .flat_map(|p| &p.security)
                .flat_map(|a| &a.schemes)
                .find(|(name, family)| {
                    **family == Family::Bearer
                        && sent.credential_schemes().binary_search(name).is_ok()
                })
                .map_or(first, |(name, _)| name)
        };
        return Unread::Status(
            "The service reported insufficient_scope for the bearer token. Supply a credential with the required scopes.".into(),
            Remedy::context(credential_pointer(&url.origin().ascii_serialization(), scheme)).stated(),
        );
    }
    let mut target = format!("the response with status {status}");
    let detail = if head {
        "A response to HEAD carries no content.".into()
    } else if !carries_content(status, head) {
        Message::from("A response with status ")
            .value(status)
            .fixed(" carries no content.")
    } else if outcome.raw().is_some_and(|bytes| !bytes.is_empty()) {
        target.push_str(" and its content");
        "The service's response content may explain the status.".into()
    } else {
        "The service sent no response content.".into()
    };
    Unread::Status(detail, Remedy::service(target).stated())
}

/// Whether an error value belongs to a Bearer challenge in the supplied
/// `WWW-Authenticate` field lines. The error value is matched case-sensitively
/// after removing quotes and interpreting quoted-pairs (RFC 9110 §5.6.4).
pub fn bearer_challenge_has_error<'a>(
    fields: impl IntoIterator<Item = &'a [u8]>,
    expected: &[u8],
) -> bool {
    let mut bearer = false;
    for field in fields {
        let mut quoted = false;
        let mut escaped = false;
        let challenges = field.split(|&byte| {
            if escaped {
                escaped = false;
            } else if quoted && byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = !quoted;
            }
            byte == b',' && !quoted
        });
        for part in challenges {
            let part = part.trim_ascii();
            if part.is_empty() {
                continue;
            }
            let end = part
                .iter()
                .position(|b| b.is_ascii_whitespace() || *b == b'=')
                .unwrap_or(part.len());
            let (name, rest) = part.split_at(end);
            let rest = rest.trim_ascii_start();
            let param = if rest.starts_with(b"=") {
                part
            } else {
                bearer = name.eq_ignore_ascii_case(b"Bearer");
                rest
            };
            if bearer
                && let Some(eq) = param.iter().position(|b| *b == b'=')
                && param[..eq].trim_ascii_end().eq_ignore_ascii_case(b"error")
            {
                let value = param[eq + 1..].trim_ascii();
                if auth_param_matches(value, expected) {
                    return true;
                }
            }
        }
    }
    false
}

fn auth_param_matches(value: &[u8], expected: &[u8]) -> bool {
    let Some(quoted) = value.strip_prefix(b"\"") else {
        return value == expected;
    };
    let Some(quoted) = quoted.strip_suffix(b"\"") else {
        return false;
    };
    let mut bytes = quoted.iter().copied();
    for &expected in expected {
        let byte = match bytes.next() {
            Some(b'\\') => bytes.next(),
            Some(b'"') => return false,
            byte => byte,
        };
        if byte != Some(expected) {
            return false;
        }
    }
    bytes.next().is_none()
}

fn carries_content(status: u16, head: bool) -> bool {
    !(head || matches!(status, 204 | 304))
}

/// Diagnostics of the final response of an invocation that completed with
/// [`CODE_STATUS`](crate::CODE_STATUS), or with [`CODE_RESPONSE`](crate::CODE_RESPONSE)
/// after a final response, or of the redirect response that exceeded the limit.
/// The host reads these owned facts through [`crate::OpenApiDiagnostic::response`].
///
/// A responder can echo a credential or reveal its internals. Redact these
/// fields before logging or sharing them (OpenAPI kind §13).
pub struct ResponseDiagnostics {
    origin: String,
    status: u16,
    retry_after: Option<String>,
    content: Option<Vec<u8>>,
    content_length: Option<usize>,
    pub(crate) redirect_origin: Option<String>,
}
impl ResponseDiagnostics {
    pub(crate) fn of(
        request: &PreparedRequest,
        outcome: &Outcome,
        head: bool,
        bound: usize,
    ) -> Option<Self> {
        let status = outcome.status()?;
        let headers = outcome.headers()?;
        let origin = url::Url::parse(request.target()).ok()?.origin();
        let content = outcome.raw().filter(|bytes| {
            carries_content(status, head)
                && (bytes.is_empty() || !needs_decoding(headers, outcome.provenance()))
        });
        let mut retry_after = None::<String>;
        for field in headers
            .iter()
            .filter(|h| h.name().eq_ignore_ascii_case("retry-after"))
        {
            if let Some(previous) = &mut retry_after {
                previous.push_str(", ");
            }
            retry_after
                .get_or_insert_with(String::new)
                .extend(field.value().iter().copied().map(char::from));
        }
        Some(Self {
            origin: origin.ascii_serialization(),
            status,
            retry_after,
            content_length: content.map(<[u8]>::len),
            content: content.map(|bytes| bytes[..bytes.len().min(bound)].to_vec()),
            redirect_origin: None,
        })
    }

    /// The target origin of a stopped redirect, when the URL has a tuple origin.
    pub fn redirect_origin(&self) -> Option<&str> {
        self.redirect_origin.as_deref()
    }
    /// The canonical origin (OA31-129) of the request the final response answered: after a
    /// redirect to another origin, that origin. A 407 comes from the proxy the host's
    /// transport used to reach it, not from the origin, so its content is the proxy's.
    pub fn origin(&self) -> &str {
        &self.origin
    }
    /// The final status.
    pub fn status(&self) -> u16 {
        self.status
    }
    /// The received `Retry-After` field value. Repeated lines are joined with
    /// `, ` in order. Each octet is preserved as the character of the
    /// same number. It is a request, not an obligation: a host bounds any wait it accepts.
    pub fn retry_after(&self) -> Option<&str> {
        self.retry_after.as_deref()
    }
    /// Delivered content length before the diagnostic excerpt was bounded.
    pub fn content_length(&self) -> Option<usize> {
        self.content_length
    }

    /// The bounded prefix of the octets the host delivered, once their codings are removed.
    /// A 204, a 304 or a response to HEAD gives `None`. For other responses, zero octets
    /// give an empty slice even with a coding header. Nonempty content still in a coding
    /// the host did not remove gives `None`. A host chooses its bound (OA31-112).
    pub fn content(&self) -> Option<&[u8]> {
        self.content.as_deref()
    }
}
impl std::fmt::Debug for ResponseDiagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseDiagnostics")
            .field("status", &self.status)
            .field("content_bytes", &self.content.as_ref().map(Vec::len))
            .finish()
    }
}

/// A machine-readable cause of a response content failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ResponseReason {
    /// A host decoder rejected the bytes of a supported content coding.
    InvalidContentCoding,
    /// The received content cannot be read as JSON.
    MalformedJson,
    /// The received media does not match the binding's selected successful response media.
    ResponseMediaMismatch,
    /// No media declaration for this status covers the received type.
    ResponseMediaUndeclared,
}

/// A parser location in the JSON response, with one-based lines and byte columns.
/// A leading UTF-8 byte-order mark is excluded from the column count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JsonParsePosition {
    /// The one-based line reported by the JSON parser.
    pub line: usize,
    /// The one-based byte column reported by the JSON parser.
    pub byte_column: usize,
}
impl ResponseReason {
    /// Stable reason code for a host diagnostic.
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidContentCoding => "invalid-content-coding",
            Self::MalformedJson => "malformed-json",
            Self::ResponseMediaMismatch => "response-media-mismatch",
            Self::ResponseMediaUndeclared => "response-media-undeclared",
        }
    }
}

/// Why content does not become a value.
#[derive(Debug)]
pub(crate) enum Unread {
    /// The kinds cannot read it: the response cannot become a value, for this reason.
    Unreadable(Message, Remedy),
    Content(ResponseReason, Message, Remedy),
    MalformedJson(Message, Option<JsonParsePosition>),
    /// It exceeds a bound this implementation keeps, a host policy: an exchange failure.
    Bound(&'static str, usize),
    ValueLimit(usize),
    /// A final status that the binding does not map.
    Status(Message, Remedy),
    /// A proxy's 407 response.
    ProxyStatus,
    /// Content contrary to HTTP framing.
    Framing,
    /// The first 401 required a challenge larger than the host allows.
    ChallengeLimit,
    /// Another portable ending.
    Ended(InvocationError),
}
impl Unread {
    pub(crate) fn completion(
        self,
        status: u16,
        mut redirect: Option<(&Message, Remedy)>,
    ) -> (InvocationError, Option<crate::OpenApiDiagnostic>) {
        let content_reason = match &self {
            Self::Content(reason, ..) => Some(*reason),
            Self::MalformedJson(..) => Some(ResponseReason::MalformedJson),
            _ => None,
        };
        let json_parse_position = match &self {
            Self::MalformedJson(_, position) => *position,
            _ => None,
        };
        let (error, mut sentence, mut remedy) = match self {
            Self::MalformedJson(reason, _) => (
                crate::invocation::unreadable(),
                Message::from("The response with status ")
                    .value(status)
                    .fixed(" cannot become a value because ")
                    .part(&reason)
                    .fixed("."),
                Remedy::service("the JSON response body"),
            ),
            Self::Unreadable(reason, remedy) | Self::Content(_, reason, remedy) => (
                crate::invocation::unreadable(),
                Message::from("The response with status ")
                    .value(status)
                    .fixed(" cannot become a value because ")
                    .part(&reason)
                    .fixed("."),
                remedy,
            ),
            Self::ChallengeLimit => {
                let mut why = crate::OpenApiDiagnostic::failure(
                    "The credential challenge required by the 401 response exceeds result_bytes."
                        .into(),
                    Remedy::implementation_limit("result_bytes"),
                );
                why.limit = Some("result_bytes");
                return (InvocationError::execution_failed(), Some(why));
            }
            Self::ValueLimit(maximum) => {
                let mut why = crate::OpenApiDiagnostic::failure(
                    Message::from("The response with status ")
                        .value(status)
                        .fixed(" exceeds the limit of ")
                        .value(maximum)
                        .fixed(" JSON values (limits.nodes)."),
                    Remedy::implementation_limit("limits.nodes"),
                );
                why.limit = Some("limits.nodes");
                return (InvocationError::execution_failed(), Some(why));
            }
            Self::Bound(limit, maximum) => {
                let fixed = limit.starts_with("JsonLimits.");
                let bound = match limit {
                    "JsonLimits.max_bytes" | "limits.body_bytes" => " bytes of JSON",
                    "JsonLimits.max_depth" | "limits.depth" => " nested JSON containers",
                    _ => " JSON tokens",
                };
                let mut why = crate::OpenApiDiagnostic::failure(
                    Message::from("Decoding the response with status ")
                        .value(status)
                        .fixed(" exceeds ")
                        .fixed(limit)
                        .fixed(" (maximum ")
                        .value(maximum)
                        .fixed(bound)
                        .fixed(")."),
                    if fixed {
                        Remedy::service(match limit {
                            "JsonLimits.max_depth" => "the nesting of the response body",
                            _ => "the size of the response body",
                        })
                    } else {
                        Remedy::implementation_limit(limit)
                    },
                );
                why.limit = Some(limit);
                return (InvocationError::execution_failed(), Some(why));
            }
            Self::ProxyStatus => (
                crate::invocation::unmapped(),
                Message::from("The final status is ")
                    .value(status)
                    .fixed(". It comes from a proxy and cannot be mapped (OA31-117)."),
                Remedy::implementation("proxy authentication"),
            ),
            Self::Status(detail, remedy) => {
                let (detail, remedy) = redirect.take().unwrap_or((&detail, remedy));
                (
                    crate::invocation::unmapped(),
                    Message::from("The final status ")
                        .value(status)
                        .fixed(" is not a 2xx (OA31-117). ")
                        .part(detail),
                    remedy,
                )
            }
            Self::Framing => (
                InvocationError::execution_failed(),
                Message::from("The transport delivered content for a response with status ")
                    .value(status)
                    .fixed(" whose HTTP framing allows none."),
                Remedy::service("the response framing"),
            ),
            Self::Ended(error) => return (error, None),
        };
        if let Some((reason, action)) = redirect {
            sentence.push_str(" ");
            sentence.push(reason);
            if content_reason != Some(ResponseReason::InvalidContentCoding) {
                remedy = action;
            }
        }
        let mut diagnostic = crate::OpenApiDiagnostic::failure(sentence, remedy);
        diagnostic.response_reason = content_reason;
        diagnostic.json_parse_position = json_parse_position;
        (error, Some(diagnostic))
    }
}
impl From<InvocationError> for Unread {
    fn from(error: InvocationError) -> Self {
        Self::Ended(error)
    }
}
/// Content that is not one media type's under its `Content-Type`.
fn unreadable(reason: impl Into<Message>, remedy: Remedy) -> Unread {
    Unread::Unreadable(reason.into(), remedy)
}

/// The value a complete final response of `status` carries, `Ok(None)` for none. `head`
/// says whether the request was a HEAD request.
pub(crate) fn content(
    outcome: &Outcome,
    status: u16,
    head: bool,
    selected: Option<&crate::media::Media>,
    limits: &Limits,
    invalid_content_coding: bool,
    mismatch: impl FnOnce(&[u8]) -> (ResponseReason, Message, Remedy),
) -> Result<Option<JsonValue>, Unread> {
    let failed = InvocationError::execution_failed;
    let headers = outcome.headers().ok_or_else(failed)?;
    let content = outcome.raw().ok_or_else(failed)?;
    // Zero octets yield no value under OpenAPI 3.1 §10.2 (OA31-119). Even with
    // Content-Encoding, there are no representation bytes to decode under OA31-120.
    if content.is_empty() {
        return Ok(None);
    }
    // HTTP framing ends a 204, a 304 and a response to HEAD at the header section.
    if status == 204 || status == 304 || head {
        return Err(Unread::Framing);
    }
    if needs_decoding(headers, outcome.provenance()) {
        if invalid_content_coding {
            return Err(Unread::Content(
                ResponseReason::InvalidContentCoding,
                "the response body does not decode under its declared content coding (OA31-120)"
                    .into(),
                Remedy::service("the response's encoded content"),
            ));
        }
        return Err(unreadable(
            "the host did not remove the content coding (OA31-120)",
            Remedy::implementation("decoding the Content-Encoding response field"),
        ));
    }
    // A server must not generate content on a 205, and HTTP framing does not prevent it.
    if status == 205 {
        return Err(unreadable(
            "a 205 response carries content, which cannot be read (OA31-119)",
            Remedy::service("the content of the 205 response"),
        ));
    }
    value(
        headers,
        content,
        selected.filter(|_| (200..300).contains(&status)),
        limits,
        mismatch,
    )
    .map(Some)
}

/// An output member map, owned: the member holding the value content becomes, or `None`
/// for its members, and each header field's lowercase name with the member holding it.
pub(crate) struct Output {
    pub body: Option<Option<String>>,
    pub header: Vec<(String, String)>,
    /// The members the header fields are held in, which a spread member may not share.
    held: BTreeSet<String>,
}
impl Output {
    pub fn of(map: &crate::binding::OutputMap<'_>) -> Self {
        use crate::binding::Slot;
        Self {
            body: map.body.map(|slot| match slot {
                Slot::Member(name) => Some(name.to_owned()),
                _ => None,
            }),
            header: map
                .header
                .iter()
                .map(|(field, member)| (field.clone(), (*member).to_owned()))
                .collect(),
            held: map
                .header
                .iter()
                .map(|(_, member)| (*member).to_owned())
                .collect(),
        }
    }
    /// The output value a complete final 2xx becomes under this map: an object whose body
    /// member holds `value`, omitted without content, or, for `"*"`, the members of an
    /// object value; and whose header members hold the response view's field values,
    /// each omitted when the field is absent. A value that is not an object under `"*"`,
    /// or a spread member sharing a header member's name, cannot become a value. The
    /// status is never available, and nothing is evaluated.
    pub fn shape(&self, headers: &[Header], value: Option<JsonValue>) -> Result<JsonValue, Unread> {
        let mut members: Vec<(String, String)> = Vec::new();
        match (&self.body, &value) {
            (Some(Some(name)), Some(value)) => {
                members.push((json_string(name)?, value.text().to_owned()));
            }
            (Some(None), Some(value)) => {
                let spread = value.view().members().ok_or_else(|| {
                    unreadable("the binding's output spreads the members of the content's value, which is not an object (OA31-045)", Remedy::binding_data("/output/body"))
                })?;
                for member in spread {
                    let name = member.name.as_str().ok_or_else(|| {
                        unreadable(
                            "a member name of the content's value holds an unpaired surrogate",
                            Remedy::service("the JSON response body"),
                        )
                    })?;
                    #[cfg(test)]
                    COMPARED.with(|c| c.set(c.get() + 1));
                    if self.held.contains(name) {
                        return Err(unreadable(
                            "the binding's output gives a header field and a content member the same name (OA31-045)",
                            Remedy::binding_data("/output"),
                        ));
                    }
                    members.push((
                        member.name.text().to_owned(),
                        member.value.text().to_owned(),
                    ));
                }
            }
            _ => {}
        }
        let view = view(headers);
        for (field, member) in &self.header {
            if let Some(value) = view.get(field) {
                members.push((json_string(member)?, json_string(value)?));
            }
        }
        let mut text = String::from("{");
        for (i, (name, value)) in members.iter().enumerate() {
            if i > 0 {
                text.push(',');
            }
            text.push_str(name);
            text.push(':');
            text.push_str(value);
        }
        text.push('}');
        // The body and header values are already admitted. Counting their member
        // names again must not impose a smaller bound on a mapped response.
        let mut limits = JsonLimits::default();
        limits.max_nodes = limits.max_nodes.max(text.len());
        JsonValue::parse_with_limits(text, limits).map_err(|error| sdk_value_error(error, limits))
    }
}
fn sdk_value_error(error: openbindings::InputError, limits: JsonLimits) -> Unread {
    match error.code() {
        "byte-limit" => Unread::Bound("JsonLimits.max_bytes", limits.max_bytes),
        "depth-limit" => Unread::Bound("JsonLimits.max_depth", limits.max_depth),
        "node-limit" => Unread::Bound("JsonLimits.max_nodes", limits.max_nodes),
        _ => InvocationError::execution_failed().into(),
    }
}
fn json_string(text: &str) -> Result<String, InvocationError> {
    serde_json_compat::to_string(text).map_err(|_| InvocationError::execution_failed())
}

/// The header fields the response view never holds (OA31-123), since hosts differ in
/// exposing them; so does every field `Connection` nominates.
pub(crate) const ABSENT: [&str; 9] = [
    "set-cookie",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "content-length",
    "content-encoding",
];

/// The response view's header fields: the final response's fields keyed by lowercase name,
/// repeated field lines joined with `, ` in the order received, each octet of a value the
/// character of the same number. `set-cookie`, the connection and framing fields,
/// `content-length`, `content-encoding` and every field `Connection` nominates are absent,
/// since hosts differ in exposing them.
pub(crate) fn view(headers: &[Header]) -> std::collections::BTreeMap<String, String> {
    let nominated: BTreeSet<String> = headers
        .iter()
        .filter(|h| h.name().eq_ignore_ascii_case("connection"))
        .flat_map(|h| h.value().split(|&b| b == b','))
        .map(|token| String::from_utf8_lossy(ows_trim(token)).to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect();
    let mut view = std::collections::BTreeMap::<String, String>::new();
    for header in headers {
        let name = header.name().to_ascii_lowercase();
        if ABSENT.contains(&name.as_str()) || nominated.contains(&name) {
            continue;
        }
        let value: String = header.value().iter().map(|&b| char::from(b)).collect();
        view.entry(name)
            .and_modify(|joined| {
                joined.push_str(", ");
                joined.push_str(&value);
            })
            .or_insert(value);
    }
    view
}

/// Whether nonempty content is still in a coding the host did not remove.
fn needs_decoding(headers: &[Header], provenance: Option<Provenance>) -> bool {
    if matches!(
        provenance,
        Some(Provenance::Decoded | Provenance::HostDelivered)
    ) {
        return false;
    }
    headers
        .iter()
        .filter(|h| h.name().eq_ignore_ascii_case("content-encoding"))
        .flat_map(|h| h.value().split(|&b| b == b','))
        .map(ows_trim)
        .any(|coding| !coding.is_empty() && !coding.eq_ignore_ascii_case(b"identity"))
}

/// The value of non-empty content, chosen by its one `Content-Type`.
fn value(
    headers: &[Header],
    content: &[u8],
    selected: Option<&crate::media::Media>,
    limits: &Limits,
    mismatch: impl FnOnce(&[u8]) -> (ResponseReason, Message, Remedy),
) -> Result<JsonValue, Unread> {
    let mut fields = headers
        .iter()
        .filter(|h| h.name().eq_ignore_ascii_case("content-type"));
    // No `Content-Type` is read as `application/octet-stream`, without sniffing.
    let received = fields
        .next()
        .map_or(b"application/octet-stream".as_slice(), |field| {
            field.value()
        });
    if fields.next().is_some() {
        return Err(unreadable(
            "the response has more than one Content-Type field, so its media type is unknown (OA31-121)",
            Remedy::service("the Content-Type response field"),
        ));
    }
    // Compare the actual parameter octets. A lossy UTF-8 conversion could make two
    // different values equal. Extra received parameters need no storage.
    let mut needed = std::collections::BTreeMap::<_, BTreeSet<_>>::new();
    for (name, value) in selected.into_iter().flat_map(|m| m.parameters()) {
        needed.entry(name).or_default().insert(value);
    }
    let media = MediaType::parse(received, |name, raw| {
        if needed.is_empty() {
            return;
        }
        let name = String::from_utf8_lossy(name).to_ascii_lowercase();
        if let Some(values) = needed.get_mut(name.as_str())
            && let Ok(value) = std::str::from_utf8(raw)
        {
            if name == "charset" {
                values.remove(value.to_ascii_lowercase().as_str());
            } else {
                values.remove(value);
            }
            if values.is_empty() {
                needed.remove(name.as_str());
            }
        }
    })
    .ok_or_else(|| {
        unreadable(
            "its Content-Type is not one media type (OA31-121)",
            Remedy::service("the Content-Type response field"),
        )
    })?;
    if let Some(selected) = selected
        && (!needed.is_empty() || !selected.same_type(media.kind, media.subtype))
    {
        let mut why = Message::from("its media type ")
            .value(crate::stop::quoted(
                &received
                    .iter()
                    .map(|&octet| char::from(octet))
                    .collect::<String>(),
            ))
            .fixed(" does not match the binding's responseMedia ")
            .value(crate::stop::quoted(&selected.canonical()))
            .fixed(" (OA31-117)");
        let mut reason = ResponseReason::ResponseMediaMismatch;
        let mut action = Remedy::binding_data("/responseMedia").stated();
        if !media.is_json()
            && let Some(reason) = media.unreadable_charset()
        {
            action = Remedy::service("the response charset");
            why.push_str(". The text cannot be decoded: ");
            why.push_str(reason);
            why.push_str(" (OA31-121)");
        } else if selected.same_type(media.kind, media.subtype) {
            let shorter = selected.canonical_with(|name| !needed.contains_key(name));
            why.push(
                &Message::from(
                    ". Only the media parameters differ. To accept this response, set responseMedia to ",
                )
                .value(crate::stop::quoted(&shorter)),
            );
        } else {
            why.push_str(". ");
            let (cause, sentence, correction) = mismatch(received);
            reason = cause;
            action = correction;
            why.push(&sentence);
        }
        return Err(Unread::Content(reason, why, action));
    }
    if media.is_json() {
        json(content, limits)
    } else if media.is_text() {
        let text = text(&media, content).ok_or_else(|| {
            unreadable(
                Message::from("the text cannot be decoded: ")
                    .fixed(undecoded(&media, content))
                    .fixed(" (OA31-121)"),
                Remedy::service("the response charset"),
            )
        })?;
        JsonValue::string(text).map_err(|error| sdk_value_error(error, JsonLimits::default()))
    } else {
        base64(content)
    }
}

/// A concrete selector for the received representation, using the most specific
/// matching key for this status. Extra parameters sent by the service need not be
/// copied into the binding. Compare parameter values as octets, as a call does.
pub(crate) fn declared_representation(
    received: &[u8],
    declarations: &crate::media::ResponseMedia,
    status: u16,
) -> Option<crate::media::Media> {
    let mut parameters = std::collections::BTreeMap::<String, BTreeSet<Vec<u8>>>::new();
    let media = MediaType::parse(received, |name, value| {
        let name = String::from_utf8_lossy(name).to_ascii_lowercase();
        let value = if name == "charset" {
            value.to_ascii_lowercase()
        } else {
            value.to_vec()
        };
        parameters.entry(name).or_default().insert(value);
    })?;
    let bare = format!(
        "{}/{}",
        std::str::from_utf8(media.kind).ok()?,
        std::str::from_utf8(media.subtype).ok()?
    )
    .to_ascii_lowercase();
    declarations.representation(status, crate::media::Media::parse(&bare)?, |name, value| {
        parameters
            .get(name)
            .is_some_and(|values| values.contains(value.as_bytes()))
    })
}

/// Why text content does not decode under its media type ([`text`]).
fn undecoded(media: &MediaType<'_>, content: &[u8]) -> &'static str {
    if let Some(reason) = media.unreadable_charset() {
        reason
    } else if media
        .charset
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case(b"us-ascii"))
        && !content.is_ascii()
    {
        "it holds an octet above 0x7F, which charset=us-ascii does not"
    } else {
        "it is not well-formed UTF-8"
    }
}

/// One media type, as `Content-Type` carries it (RFC 9110 section 8.3.1).
struct MediaType<'a> {
    kind: &'a [u8],
    subtype: &'a [u8],
    /// The last `charset` parameter's value, unquoted, and how many there are.
    charset: Option<Cow<'a, [u8]>>,
    charsets: usize,
}
impl<'a> MediaType<'a> {
    /// `type "/" subtype *( OWS ";" OWS [ parameter ] )`, or `None` when the field value
    /// does not parse as one media type. A list of media types does not parse.
    fn parse(value: &'a [u8], mut visit: impl FnMut(&[u8], &[u8])) -> Option<Self> {
        let mut at = 0;
        let kind = token(value, &mut at)?;
        if value.get(at) != Some(&b'/') {
            return None;
        }
        at += 1;
        let subtype = token(value, &mut at)?;
        let (mut charset, mut charsets) = (None, 0);
        loop {
            ows(value, &mut at);
            match value.get(at) {
                None => break,
                Some(b';') => at += 1,
                Some(_) => return None,
            }
            ows(value, &mut at);
            if matches!(value.get(at), None | Some(b';')) {
                continue;
            }
            let name = token(value, &mut at)?;
            if value.get(at) != Some(&b'=') {
                return None;
            }
            at += 1;
            let parameter = if value.get(at) == Some(&b'"') {
                quoted(value, &mut at)?
            } else {
                Cow::Borrowed(token(value, &mut at)?)
            };
            visit(name, &parameter);
            if name.eq_ignore_ascii_case(b"charset") {
                charsets += 1;
                charset = Some(parameter);
            }
        }
        Some(Self {
            kind,
            subtype,
            charset,
            charsets,
        })
    }
    /// `application/json`, `text/json`, or any type with the `+json` structured syntax
    /// suffix (OA31-121). `text/json` is JSON though its top-level type is `text`.
    fn is_json(&self) -> bool {
        ((self.kind.eq_ignore_ascii_case(b"application")
            || self.kind.eq_ignore_ascii_case(b"text"))
            && self.subtype.eq_ignore_ascii_case(b"json"))
            || (self.subtype.len() >= 5
                && self.subtype[self.subtype.len() - 5..].eq_ignore_ascii_case(b"+json"))
    }
    fn unreadable_charset(&self) -> Option<&'static str> {
        match self.charset.as_deref() {
            _ if self.charsets > 1 => Some("its media type repeats charset"),
            Some(s)
                if !s.eq_ignore_ascii_case(b"utf-8") && !s.eq_ignore_ascii_case(b"us-ascii") =>
            {
                Some("its charset is neither utf-8 nor us-ascii")
            }
            _ => None,
        }
    }
    /// `text/*`, or any other type with a `charset` parameter.
    fn is_text(&self) -> bool {
        self.kind.eq_ignore_ascii_case(b"text") || self.charsets > 0
    }
}

/// The string text content holds in its charset, or `None` when it is not valid there.
/// Text without a `charset`, or with `utf-8`, is read as UTF-8, and a leading byte order
/// mark is not part of the string. `us-ascii` text must hold octets below 0x80 only.
/// Every other charset, and a repeated `charset` parameter, is not read: this is the one
/// place a decision to decode more charsets changes.
fn text<'a>(media: &MediaType<'_>, content: &'a [u8]) -> Option<&'a str> {
    let utf8 =
        || std::str::from_utf8(content.strip_prefix(BYTE_ORDER_MARK).unwrap_or(content)).ok();
    match media.charset.as_deref() {
        _ if media.charsets > 1 => None,
        None => utf8(),
        Some(charset) if charset.eq_ignore_ascii_case(b"utf-8") => utf8(),
        Some(charset) if charset.eq_ignore_ascii_case(b"us-ascii") => content
            .is_ascii()
            .then(|| std::str::from_utf8(content).ok())
            .flatten(),
        Some(_) => None,
    }
}

/// The JSON value of content in JSON media, parsed once from the delivered bytes with
/// exact numbers. A leading byte order mark is ignored. Duplicate member names take the
/// last occurrence's value, at every depth; only a value that has duplicates is rebuilt.
/// Invalid JSON, including an escape denoting an unpaired surrogate, is unreadable; JSON
/// beyond the client's byte, depth or value bounds exceeds a bound.
fn json(content: &[u8], limits: &Limits) -> Result<JsonValue, Unread> {
    let content = content.strip_prefix(BYTE_ORDER_MARK).unwrap_or(content);
    let values = limits.nodes;
    let sdk = JsonLimits::default();
    // Bytes and depth also respect the SDK defaults. The parser counts member names,
    // so allow two nodes per client value and check the value count separately below.
    let mut json_limits = JsonLimits::default();
    json_limits.max_bytes = limits.body_bytes.min(sdk.max_bytes);
    json_limits.max_depth = limits.depth.min(sdk.max_depth);
    json_limits.max_nodes = values.saturating_mul(2);
    let value = JsonValue::parse_with_limits(content, json_limits).map_err(|e| match e.kind() {
        InputErrorKind::Limit => match e.code() {
            "byte-limit" if limits.body_bytes <= sdk.max_bytes => {
                Unread::Bound("limits.body_bytes", limits.body_bytes)
            }
            "byte-limit" => Unread::Bound("JsonLimits.max_bytes", sdk.max_bytes),
            "depth-limit" if limits.depth <= sdk.max_depth => {
                Unread::Bound("limits.depth", limits.depth)
            }
            "depth-limit" => Unread::Bound("JsonLimits.max_depth", sdk.max_depth),
            "node-limit" => Unread::ValueLimit(values),
            _ => InvocationError::execution_failed().into(),
        },
        _ => Unread::MalformedJson(
            Message::from("the JSON content is not well-formed JSON: it fails at line ")
                .value(e.line())
                .fixed(", byte column ")
                .value(e.byte_column())
                .fixed(" (OA31-121)"),
            Some(JsonParsePosition {
                line: e.line(),
                byte_column: e.byte_column(),
            }),
        ),
    })?;
    if unpaired_surrogate_escape(content) {
        return Err(Unread::MalformedJson(
            "the JSON content holds a JSON escape denoting an unpaired surrogate, which cannot be read (OA31-121)".into(),
            None,
        ));
    }
    if !within_values(value.view(), values) {
        return Err(Unread::ValueLimit(values));
    }
    if value.has_duplicate_names() {
        last_occurrences(&value, json_limits)
            .ok_or_else(|| InvocationError::execution_failed().into())
    } else {
        Ok(value)
    }
}

/// Whether `value` holds at most `maximum` JSON values, counting every element and member
/// value at every depth but no member name. Containers are visited with one iterator per
/// open level, so the work is bounded by the parse and the memory by its depth.
fn within_values(value: JsonRef<'_>, maximum: usize) -> bool {
    fn children<'a>(value: JsonRef<'a>) -> Option<Box<dyn Iterator<Item = JsonRef<'a>> + 'a>> {
        match value.kind() {
            JsonKind::Array => Some(Box::new(value.elements()?)),
            JsonKind::Object => Some(Box::new(value.members()?.map(|m| m.value))),
            _ => None,
        }
    }
    let mut count = 1usize;
    let mut open: Vec<_> = children(value).into_iter().collect();
    while let Some(level) = open.last_mut() {
        let Some(child) = level.next() else {
            open.pop();
            continue;
        };
        count += 1;
        if count > maximum {
            return false;
        }
        open.extend(children(child));
    }
    count <= maximum
}

/// Whether valid JSON text holds a `\u` escape denoting an unpaired UTF-16 surrogate: a
/// high surrogate not followed by a low surrogate escape, or a low surrogate alone.
fn unpaired_surrogate_escape(text: &[u8]) -> bool {
    let unit = |at: usize| -> Option<u16> {
        let digits = text.get(at..at + 4)?;
        digits.iter().try_fold(0u16, |unit, &digit| {
            Some((unit << 4) | u16::try_from((digit as char).to_digit(16)?).ok()?)
        })
    };
    let mut at = 0;
    while let Some(found) = text[at..].iter().position(|&b| b == b'\\') {
        let escape = at + found;
        if text.get(escape + 1) != Some(&b'u') {
            // A two-character escape, `\\` included.
            at = escape + 2;
            continue;
        }
        at = escape + 6;
        match unit(escape + 2) {
            Some(0xD800..=0xDBFF) => {
                let low = text.get(at..at + 2) == Some(b"\\u")
                    && unit(at + 2).is_some_and(|u| (0xDC00..=0xDFFF).contains(&u));
                if !low {
                    return true;
                }
                at += 6;
            }
            Some(0xDC00..=0xDFFF) | None => return true,
            Some(_) => {}
        }
    }
    false
}

/// Rebuild a value with duplicate member names, keeping each name's last occurrence in
/// its own position, at every depth. Containers without duplicates and every scalar
/// keep their exact text, numbers included.
fn last_occurrences(value: &JsonValue, limits: JsonLimits) -> Option<JsonValue> {
    enum Step<'a> {
        Value(JsonRef<'a>),
        Text(&'a [u8]),
    }
    let mut out = Vec::with_capacity(value.bytes().len());
    let mut steps = vec![Step::Value(value.view())];
    while let Some(step) = steps.pop() {
        let value = match step {
            Step::Text(text) => {
                out.extend_from_slice(text);
                continue;
            }
            Step::Value(value) => value,
        };
        let rebuilt = matches!(value.kind(), JsonKind::Array | JsonKind::Object)
            && value.to_owned().has_duplicate_names();
        if !rebuilt {
            out.extend_from_slice(value.text().as_bytes());
            continue;
        }
        // Steps run last in, first out: push each container's closing text, then its
        // parts from last to first.
        if let Some(elements) = value.elements() {
            out.push(b'[');
            steps.push(Step::Text(b"]"));
            let elements: Vec<_> = elements.collect();
            for (index, element) in elements.into_iter().enumerate().rev() {
                steps.push(Step::Value(element));
                if index > 0 {
                    steps.push(Step::Text(b","));
                }
            }
        } else {
            out.push(b'{');
            steps.push(Step::Text(b"}"));
            let members: Vec<JsonMember<'_>> = value.members()?.collect();
            let mut seen = BTreeSet::new();
            // From the last member back: each name's first sighting is its last occurrence.
            let mut kept = Vec::with_capacity(members.len());
            for member in members.iter().rev() {
                if seen.insert(member.name.as_str()?) {
                    kept.push(*member);
                }
            }
            let count = kept.len();
            for (index, member) in kept.into_iter().enumerate() {
                steps.push(Step::Value(member.value));
                steps.push(Step::Text(b":"));
                steps.push(Step::Text(member.name.text().as_bytes()));
                if index + 1 < count {
                    steps.push(Step::Text(b","));
                }
            }
        }
    }
    JsonValue::parse_owned_with_limits(out, limits).ok()
}

/// The octets as a JSON string of their padded Base64 encoding (RFC 4648 section 4),
/// within the SDK's default JSON byte limit.
fn base64(content: &[u8]) -> Result<JsonValue, Unread> {
    let limits = JsonLimits::default();
    let length = content
        .len()
        .div_ceil(3)
        .checked_mul(4)
        .and_then(|n| n.checked_add(2))
        .ok_or(Unread::Bound("JsonLimits.max_bytes", limits.max_bytes))?;
    if length > limits.max_bytes {
        return Err(Unread::Bound("JsonLimits.max_bytes", limits.max_bytes));
    }
    let mut out = Vec::with_capacity(length);
    out.push(b'"');
    base64_into(content, &mut out);
    out.push(b'"');
    JsonValue::parse_owned_with_limits(out, limits)
        .map_err(|_| Unread::Bound("JsonLimits.max_bytes", limits.max_bytes))
}
fn base64_into(content: &[u8], out: &mut Vec<u8>) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in content.chunks(3) {
        let octet = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let group = (octet(0) << 16) | (octet(1) << 8) | octet(2);
        let sextet = |shift: u32| ALPHABET[((group >> shift) & 0x3F) as usize];
        out.push(sextet(18));
        out.push(sextet(12));
        out.push(if chunk.len() > 1 { sextet(6) } else { b'=' });
        out.push(if chunk.len() > 2 { sextet(0) } else { b'=' });
    }
}

/// RFC 9110 `tchar`.
fn tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}
fn token<'a>(value: &'a [u8], at: &mut usize) -> Option<&'a [u8]> {
    let start = *at;
    while value.get(*at).copied().is_some_and(tchar) {
        *at += 1;
    }
    (*at > start).then(|| &value[start..*at])
}
fn ows(value: &[u8], at: &mut usize) {
    while matches!(value.get(*at), Some(b' ' | b'\t')) {
        *at += 1;
    }
}
fn ows_trim(value: &[u8]) -> &[u8] {
    let start = value.iter().position(|b| !matches!(b, b' ' | b'\t'));
    let end = value.iter().rposition(|b| !matches!(b, b' ' | b'\t'));
    match (start, end) {
        (Some(start), Some(end)) => &value[start..=end],
        _ => &[],
    }
}
/// An RFC 9110 `quoted-string` starting at `at`, with its quoted pairs unescaped.
fn quoted<'a>(value: &'a [u8], at: &mut usize) -> Option<Cow<'a, [u8]>> {
    let start = *at + 1;
    let mut unescaped: Option<Vec<u8>> = None;
    let mut i = start;
    loop {
        let b = *value.get(i)?;
        match b {
            b'"' => break,
            b'\\' => {
                let escaped = *value.get(i + 1)?;
                if !(escaped == b'\t' || escaped == b' ' || (escaped >= 0x21 && escaped != 0x7F)) {
                    return None;
                }
                unescaped
                    .get_or_insert_with(|| value[start..i].to_vec())
                    .push(escaped);
                i += 2;
            }
            b'\t' | b' ' | 0x21 | 0x23..=0x5B | 0x5D..=0x7E | 0x80..=0xFF => {
                if let Some(unescaped) = &mut unescaped {
                    unescaped.push(b);
                }
                i += 1;
            }
            _ => return None,
        }
    }
    *at = i + 1;
    Some(match unescaped {
        Some(unescaped) => Cow::Owned(unescaped),
        None => Cow::Borrowed(&value[start..i]),
    })
}

#[cfg(test)]
thread_local! {
    /// Lookups a spread makes among the header members' names.
    static COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    #[test]
    fn bearer_error_belongs_to_its_challenge() {
        use crate::bearer_challenge_has_error;

        for (fields, matched) in [
            (&[r#"bEaReR ErRoR="insufficient_scope""#][..], true),
            (
                &[
                    r#"Basic realm="one", Bearer realm="two,three""#,
                    "error = insufficient_scope",
                ],
                true,
            ),
            (&[r#"Bearer error="insufficient\_scope""#][..], true),
            (&[r#"Basic error="insufficient_scope""#][..], false),
            (
                &[r#"Bearer realm="one", Basic error="insufficient_scope""#][..],
                false,
            ),
            (
                &[
                    r#"Bearer realm="quoted \"text, error=insufficient_scope", error="invalid_token""#,
                ][..],
                false,
            ),
            (&["Bearer error_description=insufficient_scope"][..], false),
            (&["Bearer error=INSUFFICIENT_SCOPE"][..], false),
        ] {
            assert_eq!(
                bearer_challenge_has_error(
                    fields.iter().map(|s| s.as_bytes()),
                    b"insufficient_scope"
                ),
                matched,
                "{fields:?}"
            );
        }
    }

    #[test]
    fn bearer_error_decodes_escaped_quotes_and_backslashes() {
        use crate::bearer_challenge_has_error;

        assert!(bearer_challenge_has_error(
            [br#"Bearer error="a\"b\\c""#.as_slice()],
            br#"a"b\c"#,
        ));
        assert!(!bearer_challenge_has_error(
            [br#"Bearer error="a\"#.as_slice()],
            b"a",
        ));
    }

    use super::*;

    #[test]
    fn complete_response_requires_a_status() {
        let outcome = Outcome::not_dispatched(
            crate::Diagnostic::new(crate::diagnostics::Code::TransportFailure),
            false,
            None,
        );
        let (cause, remedy) = complete(&outcome).unwrap_err();
        assert_eq!(cause, "The transport supplied no response status.");
        assert_eq!(
            (remedy.kind(), remedy.target()),
            ("implementation", "response status delivery")
        );
    }

    #[test]
    fn json_counts_values_without_charging_for_object_keys() {
        let mut limits = Limits::default();
        let count = JsonLimits::default().max_nodes / 3 + 1;
        let body = format!("[{}]", vec![r#"{"k":1}"#; count].join(","));
        limits.nodes = 1 + 2 * count;
        let value = json(body.as_bytes(), &limits).unwrap();
        let output = Output {
            body: Some(Some("payload".into())),
            header: vec![],
            held: BTreeSet::new(),
        };
        assert!(output.shape(&[], Some(value)).is_ok());
        limits.nodes -= 1;
        assert!(
            matches!(json(body.as_bytes(), &limits), Err(Unread::ValueLimit(n)) if n == limits.nodes)
        );
    }

    #[test]
    fn a_spread_checks_each_member_against_the_header_members_once() {
        const N: usize = 3000;
        let map = format!(
            r#"{{"body":"*","header":{{{}}}}}"#,
            (0..N)
                .map(|i| format!(r#""x-{i}":"h{i}""#))
                .collect::<Vec<_>>()
                .join(",")
        );
        let map = JsonValue::parse(map).unwrap();
        let data = JsonValue::parse(format!(
            r#"{{"path":"/a","method":"get","output":{}}}"#,
            map.text()
        ))
        .unwrap();
        let binding = crate::binding::BindingData::read(data.view()).ok().unwrap();
        let output = Output::of(binding.output.as_ref().unwrap());
        let value = JsonValue::parse(format!(
            "{{{}}}",
            (0..N)
                .map(|i| format!(r#""m{i}":{i}"#))
                .collect::<Vec<_>>()
                .join(",")
        ))
        .unwrap();
        COMPARED.with(|c| c.set(0));
        let shaped = output.shape(&[], Some(value)).unwrap();
        assert_eq!(shaped.view().members().unwrap().count(), N);
        let compared = COMPARED.with(std::cell::Cell::get);
        assert!(compared <= N, "{compared} lookups for {N} members");
        // A spread member sharing a header member's name still cannot become a value.
        let clash = JsonValue::parse(r#"{"h7":1}"#).unwrap();
        assert!(output.shape(&[], Some(clash)).is_err());
    }

    #[test]
    fn base64_matches_the_rfc_4648_test_vectors() {
        for (input, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            let mut out = Vec::new();
            base64_into(input.as_bytes(), &mut out);
            assert_eq!(out, encoded.as_bytes(), "{input}");
            assert_eq!(
                base64(input.as_bytes()).ok().unwrap().text(),
                format!("\"{encoded}\"")
            );
        }
        let mut out = Vec::new();
        base64_into(&[0x00, 0xFF, 0xFE, 0x3E, 0x3F], &mut out);
        assert_eq!(out, b"AP/+Pj8=");
    }

    #[test]
    fn selected_response_parameters_match_the_received_octets() {
        let selected = crate::media::Media::parse("application/json; label=\"\u{fffd}\"").unwrap();
        let accepts = |header: &[u8]| {
            super::value(
                &[Header::new("content-type", header)],
                b"{}",
                Some(&selected),
                &Limits::default(),
                |_| unreachable!("only media parameters differ"),
            )
            .is_ok()
        };
        assert!(accepts(
            b"application/json; label=\"\xef\xbf\xbd\"; extra=\"\xff\""
        ));
        assert!(!accepts(b"application/json; label=\"\xff\""));
    }

    #[test]
    fn media_types_parse_as_one_type_with_parameters() {
        for (value, parsed) in [
            ("application/json", Some(("application", "json", None, 0))),
            (
                "Text/Plain;Charset=UTF-8",
                Some(("Text", "Plain", Some("UTF-8"), 1)),
            ),
            (
                "text/plain ; charset=\"utf-8\"",
                Some(("text", "plain", Some("utf-8"), 1)),
            ),
            (
                "text/plain; charset=\"u\\tf-8\"",
                Some(("text", "plain", Some("utf-8"), 1)),
            ),
            ("text/plain;", Some(("text", "plain", None, 0))),
            ("text/plain; ;a=b", Some(("text", "plain", None, 0))),
            (
                "text/plain; charset=a; charset=b",
                Some(("text", "plain", Some("b"), 2)),
            ),
            ("text/plain, application/json", None),
            ("text/plain; charset", None),
            ("text/plain; charset=\"open", None),
            ("text /plain", None),
            ("text/", None),
            ("/plain", None),
            ("text", None),
            ("", None),
            ("text/plain; a=b c", None),
        ] {
            let media = MediaType::parse(value.as_bytes(), |_, _| {});
            assert_eq!(
                media.map(|m| (
                    String::from_utf8(m.kind.to_vec()).unwrap(),
                    String::from_utf8(m.subtype.to_vec()).unwrap(),
                    m.charset
                        .map(|c| String::from_utf8(c.into_owned()).unwrap()),
                    m.charsets
                )),
                parsed.map(|(k, s, c, n): (&str, &str, Option<&str>, usize)| (
                    k.to_owned(),
                    s.to_owned(),
                    c.map(str::to_owned),
                    n
                )),
                "{value}"
            );
        }
    }

    // This implementation refuses HEAD operations before any request, so a response to
    // HEAD is read here directly.
    #[tokio::test]
    async fn a_response_to_head_carries_no_content() {
        use dynamic_openapi_client::{
            Cancellation, Document,
            transport::{BodyState, HostCapabilities, ResponseInput, TransportResult, UploadState},
        };
        let document = Document::parse(
            r#"{"openapi":"3.1.2","info":{"title":"Head","version":"1"},"servers":[{"url":"https://head.example.test"}],"paths":{"/x":{"head":{"responses":{"200":{"description":"ok","content":{"application/json":{}}}}}}}}"#.as_bytes(),
            None,
            Limits::default(),
        )
        .unwrap();
        let request = document
            .operations()
            .next()
            .unwrap()
            .request()
            .prepare()
            .unwrap();
        for (head, body, coding, expected) in [
            (true, "", None, Ok(None)),
            (true, "", Some("gzip"), Ok(None)),
            // Bytes HTTP framing cannot deliver are an exchange failure.
            (true, "[1]", None, Err("ERR_EXECUTION_FAILED")),
            (false, "[1]", None, Ok(Some("[1]"))),
            (false, "", None, Ok(None)),
            (false, "", Some("gzip"), Ok(None)),
            // A coding this implementation cannot remove leaves content it cannot read.
            (false, "[1]", Some("gzip"), Err(crate::CODE_RESPONSE)),
        ] {
            let outcome = request
                .invoke(
                    Cancellation::default(),
                    &HostCapabilities::programmable(),
                    |_, _| async move {
                        let mut headers = vec![
                            Header::new("content-type", "application/json"),
                            Header::new("content-length", "3"),
                        ];
                        headers.extend(coding.map(|c| Header::new("content-encoding", c)));
                        let mut response = ResponseInput::new(
                            200,
                            headers,
                            body.as_bytes().into(),
                            BodyState::Complete,
                            Provenance::Wire,
                        );
                        response.header_delivery = HeaderDelivery::Complete;
                        TransportResult {
                            response: Some(response),
                            upload: UploadState::Complete,
                            error_detail: None,
                        }
                    },
                )
                .await;
            let read = complete(&outcome)
                .map_err(|_| InvocationError::execution_failed())
                .and_then(|status| {
                    content(
                        &outcome,
                        status,
                        head,
                        None,
                        &Limits::default(),
                        false,
                        |_| unreachable!("no responseMedia"),
                    )
                    .map_err(|u| u.completion(status, None).0)
                });
            assert_eq!(
                read.as_ref()
                    .map(|v| v.as_ref().map(|v| v.text()))
                    .map_err(|e| e.code()),
                expected,
                "head={head} body={body} coding={coding:?}"
            );
        }
    }

    #[test]
    fn json_values_stay_within_the_client_node_limit() {
        let limits = Limits {
            nodes: 64,
            ..Limits::default()
        };
        let array = |n: usize| format!("[{}]", vec!["1"; n].join(","));
        let object = |n: usize| {
            let members: Vec<_> = (0..n).map(|i| format!(r#""m{i}":{i}"#)).collect();
            format!("{{{}}}", members.join(","))
        };
        // The client counts JSON values; member names are not values.
        for (text, within) in [
            (array(63), true),
            (array(64), false),
            (object(63), true),
            (object(64), false),
            (format!("[{},[1]]", vec!["1"; 61].join(",")), true),
            (format!("[{},[1]]", vec!["1"; 62].join(",")), false),
            ("[]".to_owned(), true),
            ("7".to_owned(), true),
        ] {
            assert_eq!(json(text.as_bytes(), &limits).is_ok(), within, "{text}");
        }
    }

    #[test]
    fn surrogate_escapes_must_pair() {
        for (text, unpaired) in [
            (r#""plain""#, false),
            (r#""😀""#, false),
            (r#""😀""#, false),
            (r#""\\ud83d""#, false),
            (r#""é\n""#, false),
            (r#""\ud83d""#, true),
            (r#""\ude00""#, true),
            (r#""\ud83dA""#, true),
            (r#""\ud83dx""#, true),
            (r#"{"\udfff":1}"#, true),
            (r#""\\\ud83d""#, true),
        ] {
            assert_eq!(
                unpaired_surrogate_escape(text.as_bytes()),
                unpaired,
                "{text}"
            );
        }
    }
}
