//! Request content: the body value under the media type chosen, by the first row of the
//! kinds' content table that matches.
//!
//! | Media type | Body value | Content |
//! | --- | --- | --- |
//! | JSON: `application/json`, `text/json`, or a `+json` subtype | Any JSON value | Its JSON text, numbers exact |
//! | `application/x-www-form-urlencoded` | An object | Form fields |
//! | `multipart/form-data` | An object, or in 3.2 an array | Form parts, framed by the client |
//! | Any other `multipart/*`, in 3.2 | An array | Parts without names, framed by the client |
//! | In 3.2, a sequence of items, such as `application/jsonl` | An array | Its items, framed ([`crate::sequence`]) |
//! | Text: `text/*`, or any type with a `charset` parameter | A string | Its UTF-8 octets |
//! | Any other but `multipart/*` | A string in canonical Base64 | The octets it encodes |
//!
//! A body of a JSON type the row does not admit cannot be sent. Text in a `charset` other
//! than `utf-8` or `us-ascii` cannot be sent, nor a non-ASCII string unless the media type
//! carries `charset=utf-8`, but under `text/plain` with no `charset`, which is sent as UTF-8
//! and labelled `charset=utf-8` when it holds a non-ASCII character (OA31-036, OA31-074).
//! A supplied `Content-Encoding` decides the coding of every row's content but the last's,
//! whose octets the caller supplied (OA31-104).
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
    /// The octets the body's Base64 encodes, sent as they are.
    Octets(Vec<u8>),
    /// Text or a URL-encoded form.
    Written(Vec<u8>),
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
                message!(
                    "reading the JSON requires at least {}, exceeding {} (maximum {})",
                    actual,
                    Message::from(setting),
                    maximum
                ),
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
        Self::body("the form yields no parts (OA31-082)")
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
        message!(
            "it passes the client's {}, {}",
            Message::from(setting),
            bound
        ),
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
            "its media type names a charset other than utf-8 or us-ascii (OA31-074)",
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
/// body's own JSON, which the caller exports and sends with its numbers exact, and whose
/// encoded length is held to `limits.body_bytes` as every other content is. Under `text/json`, which the client does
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
    if form.openapi32
        && let Some(framing) = crate::sequence::Framing::of(&media)
    {
        let label = media.parameter("charset");
        let bound = ("limits.body_bytes", limit);
        return crate::sequence::write(body, framing, label, limits, limit, bound)
            .map(|text| Content::Written(text.into_bytes()))
            .map_err(whole);
    }
    match row(&media) {
        // Measured without text: a native body's compact length, a parsed one's token's.
        Row::Json if body.encoded_len() > limit => Err(whole(past("limits.body_bytes", limit))),
        Row::Json => Ok(Content::Json),
        Row::Text => text(&media, body, limit)
            .map(|octets| {
                if unlabelled_utf8(&media) && !octets.is_ascii() {
                    Content::Labelled(octets)
                } else {
                    Content::Written(octets)
                }
            })
            .map_err(whole),
        Row::Binary => decoded(body, limit, limit)
            .map(Content::Octets)
            .map_err(whole),
        Row::Form => crate::form::urlencoded(body, form, limits)
            .map(|text| Content::Written(text.into_bytes())),
        // The client frames multipart content only in UTF-8.
        Row::Multipart if !crate::form::client_charset(sent) => Err(whole(
            "its media type names a charset other than UTF-8, which the client does not write"
                .into(),
        )
        .classified(crate::RefusalClass::NotSupported)),
        Row::Multipart => crate::form::multipart(body, form, limits).map(|(fields, attempt)| {
            if let Some(attempt) = attempt {
                let (bytes, boundary) = crate::form::frame_parts(fields, attempt);
                Content::FramedMultipart(bytes, boundary)
            } else {
                Content::Multipart(fields)
            }
        }),
        Row::Excluded => Err(whole(
            "the kind sends multipart bodies only as multipart/form-data (OA31-073)".into(),
        )
        .classified(crate::RefusalClass::Excluded)),
    }
}

/// Types whose non-ASCII text the kind sends with a UTF-8 label (OA31-074).
pub(crate) fn unlabelled_utf8(media: &Media) -> bool {
    media.parameter("charset").is_none() && labels_utf8(media)
}
/// Types the kind can add a `charset=utf-8` to (OA31-036).
pub(crate) fn labels_utf8(media: &Media) -> bool {
    media.is("text", "plain") || xml_text(media)
}

