//! Request content: the body value under the media type chosen, by the first row of the
//! kinds' content table that matches.
//!
//! | Media type | Body value | Content |
//! | --- | --- | --- |
//! | JSON: `application/json`, `text/json`, or a `+json` subtype | Any JSON value | Its JSON text, numbers exact |
//! | `application/x-www-form-urlencoded` | An object | Form fields |
//! | `multipart/form-data` | An object | Form parts, framed by the client |
//! | Text: `text/*`, or any type with a `charset` parameter | A string | Its UTF-8 octets |
//! | Any other but `multipart/*` | A string in canonical Base64 | The octets it encodes |
//!
//! A body of a JSON type the row does not admit cannot be sent. Text in a `charset` other
//! than `utf-8` or `us-ascii` cannot be sent, nor a non-ASCII string unless the media type
//! carries `charset=utf-8`, but under `text/plain` with no `charset`, which is sent as UTF-8
//! and labelled `charset=utf-8` when it holds a non-ASCII character (OA31-036, OA31-074).
//! The client holds every request body to its `body_bytes`, so
//! content past it is refused here, before any challenge, and never built. Each refusal
//! says why ([`Unsendable`]), never repeating the body's values.
use crate::Message;
use crate::media::{Form, Media};
use base64::Engine as _;
use dynamic_openapi_client::Limits;
use openbindings::{JsonKind, JsonRef};

/// The content of a request.
pub(crate) enum Content {
    /// JSON text, which the client sends with its numbers exact.
    Json,
    /// The octets sent, a `text/json` body's JSON text among them.
    Octets(Vec<u8>),
    /// Non-ASCII text sent with a UTF-8 label after the chosen media type (OA31-036, OA31-074).
    Labelled(Vec<u8>),
    /// `multipart/form-data` fields, which the client frames.
    Multipart(Vec<crate::form::Field>),
    /// A checked OA30-017 or OA31-079 multipart body framed from composed schema facts.
    FramedMultipart(Vec<u8>, String),
}

/// The reason a request value cannot be sent, with the setting if a bound stopped it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ValueProblem {
    pub class: Option<crate::RefusalClass>,
    pub message: Message,
    pub limit: Option<&'static str>,
    pub remedy: Option<Box<crate::Remedy>>,
}
impl From<Message> for ValueProblem {
    fn from(message: Message) -> Self {
        Self {
            message,
            class: Some(crate::RefusalClass::CannotBeSent),
            limit: None,
            remedy: None,
        }
    }
}
impl From<&'static str> for ValueProblem {
    fn from(message: &'static str) -> Self {
        Message::from(message).into()
    }
}
impl ValueProblem {
    pub fn with_remedy(mut self, remedy: crate::Remedy) -> Self {
        self.remedy = Some(Box::new(remedy));
        self
    }
    pub fn delimiter(cause: impl Into<Message>) -> Self {
        Self::from(cause.into().fixed(
            " (OA31-067). Send it without that character; this style cannot carry it in a value",
        ))
        .with_remedy(crate::Remedy::input("").stated())
    }

    pub fn json_limit(cause: &crate::Diagnostic, limits: &Limits) -> Self {
        if let (
            Some(setting),
            Some(crate::diagnostics::DiagnosticReason::Limit {
                maximum, actual, ..
            }),
        ) = (crate::diagnostic::client_limit(cause), cause.reason())
        {
            return Self::limited(
                setting,
                Message::from("reading the JSON requires at least ")
                    .value(actual)
                    .fixed(", exceeding ")
                    .fixed(setting)
                    .fixed(" (maximum ")
                    .value(maximum)
                    .fixed(")"),
            );
        }
        past("limits.document_bytes", limits.document_bytes)
    }

