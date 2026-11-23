//! Form request content: `application/x-www-form-urlencoded` and `multipart/form-data`.
//!
//! Each member of the body object is a field or part named by the member name, in
//! ascending order of the names' UTF-16 code units, a member's own fields or parts in their
//! order. A member whose Encoding Object sets `style`, `explode` or `allowReserved` takes
//! the style branch: it is serialized as a `query` parameter with those fields would be.
//! Each other member takes the media branch: its media type is its Encoding Object's
//! `contentType`, else OAS's default for its property schema, and its content is its value
//! under that media type by the content table. An array member is one field or part per
//! item, and a null member or item contributes nothing.
//!
//! In `application/x-www-form-urlencoded`, a style-branch member's names and values are
//! percent-encoded as in a query. A media-branch member's name and value take the URL
//! Standard's `application/x-www-form-urlencoded` serializer: a space as `+`, ASCII
//! alphanumerics and `*-._` as themselves, every other octet `%HH`, and a line break in a
//! text value sent as `%0D%0A`. A `string` member with `contentEncoding` is its own text.
//!
//! In `multipart/form-data`, each media-branch field is a part carrying its media type,
//! with `filename="blob"` when that media type falls in the content table's last row; the
//! client frames the parts and chooses a boundary that occurs in none of them. A part name
//! that is not ASCII, or holds `"`, `\`, or a control character, and a `string` member with
//! `contentEncoding`, cannot be sent; neither can text in a charset other than UTF-8 or
//! US-ASCII, nor a non-ASCII text part without `charset=utf-8`. A required Encoding header
//! other than `Content-Type` makes the request body unusable.
//!
//! A `contentType` that is not a media type, or holds CR or LF, makes the request body
//! unusable. Not implemented here, and refused before sending: a property schema or Media
//! Type schema reached through `$ref`, a schema of another dialect, `allowReserved`, a
//! style-branch member of `multipart/form-data`, whose part the client gives a
//! `Content-Type` the kinds leave out, and an Encoding header of `multipart/form-data`
//! reached through `$ref`, which may be required.
use crate::media::Media;
use dynamic_openapi_client::exact::{Value, ValueKind};
use openbindings::{JsonKind, JsonRef};

/// How a member's value becomes octets in the media branch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Compact JSON text.
    Json,
    /// A string's text, a number's canonical numeral or a boolean.
    Text,
    /// The octets a canonical Base64 string encodes.
    Octets,
    /// Decided by the value's own JSON type, as the first four rows of OAS's defaults.
    ByValue,
}

/// One media-branch field or part: its media type and its octets.
pub(crate) struct Piece {
    /// The Encoding Object's `contentType` as written, or OAS's default.
    pub media: String,
    pub octets: Vec<u8>,
    /// Whether the media type falls in the content table's last row, whose octets come
    /// from Base64 and whose part carries `filename="blob"`.
    pub binary: bool,
}

/// One `multipart/form-data` field: a member's name and its parts in order. `array` when
/// the member's value is an array whose items are each a part.
pub(crate) struct Field {
    pub name: String,
    pub parts: Vec<Piece>,
    pub array: bool,
}

/// What one member contributes.
enum Contribution {
    /// Media-branch fields or parts; `array` when they are an array's items.
    Media { pieces: Vec<Piece>, array: bool },
    /// Style-branch pairs, each name and value already encoded as in a query.
    Styled(Vec<(String, String)>),
}

/// The `application/x-www-form-urlencoded` content of `body`, or `None` when it cannot be
/// sent here.
pub(crate) fn urlencoded(
    body: JsonRef<'_>,
    schema: Option<&Value>,
    encoding: Option<&Value>,
    number_chars: usize,
) -> Option<String> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (name, contribution) in members(body, schema, encoding, number_chars, false)? {
        match contribution {
            Contribution::Styled(styled) => pairs.extend(styled),
            Contribution::Media { pieces, .. } => {
                let name = serialize(name.as_bytes());
                for piece in pieces {
                    pairs.push((name.clone(), serialize(&piece.octets)));
                }
            }
        }
    }
    let mut text = String::new();
    for (i, (name, value)) in pairs.iter().enumerate() {
        if i > 0 {
            text.push('&');
        }
        text.push_str(name);
        text.push('=');
        text.push_str(value);
    }
    Some(text)
}

