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
    /// UTF-8 text under `text/plain` with no `charset` that holds a non-ASCII character,
    /// sent with `; charset=utf-8` after the media type chosen (OA31-036, OA31-074), since
    /// RFC 2046 makes US-ASCII that type's default. All-ASCII text, the same octets under
    /// either reading, is [`Self::Octets`] and keeps the type as written.
    Labelled(Vec<u8>),
    /// `multipart/form-data` fields, which the client frames.
    Multipart(Vec<crate::form::Field>),
}

/// Why a body cannot be sent under the media type chosen, as a refusal says it: the name of
/// the body member that caused it, when one did, and the reason, which names what the
/// document or binding declares and the client's bounds, never a value of the body.
#[derive(Debug)]
pub(crate) struct Unsendable {
    pub member: Option<String>,
    pub reason: String,
}
impl Unsendable {
    /// The body as a whole cannot be sent.
    pub fn body(reason: impl Into<String>) -> Self {
        Self {
            member: None,
            reason: reason.into(),
        }
    }
    /// The body member `name` cannot be sent.
    pub fn member(name: &str, reason: impl Into<String>) -> Self {
        Self {
            member: Some(name.to_owned()),
            reason: reason.into(),
        }
    }
}
/// The reason content past one of the client's limits gives: the setting and its bound.
pub(crate) fn past(setting: &str, bound: usize) -> String {
    format!("it passes the client's {setting}, {bound}")
}
/// The reason text under a `charset` the kinds do not send, or non-ASCII text the media
/// type does not let through, gives (OA31-074); `None` for text that can be sent.
pub(crate) fn charset(charset: Option<&str>, ascii: bool, utf8_by_default: bool) -> Option<String> {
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
        Some(_) => Some(
            "its media type names a charset other than utf-8 or us-ascii, which cannot be sent (OA31-074)"
                .into(),
        ),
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
    let media = Media::parse(sent)
        .ok_or_else(|| Unsendable::body("this implementation does not read its media type"))?;
    let limit = limits.body_bytes;
    let whole = |reason: String| Unsendable::body(reason);
    match row(&media) {
        Row::Json if body.text().len() > limit => Err(whole(past("limits.body_bytes", limit))),
        Row::Json if media.client_json() => Ok(Content::Json),
        Row::Json => Ok(Content::Octets(body.text().as_bytes().to_vec())),
        Row::Text => text(&media, body, limit)
            .map(|octets| {
                if unlabelled_plain(&media) && !octets.is_ascii() {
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
        )),
        Row::Multipart => crate::form::multipart(body, form, limits).map(Content::Multipart),
        Row::Excluded => Err(whole(
            "the kind excludes multipart media other than multipart/form-data (OA31-073)".into(),
        )),
    }
}

/// Whether `media` is `text/plain` with no `charset`, whose text is sent as UTF-8 and
/// labelled when it is not ASCII (OA31-074). Other `text` subtypes keep US-ASCII's default.
fn unlabelled_plain(media: &Media) -> bool {
    media.is("text", "plain") && media.parameter("charset").is_none()
}

/// A string's UTF-8 octets under a text media type, at most `limit` of them, or why they
/// cannot be sent.
pub(crate) fn text(media: &Media, body: JsonRef<'_>, limit: usize) -> Result<Vec<u8>, String> {
    let text = body.as_str().ok_or_else(|| {
        "a text media type sends a string, and the body is not one (OA31-073)".to_owned()
    })?;
    if text.len() > limit {
        return Err(past("limits.body_bytes", limit));
    }
    let utf8_by_default = unlabelled_plain(media);
    if let Some(reason) = charset(media.parameter("charset"), text.is_ascii(), utf8_by_default) {
        return Err(reason);
    }
    Ok(text.as_bytes().to_vec())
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
) -> Result<Vec<u8>, String> {
    let base64 = || {
        "this media type sends the octets a string in canonical Base64 encodes, and the value is not one (OA31-073)".to_owned()
    };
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
