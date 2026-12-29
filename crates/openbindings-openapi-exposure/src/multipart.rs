//! Reads `multipart/*` content into the value that it was written from.
//!
//! The framing is written here because no maintained crate fits a body that is already
//! whole. `multer`, the usual one, reads an asynchronous stream, documents
//! `multipart/form-data` alone, and in its stable release limits neither the number of parts
//! nor their header fields.
//!
//! RFC 2046 section 5.1 gives the framing, and RFC 7578 what a form's parts say. Preamble
//! and epilogue are ignored, as RFC 2046 asks. Everything else that these do not allow is
//! refused, as is content that ends without its last boundary. So is a line that begins with
//! the boundary and goes on otherwise, since the boundary may begin no line of a part.
//!
//! [`crate::form`] says which values are written alike. Two of its cases do not arise here:
//! our writer keeps line breaks, although a browser makes each one of a text CR LF, and
//! nothing is percent-encoded. File names add two:
//!
//! - Octets without a file name are sent as `blob`, as are those with that name.
//! - A name is given as it stands between its quotation marks. Our writer escapes nothing in
//!   it (OA31-082). Other software writes a `"` there as `\"` or as `%22`, and only its
//!   author can tell that from a name that has those characters.
use crate::{
    At, Refused,
    form::{Content, Fields, FormLimits, Found, Item, Positions, Reading, below, no},
    text::object,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use dynamic_openapi_client::inspect::MediaType;
use http::{HeaderName, HeaderValue, StatusCode};
use openbindings::JsonValue;
use std::collections::BTreeMap;

/// What the parts of one body are.
#[derive(Clone, Debug)]
pub(crate) enum Parts {
    /// The members of an object, as `multipart/form-data`.
    Named(Fields),
    /// `multipart/form-data` whose order counts: a list of objects with one member each
    /// (OA32-042).
    NamedInOrder(Positions<BTreeMap<String, Item>>),
    /// A list, as any other multipart type (OA32-042).
    Unnamed(Positions<Item>),
}
impl Parts {
    pub fn media(&self) -> &'static str {
        match self {
            Self::Unnamed(_) => "multipart/mixed",
            _ => FORM_DATA,
        }
    }
}
const MORE: &str = "is past the last position that is described";
const FORM_DATA: &str = "multipart/form-data";

/// A body's value, and what its parts say that is not in it.
#[derive(Debug)]
pub(crate) struct Body {
    pub value: JsonValue,
    pub parts: Vec<Beside>,
}
/// What one part says beside its value.
#[derive(Debug, PartialEq)]
pub(crate) struct Beside {
    /// The place of the part's value in the body's, as a JSON Pointer.
    pub at: String,
    /// The media type as it was sent.
    pub media: Option<String>,
    pub filename: Option<String>,
    /// The declared header fields that a part without a name has, under their declared names.
    pub headers: Vec<(String, String)>,
}

/// The value of a body with this `Content-Type`.
pub(crate) fn read(
    content_type: &str,
    body: &[u8],
    parts: &Parts,
    limits: &FormLimits,
) -> Result<Body, Refused> {
    let media = MediaType::parse(content_type.trim_matches([' ', '\t'])).ok_or_else(unmarked)?;
    let mut reader = Reader {
        reading: Reading::start(body, limits)?,
        beside: vec![],
    };
    let value = reader.parts(&media, body, parts, "")?;
    Ok(Body {
        value: reader.reading.finish(value)?,
        parts: reader.beside,
    })
}
fn unmarked() -> Refused {
    Refused {
        at: At::Media,
        status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
        message: format!("the body {MARK}"),
    }
}
const MARK: &str = "needs the described multipart type with one boundary";

/// The boundary that a media type names, as RFC 2046 section 5.1.1 allows it.
fn boundary(media: &MediaType) -> Option<&str> {
    let mut all = media.parameters().filter(|(name, _)| *name == "boundary");
    let (Some((_, boundary)), None) = (all.next(), all.next()) else {
        return None;
    };
    let fits = |byte: u8| byte.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(&byte);
    ((1..=70).contains(&boundary.len()) && boundary.bytes().all(fits) && !boundary.ends_with(' '))
        .then_some(boundary)
}