/// The `multipart/form-data` fields of `body`, for the client to frame, or `None` when they
/// cannot be sent here. A member that contributes no part is left out.
pub(crate) fn multipart(
    body: JsonRef<'_>,
    schema: Option<&Value>,
    encoding: Option<&Value>,
    number_chars: usize,
) -> Option<Vec<Field>> {
    let mut fields = Vec::new();
    for (name, contribution) in members(body, schema, encoding, number_chars, true)? {
        let Contribution::Media { pieces, array } = contribution else {
            return None;
        };
        if pieces.is_empty() {
            continue;
        }
        if !name
            .bytes()
            .all(|b| (0x20..0x7F).contains(&b) && !matches!(b, b'"' | b'\\'))
        {
            return None;
        }
        for piece in &pieces {
            if !piece.binary && !text_part(&piece.media, &piece.octets)? {
                return None;
            }
        }
        fields.push(Field {
            name: name.to_owned(),
            parts: pieces,
            array,
        });
    }
    Some(fields)
}

/// Whether a part's octets can be sent under its media type when that type falls in the
/// text row: in a `charset` of UTF-8 or US-ASCII, and non-ASCII only under `charset=utf-8`.
/// `Some(true)` for a media type in another row, `None` when the type does not parse.
fn text_part(media: &str, octets: &[u8]) -> Option<bool> {
    let media = Media::parse(media)?;
    if media.row() != crate::media::Row::Text {
        return Some(true);
    }
    Some(match media.parameter("charset") {
        Some("utf-8") => true,
        Some("us-ascii") | None => octets.is_ascii(),
        Some(_) => false,
    })
}

/// The members of a form body in ascending order of their names' UTF-16 code units, each
/// with what it contributes, or `None` when the body cannot be sent here.
fn members<'a>(
    body: JsonRef<'a>,
    schema: Option<&Value>,
    encoding: Option<&Value>,
    number_chars: usize,
    multipart: bool,
) -> Option<Vec<(&'a str, Contribution)>> {
    if schema.is_some_and(|s| s.get("$ref").is_some()) || !encodings_usable(encoding, multipart)? {
        return None;
    }
    let properties = schema.and_then(|s| s.get("properties"));
    let mut members: Vec<_> = body.members()?.collect();
    members.sort_by(|a, b| {
        let (a, b) = (a.name.as_str(), b.name.as_str());
        a.unwrap_or_default()
            .encode_utf16()
            .cmp(b.unwrap_or_default().encode_utf16())
    });
    let mut out = Vec::with_capacity(members.len());
    for member in members {
        let name = member.name.as_str()?;
        let value = member.value;
        if value.kind() == JsonKind::Null {
            continue;
        }
        let encoding = encoding.and_then(|e| e.get(name));
        if styled(encoding.as_ref()) {
            let mut pairs = Vec::new();
            styled_fields(name, value, encoding.as_ref()?, number_chars, &mut pairs)?;
            out.push((name, Contribution::Styled(pairs)));
            continue;
        }
        let property = properties.as_ref().and_then(|p| p.get(name));
        if property.as_ref().is_some_and(|p| p.get("$ref").is_some()) {
            return None;
        }
        // A multipart string member with `contentEncoding` would need a
        // `Content-Transfer-Encoding`, which RFC 7578 deprecates.
        if multipart
            && property_type(property.as_ref()).as_deref() == Some("string")
            && property
                .as_ref()
                .is_some_and(|p| p.get("contentEncoding").is_some())
        {
            return None;
        }
        let declared = match encoding.as_ref().and_then(|e| e.get("contentType")) {
            Some(declared) => {
                let text = declared.as_str()?.trim_matches([' ', '\t']).to_owned();
                let kind = content_type(&text)?;
                Some((text, kind))
            }
            None => None,
        };
        let breaks = !multipart;
        if value.kind() == JsonKind::Array
            && declared
                .as_ref()
                .is_none_or(|(_, kind)| *kind != Kind::Json)
        {
            // One field per item, each with the media type its items schema gives it.
            let items = property.as_ref().and_then(|p| p.get("items"));
            let item_kind = match &declared {
                Some((_, kind)) => *kind,
                None if property_type(property.as_ref()).as_deref() == Some("array") => {
                    default_kind(items.as_ref())
                }
                None => Kind::ByValue,
            };
            let mut pieces = Vec::new();
            for item in value.elements()? {
                if item.kind() == JsonKind::Null {
                    continue;
                }
                pieces.push(piece(
                    item,
                    item_kind,
                    declared.as_ref(),
                    number_chars,
                    breaks,
                )?);
            }
            out.push((
                name,
                Contribution::Media {
                    pieces,
                    array: true,
                },
            ));
            continue;
        }
        let kind = match &declared {
            Some((_, kind)) => *kind,
            None => default_kind(property.as_ref()),
        };
        let one = piece(value, kind, declared.as_ref(), number_chars, breaks)?;
        out.push((
            name,
            Contribution::Media {
                pieces: vec![one],
                array: false,
            },
        ));
    }
    Some(out)
}

