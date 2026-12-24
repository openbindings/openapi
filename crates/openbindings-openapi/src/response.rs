//! Reading a received response. The received response decides: the description's
//! response declarations never change how a response is read.
//!
//! A final response counts only with complete evidence: dispatched with no execution error
//! and no cancellation, a complete body, and header delivery `Complete` with nothing
//! omitted; anything less is an exchange failure, except that a size bound may cut off
//! content that is not read (OA31-117). Its content then becomes at most one
//! value. HEAD, 204, 304, an empty 205 and untyped zero octets have no body value.
//! For a typed representation, even zero decoded octets go through the media decoder.
//! JSON media become the JSON value, text a string, and anything else, including no
//! `Content-Type`, a Base64 string of the octets. Nothing from a header reaches the value.
use crate::{
    Message, Remedy,
    analysis::Profile,
    security::{Family, credential_pointer},
};
use dynamic_openapi_client::{
    Header, Limits, Outcome,
    inspect::MediaType,
    transport::{BodyState, HeaderDelivery, PreparedRequest, Provenance},
};
use openbindings::{InputErrorKind, JsonKind, JsonLimits, JsonMember, JsonRef, JsonValue};
use openbindings_invocation::InvocationError;
use std::collections::BTreeSet;

pub(crate) mod events;
pub(crate) mod sequence;

const BYTE_ORDER_MARK: &[u8] = b"\xEF\xBB\xBF";

/// A final 2xx read one record at a time: a JSON-based sequence's records, or an event
/// stream's dispatched events. Each is its own value as soon as its end is received.
pub(crate) enum Reader {
    Records(sequence::Records),
    Events(events::Events),
}
impl Reader {
    /// The reader of media [`incremental`] admitted.
    pub(crate) fn new(media: &MediaType, kind: crate::Kind) -> Self {
        if crate::media::event_stream(media) {
            Self::Events(events::Events::new())
        } else {
            Self::Records(sequence::Records::new(media, kind))
        }
    }
    /// Receive the next octet: the record it ends, if any.
    pub(crate) fn push(&mut self, byte: u8, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        match self {
            Self::Records(records) => records.push(byte, limits),
            Self::Events(events) => events.push(byte, limits),
        }
    }
    /// End the content: a last record it ends, if any.
    pub(crate) fn finish(&mut self, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        match self {
            Self::Records(records) => records.finish(limits),
            Self::Events(events) => events.finish(limits),
        }
    }
}

