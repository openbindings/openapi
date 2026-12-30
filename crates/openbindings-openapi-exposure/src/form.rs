//! Reads `application/x-www-form-urlencoded` content into the value that it was written from.
//!
//! The caller says how each field is written. Where a field cannot be read as that says, the
//! whole body is refused. Nothing is read from the content alone: `1` is a number only where
//! the field holds a number.
//!
//! Pairs are split and decoded by the URL Standard's section 5.1, with one difference. The
//! standard replaces octets that are no UTF-8 and keeps a percent sign without two digits.
//! Both hide what was sent, so both are refused. That is also why `form_urlencoded`, which
//! does as the standard says, is not used here. Nor does it give a value before its
//! percent-encoding is undone, and only there does a `,` between items differ from one in
//! an item.
//!
//! Some different values are written as the same octets. Then this gives the one that the
//! octets spell, and the author has to accept the loss:
//!
//! - `null`, an empty list and an empty styled object are not written, so their field is
//!   left out. A `null` in a list is left out of it, and every item after it is read at the
//!   position before its own. Where [`Positions`] differ, such an item may be read as another
//!   type, or be refused.
//! - Before OpenAPI 3.2, a line break in text is written as CR LF, whichever it was.
//! - A number is written without an exponent or a trailing zero.
//! - A field that may be of several types says nothing about which it was, nor whether one
//!   text was a list of one. [`Content`] has no way to say several types.
//! - In a field that has spaces between its items, `+` and `%20` are both that delimiter
//!   (OpenAPI, appendix E.6). A sender that writes a space in an item as `+` gives two items.
//! - With `allowReserved`, `%41` in a value is written as it is and read as `A`.
use crate::{
    At, Refused,
    multipart::Parts,
    text::{Scalar, decoded, object, uncounted},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use dynamic_openapi_client::inspect::MediaType;
use http::StatusCode;
use openbindings::{JsonLimits, JsonValue};
use std::{borrow::Cow, collections::BTreeMap};

/// What one form body may hold. Past any of these it is refused.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FormLimits {
    /// The fields or parts, those of nested content included.
    pub parts: usize,
    /// The octets of the header fields of one part.
    pub header_bytes: usize,
    /// The octets of the body as it was sent, and the depth and nodes of the value of each
    /// field or part. What the reading adds around these values is not counted, and neither is
    /// the length of Base64 or of an escape in the value.
    pub value: JsonLimits,
}
/// The parts that the client's own limits let a caller send, and 16 KiB of header fields for
/// each.
impl Default for FormLimits {
    fn default() -> Self {
        Self {
            parts: 1024,
            header_bytes: 16 * 1024,
            value: JsonLimits::default(),
        }
    }
}

/// How one value stands in one field or part.
#[derive(Clone, Debug)]
pub(crate) enum Content {
    /// A string, a number or a boolean as its text.
    Text(Scalar),
    /// JSON text.
    Json,
    /// Octets, which are a canonical Base64 string in the value. A URL-encoded field holds
    /// that string (OA31-085).
    Octets,
    /// A string that is encoded already, with its coding. It is its own text, and a part
    /// names the coding in `Content-Transfer-Encoding` (OA31-084).
    Encoded(String),
    /// Several values with this delimiter between them, as `style` writes them without
    /// `explode`.
    Joined(char, Joined),
    /// A URL-encoded form inside a field or part (OA32-030).
    Form(Fields),
    /// Parts inside a part (OA32-030). A URL-encoded field cannot name their boundary, so
    /// there it is refused.
    Parts(Box<Parts>),
}
/// What a delimiter stands between.
#[derive(Clone, Debug)]
pub(crate) enum Joined {
    List(Scalar),
    /// Names and values in turn.
    Object(BTreeMap<String, Scalar>),
}