/// Whether an Encoding Object puts its member in the style branch.
fn styled(encoding: Option<&Value>) -> bool {
    encoding.is_some_and(|e| {
        e.get("style").is_some() || e.get("explode").is_some() || e.get("allowReserved").is_some()
    })
}

/// Whether every Encoding Object leaves the request body usable, `None` when the encoding
/// map cannot be read. A media-branch `contentType` that is not one or more media types,
/// or holds CR or LF, makes it unusable; in `multipart/form-data` so does a required
/// Encoding header other than `Content-Type`, and this implementation counts one reached
/// through `$ref` among them, since it may be required.
fn encodings_usable(encoding: Option<&Value>, multipart: bool) -> Option<bool> {
    let Some(encoding) = encoding else {
        return Some(true);
    };
    for (_, entry) in encoding.members()? {
        if !styled(Some(&entry))
            && let Some(declared) = entry.get("contentType")
        {
            let text = declared.as_str()?;
            if !text.split(',').all(|media| Media::parse(media).is_some()) {
                return Some(false);
            }
        }
        if multipart && let Some(headers) = entry.get("headers") {
            for (name, header) in headers.members()? {
                if name.eq_ignore_ascii_case("content-type") {
                    continue;
                }
                if header.get("$ref").is_some()
                    || header
                        .get("required")
                        .is_some_and(|r| r.as_bool() != Some(false))
                {
                    return Some(false);
                }
            }
        }
    }
    Some(true)
}

/// A media-branch value's field or part: under `declared`, the member's `contentType` as
/// written with its kind, or else OAS's default for `kind`. `breaks` makes a line break in
/// text CR LF, as `application/x-www-form-urlencoded` sends it.
fn piece(
    value: JsonRef<'_>,
    kind: Kind,
    declared: Option<&(String, Kind)>,
    number_chars: usize,
    breaks: bool,
) -> Option<Piece> {
    let kind = match kind {
        Kind::ByValue => match value.kind() {
            JsonKind::Object | JsonKind::Array => Kind::Json,
            _ => Kind::Text,
        },
        kind => kind,
    };
    let media = match declared {
        Some((text, _)) => text.clone(),
        None => match kind {
            Kind::Json => "application/json",
            Kind::Octets => "application/octet-stream",
            _ => "text/plain",
        }
        .to_owned(),
    };
    Some(Piece {
        media,
        octets: member_octets(value, kind, number_chars, breaks)?,
        binary: kind == Kind::Octets,
    })
}

/// A property schema's one type name, or the one beside `"null"`; `None` for any other
/// type form or none.
fn property_type(property: Option<&Value>) -> Option<String> {
    let declared = property?.get("type")?;
    match declared.kind() {
        ValueKind::String => declared.as_str().map(str::to_owned),
        ValueKind::Array => {
            let names: Vec<String> = declared
                .elements()?
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            match names
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice()
            {
                [one] => Some((*one).to_owned()),
                [a, "null"] | ["null", a] => Some((*a).to_owned()),
                _ => None,
            }
        }
        _ => None,
    }
}