/// Whether a size bound alone cut the content of `outcome` off (OA31-112). Where the content is
/// not read, that changes nothing (OA31-117).
pub(crate) fn past_bound(outcome: &Outcome) -> bool {
    use dynamic_openapi_client::diagnostics::{DiagnosticReason, LimitKind};
    // The client gives an incomplete body's reason before it parses any of it.
    outcome.error().is_none()
        && outcome.body_state() == Some(BodyState::Truncated)
        && matches!(
            outcome.body_json().err().as_ref().and_then(|e| e.reason()),
            Some(DiagnosticReason::Limit {
                kind: LimitKind::BodyBytes | LimitKind::StreamBytes,
                ..
            })
        )
}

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
    if status < 200 {
        return Err((
            "The transport delivered an interim response as the final one.",
            Remedy::implementation("final response delivery"),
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
    let content =
        carries_content(status, head) && outcome.raw().is_some_and(|bytes| !bytes.is_empty());
    let (detail, target) = if content {
        (
            "The service's response content may explain the status.",
            format!("the response with status {status} and its content"),
        )
    } else if carries_content(status, head)
        && outcome.raw().is_some_and(<[u8]>::is_empty)
        && outcome.headers().is_some_and(has_content_type)
    {
        (
            "The typed response body was zero bytes.",
            format!("the response with status {status}"),
        )
    } else {
        (
            "The service sent no response content.",
            format!("the response with status {status}"),
        )
    };
    Unread::Status(detail.into(), Remedy::service(target).stated())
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

fn has_content_type(headers: &[Header]) -> bool {
    headers
        .iter()
        .any(|h| h.name().eq_ignore_ascii_case("content-type"))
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
    /// The binding's `output` or `failure` expression failed.
    ExpressionFailed,
    /// The binding's `output` or `failure` expression reached a limit of this implementation.
    ExpressionLimit,
    /// The evaluator declined the binding's `output` or `failure` expression.
    ExpressionDeclined,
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
            Self::ExpressionFailed => "expression-failed",
            Self::ExpressionLimit => "expression-limit",
            Self::ExpressionDeclined => "expression-declined",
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
    /// It exceeds a bound this implementation keeps, a host policy. Past a size, no complete
    /// response was taken in, an exchange failure. Content taken in whole that nests too deep
    /// or holds too many values cannot be read (OA31-117, OA32-034).
    Bound(&'static str, usize),
    ValueLimit(usize),
    /// One record or event of a response read one at a time exceeds such a bound by itself.
    Item(Box<Unread>),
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
    /// Whether the kinds cannot read the content, rather than this implementation or the
    /// exchange stopping short of it.
    pub(crate) fn is_unreadable(&self) -> bool {
        match self {
            Self::Unreadable(..)
            | Self::Content(..)
            | Self::MalformedJson(..)
            | Self::ValueLimit(_) => true,
            Self::Bound(limit, _) => !limit.ends_with("bytes"),
            Self::Item(unread) => unread.is_unreadable(),
            _ => false,
        }
    }
    /// The same, where a bound is exceeded by the one record or event just read.
    pub(crate) fn of_item(self) -> Self {
        match self {
            Self::Bound(..) | Self::ValueLimit(_) => Self::Item(Box::new(self)),
            other => other,
        }
    }
    pub(crate) fn completion(
        self,
        status: u16,
        mut redirect: Option<(&Message, Remedy)>,
    ) -> (InvocationError, Option<crate::OpenApiDiagnostic>) {
        let bounded = if self.is_unreadable() {
            crate::invocation::unreadable
        } else {
            InvocationError::execution_failed
        };
        let (this, subject) = match self {
            Self::Item(unread) => (*unread, "one record or event of the response"),
            unread => (unread, "the response"),
        };
        let subject = Message::from(subject);
        let content_reason = match &this {
            Self::Content(reason, ..) => Some(*reason),
            Self::MalformedJson(..) => Some(ResponseReason::MalformedJson),
            _ => None,
        };
        let json_parse_position = match &this {
            Self::MalformedJson(_, position) => *position,
            _ => None,
        };
        let (error, mut sentence, mut remedy) = match this {
            Self::Item(_) => return (InvocationError::execution_failed(), None),
            Self::MalformedJson(reason, _) => (
                crate::invocation::unreadable(),
                message!(
                    "The response with status {} cannot become a value because {}.",
                    status,
                    reason
                ),
                Remedy::service("the JSON response body"),
            ),
            Self::Unreadable(reason, remedy) | Self::Content(_, reason, remedy) => (
                crate::invocation::unreadable(),
                message!(
                    "The response with status {} cannot become a value because {}.",
                    status,
                    reason
                ),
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
                    message!(
                        "Decoding {} with status {} finds more than {} JSON values, limits.nodes.",
                        subject,
                        status,
                        maximum
                    ),
                    Remedy::implementation_limit("limits.nodes"),
                );
                why.limit = Some("limits.nodes");
                return (bounded(), Some(why));
            }
            Self::Bound(limit, maximum) => {
                let fixed = limit.starts_with("JsonLimits.");
                let bound = match limit {
                    "JsonLimits.max_bytes" => " bytes of JSON",
                    "limits.body_bytes" => " bytes",
                    "limits.stream_bytes" => " bytes in all",
                    "JsonLimits.max_depth" | "limits.depth" => " nested JSON containers",
                    _ => " JSON tokens",
                };
                let mut why = crate::OpenApiDiagnostic::failure(
                    message!(
                        "Decoding {} with status {} exceeds {} (maximum {}{}).",
                        subject,
                        status,
                        Message::from(limit),
                        maximum,
                        Message::from(bound)
                    ),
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
                return (bounded(), Some(why));
            }
            Self::ProxyStatus => (
                crate::invocation::unmapped(),
                message!("The final status {} comes from a proxy (OA31-117).", status),
                Remedy::implementation("proxy authentication"),
            ),
            Self::Status(detail, remedy) => {
                let (detail, remedy) = redirect.take().unwrap_or((&detail, remedy));
                (
                    crate::invocation::unmapped(),
                    message!(
                        "The server answered with status {}, so the call did not succeed (OA31-117). {}",
                        status,
                        detail
                    ),
                    remedy,
                )
            }
            Self::Framing => (
                InvocationError::execution_failed(),
                message!(
                    "The transport delivered content for status {}, whose HTTP framing allows none.",
                    status
                ),
                Remedy::service("the response framing"),
            ),
            Self::Ended(error) => return (error, None),
        };
        if let Some((reason, action)) = redirect {
            sentence.push_str(" ");
            sentence.push(reason);
            if !matches!(
                content_reason,
                Some(
                    ResponseReason::InvalidContentCoding
                        | ResponseReason::ExpressionFailed
                        | ResponseReason::ExpressionLimit
                        | ResponseReason::ExpressionDeclined
                )
            ) {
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

/// What the Response Object a status selects says of how Swagger 2.0 reads its content.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Declared {
    /// A `schema` whose root type is `file`: content is its octets, whatever its
    /// `Content-Type` (OA20-042).
    File,
    /// No `schema`, so zero octets are no content, whatever the `Content-Type` (OA20-043).
    NoSchema,
    /// Nothing that changes how content is read.
    Other,
}
impl Declared {
    /// Of a Swagger 2.0 Response Object, its schema's references followed.
    pub fn of(
        document: &dynamic_openapi_client::Document,
        response: &dynamic_openapi_client::exact::Value,
        cancellation: &dynamic_openapi_client::Cancellation,
    ) -> Result<Self, crate::Error> {
        let Some(mut schema) = response.get("schema") else {
            return Ok(Self::NoSchema);
        };
        let mut seen = BTreeSet::new();
        while schema.get("$ref").is_some() {
            let site = (
                schema.source_context().id,
                schema.location().pointer.to_string(),
            );
            if !seen.insert(site) {
                return Ok(Self::Other);
            }
            match crate::analysis::schema_target(document, &schema, cancellation)? {
                Some(target) => schema = target,
                None => return Ok(Self::Other),
            }
        }
        let file = schema
            .get("type")
            .is_some_and(|ty| ty.as_str() == Some("file"));
        Ok(if file { Self::File } else { Self::Other })
    }
}

/// The rules a response's content is read under.
#[derive(Clone, Copy)]
pub(crate) struct Reading {
    pub kind: crate::Kind,
    pub declared: Declared,
}
impl From<crate::Kind> for Reading {
    fn from(kind: crate::Kind) -> Self {
        let declared = Declared::Other;
        Self { kind, declared }
    }
}

/// The value a complete final response carries, `Ok(None)` for none. `head`
/// says whether the request was a HEAD request.
pub(crate) fn content(
    outcome: &Outcome,
    reading: Reading,
    head: bool,
    selected: Option<&crate::media::Media>,
    limits: &Limits,
    invalid_content_coding: bool,
    mismatch: impl FnOnce(&crate::media::Media, &[u8]) -> (ResponseReason, Message, Remedy),
) -> Result<Option<JsonValue>, Unread> {
    let failed = InvocationError::execution_failed;
    let Some(content) = representation(outcome, head, invalid_content_coding)?
        .filter(|content| reading.declared != Declared::NoSchema || !content.is_empty())
    else {
        return Ok(None);
    };
    let headers = outcome.headers().ok_or_else(failed)?;
    let status = outcome.status().ok_or_else(failed)?;
    value(
        reading,
        headers,
        content,
        selected.filter(|_| (200..300).contains(&status)),
        limits,
        mismatch,
    )
    .map(Some)
}

/// The octets a complete final response's representation holds, `Ok(None)` for no body
/// value: what [`content`] reads, once framing, the 205 rule and content codings allow it.
pub(crate) fn representation(
    outcome: &Outcome,
    head: bool,
    invalid_content_coding: bool,
) -> Result<Option<&[u8]>, Unread> {
    let failed = InvocationError::execution_failed;
    let headers = outcome.headers().ok_or_else(failed)?;
    let content = outcome.raw().ok_or_else(failed)?;
    let status = outcome.status().ok_or_else(failed)?;
    if !carries_content(status, head) {
        return if content.is_empty() {
            Ok(None)
        } else {
            Err(Unread::Framing)
        };
    }
    if status == 205 && content.is_empty() {
        return Ok(None);
    }
    decoded(headers, outcome.provenance(), invalid_content_coding)?;
    // A server must not generate content on a 205, and HTTP framing does not prevent it.
    if status == 205 {
        return Err(unreadable(
            "a 205 response carries content, which cannot be read (OA31-119)",
            Remedy::service("the content of the 205 response"),
        ));
    }
    // Only an untyped, empty representation retains the absence convention.
    if content.is_empty() && !has_content_type(headers) {
        return Ok(None);
    }
    Ok(Some(content))
}

/// Why delivered content is still in a coding the host did not remove, if it is.
pub(crate) fn decoded(
    headers: &[Header],
    provenance: Option<Provenance>,
    invalid_content_coding: bool,
) -> Result<(), Unread> {
    if !needs_decoding(headers, provenance) {
        return Ok(());
    }
    if invalid_content_coding {
        return Err(Unread::Content(
            ResponseReason::InvalidContentCoding,
            "the response body does not decode under its declared content coding (OA31-120)".into(),
            Remedy::service("the response's encoded content"),
        ));
    }
    Err(unreadable(
        "the host did not remove the content coding (OA31-120)",
        Remedy::implementation("decoding the Content-Encoding response field"),
    ))
}

/// The media of a 2xx whose records or events can be delivered one at a time, judged
/// from its header section alone: content the status and method allow, one `Content-Type`
/// naming a JSON sequence or `text/event-stream`, and one the binding's `responseMedia`
/// accepts when it names one. `None` leaves the response to [`content`], which reads it
/// whole, as it does a status in `files`, for which Swagger 2.0 declares a file (OA20-042).
pub(crate) fn incremental(
    status: u16,
    head: bool,
    headers: &[Header],
    selected: Option<&crate::media::Media>,
    files: &[u16],
) -> Option<MediaType> {
    if !(200..300).contains(&status)
        || status == 205
        || !carries_content(status, head)
        || files.contains(&status)
    {
        return None;
    }
    let mut fields = headers
        .iter()
        .filter(|h| h.name().eq_ignore_ascii_case("content-type"));
    let field = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    let (media, carried) = received_media(field.value())?;
    if !crate::media::item_sequence(&media) {
        return None;
    }
    if let Some(selected) = selected
        && (selected.essence() != media.essence()
            || !(selected.parameters()).all(|(name, value)| carried(name, value)))
    {
        return None;
    }
    Some(media)
}

/// Why a final 2xx of a call that reads records one at a time does not have the media the
/// binding's `responseMedia` names, `None` when it has. The header section decides this before
/// any content, so it holds for content that is then cut off. Where the binding asked for
/// records, that is any received media (OA31-117), `asked` saying whether octets came, which
/// show content that no `Content-Type` announces. In 3.2, where no binding asks, it is a JSON
/// sequence or an event stream (OA32-034).
pub(crate) fn sequence_mismatch(
    asked: Option<bool>,
    status: u16,
    head: bool,
    headers: &[Header],
    selected: &crate::media::Media,
    limits: &Limits,
    mismatch: impl FnOnce(&crate::media::Media, &[u8]) -> (ResponseReason, Message, Remedy),
) -> Option<Unread> {
    if let Some(octets) = asked {
        let typed = headers
            .iter()
            .any(|h| h.name().eq_ignore_ascii_case("content-type"));
        if !(200..300).contains(&status)
            || status == 205
            || !carries_content(status, head)
            || !(typed || octets)
        {
            return None;
        }
    } else {
        incremental(status, head, headers, None, &[])?;
    }
    let reading = crate::Kind::OpenApi32.into();
    match value(reading, headers, &[], Some(selected), limits, mismatch) {
        Err(
            unread @ Unread::Content(
                ResponseReason::ResponseMediaMismatch | ResponseReason::ResponseMediaUndeclared,
                ..,
            ),
        ) => Some(unread),
        _ => None,
    }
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
            body: map.body.as_ref().map(|slot| match slot {
                Slot::Member(name) => Some((**name).to_owned()),
                _ => None,
            }),
            header: map
                .header
                .iter()
                .map(|(field, member)| (field.clone(), (**member).to_owned()))
                .collect(),
            held: map
                .header
                .iter()
                .map(|(_, member)| (**member).to_owned())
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
        self.shape_within(headers, value, JsonLimits::default())
    }
    /// [`Self::shape`] within `limits`. A body member holding native octets is built
    /// natively with the header members, never through text, so the octets keep their
    /// backing. The native spelling of a control, `\u0009`, can be longer than the text
    /// path's `\t`; an object only that pushes past `max_bytes` keeps the text path. A map
    /// in which two members could share a name keeps the text path.
    fn shape_within(
        &self,
        headers: &[Header],
        value: Option<JsonValue>,
        mut limits: JsonLimits,
    ) -> Result<JsonValue, Unread> {
        let mut members: Vec<(String, String)> = Vec::new();
        let content = value.as_ref().map(JsonValue::view);
        let distinct = self.held.len() == self.header.len();
        // The body member's name, its quoted text and its octets, which are kept natively.
        let mut native = None;
        match (&self.body, &value) {
            (Some(Some(name)), Some(value)) => {
                let octets = (content.as_ref())
                    .and_then(|content| content.native_octets())
                    .filter(|_| distinct && !self.held.contains(name));
                let name_text = json_string(name)?;
                match octets {
                    Some(octets) => native = Some((name.as_str(), name_text, octets)),
                    None => members.push((name_text, value.text().into_owned())),
                }
            }
            (Some(None), Some(value)) => {
                let spread = value.view().members().ok_or_else(|| {
                    unreadable("the binding's output spreads its members, and it is not an object (OA31-045)", Remedy::binding_data("/output/body"))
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
                    if self.held.contains(&*name) {
                        return Err(unreadable(
                            "the binding's output gives a header field and a content member the same name (OA31-045)",
                            Remedy::binding_data("/output"),
                        ));
                    }
                    members.push((
                        member.name.text().into_owned(),
                        member.value.text().into_owned(),
                    ));
                }
            }
            _ => {}
        }
        let view = view(headers);
        let mut fields = Vec::new();
        for (field, member) in &self.header {
            if let Some(value) = view.get(field) {
                members.push((json_string(member)?, json_string(value)?));
                fields.push((member.as_str(), value.as_str()));
            }
        }
        let mut text = String::from("{");
        if let Some((name, name_text, octets)) = native {
            let shaped = Shaped {
                body: (name, octets),
                header: &fields,
            };
            // The object, then a name and a value for each member: no names charged again.
            let mut within = limits;
            within.max_nodes = within.max_nodes.max(3 + 2 * fields.len());
            if let Ok(shaped) = JsonValue::from_native_with_limits(&shaped, within) {
                return Ok(shaped);
            }
            // Braces, the name, a colon and the quoted Base64 bound the text from below, so
            // the octets are exported for the text path only when they could fit.
            base64::encoded_len(octets.len(), true)
                .and_then(|n| n.checked_add(name_text.len() + 5))
                .filter(|n| *n <= limits.max_bytes)
                .ok_or(Unread::Bound("JsonLimits.max_bytes", limits.max_bytes))?;
            // The quoted padded Base64 the native value spells, encoded into the text itself.
            use base64::Engine as _;
            text.push_str(&name_text);
            text.push_str(":\"");
            base64::engine::general_purpose::STANDARD.encode_string(octets, &mut text);
            text.push('"');
        }
        for (name, value) in &members {
            if text.len() > 1 {
                text.push(',');
            }
            text.push_str(name);
            text.push(':');
            text.push_str(value);
        }
        text.push('}');
        // The text now holds every member: the parts and the content need not outlive it.
        drop((members, value));
        // The body and header values are already admitted. Counting their member
        // names again must not impose a smaller bound on a mapped response.
        limits.max_nodes = limits.max_nodes.max(text.len());
        JsonValue::parse_owned_with_limits(text.into_bytes(), limits)
            .map_err(|error| sdk_value_error(error, limits))
    }
}

/// An output object of a body member holding octets, then its header members' strings,
/// in that order: serialized natively, so the octets stay a binary-backed string.
struct Shaped<'a> {
    body: (&'a str, &'a [u8]),
    header: &'a [(&'a str, &'a str)],
}
impl serde::Serialize for Shaped<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap as _;
        let mut map = serializer.serialize_map(Some(1 + self.header.len()))?;
        map.serialize_entry(self.body.0, &Octets(self.body.1))?;
        for (name, value) in self.header {
            map.serialize_entry(name, value)?;
        }
        map.end()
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

/// Whether content is still in a coding the host did not remove.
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

/// The value of a representation, chosen by its one `Content-Type`, which a declared file
/// leaves only to be compared with the binding's `responseMedia`.
fn value(
    Reading { kind, declared }: Reading,
    headers: &[Header],
    content: &[u8],
    selected: Option<&crate::media::Media>,
    limits: &Limits,
    mismatch: impl FnOnce(&crate::media::Media, &[u8]) -> (ResponseReason, Message, Remedy),
) -> Result<JsonValue, Unread> {
    if declared == Declared::File && selected.is_none() {
        return base64(content);
    }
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
            "it has more than one Content-Type field (OA31-121)",
            Remedy::service("the Content-Type response field"),
        ));
    }
    let (media, carried) = received_media(received).ok_or_else(|| {
        unreadable(
            "its Content-Type is not one media type (OA31-121)",
            Remedy::service("the Content-Type response field"),
        )
    })?;
    // Extra received parameters are no mismatch.
    if let Some(selected) = selected
        && (selected.essence() != media.essence()
            || !(selected.parameters()).all(|(name, value)| carried(name, value)))
    {
        let mut why = message!(
            "its media type {:?} does not match the binding's responseMedia {:?} (OA31-117)",
            octets(received),
            selected.canonical()
        );
        if !media.is_json()
            && let Some(reason) = unreadable_charset(&media)
        {
            why.push_str(". The text cannot be decoded: ");
            why.push_str(reason);
            why.push_str(" (OA31-121)");
            let action = Remedy::service("the response charset");
            let reason = ResponseReason::ResponseMediaMismatch;
            return Err(Unread::Content(reason, why, action));
        }
        why.push_str(". ");
        let (reason, sentence, action) = mismatch(selected, received);
        why.push(&sentence);
        return Err(Unread::Content(reason, why, action));
    }
    if declared == Declared::File {
        return base64(content);
    }
    if kind == crate::Kind::OpenApi32 && crate::media::sequential(&media) {
        if crate::media::sequence_array(&media) {
            return sequence::read(&media, content, limits);
        }
        if crate::media::event_stream(&media) {
            return events::read(content, limits);
        }
        return Err(Unread::Unreadable(
            "this sequential representation cannot be read (OA32-021)".into(),
            Remedy::service("the response Content-Type and content"),
        ));
    }
    if media.is_json() {
        json(content, limits)
    } else if media.top_level() == "text" || media.parameter("charset").is_some() {
        let text = text(&media, content).map_err(|reason| {
            unreadable(
                message!(
                    "the text cannot be decoded: {} (OA31-121)",
                    Message::from(reason)
                ),
                Remedy::service("the response charset"),
            )
        })?;
        JsonValue::string(text).map_err(|error| sdk_value_error(error, JsonLimits::default()))
    } else {
        base64(content)
    }
}

/// A concrete selector for the received representation, using the most specific
/// matching key for this status or the binding's own. Extra parameters sent by the service
/// need not be copied into the binding. Compare parameter values as octets, as a call does.
pub(crate) fn accepting(
    selected: &crate::media::Media,
    received: &[u8],
    declarations: &crate::media::ResponseMedia,
    status: u16,
) -> Option<crate::media::Media> {
    let (media, carried) = received_media(received)?;
    declarations.representation(status, selected, media, carried)
}

/// Octets as text, one character for each, so that no two values become equal.
fn octets(value: &[u8]) -> String {
    value.iter().map(|&octet| char::from(octet)).collect()
}
/// A received `Content-Type` and whether it carries a parameter, compared octet by octet. A
/// JSON type carries every `charset`, which says nothing there: its content is UTF-8
/// (OA31-117, OA31-121). `None` when the field value is not one media type.
fn received_media(value: &[u8]) -> Option<(MediaType, impl Fn(&str, &str) -> bool)> {
    let media = MediaType::parse(&octets(value))?;
    let carried: BTreeSet<_> = media
        .parameters()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    let json = media.is_json();
    Some((media, move |name: &str, value: &str| {
        json && name == "charset" || carried.contains(&(name.to_owned(), octets(value.as_bytes())))
    }))
}
/// Why text of this type is not read: a decision to decode more charsets starts here.
fn unreadable_charset(media: &MediaType) -> Option<&'static str> {
    if media.parameters().filter(|(n, _)| *n == "charset").count() > 1 {
        return Some("its media type repeats charset");
    }
    media
        .parameter("charset")
        .is_some_and(|charset| !matches!(charset, "utf-8" | "us-ascii"))
        .then_some("its charset is neither utf-8 nor us-ascii")
}
/// The string text content holds in its charset, or why it does not decode. Text without a
/// `charset`, or with `utf-8`, is read as UTF-8, and a leading byte order mark is not part
/// of the string. `us-ascii` text must hold octets below 0x80 only.
fn text<'a>(media: &MediaType, content: &'a [u8]) -> Result<&'a str, &'static str> {
    if let Some(reason) = unreadable_charset(media) {
        return Err(reason);
    }
    if media.parameter("charset") == Some("us-ascii") && !content.is_ascii() {
        return Err("it holds an octet above 0x7F, which charset=us-ascii does not");
    }
    std::str::from_utf8(content.strip_prefix(BYTE_ORDER_MARK).unwrap_or(content))
        .map_err(|_| "it is not well-formed UTF-8")
}

/// The JSON value of content in JSON media, parsed once from the delivered bytes with
/// exact numbers. A leading byte order mark is ignored. Duplicate member names take the
/// last occurrence's value, at every depth; only a value that has duplicates is rebuilt.
/// Invalid JSON, including an escape denoting an unpaired surrogate, is unreadable; JSON
/// beyond the client's byte, depth or value bounds exceeds a bound.
fn json(content: &[u8], limits: &Limits) -> Result<JsonValue, Unread> {
    checked_json(content, limits, |_, _| Ok(()))
}

/// [`json`], with `verify` given the parsed value and the JSON values it holds, both
/// before duplicate member names are removed.
fn checked_json(
    content: &[u8],
    limits: &Limits,
    verify: impl FnOnce(&JsonValue, usize) -> Result<(), Unread>,
) -> Result<JsonValue, Unread> {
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
            message!(
                "its JSON is not well-formed at line {}, byte column {} (OA31-121)",
                e.line(),
                e.byte_column()
            ),
            Some(JsonParsePosition {
                line: e.line(),
                byte_column: e.byte_column(),
            }),
        ),
    })?;
    if unpaired_surrogate_escape(content) {
        return Err(Unread::MalformedJson(
            "its JSON holds an unpaired surrogate escape (OA31-121)".into(),
            None,
        ));
    }
    let count = value_count(value.view(), values).ok_or(Unread::ValueLimit(values))?;
    verify(&value, count)?;
    if value.has_duplicate_names() {
        last_occurrences(&value, json_limits)
            .ok_or_else(|| InvocationError::execution_failed().into())
    } else {
        Ok(value)
    }
}