/// One field or part: its content, and what a part says beside it.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub content: Content,
    /// The media types and ranges that a part may have. A URL-encoded field has none.
    pub media: Vec<MediaType>,
    /// The header fields declared for a part without a name (OA32-043). A form ignores them.
    pub headers: Vec<String>,
}
/// With the media type that OpenAPI gives such content by default.
impl From<Content> for Item {
    fn from(content: Content) -> Self {
        let media = match &content {
            Content::Text(_) | Content::Joined(..) => "text/plain",
            Content::Json => "application/json",
            Content::Octets | Content::Encoded(_) => "application/octet-stream",
            Content::Form(_) => "application/x-www-form-urlencoded",
            Content::Parts(parts) => parts.media(),
        };
        Self {
            content,
            media: vec![MediaType::parse(media).expect("a media type")],
            headers: vec![],
        }
    }
}

/// How one member of a form is written.
#[derive(Clone, Debug)]
pub(crate) enum Member {
    One(Item),
    /// A list, as one field or part for each item.
    List(Positions<Item>),
    /// An object under `deepObject`: `name[key]` for each of its members.
    Keyed(BTreeMap<String, Scalar>),
    /// An object under an exploded `form`: each of its members under its own name.
    Spread(BTreeMap<String, Scalar>),
}

/// What stands at each position of a list, by `prefixEncoding` and `itemEncoding` or by
/// `prefixItems` and `items`.
#[derive(Clone, Debug)]
pub(crate) struct Positions<T> {
    pub prefix: Vec<T>,
    pub rest: Option<T>,
}
impl<T> Positions<T> {
    pub fn every(item: T) -> Self {
        Self {
            prefix: vec![],
            rest: Some(item),
        }
    }
    pub fn at(&self, index: usize) -> Option<&T> {
        self.prefix.get(index).or(self.rest.as_ref())
    }
}

/// The fields of a form by the names they are sent under.
#[derive(Clone, Debug)]
pub(crate) struct Fields(BTreeMap<String, Field>);
#[derive(Clone, Debug)]
struct Field {
    member: String,
    /// The member of that member, where an object is written as several fields.
    key: Option<String>,
    list: bool,
    /// One position where it is no list.
    items: Positions<Item>,
}
impl Fields {
    /// Refuses two members that would be sent under one name, since neither could be told
    /// from the other.
    pub fn new(members: impl IntoIterator<Item = (String, Member)>) -> Result<Self, String> {
        let mut fields = BTreeMap::new();
        let mut add = |name: String, field: Field| match fields.insert(name.clone(), field) {
            None => Ok(()),
            Some(_) => Err(format!("two members of the form are sent as {name}")),
        };
        for (member, written) in members {
            let one = |key, item| Field {
                member: member.clone(),
                key,
                list: false,
                items: Positions {
                    prefix: vec![item],
                    rest: None,
                },
            };
            let keyed = |key: String, scalar| one(Some(key), Content::Text(scalar).into());
            match written {
                Member::One(item) => add(member.clone(), one(None, item))?,
                Member::List(items) => add(
                    member.clone(),
                    Field {
                        member,
                        key: None,
                        list: true,
                        items,
                    },
                )?,
                Member::Keyed(keys) => {
                    for (key, scalar) in keys {
                        add(format!("{member}[{key}]"), keyed(key, scalar))?;
                    }
                }
                Member::Spread(keys) => {
                    for (key, scalar) in keys {
                        add(key.clone(), keyed(key, scalar))?;
                    }
                }
            }
        }
        Ok(Self(fields))
    }

    /// The object that a URL-encoded body was written from. A member whose field is not
    /// there is left out.
    pub fn read(&self, body: &[u8], limits: &FormLimits) -> Result<JsonValue, Refused> {
        let mut reading = Reading::start(body, limits)?;
        let text = std::str::from_utf8(body).map_err(|_| no("", "is not UTF-8"))?;
        let value = self.pairs(text, "", &mut reading)?;
        reading.finish(value)
    }