    pub fn excluded(message: impl Into<Message>) -> Self {
        Self {
            message: message.into(),
            limit: None,
            remedy: None,
            class: Some(crate::RefusalClass::Excluded),
        }
    }
    pub fn limited(limit: &'static str, message: Message) -> Self {
        Self {
            limit: Some(limit),
            remedy: None,
            class: Some(crate::RefusalClass::NotSupported),
            message,
        }
    }
}
/// The part of the request to identify in a body refusal.
#[derive(Debug)]
pub(crate) enum BodySubject {
    Body,
    Member(String),
    EmptyMultipart,
}
/// Why a body cannot be sent under the media type chosen, as a refusal says it: the name of
/// the body member that caused it, when one did, and the reason, which names what the
/// document or binding declares and the client's bounds, never a value of the body.
#[derive(Debug)]
pub(crate) struct Unsendable {
    pub subject: BodySubject,
    pub reason: ValueProblem,
}
impl Unsendable {
    /// The body as a whole cannot be sent.
    pub fn body(reason: impl Into<ValueProblem>) -> Self {
        Self {
            subject: BodySubject::Body,
            reason: reason.into(),
        }
    }
    pub fn empty_multipart() -> Self {
        Self {
            subject: BodySubject::EmptyMultipart,
            reason: "the form has no part".into(),
        }
    }
    pub fn classified(mut self, class: crate::RefusalClass) -> Self {
        self.reason.class = Some(class);
        self
    }
    /// The body member `name` cannot be sent.
    pub fn member(name: &str, reason: impl Into<ValueProblem>) -> Self {
        Self {
            subject: BodySubject::Member(name.to_owned()),
            reason: reason.into(),
        }
    }
}
/// The reason content past one of the client's limits gives: the setting and its bound.
pub(crate) fn past(setting: &'static str, bound: usize) -> ValueProblem {
    ValueProblem::limited(
        setting,
        Message::from("it passes the client's ")
            .fixed(setting)
            .fixed(", ")
            .value(bound),
    )
}
/// The reason text under a `charset` the kinds do not send, or non-ASCII text the media
/// type does not let through, gives (OA31-074); `None` for text that can be sent.
pub(crate) fn charset(
    charset: Option<&str>,
    ascii: bool,
    utf8_by_default: bool,
) -> Option<ValueProblem> {
    match charset {
        Some("utf-8") => None,
        Some("us-ascii") if ascii => None,
        None if utf8_by_default || ascii => None,
        Some("us-ascii") => {
            Some("it holds non-ASCII text, which charset=us-ascii cannot carry (OA31-074)".into())
        }
        None => Some(
            "it holds non-ASCII text, which needs charset=utf-8 in the media type (OA31-074)"
                .into(),
        ),
        Some(_) => Some(ValueProblem::excluded(
            "its media type names a charset other than utf-8 or us-ascii, which cannot be sent (OA31-074)",
        )),
    }
}

/// Which row of the content table a concrete media type falls in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Json,
    Form,
    Multipart,
    Text,
    Binary,
    /// `multipart/*` other than `multipart/form-data`, which the kinds exclude.
    Excluded,
}
fn row(media: &Media) -> Row {
    if media.json() {
        Row::Json
    } else if media.is("application", "x-www-form-urlencoded") {
        Row::Form
    } else if media.is("multipart", "form-data") {
        Row::Multipart
    } else if media.kind() == "text" || media.parameter("charset").is_some() {
        Row::Text
    } else if media.kind() == "multipart" {
        Row::Excluded
    } else {
        Row::Binary
    }
}

/// The content of `body` under the media type `sent`, the `Content-Type` chosen, or why it
/// cannot be sent here. `form` is the chosen Media Type Object's `schema` and `encoding`,
/// which a form body reads within the client's request `limits`. JSON content is the
/// body's own text, which the caller sends with its numbers exact, and which is held to
/// `limits.body_bytes` as every other content is. Under `text/json`, which the client does
/// not send as JSON, that text goes as its UTF-8 octets.
pub(crate) fn content(
    sent: &str,
    body: JsonRef<'_>,
    form: Form<'_>,
    limits: &Limits,
) -> Result<Content, Unsendable> {
    let media = Media::parse(sent).ok_or_else(|| {
        Unsendable::body("this implementation does not read its media type")
            .classified(crate::RefusalClass::NotSupported)
    })?;
    let limit = limits.body_bytes;
    let whole = |reason: ValueProblem| Unsendable::body(reason);
    match row(&media) {
        Row::Json if body.text().len() > limit => Err(whole(past("limits.body_bytes", limit))),
        Row::Json if media.client_json() => Ok(Content::Json),
        Row::Json => Ok(Content::Octets(body.text().as_bytes().to_vec())),
        Row::Text => text(&media, body, limit)
            .map(|octets| {
                if unlabelled_utf8(&media) && !octets.is_ascii() {
                    Content::Labelled(octets)
                } else {
                    Content::Octets(octets)
                }
            })
            .map_err(whole),
        Row::Binary => decoded(body, limit, limit)
            .map(Content::Octets)
            .map_err(whole),
        Row::Form => crate::form::urlencoded(body, form, limits)
            .map(|text| Content::Octets(text.into_bytes())),
        // The client frames multipart content only in UTF-8.
        Row::Multipart if !crate::form::client_charset(sent) => Err(whole(
            "the client writes multipart content only in UTF-8, and the media type names another charset"
                .into(),
        ).classified(crate::RefusalClass::NotSupported)),
        Row::Multipart => crate::form::multipart(body, form, limits).map(|(fields, attempt)| {
            if let Some(attempt) = attempt {
                let (bytes, boundary) = crate::form::frame_parts(fields, attempt);
                Content::FramedMultipart(bytes, boundary)
            } else {
                Content::Multipart(fields)
            }
        }),
        Row::Excluded => Err(whole(
            "the kind excludes multipart media other than multipart/form-data (OA31-073)".into(),
        ).classified(crate::RefusalClass::Excluded)),
    }
}