struct Reader<'l> {
    reading: Reading<'l>,
    beside: Vec<Beside>,
}
impl Reader<'_> {
    fn parts(
        &mut self,
        media: &MediaType,
        body: &[u8],
        parts: &Parts,
        at: &str,
    ) -> Result<String, Refused> {
        let suits = media.top_level() == "multipart"
            && (media.essence() == FORM_DATA) == (parts.media() == FORM_DATA);
        let boundary = (boundary(media).filter(|_| suits)).ok_or_else(|| match at {
            "" => unmarked(),
            at => no(at, MARK),
        })?;
        let framed = self.framed(boundary, body, at)?;
        match parts {
            Parts::Unnamed(items) => {
                let mut texts = Vec::new();
                for (index, part) in framed.iter().enumerate() {
                    let fields = part.fields(at)?;
                    let at = below(at, &index.to_string());
                    let item = items.at(index).ok_or_else(|| no(&at, MORE))?;
                    texts.push(self.item((part, fields), item, &at, None, None)?);
                }
                Ok(format!("[{}]", texts.join(",")))
            }
            Parts::NamedInOrder(items) => {
                let (named, charset) = named(&framed, at)?;
                let mut texts = Vec::new();
                for (index, (part, it)) in named.into_iter().enumerate() {
                    let sent = (part, part.fields(at)?);
                    let at = below(at, &index.to_string());
                    let (name, item) = (items.at(index))
                        .ok_or_else(|| no(&at, MORE))?
                        .get_key_value(&it.name)
                        .ok_or_else(|| no(&at, "has a name that is not described"))?;
                    let at = below(&at, name);
                    let value = self.item(sent, item, &at, Some(charset), it.filename)?;
                    texts.push(object(&[(name.clone(), value)]));
                }
                Ok(format!("[{}]", texts.join(",")))
            }
            Parts::Named(fields) => {
                let (named, charset) = named(&framed, at)?;
                let mut found = Found::new(fields, at);
                for (part, it) in named {
                    let sent = (part, part.fields(at)?);
                    let (at, item) = found.field(&it.name)?;
                    let value = self.item(sent, item, &at, Some(charset), it.filename)?;
                    found.add(&it.name, value);
                }
                Ok(found.object())
            }
        }
    }

    /// The parts between the boundaries. The search is linear: a delimiter has a CR only at
    /// its start, so no two candidates overlap.
    fn framed<'b>(
        &mut self,
        boundary: &str,
        body: &'b [u8],
        at: &str,
    ) -> Result<Vec<Part<'b>>, Refused> {
        let delimiter = format!("\r\n--{boundary}").into_bytes();
        let cut = |body: &'b [u8]| {
            let start = find(body, &delimiter)?;
            Some((&body[..start], &body[start + delimiter.len()..]))
        };
        let last = || no(at, "ends without its last boundary");
        // The first boundary needs no line break before it.
        let mut rest = match body.strip_prefix(&delimiter[2..]) {
            Some(rest) => rest,
            None => cut(body).ok_or_else(last)?.1,
        };
        let mut parts = Vec::new();
        loop {
            let (closes, line) = match rest.strip_prefix(b"--") {
                Some(line) => (true, line),
                None => (false, rest),
            };
            let line = unpadded(line);
            if closes && (line.is_empty() || line.starts_with(b"\r\n")) {
                break;
            }
            let part = (line.strip_prefix(b"\r\n").filter(|_| !closes)).ok_or_else(|| {
                no(
                    at,
                    "has a line that begins with the boundary and goes on otherwise",
                )
            })?;
            self.reading.part()?;
            let (part, after) = cut(part).ok_or_else(last)?;
            let limit = self.reading.limits.header_bytes;
            parts.push(Part::read(part, parts.len(), limit, at)?);
            rest = after;
        }
        match parts.is_empty() {
            true => Err(no(at, "has no part")),
            false => Ok(parts),
        }
    }

    /// The JSON text of one part's value. `charset` is the form's, and `None` for a part
    /// without a name.
    fn item(
        &mut self,
        (part, fields): (&Part<'_>, Vec<(HeaderName, String)>),
        item: &Item,
        at: &str,
        charset: Option<Charset>,
        filename: Option<String>,
    ) -> Result<String, Refused> {
        let sent = one(&fields, "content-type", at)?;
        // RFC 7578 section 4.4 and RFC 2046 section 5.1.
        let media = MediaType::parse(sent.unwrap_or("text/plain"))
            .filter(|media| !media.repeats_a_parameter() && !media.essence().contains('*'))
            .ok_or_else(|| no(at, "has a Content-Type that is no media type"))?;
        if !item.media.iter().any(|described| covers(described, &media)) {
            return Err(no(at, "has another media type than its description"));
        }
        let coding = one(&fields, "content-transfer-encoding", at)?;
        let fits = match (&item.content, coding) {
            (Content::Encoded(described), Some(sent)) => described.eq_ignore_ascii_case(sent),
            (Content::Encoded(_), None) => false,
            (_, None) => true,
            (_, Some(sent)) => ["7bit", "8bit", "binary"]
                .iter()
                .any(|identity| identity.eq_ignore_ascii_case(sent)),
        };
        if !fits {
            return Err(no(
                at,
                "has another Content-Transfer-Encoding than its description",
            ));
        }
        let mut headers = Vec::new();
        for name in &item.headers {
            if let Some(value) = one(&fields, name, at)? {
                headers.push((name.clone(), value.to_owned()));
            }
        }
        self.beside.push(Beside {
            at: at.to_owned(),
            media: sent.map(str::to_owned),
            filename,
            headers,
        });
        match &item.content {
            Content::Octets => {
                let length = base64::encoded_len(part.content.len(), true).unwrap_or(usize::MAX);
                self.reading.hold(length.saturating_add(2))?;
                Ok(format!("\"{}\"", STANDARD.encode(part.content)))
            }
            Content::Json => self.reading.json(part.content, at),
            Content::Parts(parts) => self.parts(&media, part.content, parts, at),
            content => {
                let ascii = match (media.parameter("charset"), charset) {
                    (Some("utf-8"), _) => false,
                    (Some("us-ascii"), _) | (None, Some(Charset::Ascii)) => true,
                    (None, Some(Charset::Utf8)) => false,
                    // The default of RFC 2046 section 4.1.2.
                    (None, None) => media.top_level() == "text",
                    (Some(_), _) => return Err(no(at, "has a charset that is not read here")),
                };
                let text = std::str::from_utf8(part.content)
                    .ok()
                    .filter(|text| !ascii || text.is_ascii())
                    .ok_or_else(|| no(at, "is not text in its charset"))?;
                content.read(text, at, &mut self.reading)
            }
        }
    }
}

