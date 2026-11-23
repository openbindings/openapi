//! Request content: the body value under the media type chosen, by the first row of the
//! kinds' content table that matches.
//!
//! | Media type | Body value | Content |
//! | --- | --- | --- |
//! | JSON: `application/json`, or a `+json` subtype | Any JSON value | Its JSON text, numbers exact |
//! | `application/x-www-form-urlencoded` | An object | Form fields |
//! | `multipart/form-data` | An object | Form parts, framed by the client |
//! | Text: `text/*`, or any type with a `charset` parameter | A string | Its UTF-8 octets |
//! | Any other but `multipart/*` | A string in canonical Base64 | The octets it encodes |
//!
//! A body of a JSON type the row does not admit cannot be sent. Text in a `charset` other
//! than `utf-8` or `us-ascii` cannot be sent, nor a non-ASCII string unless the media type
//! carries `charset=utf-8`. The client holds every request body to its `body_bytes`, so
//! content past it is refused here, before any challenge, and never built.
use crate::media::{Form, Media};
use base64::Engine as _;
use dynamic_openapi_client::Limits;
use openbindings::{JsonKind, JsonRef};

/// The content of a request.
pub(crate) enum Content {
    /// JSON text, sent with its numbers exact.
    Json,
    /// The octets sent.
    Octets(Vec<u8>),
    /// `multipart/form-data` fields, which the client frames.
    Multipart(Vec<crate::form::Field>),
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

/// The content of `body` under the media type `sent`, the `Content-Type` chosen, or `None`
/// when it cannot be sent here. `form` is the chosen Media Type Object's `schema` and
/// `encoding`, which a form body reads within the client's request `limits`. JSON content is
/// the body's own text, which the caller sends with its numbers exact, and which is held to
/// `limits.body_bytes` as every other content is.
pub(crate) fn content(
    sent: &str,
    body: JsonRef<'_>,
    form: Form<'_>,
    limits: &Limits,
) -> Option<Content> {
    let media = Media::parse(sent)?;
    let limit = limits.body_bytes;
    match row(&media) {
        Row::Json => (body.text().len() <= limit).then_some(Content::Json),
        Row::Text => text(&media, body, limit).map(Content::Octets),
        Row::Binary => binary(body, limit).map(Content::Octets),
        Row::Form => crate::form::urlencoded(body, form, limits)
            .map(|text| Content::Octets(text.into_bytes())),
        // The client frames multipart content only in UTF-8.
        Row::Multipart if !crate::form::client_charset(sent) => None,
        Row::Multipart => crate::form::multipart(body, form, limits).map(Content::Multipart),
        Row::Excluded => None,
    }
}

/// A string's UTF-8 octets under a text media type, at most `limit` of them.
pub(crate) fn text(media: &Media, body: JsonRef<'_>, limit: usize) -> Option<Vec<u8>> {
    let text = body.as_str().filter(|text| text.len() <= limit)?;
    match media.parameter("charset") {
        Some("utf-8") => {}
        Some("us-ascii") | None if text.is_ascii() => {}
        _ => return None,
    }
    Some(text.as_bytes().to_vec())
}

/// The octets a canonical Base64 string encodes, at most `limit` of them: RFC 4648 section
/// 4's alphabet, padded, with canonical pad bits and no whitespace. A string encoding more
/// is refused before it is decoded: its four-character groups each encode three octets,
/// less at most two of padding.
pub(crate) fn binary(body: JsonRef<'_>, limit: usize) -> Option<Vec<u8>> {
    if body.kind() != JsonKind::String {
        return None;
    }
    let text = body.as_str()?;
    if (text.len() / 4).saturating_mul(3).saturating_sub(2) > limit {
        return None;
    }
    let octets = base64::engine::general_purpose::STANDARD
        .decode(text)
        .ok()?;
    (octets.len() <= limit).then_some(octets)
}