/// A string's UTF-8 octets under a text media type, at most `limit` of them, or why they
/// cannot be sent.
fn text(media: &Media, body: JsonRef<'_>, limit: usize) -> Result<Vec<u8>, ValueProblem> {
    // A binary-backed string is its canonical Base64, which is not built past `limit`: its
    // JSON token is that Base64 within two quotes, so its length is never under 2.
    if body.native_octets().is_some() && body.encoded_len().saturating_sub(2) > limit {
        return Err(past("limits.body_bytes", limit));
    }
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
    if let Some(why) = xml_conflict(media, &text) {
        return Err(why.into());
    }
    Ok(text.into_owned().into_bytes())
}

/// Why text labelled UTF-8 for want of a `charset` contradicts its own XML declaration.
pub(crate) fn xml_conflict(media: &Media, text: &str) -> Option<&'static str> {
    (unlabelled_utf8(media)
        && !text.is_ascii()
        && xml_text(media)
        && xml_encoding(text).is_some_and(|encoding| !encoding.eq_ignore_ascii_case("utf-8")))
    .then_some("its XML declaration names an encoding other than UTF-8 (OA31-074)")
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
/// less at most two of padding. A binary-backed string is canonical Base64 of the octets it
/// holds, which are taken as they are, never encoded and decoded again. Otherwise, why the
/// value cannot be sent: past `limit`, it passes the client's `body_bytes`, whose bound is
/// `body_bytes`.
pub(crate) fn decoded(
    body: JsonRef<'_>,
    limit: usize,
    body_bytes: usize,
) -> Result<Vec<u8>, ValueProblem> {
    if let Some(octets) = body.native_octets() {
        if octets.len() > limit {
            return Err(past("limits.body_bytes", body_bytes));
        }
        return Ok(octets.to_vec());
    }
    let base64 = || "this media type sends the octets a string in canonical Base64 encodes, and the value is not one (OA31-073)";
    let text = body
        .as_str()
        .filter(|_| body.kind() == JsonKind::String)
        .ok_or_else(base64)?;
    if (text.len() / 4).saturating_mul(3).saturating_sub(2) > limit {
        return Err(past("limits.body_bytes", body_bytes));
    }
    let octets = base64::engine::general_purpose::STANDARD
        .decode(text.as_bytes())
        .map_err(|_| base64())?;
    if octets.len() > limit {
        return Err(past("limits.body_bytes", body_bytes));
    }
    Ok(octets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbindings::{JsonLimits, JsonValue};

    const NOT_BASE64: &str = "this media type sends the octets a string in canonical Base64 encodes, and the value is not one (OA31-073)";

    fn native(octets: &[u8]) -> JsonValue {
        let octets = crate::response::Octets(octets);
        JsonValue::from_native_with_limits(&octets, JsonLimits::default())
            .ok()
            .unwrap()
    }

    #[test]
    fn binary_backed_strings_send_their_own_octets() {
        for octets in [&b""[..], b"f", &[0x00, 0xFF, 0xFE, 0x3E, 0x3F]] {
            let value = native(octets);
            assert_eq!(value.view().native_octets(), Some(octets));
            assert_eq!(decoded(value.view(), octets.len(), 99), Ok(octets.to_vec()));
        }
        let value = native(&[0x00, 0xFF]);
        let limits = Limits::default();
        let Ok(Content::Octets(sent)) = content(
            "application/octet-stream",
            value.view(),
            Form::default(),
            &limits,
        ) else {
            panic!("binary content is sent");
        };
        assert_eq!(sent, [0x00, 0xFF]);
    }

    #[test]
    fn binary_backed_strings_past_the_limit_are_refused() {
        let value = native(&[7; 4]);
        assert_eq!(decoded(value.view(), 4, 99), Ok(vec![7; 4]));
        assert_eq!(
            decoded(value.view(), 3, 99),
            Err(past("limits.body_bytes", 99))
        );
        assert_eq!(decoded(native(&[]).view(), 0, 0), Ok(Vec::new()));
        let limits = Limits {
            body_bytes: 3,
            ..Limits::default()
        };
        let Err(refused) = content(
            "application/octet-stream",
            value.view(),
            Form::default(),
            &limits,
        ) else {
            panic!("content past body_bytes is refused");
        };
        assert_eq!(refused.reason, past("limits.body_bytes", 3));
    }

    /// The written octets of `body` under the text media type `sent`, or why it is refused.
    fn sent_text(
        sent: &str,
        body: JsonRef<'_>,
        body_bytes: usize,
    ) -> Result<Vec<u8>, ValueProblem> {
        let limits = Limits {
            body_bytes,
            ..Limits::default()
        };
        match content(sent, body, Form::default(), &limits) {
            Ok(Content::Written(octets)) => Ok(octets),
            Ok(_) => panic!("ASCII text is written unlabelled"),
            Err(refused) => Err(refused.reason),
        }
    }

    #[test]
    fn binary_backed_text_is_held_to_body_bytes_by_its_base64_length() {
        use base64::Engine as _;
        for size in 0..=7 {
            let octets = vec![0xA5; size];
            let base64 = base64::engine::general_purpose::STANDARD.encode(&octets);
            let value = native(&octets);
            // Its token is the Base64 within two quotes, so the length never underflows.
            assert!(value.view().encoded_len() >= 2, "{size}");
            assert_eq!(value.view().encoded_len() - 2, base64.len(), "{size}");
            assert_eq!(value.view().as_str().as_deref(), Some(base64.as_str()));
            let parsed = JsonValue::parse(format!("\"{base64}\"")).unwrap();
            assert_eq!(parsed.view().native_octets(), None);
            for body in [value.view(), parsed.view()] {
                assert_eq!(
                    sent_text("text/plain", body, base64.len()),
                    Ok(base64.clone().into_bytes()),
                    "{size}"
                );
                if let Some(short) = base64.len().checked_sub(1) {
                    assert_eq!(
                        sent_text("text/plain", body, short),
                        Err(past("limits.body_bytes", short)),
                        "{size}"
                    );
                }
            }
        }
    }

    #[test]
    fn binary_backed_text_keeps_the_refusal_order_of_parsed_text() {
        let value = native(&[0x00, 0xFF, 0xFE, 0x3E, 0x3F]);
        let parsed = JsonValue::parse(r#""AP/+Pj8=""#).unwrap();
        for sent in [
            "text/plain",
            "text/plain; charset=us-ascii",
            "text/plain; charset=iso-8859-1",
            "text/xml",
            "application/xml; charset=utf-8",
        ] {
            for limit in [0, 7, 8, 9] {
                assert_eq!(
                    sent_text(sent, value.view(), limit),
                    sent_text(sent, parsed.view(), limit),
                    "{sent} {limit}"
                );
            }
        }
        // Past the bound, the length is refused before the charset.
        let excluded = "text/plain; charset=iso-8859-1";
        assert_eq!(
            sent_text(excluded, value.view(), 7),
            Err(past("limits.body_bytes", 7))
        );
        assert_eq!(
            sent_text(excluded, value.view(), 8),
            Err(ValueProblem::excluded(
                "its media type names a charset other than utf-8 or us-ascii (OA31-074)"
            ))
        );
        // A value that is no string is refused as one, before any bound.
        assert_eq!(
            sent_text("text/plain", JsonValue::parse("1").unwrap().view(), 0),
            Err(ValueProblem::from(
                "a text media type sends a string, and the body is not one (OA31-073)"
            ))
        );
    }

    #[test]
    fn parsed_strings_keep_the_canonical_base64_rules() {
        let parsed = |text: &str| JsonValue::parse(text).unwrap();
        // The same Base64 read from JSON text holds no octets of its own and is decoded.
        let text = parsed(r#""AP/+Pj8=""#);
        assert_eq!(text.view().native_octets(), None);
        assert_eq!(
            decoded(text.view(), 5, 99),
            Ok(vec![0x00, 0xFF, 0xFE, 0x3E, 0x3F])
        );
        assert_eq!(
            decoded(text.view(), 4, 99),
            Err(past("limits.body_bytes", 99))
        );
        // Refused by its length before it is decoded.
        assert_eq!(
            decoded(parsed(r#""Zm9vYmFy""#).view(), 3, 99),
            Err(past("limits.body_bytes", 99))
        );
        assert_eq!(decoded(parsed(r#""""#).view(), 0, 0), Ok(Vec::new()));
        for rejected in [
            r#""Zg""#,
            r#""Zh==""#,
            r#""Zg==\n""#,
            r#"" Zg==""#,
            r#""Zm9v!""#,
            "1",
            "null",
            r#"["Zg=="]"#,
        ] {
            let value = parsed(rejected);
            assert_eq!(value.view().native_octets(), None, "{rejected}");
            assert_eq!(
                decoded(value.view(), 99, 99),
                Err(ValueProblem::from(NOT_BASE64)),
                "{rejected}"
            );
        }
    }
}
