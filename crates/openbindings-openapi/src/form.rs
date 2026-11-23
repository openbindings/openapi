//! `application/x-www-form-urlencoded` request content.
//!
//! Each member of the body object is a field named by the member name, in ascending order
//! of the names' UTF-16 code units, a member's own fields in their order. A member whose
//! Encoding Object sets `style`, `explode` or `allowReserved` takes the style branch: it is
//! serialized as a `query` parameter with those fields would be. Each other member takes
//! the media branch: its media type is its Encoding Object's `contentType`, else OAS's
//! default for its property schema, and its content is its value under that media type by
//! the content table. A style-branch member's names and values are percent-encoded as in a
//! query. A media-branch member's name and value take the URL Standard's
//! `application/x-www-form-urlencoded` serializer: a space as `+`, ASCII alphanumerics and
//! `*-._` as themselves, every other octet `%HH`, and a line break in a text value sent as
//! `%0D%0A`. A null member or item contributes nothing.
//!
//! Not implemented here, and refused before sending: a property schema or Media Type
//! schema reached through `$ref`, a schema of another dialect, and `allowReserved`.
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

/// The form content of `body`, or `None` when it cannot be sent here.
pub(crate) fn urlencoded(
    body: JsonRef<'_>,
    schema: Option<&Value>,
    encoding: Option<&Value>,
    number_chars: usize,
) -> Option<String> {
    if schema.is_some_and(|s| s.get("$ref").is_some()) {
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
    let mut fields: Vec<(String, String)> = Vec::new();
    for member in members {
        let name = member.name.as_str()?;
        let value = member.value;
        if value.kind() == JsonKind::Null {
            continue;
        }
        let encoding = encoding.and_then(|e| e.get(name));
        let styled = encoding.as_ref().is_some_and(|e| {
            e.get("style").is_some()
                || e.get("explode").is_some()
                || e.get("allowReserved").is_some()
        });
        if styled {
            styled_fields(name, value, encoding.as_ref()?, number_chars, &mut fields)?;
            continue;
        }
        let property = properties.as_ref().and_then(|p| p.get(name));
        if property.as_ref().is_some_and(|p| p.get("$ref").is_some()) {
            return None;
        }
        let content_type = match encoding.as_ref().and_then(|e| e.get("contentType")) {
            Some(declared) => Some(content_type(declared.as_str()?)?),
            None => None,
        };
        let kind = match content_type {
            Some(kind) => kind,
            None => default_kind(property.as_ref()),
        };
        let encoded_name = serialize(name.as_bytes());
        if value.kind() == JsonKind::Array && kind != Kind::Json {
            // One field per item, each with the media type its items schema gives it.
            let items = property.as_ref().and_then(|p| p.get("items"));
            let item_kind = match content_type {
                Some(kind) => kind,
                None if property_type(property.as_ref()).as_deref() == Some("array") => {
                    default_kind(items.as_ref())
                }
                None => Kind::ByValue,
            };
            for item in value.elements()? {
                if item.kind() == JsonKind::Null {
                    continue;
                }
                let octets = member_octets(item, item_kind, number_chars)?;
                fields.push((encoded_name.clone(), serialize(&octets)));
            }
            continue;
        }
        let octets = member_octets(value, kind, number_chars)?;
        fields.push((encoded_name, serialize(&octets)));
    }
    let mut text = String::new();
    for (i, (name, value)) in fields.iter().enumerate() {
        if i > 0 {
            text.push('&');
        }
        text.push_str(name);
        text.push('=');
        text.push_str(value);
    }
    Some(text)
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

/// A media-branch value's octets under `kind`.
fn member_octets(value: JsonRef<'_>, kind: Kind, number_chars: usize) -> Option<Vec<u8>> {
    let kind = match kind {
        Kind::ByValue => match value.kind() {
            JsonKind::Object | JsonKind::Array => Kind::Json,
            _ => Kind::Text,
        },
        kind => kind,
    };
    match kind {
        Kind::Json => Some(compact(value, number_chars)?.into_bytes()),
        Kind::Text => {
            let text = scalar(value, number_chars)?;
            // A line break, CR LF or a CR or LF alone, is sent as CR LF.
            Some(
                text.replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\n', "\r\n")
                    .into_bytes(),
            )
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