/// The JSON values `value` holds, itself included, or `None` beyond `maximum`: every
/// element and member value at every depth but no member name. Containers are visited
/// with one iterator per open level, so the work is bounded by the parse and the memory
/// by its depth, and the count stops once it passes `maximum`.
fn value_count(value: JsonRef<'_>, maximum: usize) -> Option<usize> {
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
            return None;
        }
        open.extend(children(child));
    }
    (count <= maximum).then_some(count)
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
    let mut out = Vec::with_capacity(value.encoded_len());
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
                // A name is a string, so it is written as its own exact text.
                steps.push(Step::Value(member.name));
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
    base64_within(content, JsonLimits::default())
}

/// [`base64()`] within `limits`: the encoded string, quotes included, is held to
/// `max_bytes` before the value is built, and the value keeps the octets themselves.
fn base64_within(content: &[u8], limits: JsonLimits) -> Result<JsonValue, Unread> {
    base64::encoded_len(content.len(), true)
        .and_then(|n| n.checked_add(2))
        .filter(|n| *n <= limits.max_bytes)
        .ok_or(Unread::Bound("JsonLimits.max_bytes", limits.max_bytes))?;
    JsonValue::from_native_with_limits(&Octets(content), limits)
        .map_err(|_| Unread::Bound("JsonLimits.max_bytes", limits.max_bytes))
}