fn find(body: &[u8], what: &[u8]) -> Option<usize> {
    body.windows(what.len()).position(|window| window == what)
}
/// Without the padding that a transport may add to a boundary's line.
fn unpadded(line: &[u8]) -> &[u8] {
    let blank = |byte: &&u8| matches!(byte, b' ' | b'\t');
    &line[line.iter().take_while(blank).count()..]
}

/// Whether a described media type or range covers the one that was sent. A sent parameter
/// that the description does not name changes nothing here, and [`Beside::media`] has it.
fn covers(described: &MediaType, sent: &MediaType) -> bool {
    let subtype = match described.subtype().strip_prefix('*') {
        Some(suffix) => sent.subtype().ends_with(suffix),
        None => sent.subtype() == described.subtype(),
    };
    subtype
        && (described.top_level() == "*" || described.top_level() == sent.top_level())
        && (described.parameters()).all(|(name, value)| sent.parameter(name) == Some(value))
}

#[derive(Clone, Copy, PartialEq)]
enum Charset {
    Utf8,
    Ascii,
}
/// The parts of a form, each with what it says of itself.
type Named<'p, 'b> = Vec<(&'p Part<'b>, Disposition)>;
/// What each part of a form says of itself, and the charset of the text parts without one:
/// what the field `_charset_` names, or else UTF-8 (RFC 7578 sections 4.6 and 5.1.2,
/// OA31-074).
fn named<'p, 'b>(parts: &'p [Part<'b>], at: &str) -> Result<(Named<'p, 'b>, Charset), Refused> {
    let named = (parts.iter())
        .map(|part| Ok((part, Disposition::read(part, at)?)))
        .collect::<Result<Vec<_>, _>>()?;
    let mut all = named.iter().filter(|(_, it)| it.name == "_charset_");
    let charset = match (all.next(), all.next()) {
        (None, _) => Charset::Utf8,
        (Some((it, _)), None) if it.content.eq_ignore_ascii_case(b"utf-8") => Charset::Utf8,
        (Some((it, _)), None) if it.content.eq_ignore_ascii_case(b"us-ascii") => Charset::Ascii,
        _ => return Err(no(at, "has a _charset_ that is not read here")),
    };
    let ascii = |it: &Disposition| it.filename.as_ref().is_none_or(|name| name.is_ascii());
    if charset == Charset::Ascii && !named.iter().all(|(_, it)| ascii(it)) {
        return Err(no(at, "has a file name that is not text in its _charset_"));
    }
    Ok((named, charset))
}