    fn pairs(&self, text: &str, at: &str, reading: &mut Reading<'_>) -> Result<String, Refused> {
        let mut found = Found::new(self, at);
        for pair in text.split('&').filter(|pair| !pair.is_empty()) {
            reading.part()?;
            let (name, raw) = pair.split_once('=').unwrap_or((pair, ""));
            let name =
                plain(name).ok_or_else(|| no(at, "has a name that is no percent-encoded UTF-8"))?;
            let (at, item) = found.field(&name)?;
            let bad = || no(&at, "is no percent-encoded UTF-8");
            // The delimiter is `%7C` (OAS 3.1.2 section 4.8.12.6), so a plain `|` says neither
            // that it is one nor that it is data. The query is read by the same rule.
            if matches!(&item.content, Content::Joined('|', _)) && raw.contains('|') {
                return Err(no(&at, "has a | that is not percent-encoded"));
            }
            let value = if let Content::Joined(',', joined) = &item.content {
                let pieces = raw
                    .split(',')
                    .map(|piece| plain(piece).map(Cow::Owned).ok_or_else(bad));
                joined.read(pieces, &at, reading)?
            } else {
                let text = plain(raw).ok_or_else(bad)?;
                match &item.content {
                    Content::Octets if STANDARD.decode(&text).is_err() => {
                        return Err(no(&at, "is no canonical Base64"));
                    }
                    Content::Octets => scalar(Scalar::String, &text, &at)?,
                    content => content.read(&text, &at, reading)?,
                }
            };
            found.add(&name, value);
        }
        Ok(found.object())
    }
}

/// One name or value of a pair, by the URL Standard, section 5.1.
fn plain(raw: &str) -> Option<String> {
    decoded(&raw.replace('+', " "))
}

/// The fields found so far, each value as JSON text.
pub(crate) struct Found<'f> {
    fields: &'f Fields,
    at: &'f str,
    texts: BTreeMap<&'f str, Vec<String>>,
}
impl<'f> Found<'f> {
    pub fn new(fields: &'f Fields, at: &'f str) -> Self {
        let texts = BTreeMap::new();
        Self { fields, at, texts }
    }
    /// Where the value of the next field of this name stands, and how it is written.
    pub fn field(&self, name: &str) -> Result<(String, &'f Item), Refused> {
        let field = (self.fields.0.get(name))
            .ok_or_else(|| no(self.at, "has a field that is not described"))?;
        let mut at = below(self.at, &field.member);
        if let Some(key) = &field.key {
            at = below(&at, key);
        }
        let before = self.texts.get(name).map_or(0, Vec::len);
        if field.list {
            at = below(&at, &before.to_string());
        }
        match field.items.at(before) {
            Some(item) => Ok((at, item)),
            None if field.list => Err(no(&at, "is past the last position that is described")),
            None => Err(no(&at, "is there twice")),
        }
    }
    /// The value of the field that [`Self::field`] found.
    pub fn add(&mut self, name: &str, value: String) {
        let (name, _) = self.fields.0.get_key_value(name).expect("found before");
        self.texts.entry(name).or_default().push(value);
    }
    pub fn object(self) -> String {
        let (mut members, mut objects) = (Vec::new(), BTreeMap::<_, Vec<_>>::new());
        for (name, mut texts) in self.texts {
            let field = &self.fields.0[name];
            let value = match field.list {
                true => format!("[{}]", texts.join(",")),
                false => texts.pop().expect("found once"),
            };
            match &field.key {
                None => members.push((field.member.clone(), value)),
                Some(key) => {
                    (objects.entry(field.member.clone()).or_default()).push((key.clone(), value))
                }
            }
        }
        members.extend(
            objects
                .into_iter()
                .map(|(name, keys)| (name, object(&keys))),
        );
        object(&members)
    }
}

impl Content {
    /// The JSON text of the value that this text holds. Octets differ between a field and
    /// a part, and each reader handles them itself.
    pub fn read(&self, text: &str, at: &str, reading: &mut Reading<'_>) -> Result<String, Refused> {
        match self {
            Self::Text(kind) => scalar(*kind, text, at),
            Self::Json => reading.json(text.as_bytes(), at),
            Self::Octets | Self::Encoded(_) => scalar(Scalar::String, text, at),
            Self::Joined(delimiter, joined) => {
                let pieces = text.split(*delimiter).map(|piece| Ok(Cow::Borrowed(piece)));
                joined.read(pieces, at, reading)
            }
            Self::Form(fields) => fields.pairs(text, at, reading),
            Self::Parts(_) => Err(no(at, "has no place to name a boundary")),
        }
    }
}