/// Octets that serialize as bytes, which the SDK holds as a binary-backed Base64 string.
/// A bare `&[u8]` or `Vec<u8>` serializes as an array of numbers.
pub(crate) struct Octets<'a>(pub &'a [u8]);
impl serde::Serialize for Octets<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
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
            assert_eq!(
                base64(input.as_bytes()).ok().unwrap().text(),
                format!("\"{encoded}\"")
            );
        }
        let octets = base64(&[0x00, 0xFF, 0xFE, 0x3E, 0x3F]).ok().unwrap();
        assert_eq!(octets.text(), r#""AP/+Pj8=""#);
    }

    #[test]
    fn base64_values_keep_their_octets_and_read_as_strings() {
        use base64::Engine as _;
        for content in [
            &b""[..],
            b"f",
            &[0x00, 0xFF, 0xFE, 0x3E, 0x3F],
            &[0xA5; 1000],
        ] {
            let value = base64(content).ok().unwrap();
            let encoded = base64::engine::general_purpose::STANDARD.encode(content);
            let view = value.view();
            assert_eq!(view.native_octets(), Some(content));
            assert_eq!(view.kind(), JsonKind::String);
            assert_eq!(view.as_str().as_deref(), Some(encoded.as_str()));
            assert_eq!(value.text(), format!("\"{encoded}\""));
            // The same string read from JSON text is no binary-backed string.
            let parsed = JsonValue::parse(value.text().as_bytes()).unwrap();
            assert_eq!(parsed.view().native_octets(), None);
            assert_eq!(parsed.view().as_str().as_deref(), Some(encoded.as_str()));
        }
        // Octets carry no encoding of their own: a byte vector is an array of numbers.
        let array = JsonValue::from_native_with_limits(&vec![0u8, 255], JsonLimits::default())
            .ok()
            .unwrap();
        assert_eq!(array.view().kind(), JsonKind::Array);
        assert_eq!(array.view().native_octets(), None);
    }

    #[test]
    fn base64_holds_the_encoded_length_to_max_bytes() {
        let mut limits = JsonLimits::default();
        // Six octets encode as eight characters, ten with the quotes; seven as twelve.
        limits.max_bytes = 10;
        let within = base64_within(&[1; 6], limits).ok().unwrap();
        assert_eq!(within.view().native_octets(), Some(&[1; 6][..]));
        assert!(matches!(
            base64_within(&[1; 7], limits),
            Err(Unread::Bound("JsonLimits.max_bytes", 10))
        ));
        limits.max_bytes = 2;
        let empty = base64_within(&[], limits).ok().unwrap();
        assert_eq!(empty.text(), r#""""#);
        assert_eq!(empty.view().native_octets(), Some(&[][..]));
        limits.max_bytes = 1;
        assert!(matches!(
            base64_within(&[], limits),
            Err(Unread::Bound("JsonLimits.max_bytes", 1))
        ));
    }

    #[test]
    fn a_mapped_body_keeps_native_octets_with_its_header_members() {
        let output = Output {
            body: Some(Some("file".into())),
            header: vec![
                ("x-name".into(), "name".into()),
                ("x-absent".into(), "absent".into()),
            ],
            held: BTreeSet::from(["name".to_owned(), "absent".to_owned()]),
        };
        let headers = [
            Header::new("content-type", "application/octet-stream"),
            Header::new("x-name", b"a\"b\t\xff".as_slice()),
        ];
        for content in [&b""[..], &[0x00, 0xFF, 0x7B], &[0xA5; 1000]] {
            let native = base64(content).ok().unwrap();
            let encoded = native.text().into_owned();
            let text = JsonValue::parse(encoded.as_bytes()).unwrap();
            let shaped = output.shape(&headers, Some(native)).ok().unwrap();
            let view = shaped.view();
            assert_eq!(view.get("file").unwrap().native_octets(), Some(content));
            assert_eq!(
                view.get("name").unwrap().as_str().as_deref(),
                Some("a\"b\t\u{ff}")
            );
            assert!(view.get("absent").is_none());
            // Native spelling escapes every control as `\u00xx`.
            assert_eq!(
                shaped.text(),
                format!(r#"{{"file":{encoded},"name":"a\"b\u0009ÿ"}}"#)
            );
            // The same value read from text keeps the text path, its tokens and order.
            let from_text = output.shape(&headers, Some(text)).ok().unwrap();
            let from_view = from_text.view();
            assert_eq!(from_view.get("file").unwrap().native_octets(), None);
            assert_eq!(
                from_view.get("name").unwrap().as_str(),
                view.get("name").unwrap().as_str()
            );
            assert_eq!(
                from_text.text(),
                format!(r#"{{"file":{encoded},"name":"a\"b\tÿ"}}"#)
            );
        }
    }

    #[test]
    fn a_longer_native_escape_keeps_the_text_path_within_max_bytes() {
        let output = Output {
            body: Some(Some("f".into())),
            header: vec![("x-a".into(), "a".into())],
            held: BTreeSet::from(["a".to_owned()]),
        };
        let headers = [Header::new("x-a", "\t")];
        // `{"f":"AQEB","a":"\t"}` holds 21 bytes; natively `\u0009` makes it 25.
        let parsed = r#"{"f":"AQEB","a":"\t"}"#;
        let spelled = r#"{"f":"AQEB","a":"\u0009"}"#;
        let mut limits = JsonLimits::default();
        for (max_bytes, expected) in [
            (20, None),
            (21, Some((parsed, false))),
            (24, Some((parsed, false))),
            (25, Some((spelled, true))),
        ] {
            limits.max_bytes = max_bytes;
            let native = base64_within(&[1; 3], limits).ok().unwrap();
            match (
                output.shape_within(&headers, Some(native), limits),
                expected,
            ) {
                (Ok(shaped), Some((text, backed))) => {
                    assert_eq!(shaped.text(), text, "{max_bytes}");
                    let view = shaped.view();
                    let octets = view.get("f").unwrap().native_octets();
                    assert_eq!(octets.is_some(), backed, "{max_bytes}");
                    assert_eq!(view.get("a").unwrap().as_str().as_deref(), Some("\t"));
                }
                (Err(Unread::Bound("JsonLimits.max_bytes", n)), None) if n == max_bytes => {}
                (other, _) => panic!("{max_bytes}: {:?}", other.map(|v| v.text().into_owned())),
            }
        }
    }

    #[test]
    fn a_native_body_on_the_text_path_spells_the_parsed_bodys_text() {
        let output = Output {
            body: Some(Some("f".into())),
            header: vec![("x-a".into(), "a".into())],
            held: BTreeSet::from(["a".to_owned()]),
        };
        let headers = [Header::new("x-a", "\t")];
        // Padding, `+` and `/`, and a long body, each at the text path's exact length.
        for content in [
            &b""[..],
            b"\xff",
            &[0x00, 0xFF, 0xFE, 0x3E, 0x3F],
            &[0xA5; 1000],
        ] {
            let native = base64(content).ok().unwrap();
            let parsed = JsonValue::parse(native.text().as_bytes()).unwrap();
            let expected = output.shape(&headers, Some(parsed)).ok().unwrap();
            let mut limits = JsonLimits::default();
            limits.max_bytes = expected.text().len();
            let shaped = output.shape_within(&headers, Some(native), limits);
            let shaped = shaped.ok().unwrap();
            assert_eq!(shaped.text(), expected.text(), "{content:?}");
            assert_eq!(shaped.view().get("f").unwrap().native_octets(), None);
        }
    }

    #[test]
    fn a_mapped_body_keeps_the_text_paths_byte_bound() {
        let mut limits = JsonLimits::default();
        // `{"f":"` and `"}` hold 8 bytes, and `,"a":"b"` 8.
        limits.max_bytes = 20;
        for (name, field, content, within) in [
            ("f", None, &[1u8; 9][..], true),
            ("fg", None, &[1u8; 9][..], false),
            ("f", Some("b"), &[1u8; 3][..], true),
            ("f", Some("bc"), &[1u8; 3][..], false),
        ] {
            let output = Output {
                body: Some(Some(name.into())),
                header: vec![("x-a".into(), "a".into())],
                held: BTreeSet::from(["a".to_owned()]),
            };
            let headers: Vec<_> = field.map(|v| Header::new("x-a", v)).into_iter().collect();
            let native = base64_within(content, limits).ok().unwrap();
            let text = JsonValue::parse(native.text().as_bytes()).unwrap();
            for (value, backed) in [(native, true), (text, false)] {
                match output.shape_within(&headers, Some(value), limits) {
                    Ok(shaped) if within => assert_eq!(
                        shaped.view().get(name).unwrap().native_octets().is_some(),
                        backed
                    ),
                    Err(Unread::Bound("JsonLimits.max_bytes", 20)) if !within => {}
                    other => panic!(
                        "{name} {field:?} backed={backed}: {:?}",
                        other.map(|v| v.text().into_owned())
                    ),
                }
            }
        }
    }

    #[test]
    fn a_mapped_body_keeps_the_text_path_otherwise() {
        let native = || base64(&[0x00, 0xFF]).ok().unwrap();
        // A header member that may share the body member's name keeps the text path.
        let shared = Output {
            body: Some(Some("m".into())),
            header: vec![("x-m".into(), "m".into())],
            held: BTreeSet::from(["m".to_owned()]),
        };
        let shaped = shared.shape(&[Header::new("x-m", "v")], Some(native()));
        let shaped = shaped.ok().unwrap();
        assert_eq!(shaped.text(), r#"{"m":"AP8=","m":"v"}"#);
        assert_eq!(shaped.view().get("m").unwrap().native_octets(), None);
        // A spread of octets is still refused.
        let spread = Output {
            body: Some(None),
            header: vec![],
            held: BTreeSet::new(),
        };
        assert!(matches!(
            spread.shape(&[], Some(native())),
            Err(Unread::Unreadable(..))
        ));
        // Without a body value only the header members remain.
        let output = Output {
            body: Some(Some("file".into())),
            header: vec![("x-a".into(), "a".into())],
            held: BTreeSet::from(["a".to_owned()]),
        };
        let shaped = output.shape(&[Header::new("x-a", "b")], None).ok().unwrap();
        assert_eq!(shaped.text(), r#"{"a":"b"}"#);
    }

    #[test]
    fn empty_sequence_charges_one_value_and_no_wire_bytes() {
        let read = |body_bytes, nodes| {
            let limits = Limits {
                body_bytes,
                nodes,
                ..Limits::default()
            };
            super::value(
                crate::Kind::OpenApi32.into(),
                &[Header::new("content-type", "application/json-seq")],
                b"",
                None,
                &limits,
                |_, _| unreachable!("no responseMedia"),
            )
        };
        for bytes in [0, 1] {
            assert_eq!(read(bytes, 1).ok().unwrap().text(), "[]");
            assert!(matches!(read(bytes, 0), Err(Unread::ValueLimit(0))));
        }
    }

    #[test]
    fn selected_response_parameters_match_the_received_octets() {
        let selected = crate::media::Media::parse("application/json; label=\"\u{fffd}\"").unwrap();
        let accepts = |header: &[u8]| {
            super::value(
                crate::Kind::OpenApi31.into(),
                &[Header::new("content-type", header)],
                b"{}",
                Some(&selected),
                &Limits::default(),
                |_, _| {
                    let reason = super::ResponseReason::ResponseMediaMismatch;
                    (reason, Message::default(), Remedy::binding_data(""))
                },
            )
            .is_ok()
        };
        assert!(accepts(
            b"application/json; label=\"\xef\xbf\xbd\"; extra=\"\xff\""
        ));
        assert!(!accepts(b"application/json; label=\"\xff\""));
    }

    #[test]
    fn a_json_type_needs_no_charset_the_binding_names() {
        let read = |selected: &str, received: &str| {
            super::value(
                crate::Kind::OpenApi31.into(),
                &[Header::new("content-type", received)],
                "\"\u{e9}\"".as_bytes(),
                Some(&crate::media::Media::parse(selected).unwrap()),
                &Limits::default(),
                |_, _| {
                    let reason = super::ResponseReason::ResponseMediaMismatch;
                    (reason, Message::default(), Remedy::binding_data(""))
                },
            )
            .ok()
            .map(|value| value.text().into_owned())
        };
        for media in ["application/json", "text/json", "application/problem+json"] {
            let selected = format!("{media}; charset=utf-8");
            for received in ["", "; charset=utf-8", "; charset=iso-8859-1"] {
                let received = format!("{media}{received}");
                assert_eq!(read(&selected, &received).as_deref(), Some("\"\u{e9}\""));
            }
            let profile = format!("{media}; charset=utf-8; profile=a");
            assert_eq!(read(&profile, media), None);
        }
        // A charset still tells one text from another.
        assert_eq!(read("text/plain; charset=utf-8", "text/plain"), None);
        assert_eq!(
            read("application/xml; charset=utf-8", "application/xml"),
            None
        );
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
            (
                false,
                "[1]",
                None,
                Ok(Some(std::borrow::Cow::Borrowed("[1]"))),
            ),
            (false, "", None, Err(crate::CODE_RESPONSE)),
            (false, "", Some("gzip"), Err(crate::CODE_RESPONSE)),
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
                        crate::Kind::OpenApi31.into(),
                        head,
                        None,
                        &Limits::default(),
                        false,
                        |_, _| unreachable!("no responseMedia"),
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