/// OAS's default media type for a member's property schema, by the first row that
/// matches: `object` is JSON; `string` with `contentEncoding` is its own text in this
/// media type; `string`, `number`, `integer` or `boolean` is text; a schema present
/// without `type` is octets; none, or another type form, follows the value. `array` is
/// decided per item by the caller.
fn default_kind(property: Option<&Value>) -> Kind {
    let Some(property) = property else {
        return Kind::ByValue;
    };
    match property_type(Some(property)).as_deref() {
        Some("object") => Kind::Json,
        Some("string" | "number" | "integer" | "boolean") => Kind::Text,
        Some(_) => Kind::ByValue,
        None if property.get("type").is_none() => Kind::Octets,
        None => Kind::ByValue,
    }
}

/// The kind an Encoding Object's `contentType` gives: one concrete media type, by the
/// content table's rows. A list, a range, or text that is not a media type cannot be sent.
fn content_type(declared: &str) -> Option<Kind> {
    if declared.contains(',') {
        return None;
    }
    let media = Media::parse(declared)?;
    if !media.concrete() {
        return None;
    }
    Some(if media.json() {
        Kind::Json
    } else if media.kind() == "multipart" || media.is("application", "x-www-form-urlencoded") {
        return None;
    } else if media.kind() == "text" || media.parameter("charset").is_some() {
        Kind::Text
    } else {
        Kind::Octets
    })
}

/// A media-branch value's octets under a decided `kind`; with `breaks`, a line break in
/// text, CR LF or a CR or LF alone, is made CR LF.
fn member_octets(
    value: JsonRef<'_>,
    kind: Kind,
    number_chars: usize,
    breaks: bool,
) -> Option<Vec<u8>> {
    match kind {
        Kind::Json => Some(compact(value, number_chars)?.into_bytes()),
        Kind::Text => {
            let text = scalar(value, number_chars)?;
            Some(if breaks {
                text.replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\n', "\r\n")
                    .into_bytes()
            } else {
                text.into_bytes()
            })
        }
        Kind::Octets => crate::content::binary(value),
        Kind::ByValue => None,
    }
}

/// A scalar as text: a string's characters, a boolean, or a number's canonical numeral.
fn scalar(value: JsonRef<'_>, number_chars: usize) -> Option<String> {
    match value.kind() {
        JsonKind::String => value.as_str().map(str::to_owned),
        JsonKind::Boolean => Some(value.text().to_owned()),
        JsonKind::Number => {
            crate::number::canonical(value.number_text()?, number_chars).map(|n| n.into_owned())
        }
        _ => None,
    }
}

/// Compact JSON text: no insignificant whitespace, object members in ascending order of
/// their names' UTF-16 code units, strings escaped as RFC 8785 escapes them, and numbers as
/// their canonical numerals.
pub(crate) fn compact(value: JsonRef<'_>, number_chars: usize) -> Option<String> {
    let mut out = String::new();
    write(value, number_chars, &mut out)?;
    Some(out)
}
fn write(value: JsonRef<'_>, number_chars: usize, out: &mut String) -> Option<()> {
    match value.kind() {
        JsonKind::Null | JsonKind::Boolean => out.push_str(value.text()),
        JsonKind::Number => out.push_str(&crate::number::canonical(
            value.number_text()?,
            number_chars,
        )?),
        JsonKind::String => out.push_str(&serde_json_compat::to_string(value.as_str()?).ok()?),
        JsonKind::Array => {
            out.push('[');
            for (i, item) in value.elements()?.enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, number_chars, out)?;
            }
            out.push(']');
        }
        JsonKind::Object => {
            let mut members: Vec<_> = value.members()?.collect();
            members.sort_by(|a, b| {
                let (a, b) = (a.name.as_str(), b.name.as_str());
                a.unwrap_or_default()
                    .encode_utf16()
                    .cmp(b.unwrap_or_default().encode_utf16())
            });
            out.push('{');
            for (i, member) in members.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json_compat::to_string(member.name.as_str()?).ok()?);
                out.push(':');
                write(member.value, number_chars, out)?;
            }
            out.push('}');
        }
    }
    Some(())
}