/// Types whose non-ASCII text the kind sends with a UTF-8 label (OA31-074).
pub(crate) fn unlabelled_utf8(media: &Media) -> bool {
    media.parameter("charset").is_none() && (media.is("text", "plain") || xml_text(media))
}

/// A string's UTF-8 octets under a text media type, at most `limit` of them, or why they
/// cannot be sent.
fn text(media: &Media, body: JsonRef<'_>, limit: usize) -> Result<Vec<u8>, ValueProblem> {
    let text = body
        .as_str()
        .ok_or("a text media type sends a string, and the body is not one (OA31-073)")?;
    if text.len() > limit {
        return Err(past("limits.body_bytes", limit));
    }
    let utf8_by_default = unlabelled_utf8(media);
    if let Some(reason) = charset(media.parameter("charset"), text.is_ascii(), utf8_by_default) {
        return Err(reason);
    }
    if utf8_by_default
        && !text.is_ascii()
        && xml_text(media)
        && xml_encoding(text).is_some_and(|encoding| !encoding.eq_ignore_ascii_case("utf-8"))
    {
        return Err("the XML declaration names an encoding other than UTF-8, which would disagree with charset=utf-8 (OA31-074)".into());
    }
    Ok(text.as_bytes().to_vec())
}

fn xml_text(media: &Media) -> bool {
    media.is("text", "xml") || media.is("text", "xml-external-parsed-entity")
}

/// Read the declaration's encoding, if present. The rest of the document is opaque.
fn xml_encoding(text: &str) -> Option<&str> {
    let start = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .strip_prefix("<?xml")?;
    let mut declaration = start.split_once("?>")?.0;
    let xml_space = |c| matches!(c, ' ' | '\t' | '\r' | '\n');
    while declaration.starts_with(xml_space) {
        let (name, value) = declaration.trim_start_matches(xml_space).split_once('=')?;
        let value = value.trim_start_matches(xml_space);
        let quote = value.chars().next().filter(|&c| c == '\'' || c == '"')?;
        let (value, rest) = value[1..].split_once(quote)?;
        if name.trim_end_matches(xml_space) == "encoding" {
            return Some(value);
        }
        declaration = rest;
    }
    None
}

/// The octets a canonical Base64 string encodes, at most `limit` of them: RFC 4648 section
/// 4's alphabet, padded, with canonical pad bits and no whitespace. A string encoding more
/// is refused before it is decoded: its four-character groups each encode three octets,
/// less at most two of padding. Otherwise, why the value cannot be sent: past `limit`, it
/// passes the client's `body_bytes`, whose bound is `body_bytes`.
pub(crate) fn decoded(
    body: JsonRef<'_>,
    limit: usize,
    body_bytes: usize,
) -> Result<Vec<u8>, ValueProblem> {
    let base64 = || "this media type sends the octets a string in canonical Base64 encodes, and the value is not one (OA31-073)";
    let text = body
        .as_str()
        .filter(|_| body.kind() == JsonKind::String)
        .ok_or_else(base64)?;
    if (text.len() / 4).saturating_mul(3).saturating_sub(2) > limit {
        return Err(past("limits.body_bytes", body_bytes));
    }
    let octets = base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|_| base64())?;
    if octets.len() > limit {
        return Err(past("limits.body_bytes", body_bytes));
    }
    Ok(octets)
}