impl Joined {
    fn read<'t>(
        &self,
        mut pieces: impl Iterator<Item = Result<Cow<'t, str>, Refused>>,
        at: &str,
        reading: &Reading<'_>,
    ) -> Result<String, Refused> {
        let value = match self {
            Self::List(kind) => {
                // Written as it is read: a list of the pieces would take far more room than
                // the text that they come from.
                let mut list = String::from("[");
                for piece in pieces {
                    if list.len() > 1 {
                        list.push(',');
                    }
                    list.push_str(&scalar(*kind, &piece?, at)?);
                }
                list.push(']');
                list
            }
            Self::Object(keys) => {
                let mut members = BTreeMap::new();
                while let Some(key) = pieces.next() {
                    let key = key?;
                    let value = pieces
                        .next()
                        .ok_or_else(|| no(at, "has a name without a value"))??;
                    let (key, kind) = keys
                        .get_key_value(&*key)
                        .ok_or_else(|| no(at, "has a member that is not described"))?;
                    let at = below(at, key);
                    let value = scalar(*kind, &value, &at)?;
                    if members.insert(key.clone(), value).is_some() {
                        return Err(no(&at, "is there twice"));
                    }
                }
                object(&members.into_iter().collect::<Vec<_>>())
            }
        };
        reading.joined(value, at)
    }
}

/// What the reading of one body has used of its limits.
pub(crate) struct Reading<'l> {
    pub limits: &'l FormLimits,
    parts: usize,
}
impl<'l> Reading<'l> {
    pub fn start(body: &[u8], limits: &'l FormLimits) -> Result<Self, Refused> {
        if body.len() > limits.value.max_bytes {
            return Err(no("", "is larger than this address takes"));
        }
        Ok(Self { limits, parts: 0 })
    }
    /// One more field or part.
    pub fn part(&mut self) -> Result<(), Refused> {
        self.parts += 1;
        match self.parts > self.limits.parts {
            true => Err(no("", "has more parts than this address takes")),
            false => Ok(()),
        }
    }
    pub fn json(&self, text: &[u8], at: &str) -> Result<String, Refused> {
        let value = JsonValue::parse_with_limits(text, uncounted(self.limits.value))
            .map_err(|why| no(at, &format!("cannot be read as JSON: {why}")))?;
        if value.has_duplicate_names() {
            return Err(no(at, "has a member twice"));
        }
        Ok(value.text().into_owned())
    }
    /// A value that was put together here from one field or part.
    fn joined(&self, value: String, at: &str) -> Result<String, Refused> {
        match JsonValue::parse_with_limits(&value, uncounted(self.limits.value)) {
            Ok(_) => Ok(value),
            Err(_) => Err(no(at, "exceeds the input limits")),
        }
    }
    /// The whole value. Each field or part has been read within the limits, which hold for
    /// what was sent, and the levels and names around them are not the sender's.
    pub fn finish(self, value: String) -> Result<JsonValue, Refused> {
        let mut limits = uncounted(self.limits.value);
        (limits.max_depth, limits.max_nodes) = (usize::MAX, usize::MAX);
        JsonValue::parse_with_limits(value, limits)
            .map_err(|_| no("", "holds more than an input can"))
    }
}
/// The JSON text of the scalar that a text says.
fn scalar(kind: Scalar, text: &str, at: &str) -> Result<String, Refused> {
    (kind.read(text)).ok_or_else(|| no(at, &format!("is no {}", kind.name())))
}

/// A place in the value, as a JSON Pointer. It is made of described names and of indices.
pub(crate) fn below(at: &str, name: &str) -> String {
    format!("{at}/{}", name.replace('~', "~0").replace('/', "~1"))
}
/// The refusal of the whole body for what is wrong at one place in its value.
pub(crate) fn no(at: &str, why: &str) -> Refused {
    let message = match at {
        "" => format!("the body {why}"),
        at => format!("{at} in the body {why}"),
    };
    Refused {
        at: At::Body,
        status: StatusCode::BAD_REQUEST,
        message,
    }
}

#[cfg(test)]
pub(crate) mod tests;