/// The fields a style-branch member contributes, serialized as a `query` parameter with
/// its Encoding Object's `style` and `explode` would be. `allowReserved` is not
/// implemented here. A nested value, a combination OAS marks `n/a`, and data holding its
/// style's delimiter cannot be sent.
fn styled_fields(
    name: &str,
    value: JsonRef<'_>,
    encoding: &Value,
    number_chars: usize,
    fields: &mut Vec<(String, String)>,
) -> Option<()> {
    if encoding
        .get("allowReserved")
        .is_some_and(|v| v.as_bool() != Some(false))
    {
        return None;
    }
    let style = match encoding.get("style") {
        Some(style) => style.as_str()?.to_owned(),
        None => "form".to_owned(),
    };
    let explode = match encoding.get("explode") {
        Some(explode) => explode.as_bool()?,
        None => style == "form",
    };
    // Undefined values contribute nothing.
    let empty = match value.kind() {
        JsonKind::Array => value.elements()?.next().is_none(),
        JsonKind::Object => value.members()?.next().is_none(),
        _ => false,
    };
    if empty {
        return Some(());
    }
    let encoded = encode(name);
    let items: Option<Vec<String>> = match value.kind() {
        JsonKind::Array => value
            .elements()?
            .map(|item| scalar(item, number_chars))
            .collect(),
        _ => None,
    };
    let members: Option<Vec<(String, String)>> = match value.kind() {
        JsonKind::Object => {
            let mut members: Vec<_> = value.members()?.collect();
            members.sort_by(|a, b| {
                let (a, b) = (a.name.as_str(), b.name.as_str());
                a.unwrap_or_default()
                    .encode_utf16()
                    .cmp(b.unwrap_or_default().encode_utf16())
            });
            members
                .iter()
                .map(|m| Some((m.name.as_str()?.to_owned(), scalar(m.value, number_chars)?)))
                .collect()
        }
        _ => None,
    };
    if matches!(value.kind(), JsonKind::Array) && items.is_none()
        || matches!(value.kind(), JsonKind::Object) && members.is_none()
    {
        return None;
    }
    let join = |parts: &[String], delimiter: &str| {
        parts
            .iter()
            .map(|p| encode(p))
            .collect::<Vec<_>>()
            .join(delimiter)
    };
    let flat = |members: &[(String, String)]| -> Vec<String> {
        members
            .iter()
            .flat_map(|(k, v)| [k.clone(), v.clone()])
            .collect()
    };
    match (style.as_str(), explode) {
        ("form", _) if items.is_none() && members.is_none() => {
            fields.push((encoded, encode(&scalar(value, number_chars)?)));
        }
        ("form", true) => {
            if let Some(items) = items {
                for item in items {
                    fields.push((encoded.clone(), encode(&item)));
                }
            } else {
                for (k, v) in members? {
                    fields.push((encode(&k), encode(&v)));
                }
            }
        }
        ("form", false) => {
            let parts = items.unwrap_or_else(|| flat(&members.unwrap_or_default()));
            fields.push((encoded, join(&parts, ",")));
        }
        (delimited @ ("spaceDelimited" | "pipeDelimited"), false) => {
            let (raw, spelled) = if delimited == "spaceDelimited" {
                (' ', "%20")
            } else {
                ('|', "%7C")
            };
            let parts = match (items, members) {
                (Some(items), _) => items,
                (_, Some(members)) => flat(&members),
                _ => return None,
            };
            if parts.iter().any(|p| p.contains(raw)) {
                return None;
            }
            fields.push((encoded, join(&parts, spelled)));
        }
        ("deepObject", true) => {
            for (k, v) in members? {
                if k.contains(['[', ']']) {
                    return None;
                }
                fields.push((format!("{encoded}%5B{}%5D", encode(&k)), encode(&v)));
            }
        }
        _ => return None,
    }
    Some(())
}

/// Text percent-encoded as query names and values are: every octet outside RFC 3986's
/// unreserved set (section 2.3) in uppercase hexadecimal, so `~` stays and a space is
/// `%20`.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
/// Octets as the URL Standard's `application/x-www-form-urlencoded` serializer writes a
/// name or value (section 5.2): a space as `+`, ASCII alphanumerics and `*-._` as
/// themselves, and every other octet in uppercase hexadecimal.
pub(crate) fn serialize(octets: &[u8]) -> String {
    let mut out = String::with_capacity(octets.len());
    for &b in octets {
        if b.is_ascii_alphanumeric() || b"*-._".contains(&b) {
            out.push(char::from(b));
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