/// One part as it was sent. Its header fields are read where they are used and not kept,
/// since many short fields would take far more room than the body.
struct Part<'b> {
    index: usize,
    block: &'b [u8],
    content: &'b [u8],
}
impl<'b> Part<'b> {
    fn read(part: &'b [u8], index: usize, limit: usize, at: &str) -> Result<Self, Refused> {
        let split = |end: usize, content: usize| Self {
            index,
            block: &part[..end],
            content: &part[content..],
        };
        if part.starts_with(b"\r\n") {
            return Ok(split(0, 2));
        }
        let near = &part[..part.len().min(limit.saturating_add(4))];
        match find(near, b"\r\n\r\n") {
            Some(end) => Ok(split(end, end + 4)),
            // Without a blank line there is no content (RFC 2046 section 5.1.1).
            None if part.len() <= limit => Ok(split(part.len(), part.len())),
            None => Err(split(0, 0).no(at, "with larger header fields than this address takes")),
        }
    }
    /// A refusal for what the part says of itself, before its place is known.
    fn no(&self, at: &str, why: &str) -> Refused {
        no(at, &format!("has a part {} {why}", self.index))
    }
    fn fields(&self, at: &str) -> Result<Vec<(HeaderName, String)>, Refused> {
        let bad = || self.no(at, "whose header fields cannot be read");
        let block = std::str::from_utf8(self.block).map_err(|_| bad())?;
        let mut fields = Vec::<(HeaderName, String)>::new();
        for line in block.split("\r\n").filter(|_| !block.is_empty()) {
            // A folded line goes on with the field before it (RFC 5322 section 2.2.3).
            if line.starts_with([' ', '\t']) {
                fields.last_mut().ok_or_else(bad)?.1.push_str(line);
                continue;
            }
            let (name, value) = line.split_once(':').ok_or_else(bad)?;
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| bad())?;
            fields.push((name, value.to_owned()));
        }
        for (_, value) in &mut fields {
            *value = value.trim_matches([' ', '\t']).to_owned();
            HeaderValue::from_bytes(value.as_bytes()).map_err(|_| bad())?;
        }
        Ok(fields)
    }
}
/// The field of this name, if there is one.
fn one<'f>(
    fields: &'f [(HeaderName, String)],
    name: &str,
    at: &str,
) -> Result<Option<&'f str>, Refused> {
    let mut all = fields.iter().filter(|(sent, _)| sent == name);
    let first = all.next().map(|(_, value)| &**value);
    match all.next() {
        None => Ok(first),
        Some(_) => Err(no(at, "has a header field twice")),
    }
}

/// What `Content-Disposition` says of a form's part.
struct Disposition {
    name: String,
    filename: Option<String>,
}
impl Disposition {
    fn read(part: &Part<'_>, at: &str) -> Result<Self, Refused> {
        let bad = || part.no(at, "without a Content-Disposition that names its field");
        let fields = part.fields(at)?;
        let text = one(&fields, "content-disposition", at)?.ok_or_else(bad)?;
        let (kind, mut rest) = text.split_once(';').ok_or_else(bad)?;
        if !kind.trim_end().eq_ignore_ascii_case("form-data") {
            return Err(bad());
        }
        let (mut name, mut filename) = (None, None);
        loop {
            rest = rest.trim_start_matches([' ', '\t', ';']);
            if rest.is_empty() {
                break;
            }
            let (key, value, after) = parameter(rest).ok_or_else(bad)?;
            rest = after;
            let held = match &*key.to_ascii_lowercase() {
                "name" => &mut name,
                "filename" => &mut filename,
                // Its name would be lost, and with it which file or field this is.
                key if key.starts_with("name*") || key.starts_with("filename*") => {
                    return Err(part.no(
                        at,
                        "with an extended name, which RFC 7578 section 4.2 forbids",
                    ));
                }
                // RFC 2183 section 2.8.
                _ => continue,
            };
            if held.replace(value.to_owned()).is_some() {
                return Err(part.no(at, "with two names"));
            }
        }
        Ok(Self {
            name: name.ok_or_else(bad)?,
            filename,
        })
    }
}
/// The first parameter, its value as it stands between the quotation marks, and what
/// follows (RFC 2045 section 5.1).
fn parameter(text: &str) -> Option<(&str, &str, &str)> {
    let (key, value) = text.split_once('=')?;
    HeaderName::from_bytes(key.as_bytes()).ok()?;
    let (value, rest) = match value.strip_prefix('"') {
        Some(quoted) => {
            let mut escaped = false;
            let end = quoted.find(|c| {
                let ends = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                ends
            })?;
            (&quoted[..end], &quoted[end + 1..])
        }
        None => {
            let end = value.find([';', ' ', '\t']).unwrap_or(value.len());
            HeaderName::from_bytes(&value.as_bytes()[..end]).ok()?;
            value.split_at(end)
        }
    };
    let next = rest.trim_start_matches([' ', '\t']);
    (next.is_empty() || next.starts_with(';')).then_some((key, value, rest))
}

#[cfg(test)]
mod tests;
