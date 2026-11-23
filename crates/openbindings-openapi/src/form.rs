//! Form request content: `application/x-www-form-urlencoded` and `multipart/form-data`.
//!
//! Each member of the body object is a field or part named by the member name, in
//! ascending order of the names' UTF-16 code units, a member's own fields or parts in their
//! order. A member whose Encoding Object sets `style`, `explode` or `allowReserved` takes
//! the style branch: it is serialized as a `query` parameter with those fields would be.
//! Each other member takes the media branch: its media type is its Encoding Object's
//! `contentType`, else OAS's default for its property schema, and its content is its value
//! under that media type by the content table. An array member is one field or part per
//! item, and a null member or item contributes nothing, whatever its media type.
//!
//! Content is written within the client's request limits as it is built: its octets within
//! `body_bytes`, its fields or parts within `form_parts`, contributing members within
//! `form_fields`, each part's copied name and media type within `form_metadata_bytes`, each
//! multipart part's header lines within `headers`, and JSON members within `depth` levels.
//! Past any of them the body refuses, and nothing past the limit is built.
//!
//! In `application/x-www-form-urlencoded`, a style-branch member's names and values are
//! percent-encoded as in a query. A media-branch member's name and value take the URL
//! Standard's `application/x-www-form-urlencoded` serializer: a space as `+`, ASCII
//! alphanumerics and `*-._` as themselves, every other octet `%HH`, and a line break in a
//! text value sent as `%0D%0A`. A `string` member or item with `contentEncoding`, or one
//! without `type`, is its own text (OA31-085).
//! Text under a declared `charset` other than UTF-8 or US-ASCII cannot be sent, and
//! US-ASCII text holds only ASCII; without a `charset`, text is sent as UTF-8, in either form
//! media type and either branch (OA31-074, ruling R3-7).
//!
//! In `multipart/form-data`, each media-branch field is a part carrying its media type,
//! with `filename="blob"` when that media type falls in the content table's last row; the
//! client frames the parts and chooses a boundary that occurs in none of them. Under OAS's
//! default the client chooses a part's media type itself, so it is given the part's value,
//! and a part whose media type it would choose otherwise than the kinds cannot be sent
//! here (see [`client_media`]). Nor can a media-branch member whose body schema, or whose
//! own part schema, the client cannot read ([`composed`]). Each pair a
//! style-branch member emits is a part carrying its name and the value's octets, with no
//! `Content-Type` and no percent-encoding: the adapter checks and charges the pairs, and the
//! client serializes the member's value into them. A part name that is not ASCII, or holds
//! `"`, `\`, or a control character, and a part whose schema, the member's property schema
//! or, for a member whose value is an array, its `items`, declares `contentEncoding`
//! whatever their `type`, in either branch (OA31-084, rulings R3-10 to R3-12), cannot be
//! sent. A required Encoding header other than `Content-Type` makes the request body
//! unusable.
//!
//! A `contentType` that is not a media type, or holds CR or LF, makes the request body
//! unusable. Not implemented here, and refused before sending: a property, `items` or Media
//! Type schema reached through a reference ([`referenced`]), a schema of another dialect,
//! and an Encoding header of `multipart/form-data` reached through `$ref`, which may be
//! required.
//!
//! Under the 3.0 kind the same rules apply with OAS 3.0.4's differences (OA30-014 to
//! OA30-020): in `multipart/form-data` an Encoding Object's `style`, `explode` and
//! `allowReserved` are ignored, so every member takes the media branch; a member's default
//! media type is keyed on its Schema Object's one `type` name and `format` (`binary` is
//! octets), a schema without `type` following the value; a `string` with `format: byte` is
//! sent as its own text in form-urlencoded content, whatever its `contentType`, and a
//! multipart part whose schema declares `format: byte` cannot be sent (OA30-019, ruling
//! R3-12); and `contentEncoding`, `jsonSchemaDialect` and `$schema` carry no meaning.
use crate::media::{Form, Media};
use dynamic_openapi_client::{
    Limits,
    exact::{Value, ValueKind},
};
use openbindings::{JsonKind, JsonRef};
use std::{borrow::Cow, collections::BTreeSet};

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
struct Piece {
    /// The Encoding Object's `contentType` as written, or OAS's default.
    media: String,
    octets: Vec<u8>,
    /// How the value became the octets: `Json`, `Text` or `Octets`.
    kind: Kind,
}
impl Piece {
    /// Whether the media type falls in the content table's last row, whose octets come
    /// from Base64 and whose part carries `filename="blob"`.
    fn binary(&self) -> bool {
        self.kind == Kind::Octets
    }
}

/// One `multipart/form-data` member: its name and what the client frames for it.
pub(crate) struct Field {
    pub name: String,
    pub content: FieldContent,
}
/// What one `multipart/form-data` member gives the client.
pub(crate) enum FieldContent {
    /// A media-branch member's parts in order, each with its media type. `array` when the
    /// member's value is an array whose items are each a part.
    Parts { parts: Vec<MediaPart>, array: bool },
    /// A style-branch member's value as compact JSON text, its object members in order and
    /// its numbers canonical. The client serializes it by the member's Encoding Object, as
    /// a query would, into parts that carry no `Content-Type` and no percent-encoding
    /// (OA31-077, OA31-082); the adapter has checked the pairs it emits.
    Styled(String),
}
/// One media-branch part of a `multipart/form-data` member: its media type, what the client
/// writes as its content, and whether it carries `filename="blob"`.
pub(crate) struct MediaPart {
    pub media: String,
    pub payload: Payload,
    pub binary: bool,
}
/// What the client writes as a media-branch part's content.
pub(crate) enum Payload {
    /// These octets, as they are: a binary part's, or any part under a declared
    /// `contentType`.
    Octets(Vec<u8>),
    /// This exact value, for a part under OAS's default media type, which the client
    /// chooses from the declarations or, where none decides, from the value's JSON type:
    /// a text part's text as a JSON string, or a JSON part's compact JSON text. Its content
    /// is that text, and its media type the one the adapter chose ([`client_media`]).
    Value(Value),
}

/// How one member is written.
enum Plan {
    /// The style branch, under its Encoding Object.
    Styled(Value),
    /// The media branch: the declared `contentType` as written with its kind, or else OAS's
    /// default kind; for an array value, each item's. Without a declared `contentType`, a
    /// `multipart/form-data` part also carries the schema the client reads for it
    /// ([`client_schema`]), by which it chooses the part's media type.
    Media {
        declared: Option<(String, Kind)>,
        kind: Kind,
        client: Option<Value>,
    },
}

/// The client's request limits, charged as a form body is written: its content octets
/// (`body_bytes`), its fields or parts (`form_parts`) and, in multipart, the names and media
/// types copied for each part (`form_metadata_bytes`) and each part's header lines
/// (`headers`): `Content-Disposition`, and `Content-Type` for a media-branch part. Nothing
/// is built past them.
struct Budget<'l> {
    limits: &'l Limits,
    bytes: usize,
    parts: usize,
    metadata: usize,
    headers: usize,
}
impl<'l> Budget<'l> {
    fn new(limits: &'l Limits) -> Self {
        Self {
            limits,
            bytes: 0,
            parts: 0,
            metadata: 0,
            headers: 0,
        }
    }
    /// The content octets still available.
    fn remaining(&self) -> usize {
        self.limits.body_bytes.saturating_sub(self.bytes)
    }
    fn bytes(&mut self, n: usize) -> Option<()> {
        self.bytes = self
            .bytes
            .checked_add(n)
            .filter(|b| *b <= self.limits.body_bytes)?;
        Some(())
    }
    fn part(&mut self) -> Option<()> {
        self.parts = self
            .parts
            .checked_add(1)
            .filter(|p| *p <= self.limits.form_parts)?;
        Some(())
    }
    fn metadata(&mut self, n: usize) -> Option<()> {
        self.metadata = self
            .metadata
            .checked_add(n)
            .filter(|m| *m <= self.limits.form_metadata_bytes)?;
        Some(())
    }
    /// One multipart part's header lines, which the client writes within `headers`.
    fn headers(&mut self, n: usize) -> Option<()> {
        self.headers = self
            .headers
            .checked_add(n)
            .filter(|h| *h <= self.limits.headers)?;
        Some(())
    }
}

/// `application/x-www-form-urlencoded` content written as it is charged: each field counts
/// against `form_parts`, and each byte against `body_bytes` before it is appended.
struct Urlencoded<'l> {
    text: String,
    budget: Budget<'l>,
}
impl Urlencoded<'_> {
    /// Begin a field: one more field, after a `&` when it is not the first.
    fn field(&mut self) -> Option<()> {
        self.budget.part()?;
        if !self.text.is_empty() {
            self.raw("&")?;
        }
        Some(())
    }
    /// A delimiter or separator, written as it is.
    fn raw(&mut self, text: &str) -> Option<()> {
        self.budget.bytes(text.len())?;
        self.text.push_str(text);
        Some(())
    }
    /// Octets percent-encoded as query names and values are (OA31-064): every octet outside
    /// RFC 3986's unreserved set in uppercase hexadecimal, so `~` stays and a space is `%20`.
    fn encoded(&mut self, octets: &[u8]) -> Option<()> {
        let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
        self.escaped(octets, plain, false)
    }
    /// Octets as the URL Standard's `application/x-www-form-urlencoded` serializer writes a
    /// name or value (section 5.2): a space as `+`, ASCII alphanumerics and `*-._` as
    /// themselves, and every other octet in uppercase hexadecimal.
    fn serialized(&mut self, octets: &[u8]) -> Option<()> {
        let plain = |b: u8| b.is_ascii_alphanumeric() || b"*-._".contains(&b);
        self.escaped(octets, plain, true)
    }
    /// A value's octets under `allowReserved` (OA31-066): RFC 3986's unreserved and reserved
    /// characters as themselves, except `#`, `&`, `+`, `=`, `[`, `]` and `'`, which stay
    /// encoded, valid percent-encoded triples as they are, and every other octet in
    /// uppercase hexadecimal.
    fn reserved(&mut self, octets: &[u8]) -> Option<()> {
        let plain = |b: u8| {
            b.is_ascii_alphanumeric() || b"-._~".contains(&b) || (b":/?@!$()*,;".contains(&b))
        };
        let triple = |i: usize| {
            octets[i] == b'%'
                && octets.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && octets.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
        };
        let mut start = 0;
        let mut i = 0;
        while i < octets.len() {
            if triple(i) {
                self.escaped(&octets[start..i], plain, false)?;
                self.budget.bytes(3)?;
                self.text
                    .push_str(std::str::from_utf8(&octets[i..i + 3]).ok()?);
                i += 3;
                start = i;
            } else {
                i += 1;
            }
        }
        self.escaped(&octets[start..], plain, false)
    }
    fn escaped(&mut self, octets: &[u8], plain: impl Fn(u8) -> bool, plus: bool) -> Option<()> {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let length = octets.iter().fold(0usize, |n, &b| {
            n.saturating_add(if plain(b) || (plus && b == b' ') {
                1
            } else {
                3
            })
        });
        self.budget.bytes(length)?;
        for &b in octets {
            if plain(b) {
                self.text.push(char::from(b));
            } else if plus && b == b' ' {
                self.text.push('+');
            } else {
                self.text.push('%');
                self.text.push(char::from(HEX[usize::from(b >> 4)]));
                self.text.push(char::from(HEX[usize::from(b & 15)]));
            }
        }
        Some(())
    }
}

/// The `application/x-www-form-urlencoded` content of `body`, within the client's request
/// limits, or `None` when it cannot be sent here.
pub(crate) fn urlencoded(body: JsonRef<'_>, form: Form<'_>, limits: &Limits) -> Option<String> {
    let mut out = Urlencoded {
        text: String::new(),
        budget: Budget::new(limits),
    };
    for (name, value, plan) in plan(body, form, limits, false)? {
        match plan {
            Plan::Styled(encoding) => styled_fields(name, value, &encoding, limits, &mut out)?,
            Plan::Media { declared, kind, .. } => {
                for (item, kind) in items(value, kind) {
                    let piece = piece(
                        item,
                        kind,
                        declared.as_ref(),
                        limits,
                        out.budget.remaining(),
                        true,
                    )?;
                    if !text_sendable(&piece) {
                        return None;
                    }
                    out.field()?;
                    out.serialized(name.as_bytes())?;
                    out.raw("=")?;
                    out.serialized(&piece.octets)?;
                }
            }
        }
    }
    Some(out.text)
}

/// The `multipart/form-data` fields of `body`, for the client to frame, within the client's
/// request limits, or `None` when they cannot be sent here. A member that contributes no
/// part is left out.
pub(crate) fn multipart(body: JsonRef<'_>, form: Form<'_>, limits: &Limits) -> Option<Vec<Field>> {
    let mut budget = Budget::new(limits);
    let mut fields = Vec::new();
    for (name, value, plan) in plan(body, form, limits, true)? {
        let (declared, kind, client) = match plan {
            Plan::Media {
                declared,
                kind,
                client,
            } => (declared, kind, client),
            Plan::Styled(encoding) => {
                if let Some(value) = styled_parts(name, value, &encoding, limits, &mut budget)? {
                    fields.push(Field {
                        name: name.to_owned(),
                        content: FieldContent::Styled(value),
                    });
                }
                continue;
            }
        };
        if !part_name(name) {
            return None;
        }
        let mut parts = Vec::new();
        for (item, kind) in items(value, kind) {
            let piece = piece(
                item,
                kind,
                declared.as_ref(),
                limits,
                budget.remaining(),
                false,
            )?;
            if !text_sendable(&piece) || !client_charset(&piece.media) {
                return None;
            }
            budget.part()?;
            // `Content-Disposition` and `Content-Type`.
            budget.headers(2)?;
            budget.bytes(piece.octets.len())?;
            budget.metadata(name.len().saturating_add(piece.media.len()))?;
            let binary = piece.binary();
            let payload = match (&declared, piece.kind) {
                (Some(_), _) | (None, Kind::Octets) => Payload::Octets(piece.octets),
                (None, Kind::Json) => {
                    Payload::Value(Value::parse(&piece.octets, limits.clone()).ok()?)
                }
                (None, _) => {
                    let text = std::str::from_utf8(&piece.octets).ok()?;
                    let json = serde_json_compat::to_string(text).ok()?;
                    Payload::Value(Value::parse(json.as_bytes(), limits.clone()).ok()?)
                }
            };
            // Under OAS's default, the client chooses the part's media type itself; where
            // its choice is not the one the kinds make, the part cannot be sent here.
            if declared.is_none() {
                let given = match &payload {
                    Payload::Octets(_) => None,
                    Payload::Value(value) => Some(value.kind()),
                };
                if client_media(client.as_ref(), given, form.openapi30)
                    != Some(piece.media.as_str())
                {
                    return None;
                }
            }
            parts.push(MediaPart {
                media: piece.media,
                payload,
                binary,
            });
        }
        if parts.is_empty() {
            continue;
        }
        fields.push(Field {
            name: name.to_owned(),
            content: FieldContent::Parts {
                parts,
                array: value.kind() == JsonKind::Array,
            },
        });
    }
    Some(fields)
}

/// Whether the client takes a part, or a `multipart/form-data` body, under this media type:
/// one that names no `charset`, or `charset=utf-8`. The kinds send ASCII text under
/// `charset=us-ascii` (OA31-074), which the client refuses in a part and in a body's media
/// type, so such a part or body waits on the client and is refused here, before any
/// challenge.
pub(crate) fn client_charset(media: &str) -> bool {
    Media::parse(media).is_some_and(|m| m.parameter("charset").is_none_or(|c| c == "utf-8"))
}

/// Whether a part name can be sent: ASCII, with no `"`, `\` or control character (OA31-082).
fn part_name(name: &str) -> bool {
    name.bytes()
        .all(|b| (0x20..0x7F).contains(&b) && !matches!(b, b'"' | b'\\'))
}

/// A style-branch `multipart/form-data` member's value as compact JSON text for the client
/// to serialize, after checking and charging each part its pairs make: its name, `name[key]`
/// for a `deepObject` member, can be sent; and each part counts against `form_parts`, its
/// one header line against `headers`, its content against `body_bytes` and its name against
/// `form_metadata_bytes`. Its content is
/// the value's UTF-8 octets, which a part without `Content-Type` carries in the form's
/// charset (OA31-077, RFC 7578 sections 4.4 and 5.1.2). `Some(None)` when the member emits
/// no pair; `None` when it cannot be sent here.
fn styled_parts(
    name: &str,
    value: JsonRef<'_>,
    encoding: &Value,
    limits: &Limits,
    budget: &mut Budget<'_>,
) -> Option<Option<String>> {
    let mut emitted = false;
    styled_pairs(name, value, encoding, limits, true, |pair| {
        let key = pair.key.unwrap_or_default();
        if !part_name(pair.name) || !part_name(key) {
            return None;
        }
        let delimiters = pair.pieces.len().saturating_sub(1);
        let mut octets = delimiters;
        for (piece, _) in &pair.pieces {
            octets = octets.saturating_add(piece.len());
        }
        let brackets = if pair.key.is_some() { 2 } else { 0 };
        budget.part()?;
        // `Content-Disposition` alone.
        budget.headers(1)?;
        budget.bytes(octets)?;
        budget.metadata(
            pair.name
                .len()
                .saturating_add(key.len())
                .saturating_add(brackets),
        )?;
        emitted = true;
        Some(())
    })?;
    if !emitted {
        return Some(None);
    }
    // The JSON text the client reads is no content itself, and is longer than the content
    // charged above by at most its escapes and punctuation, so it is held to `body_bytes`.
    let text = compact(
        value,
        limits.number_conversion_chars,
        limits.depth,
        limits.body_bytes,
    )?;
    Some(Some(text))
}

/// What a media-branch member contributes in order: an array's items, each with the kind
/// its member gives items, or the value itself. A null member or item contributes nothing.
fn items(value: JsonRef<'_>, kind: Kind) -> impl Iterator<Item = (JsonRef<'_>, Kind)> {
    let array = value.kind() == JsonKind::Array;
    let elements = array
        .then(|| value.elements())
        .flatten()
        .into_iter()
        .flatten();
    let single = (!array).then_some(value).into_iter();
    elements
        .chain(single)
        .filter(|v| v.kind() != JsonKind::Null)
        .map(move |v| (v, kind))
}

/// Whether a media-branch field or part can be sent under its media type when that type
/// falls in the content table's text row: a declared `charset` other than UTF-8 or US-ASCII
/// cannot be, and US-ASCII text holds only ASCII (OA31-074). Without a `charset`, a form
/// member's text is sent as UTF-8 (ruling R3-7): the URL Standard's serializer encodes UTF-8,
/// and RFC 7578 gives a part the form's charset, UTF-8 when nothing names one, in place of
/// RFC 2046's US-ASCII. A media type in another row can be sent; one that does not parse
/// cannot.
fn text_sendable(piece: &Piece) -> bool {
    if piece.binary() {
        return true;
    }
    let Some(media) = Media::parse(&piece.media) else {
        return false;
    };
    if media.row() != crate::media::Row::Text {
        return true;
    }
    match media.parameter("charset") {
        None | Some("utf-8") => true,
        Some("us-ascii") => piece.octets.is_ascii(),
        Some(_) => false,
    }
}

/// The members of a form body in ascending order of their names' UTF-16 code units, each
/// with how it is written, or `None` when the body cannot be sent here: a Media Type schema
/// this implementation does not read, or reaches through `$ref`, an Encoding Object that
/// makes the body unusable, or a member [`member`] cannot plan. Null members contribute
/// nothing; more contributing members than the client's `form_fields` cannot be sent.
fn plan<'a>(
    body: JsonRef<'a>,
    form: Form<'_>,
    limits: &Limits,
    multipart: bool,
) -> Option<Vec<(&'a str, JsonRef<'a>, Plan)>> {
    let (rules, schema, properties) = readable(form, multipart)?;
    let mut members = Vec::new();
    for member in body.members()? {
        if member.value.kind() != JsonKind::Null {
            members.push((member.name.as_str()?, member.value));
        }
    }
    if members.len() > limits.form_fields {
        return None;
    }
    members.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    let mut out = Vec::with_capacity(members.len());
    for (name, value) in members {
        let property = properties.as_ref().and_then(|p| p.get(name));
        let encoding = form.encoding.and_then(|e| e.get(name));
        let plan = member(
            property.as_ref(),
            encoding,
            value.kind() == JsonKind::Array,
            rules,
            || selected(schema, property.as_ref(), rules),
        )?;
        out.push((name, value, plan));
    }
    Some(out)
}

/// The rules a form body is written under, its schema and the schema's `properties`, or
/// `None` when no body can be sent under it: a Media Type schema this implementation does
/// not read, or reaches through a reference ([`referenced`]), or an Encoding Object that
/// makes the body unusable.
fn readable(form: Form<'_>, multipart: bool) -> Option<(Rules, Option<&Value>, Option<Value>)> {
    let rules = Rules {
        multipart,
        openapi30: form.openapi30,
    };
    if form.unreadable
        || form.schema.is_some_and(|s| referenced(s, form.openapi30))
        || !encodings_usable(form.encoding, rules)?
    {
        return None;
    }
    Some((
        rules,
        form.schema,
        form.schema.and_then(|s| s.get("properties")),
    ))
}

/// The schema the client selects for a media-branch member of a `multipart/form-data` body
/// (`property`, its entry in `properties`), from which it chooses the member's default media
/// type: that entry, or else an `additionalProperties` schema; `Some(None)` when it selects
/// none, and `None` when it refuses the member: a body schema it cannot read ([`composed`]),
/// which it reads for every media-branch member, under the 3.1 kind one with
/// `patternProperties` or `unevaluatedProperties`, whose members it does not resolve, an
/// `additionalProperties` that is neither a schema nor a boolean, and a selected schema it
/// cannot read.
fn selected(
    schema: Option<&Value>,
    property: Option<&Value>,
    rules: Rules,
) -> Option<Option<Value>> {
    let Some(schema) = schema else {
        return Some(None);
    };
    if composed(schema) {
        return None;
    }
    if !rules.openapi30
        && (schema
            .get("patternProperties")
            .is_some_and(|p| p.members().is_none_or(|mut m| m.next().is_some()))
            || schema.get("unevaluatedProperties").is_some())
    {
        return None;
    }
    if let Some(property) = property {
        return (!composed(property)).then(|| Some(property.clone()));
    }
    match schema.get("additionalProperties") {
        Some(additional) if additional.kind() == ValueKind::Object => {
            (!composed(&additional)).then_some(Some(additional))
        }
        Some(additional) if additional.kind() != ValueKind::Boolean => None,
        _ => Some(None),
    }
}

/// Whether the client refuses every fact of a schema it reads for a `multipart/form-data`
/// part, the body schema's included: a `false` schema, and one holding `allOf`, `anyOf`,
/// `oneOf`, `not`, `if`, `then` or `else`, whose facts it does not compose. It refuses such a
/// part after any challenge, so the adapter refuses it before one.
fn composed(schema: &Value) -> bool {
    schema.as_bool() == Some(false)
        || ["allOf", "anyOf", "oneOf", "not", "if", "then", "else"]
            .into_iter()
            .any(|keyword| schema.get(keyword).is_some())
}

/// Whether a form's schema is reached through a reference, which this implementation does not
/// read: `$ref`, and under the 3.1 kind `$dynamicRef`, which the client follows too.
fn referenced(schema: &Value, openapi30: bool) -> bool {
    schema.get("$ref").is_some() || (!openapi30 && schema.get("$dynamicRef").is_some())
}

/// How one member is written, from its property schema and Encoding Object, `array` when
/// its value is an array, or `None` when it cannot be sent here with such a value: a
/// property or `items` schema reached through a reference ([`referenced`]), which this
/// implementation does not read, in multipart in either branch; a `contentType` that is a list, a range or a form;
/// in multipart a part whose schema declares a content coding ([`coded`]), the property
/// schema's or, for an array value, its `items`, in either branch (rulings R3-11 and
/// R3-12); and in multipart a media-branch member the
/// client refuses whatever its value: one for which `selected`, the schema the client
/// selects ([`selected`]), is `None`, one whose schema for each part ([`client_schema`]) it
/// cannot read or declares a content coding, and one under OAS's default whose part schema's
/// `type` it does not read.
fn member(
    property: Option<&Value>,
    encoding: Option<Value>,
    array: bool,
    rules: Rules,
    selected: impl FnOnce() -> Option<Option<Value>>,
) -> Option<Plan> {
    let Rules {
        multipart,
        openapi30,
    } = rules;
    // The schema of each part an array member makes: a member whose value is an array,
    // whatever its property schema's `type` (ruling R3-12).
    let array_items = property.filter(|_| array).and_then(|p| p.get("items"));
    // A multipart part whose schema declares a content coding, the member's property schema
    // or an array member's `items` whatever `type` they declare, would need a
    // `Content-Transfer-Encoding`, which RFC 7578 deprecates (OA31-084, OA30-019, ruling
    // R3-10), in either branch (ruling R3-11).
    let coded_part =
        multipart && (coded(property, openapi30) || coded(array_items.as_ref(), openapi30));
    let unread = |schema: Option<&Value>| schema.is_some_and(|s| referenced(s, openapi30));
    if rules.styled(encoding.as_ref()) {
        // A style-branch part's schema is read for its coding alone, so one reached through a
        // reference, which this implementation does not read, cannot be sent in multipart.
        if coded_part || (multipart && (unread(property) || unread(array_items.as_ref()))) {
            return None;
        }
        return Some(Plan::Styled(encoding?));
    }
    if unread(property) {
        return None;
    }
    // The client selects a schema for every media-branch part, whatever its media type.
    let selected = if multipart { selected()? } else { None };
    if coded_part {
        return None;
    }
    // A declared `contentType` applies to the member, and to each item of an array.
    // Otherwise an array's items take the media type its `items` schema gives them under an
    // array property schema, and the property schema's own otherwise.
    let items;
    let governing = if array && rules.property_type(property) == Some("array") {
        items = property.and_then(|p| p.get("items"));
        if unread(items.as_ref()) {
            return None;
        }
        items.as_ref()
    } else {
        property
    };
    // A 3.0 string declaring `format: byte` is Base64 text, which form-urlencoded content
    // sends as its own text, whatever its `contentType` (OA30-020): that row is decided
    // before the `contentType` is read, so a list or range there changes nothing.
    let (declared, kind) = if openapi30 && byte_string(governing) {
        (None, Kind::Text)
    } else {
        let declared = match encoding.as_ref().and_then(|e| e.get("contentType")) {
            Some(declared) => {
                let text = declared.as_str()?.trim_matches([' ', '\t']).to_owned();
                let kind = content_type(&text)?;
                // The client parses a part's declared media type more strictly than the
                // kinds read it, and refuses the part after any challenge.
                if multipart && !Media::parse(&text).is_some_and(|m| m.client_reads()) {
                    return None;
                }
                Some((text, kind))
            }
            None => None,
        };
        let kind = match &declared {
            Some((_, kind)) => *kind,
            None => rules.default_kind(governing),
        };
        (declared, kind)
    };
    // The client reads a schema for each part, which must be one it reads, and refuses a
    // part whose schema declares a content coding, whatever its media type. Under OAS's
    // default it chooses the part's media type from that schema's `type`; whether its choice
    // is the kinds' is decided for each part, by its value ([`client_media`]).
    let client = if multipart {
        let client = client_schema(selected.as_ref(), array, openapi30)?;
        if coded(client.as_ref(), openapi30)
            || (declared.is_none()
                && client
                    .as_ref()
                    .is_some_and(|s| client_types(s, openapi30) == ClientTypes::Unread))
        {
            return None;
        }
        client.filter(|_| declared.is_none())
    } else {
        None
    };
    Some(Plan::Media {
        declared,
        kind,
        client,
    })
}

/// The schema the client reads to choose one part's default media type, from the schema it
/// selects for the member (`selected`): that schema, or for an array value, whose items are
/// each a part, its `items`, whatever its `type`. `Some(None)` when there is none, and the
/// client goes by the value. `None` when the client refuses the parts: under the 3.1 kind
/// an array member with `prefixItems`, whose items it does not type alike, an `items` that
/// is not a schema or that it cannot read ([`composed`]), under the 3.0 kind a schema whose
/// `format` is not a string, which its coding fact reads for every part, and a schema it
/// reaches through a reference, which this implementation does not read.
fn client_schema(selected: Option<&Value>, array: bool, openapi30: bool) -> Option<Option<Value>> {
    let Some(selected) = selected else {
        return Some(None);
    };
    let schema = if array {
        if !openapi30 && selected.get("prefixItems").is_some() {
            return None;
        }
        match selected.get("items") {
            None => return Some(None),
            Some(items) if items.kind() == ValueKind::Object => items,
            Some(items) if !openapi30 && items.kind() == ValueKind::Boolean => items,
            Some(_) => return None,
        }
    } else {
        selected.clone()
    };
    if referenced(&schema, openapi30)
        || composed(&schema)
        || (openapi30 && schema.get("format").is_some_and(|f| f.as_str().is_none()))
    {
        return None;
    }
    Some(Some(schema))
}

/// What a schema's own `type` tells the client of a part's default media type.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClientTypes {
    /// A `type` the client does not read: a name outside JSON Schema's seven, a repeated or
    /// empty list, a list under the 3.0 kind, or `null` under the 3.0 kind.
    Unread,
    /// No `type`, or non-null types in different rows of OAS's default table: the client
    /// goes by what it is given.
    Undecided,
    /// Only `null`, for which the default table has no row.
    Null,
    /// The one row the non-null types share.
    Decided(&'static str),
}

/// What `schema`'s own `type` tells the client of its parts' default media type: `string`,
/// `number`, `integer` and `boolean` are `text/plain`, `object` and `array` are
/// `application/json`, and `null` decides nothing. Under the 3.0 kind `type` is one name,
/// and a `string` whose `format` is `binary` or `byte` is `application/octet-stream`.
fn client_types(schema: &Value, openapi30: bool) -> ClientTypes {
    if openapi30
        && schema
            .get("nullable")
            .is_some_and(|n| n.as_bool().is_none())
    {
        return ClientTypes::Unread;
    }
    let Some(declared) = schema.get("type") else {
        return ClientTypes::Undecided;
    };
    let names: Vec<String> = match (declared.as_str(), declared.elements()) {
        (Some(name), _) => vec![name.to_owned()],
        (None, Some(names)) if !openapi30 => {
            match names.map(|n| n.as_str().map(str::to_owned)).collect() {
                Some(names) => names,
                None => return ClientTypes::Unread,
            }
        }
        _ => return ClientTypes::Unread,
    };
    if names.is_empty() || names.iter().collect::<BTreeSet<_>>().len() != names.len() {
        return ClientTypes::Unread;
    }
    let mut decided = None;
    let mut undecided = false;
    for name in &names {
        let media = match name.as_str() {
            "null" if openapi30 => return ClientTypes::Unread,
            "null" => continue,
            "string" | "number" | "integer" | "boolean" => "text/plain",
            "object" | "array" => "application/json",
            _ => return ClientTypes::Unread,
        };
        undecided |= decided.is_some_and(|previous| previous != media);
        decided = Some(media);
    }
    match decided {
        _ if undecided => ClientTypes::Undecided,
        None => ClientTypes::Null,
        Some(_)
            if openapi30
                && names[0] == "string"
                && matches!(format(schema).as_deref(), Some("binary" | "byte")) =>
        {
            ClientTypes::Decided("application/octet-stream")
        }
        Some(media) => ClientTypes::Decided(media),
    }
}

/// The media type the client gives a part sent under OAS's default, from the schema it reads
/// for the part (`schema`, [`client_schema`]) and what it is given (`given`, the value's
/// JSON type, or `None` for octets): the row the schema's types decide, else by what it is
/// given, octets being `application/octet-stream`, an object or array `application/json`,
/// and any other value `text/plain`. `None` when the client refuses the part.
fn client_media(
    schema: Option<&Value>,
    given: Option<ValueKind>,
    openapi30: bool,
) -> Option<&'static str> {
    let by_value = match given {
        None => "application/octet-stream",
        Some(ValueKind::Object | ValueKind::Array) => "application/json",
        Some(_) => "text/plain",
    };
    match schema.map_or(ClientTypes::Undecided, |s| client_types(s, openapi30)) {
        ClientTypes::Unread | ClientTypes::Null => None,
        ClientTypes::Undecided => Some(by_value),
        ClientTypes::Decided(media) => Some(media),
    }
}

/// How a pull projects one declared member of a form body: as its schema says, or as a
/// Base64 string, or an array of them, because it is sent as the octets that string
/// encodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Projected {
    AsDeclared,
    Base64,
    Base64Items,
}

/// How a pull projects each member a form body's schema declares, by name, or `None` when
/// the body is not one a pull offers. In form-urlencoded content that is a body no value can
/// be sent under ([`plan`] refuses every one), and each declared member is projected by how
/// [`member`] writes it, an array-typed one taking an array and another a value that is not,
/// which it can carry even where an array value would refuse (ruling R3-12). In `multipart/form-data` every
/// declared member must also be one a part can carry, its media type one the client
/// chooses: so every member must plan, a style-branch member must name a combination OAS
/// defines under a part name that can be sent, and a media-branch member's name must be one
/// a part can carry. A multipart schema that declares no `properties` holds only members
/// whose values choose their media types, so the client must select for them a schema it
/// reads ([`selected`]).
pub(crate) fn projected<'f>(form: Form<'f>, multipart: bool) -> Option<Vec<(String, Projected)>> {
    let (rules, schema, properties) = readable(form, multipart)?;
    let declared = match properties.as_ref().map(Value::members) {
        Some(Some(declared)) => declared,
        Some(None) if multipart => return None,
        Some(None) => return Some(Vec::new()),
        None => {
            if multipart {
                let additional = selected(schema, None, rules)?;
                let array = rules.property_type(additional.as_ref()) == Some("array");
                member(None, None, array, rules, || Some(additional))?;
            }
            return Some(Vec::new());
        }
    };
    let mut out = Vec::new();
    for (name, property) in declared {
        let encoding = form.encoding.and_then(|e| e.get(name));
        let array = rules.property_type(Some(&property)) == Some("array");
        let plan = member(Some(&property), encoding, array, rules, || {
            selected(schema, Some(&property), rules)
        });
        let projected = match plan {
            Some(Plan::Styled(encoding)) => {
                if multipart && !(part_name(name) && style_defined(name, &encoding)) {
                    return None;
                }
                Projected::AsDeclared
            }
            Some(Plan::Media { kind, declared, .. }) => {
                if multipart
                    && (!part_name(name)
                        || declared
                            .as_ref()
                            .is_some_and(|(media, _)| !client_charset(media)))
                {
                    return None;
                }
                match kind {
                    Kind::Octets if array => Projected::Base64Items,
                    Kind::Octets => Projected::Base64,
                    _ => Projected::AsDeclared,
                }
            }
            None if multipart => return None,
            None => Projected::AsDeclared,
        };
        out.push((name.to_owned(), projected));
    }
    Some(out)
}

/// Whether a style-branch member's Encoding Object names a combination OAS defines for it
/// (OA31-059): `form` either way, `spaceDelimited` and `pipeDelimited` not exploded, and
/// `deepObject` exploded under a name holding no bracket, its delimiter (OA31-067).
fn style_defined(name: &str, encoding: &Value) -> bool {
    let style = match encoding.get("style") {
        Some(style) => style.as_str().map(str::to_owned),
        None => Some("form".to_owned()),
    };
    let explode = match encoding.get("explode") {
        Some(explode) => explode.as_bool(),
        None => Some(style.as_deref() == Some("form")),
    };
    let reserved = encoding
        .get("allowReserved")
        .is_none_or(|r| r.as_bool().is_some());
    reserved
        && match (style.as_deref(), explode) {
            (Some("form"), Some(_)) => true,
            (Some("spaceDelimited" | "pipeDelimited"), Some(false)) => true,
            (Some("deepObject"), Some(true)) => !name.contains(['[', ']']),
            _ => false,
        }
}

/// Which form rules a body is written under: its media type, and whether it is read under
/// the 3.0 kind.
#[derive(Clone, Copy)]
struct Rules {
    multipart: bool,
    openapi30: bool,
}
impl Rules {
    /// Whether an Encoding Object puts its member in the style branch: it sets `style`,
    /// `explode` or `allowReserved` (OA31-076, OA30-014), except in a 3.0 multipart body,
    /// where all three are ignored and every member takes the media branch (OA30-015).
    fn styled(self, encoding: Option<&Value>) -> bool {
        !(self.openapi30 && self.multipart)
            && encoding.is_some_and(|e| {
                e.get("style").is_some()
                    || e.get("explode").is_some()
                    || e.get("allowReserved").is_some()
            })
    }
    /// A property schema's one type name: under the 3.1 kind one name or one beside
    /// `"null"` (OA31-079); under the 3.0 kind its `type` string when it names one of OAS
    /// 3.0's six types, `nullable` changing nothing (OA30-017). `None` for any other type
    /// form or none.
    fn property_type(self, property: Option<&Value>) -> Option<&'static str> {
        let name = if self.openapi30 {
            property?.get("type")?.as_str().map(str::to_owned)
        } else {
            property_type(property)
        }?;
        [
            "object", "array", "string", "number", "integer", "boolean", "null",
        ]
        .into_iter()
        .find(|known| *known == name && !(self.openapi30 && *known == "null"))
    }
    /// OAS's default media type for a member's property schema, by the first row that
    /// matches, as its kind. Under the 3.1 kind (OA31-078): `object` is JSON; `string` with
    /// `contentEncoding` is its own text in form-urlencoded content, and so is a schema
    /// without `type` declaring `contentEncoding` (OA31-085, ruling R3-10); `string`,
    /// `number`, `integer` or `boolean` is text; any other schema present without `type` is
    /// octets; none, or another type form, follows the value. A multipart part whose schema
    /// declares `contentEncoding` is never written ([`coded`]). Under the 3.0 kind (OA30-016): `object` is
    /// JSON; `string` with `format` `binary` is octets; `string`, `number`, `integer` or
    /// `boolean` is text; none, no `type`, or one naming no other row follows the value.
    /// `array` is decided per item by the caller.
    fn default_kind(self, property: Option<&Value>) -> Kind {
        let Some(property) = property else {
            return Kind::ByValue;
        };
        match self.property_type(Some(property)) {
            Some("object") => Kind::Json,
            Some("string") if self.openapi30 && format(property).as_deref() == Some("binary") => {
                Kind::Octets
            }
            Some("string" | "number" | "integer" | "boolean") => Kind::Text,
            Some(_) => Kind::ByValue,
            None if !self.openapi30 && property.get("type").is_none() => {
                if coded(Some(property), false) {
                    Kind::Text
                } else {
                    Kind::Octets
                }
            }
            None => Kind::ByValue,
        }
    }
}

/// A 3.0 Schema Object's `format`, when it is a string.
fn format(property: &Value) -> Option<String> {
    property
        .get("format")
        .and_then(|f| f.as_str().map(str::to_owned))
}

/// Whether a part's schema declares a content coding, whatever its `type`: `contentEncoding`
/// under the 3.1 kind (OA31-084), `format: byte` under the 3.0 kind (OA30-019). Such a part
/// cannot be sent in `multipart/form-data`.
fn coded(schema: Option<&Value>, openapi30: bool) -> bool {
    schema.is_some_and(|s| {
        if openapi30 {
            format(s).as_deref() == Some("byte")
        } else {
            s.get("contentEncoding").is_some()
        }
    })
}

/// Whether a 3.0 property schema is a string declaring `format: byte` (OA30-019, OA30-020).
fn byte_string(property: Option<&Value>) -> bool {
    property.is_some_and(|p| {
        p.get("type")
            .and_then(|t| t.as_str().map(str::to_owned))
            .as_deref()
            == Some("string")
            && format(p).as_deref() == Some("byte")
    })
}

/// Whether every Encoding Object leaves the request body usable, `None` when the encoding
/// map cannot be read. A media-branch `contentType` that is not one or more media types,
/// or holds CR or LF, makes it unusable; in `multipart/form-data` so does a required
/// Encoding header other than `Content-Type`, and this implementation counts one reached
/// through `$ref` among them, since it may be required.
fn encodings_usable(encoding: Option<&Value>, rules: Rules) -> Option<bool> {
    let multipart = rules.multipart;
    let Some(encoding) = encoding else {
        return Some(true);
    };
    for (_, entry) in encoding.members()? {
        if !rules.styled(Some(&entry))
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
/// written with its kind, or else OAS's default for `kind`. Its octets are at most
/// `remaining`. `breaks` makes a line break in text CR LF, as
/// `application/x-www-form-urlencoded` sends it.
fn piece(
    value: JsonRef<'_>,
    kind: Kind,
    declared: Option<&(String, Kind)>,
    limits: &Limits,
    remaining: usize,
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
    let octets = member_octets(value, kind, limits, remaining, breaks)?;
    (octets.len() <= remaining).then_some(Piece {
        media,
        octets,
        kind,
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

/// A media-branch value's octets under a decided `kind`, at most `remaining` of them; with
/// `breaks`, a line break in text, CR LF or a CR or LF alone, is made CR LF.
fn member_octets(
    value: JsonRef<'_>,
    kind: Kind,
    limits: &Limits,
    remaining: usize,
    breaks: bool,
) -> Option<Vec<u8>> {
    let chars = limits.number_conversion_chars;
    match kind {
        Kind::Json => Some(compact(value, chars, limits.depth, remaining)?.into_bytes()),
        Kind::Text => {
            let text = scalar(value, chars)?;
            let text = if breaks && text.contains(['\r', '\n']) {
                Cow::Owned(
                    text.replace("\r\n", "\n")
                        .replace('\r', "\n")
                        .replace('\n', "\r\n"),
                )
            } else {
                text
            };
            (text.len() <= remaining).then(|| text.into_owned().into_bytes())
        }
        Kind::Octets => crate::content::binary(value, remaining),
        Kind::ByValue => None,
    }
}

/// A scalar as text: a string's characters, a boolean, or a number's canonical numeral.
fn scalar(value: JsonRef<'_>, number_chars: usize) -> Option<Cow<'_, str>> {
    match value.kind() {
        JsonKind::String => value.as_str().map(Cow::Borrowed),
        JsonKind::Boolean => Some(Cow::Borrowed(value.text())),
        JsonKind::Number => crate::number::canonical(value.number_text()?, number_chars),
        _ => None,
    }
}

/// Compact JSON text: no insignificant whitespace, object members in ascending order of
/// their names' UTF-16 code units, strings escaped as RFC 8785 escapes them, and numbers as
/// their canonical numerals. `None` past `depth` nested arrays and objects (the client's
/// `Limits::depth`) or past `limit` bytes of text: nothing is built beyond either.
pub(crate) fn compact(
    value: JsonRef<'_>,
    number_chars: usize,
    depth: usize,
    limit: usize,
) -> Option<String> {
    let mut out = Compact {
        text: String::new(),
        limit,
        number_chars,
    };
    out.write(value, depth)?;
    Some(out.text)
}
/// Compact JSON text written within a byte budget.
struct Compact {
    text: String,
    limit: usize,
    number_chars: usize,
}
impl Compact {
    fn push(&mut self, text: &str) -> Option<()> {
        if self.text.len().checked_add(text.len())? > self.limit {
            return None;
        }
        self.text.push_str(text);
        Some(())
    }
    /// One value, with `depth` more levels of arrays and objects allowed inside it.
    fn write(&mut self, value: JsonRef<'_>, depth: usize) -> Option<()> {
        match value.kind() {
            JsonKind::Null | JsonKind::Boolean => self.push(value.text()),
            JsonKind::Number => {
                let numeral = crate::number::canonical(value.number_text()?, self.number_chars)?;
                self.push(&numeral)
            }
            JsonKind::String => {
                let escaped = serde_json_compat::to_string(value.as_str()?).ok()?;
                self.push(&escaped)
            }
            JsonKind::Array => {
                let depth = depth.checked_sub(1)?;
                self.push("[")?;
                for (i, item) in value.elements()?.enumerate() {
                    if i > 0 {
                        self.push(",")?;
                    }
                    self.write(item, depth)?;
                }
                self.push("]")
            }
            JsonKind::Object => {
                let depth = depth.checked_sub(1)?;
                let mut members: Vec<_> = value.members()?.collect();
                members.sort_by(|a, b| {
                    let (a, b) = (a.name.as_str(), b.name.as_str());
                    a.unwrap_or_default()
                        .encode_utf16()
                        .cmp(b.unwrap_or_default().encode_utf16())
                });
                self.push("{")?;
                for (i, member) in members.iter().enumerate() {
                    if i > 0 {
                        self.push(",")?;
                    }
                    let name = serde_json_compat::to_string(member.name.as_str()?).ok()?;
                    self.push(&name)?;
                    self.push(":")?;
                    self.write(member.value, depth)?;
                }
                self.push("}")
            }
        }
    }
}

/// One name/value pair a style-branch member's serialization emits (OA31-077): its name,
/// with a `deepObject` member's name in brackets after it as `key`, and its value, one
/// scalar's text or several joined by `delimiter`, each piece marked whether it is a value
/// rather than an object member's name, which is always percent-encoded.
struct Pair<'v> {
    name: &'v str,
    key: Option<&'v str>,
    pieces: Vec<(Cow<'v, str>, bool)>,
    delimiter: Delimiter,
    /// Whether `allowReserved` lets reserved characters and valid triples in the value pass
    /// unencoded in a query.
    reserved: bool,
}
/// The delimiter a non-exploded `form`, `spaceDelimited` or `pipeDelimited` value joins its
/// pieces with.
#[derive(Clone, Copy)]
enum Delimiter {
    Comma,
    Space,
    Pipe,
}
impl Delimiter {
    /// The delimiter as data holds it.
    fn raw(self) -> char {
        match self {
            Self::Comma => ',',
            Self::Space => ' ',
            Self::Pipe => '|',
        }
    }
    /// The delimiter as a query writes it: `,` as itself, a space and `|` percent-encoded.
    fn in_query(self) -> &'static str {
        match self {
            Self::Comma => ",",
            Self::Space => "%20",
            Self::Pipe => "%7C",
        }
    }
}

/// The pairs a style-branch member emits, in order, each given to `pair`: serialized as a
/// `query` parameter with its Encoding Object's `style`, `explode` and `allowReserved` would
/// be (OA31-076), an object's members in ascending order of their names' UTF-16 code units
/// and each number its canonical numeral. Undefined values, `[]` and `{}`, emit none. `None`
/// when the member cannot be sent: a nested or null item or member value, a combination OAS
/// marks `n/a` or a value shape it has no row for, and data whose written form holds its
/// style's delimiter's written form (OA31-067): `[` or `]` in a `deepObject` member's name
/// or in an object member's name under it, and, in a joined value, a piece holding its
/// delimiter as written. In `application/x-www-form-urlencoded` a piece is percent-encoded
/// as in a query, so a space under `spaceDelimited` and `|` under `pipeDelimited` are such
/// data, and so, under `allowReserved`, are the delimiter's `%20` or `%7C` triple and, in a
/// `form` value, a `,`. In `multipart/form-data` (`multipart`) nothing is percent-encoded and
/// `allowReserved` does not apply, so any piece holding the delimiter itself, `,` included,
/// is such data, and a triple is not.
fn styled_pairs<'v>(
    name: &'v str,
    value: JsonRef<'v>,
    encoding: &Value,
    limits: &Limits,
    multipart: bool,
    mut pair: impl FnMut(Pair<'v>) -> Option<()>,
) -> Option<()> {
    let chars = limits.number_conversion_chars;
    // `allowReserved` changes only percent-encoding, which a multipart part never has.
    let reserved = match encoding.get("allowReserved") {
        Some(reserved) => reserved.as_bool()? && !multipart,
        None => false,
    };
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
    // An object's members in ascending order of their names' UTF-16 code units.
    let members = match value.kind() {
        JsonKind::Object => {
            let mut members: Vec<_> = value.members()?.collect();
            members.sort_by(|a, b| {
                let (a, b) = (a.name.as_str(), b.name.as_str());
                a.unwrap_or_default()
                    .encode_utf16()
                    .cmp(b.unwrap_or_default().encode_utf16())
            });
            Some(members)
        }
        _ => None,
    };
    let collection = matches!(value.kind(), JsonKind::Array | JsonKind::Object);
    let one = |name: &'v str, key: Option<&'v str>, piece: Cow<'v, str>| Pair {
        name,
        key,
        pieces: vec![(piece, true)],
        delimiter: Delimiter::Comma,
        reserved,
    };
    match (style.as_str(), explode) {
        ("form", _) if !collection => pair(one(name, None, scalar(value, chars)?)),
        ("form", true) if value.kind() == JsonKind::Array => {
            for item in value.elements()? {
                pair(one(name, None, scalar(item, chars)?))?;
            }
            Some(())
        }
        ("form", true) => {
            for member in members? {
                pair(one(
                    member.name.as_str()?,
                    None,
                    scalar(member.value, chars)?,
                ))?;
            }
            Some(())
        }
        (joined @ ("form" | "spaceDelimited" | "pipeDelimited"), false) => {
            let delimiter = match joined {
                "spaceDelimited" => Delimiter::Space,
                "pipeDelimited" => Delimiter::Pipe,
                _ => Delimiter::Comma,
            };
            if !collection {
                return None;
            }
            // An array's items, or an object's names and values in turn, each a scalar's text.
            // In a query's encoding a name is always percent-encoded, so only a value's triple
            // or comma can pass as the delimiter's written form; in a part every piece is
            // written as it is.
            let triple = match delimiter {
                Delimiter::Space => Some(b"20".as_slice()),
                Delimiter::Pipe => Some(b"7C".as_slice()),
                Delimiter::Comma => None,
            };
            let passes = |text: &str| {
                reserved
                    && match triple {
                        Some(hex) => text
                            .as_bytes()
                            .windows(3)
                            .any(|w| w[0] == b'%' && w[1..].eq_ignore_ascii_case(hex)),
                        None => text.contains(','),
                    }
            };
            let raw =
                |text: &str| (multipart || triple.is_some()) && text.contains(delimiter.raw());
            let mut pieces = Vec::new();
            match &members {
                Some(members) => {
                    for member in members {
                        let name = member.name.as_str()?;
                        let value = scalar(member.value, chars)?;
                        if raw(name) || raw(&value) || passes(&value) {
                            return None;
                        }
                        pieces.push((Cow::Borrowed(name), false));
                        pieces.push((value, true));
                    }
                }
                None => {
                    for item in value.elements()? {
                        let item = scalar(item, chars)?;
                        if raw(&item) || passes(&item) {
                            return None;
                        }
                        pieces.push((item, true));
                    }
                }
            }
            pair(Pair {
                name,
                key: None,
                pieces,
                delimiter,
                reserved,
            })
        }
        ("deepObject", true) => {
            if name.contains(['[', ']']) {
                return None;
            }
            for member in members? {
                let key = member.name.as_str()?;
                if key.contains(['[', ']']) {
                    return None;
                }
                pair(one(name, Some(key), scalar(member.value, chars)?))?;
            }
            Some(())
        }
        _ => None,
    }
}

/// The fields a style-branch member contributes to `application/x-www-form-urlencoded`
/// content: each pair it emits, its name and value encoded as in a query (OA31-081), a
/// `deepObject` name's brackets and a joined value's space or `|` delimiter
/// percent-encoded, and under `allowReserved` a value's reserved characters and valid
/// triples passed as OA31-066 says.
fn styled_fields(
    name: &str,
    value: JsonRef<'_>,
    encoding: &Value,
    limits: &Limits,
    out: &mut Urlencoded<'_>,
) -> Option<()> {
    styled_pairs(name, value, encoding, limits, false, |pair| {
        out.field()?;
        out.encoded(pair.name.as_bytes())?;
        if let Some(key) = pair.key {
            out.raw("%5B")?;
            out.encoded(key.as_bytes())?;
            out.raw("%5D")?;
        }
        out.raw("=")?;
        for (i, (piece, value)) in pair.pieces.iter().enumerate() {
            if i > 0 {
                out.raw(pair.delimiter.in_query())?;
            }
            if pair.reserved && *value {
                out.reserved(piece.as_bytes())?;
            } else {
                out.encoded(piece.as_bytes())?;
            }
        }
        Some(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbindings::JsonValue;

    fn form<'a>(schema: Option<&'a Value>, encoding: Option<&'a Value>) -> Form<'a> {
        Form {
            schema,
            unreadable: false,
            encoding,
            openapi30: false,
        }
    }

    #[test]
    fn form_content_is_bounded_before_it_is_built() {
        // A 1 KiB name repeated by 64 items needs 64 KiB of fields; with a 4 KiB body budget
        // the content refuses at the budget, and nothing past it is written.
        let body = JsonValue::parse(format!(
            r#"{{"{}":[{}]}}"#,
            "n".repeat(1024),
            vec!["0"; 64].join(",")
        ))
        .unwrap();
        let limits = |body_bytes: usize, form_parts: usize| Limits {
            body_bytes,
            form_parts,
            ..Limits::default()
        };
        assert!(urlencoded(body.view(), form(None, None), &limits(4096, 1024)).is_none());
        // The same budget for each limit: 64 fields of 1,026 bytes, with the 63 `&`.
        let fits = 64 * 1026 + 63;
        let text = urlencoded(body.view(), form(None, None), &limits(fits, 64)).unwrap();
        assert_eq!(text.len(), fits);
        assert!(urlencoded(body.view(), form(None, None), &limits(fits - 1, 64)).is_none());
        assert!(urlencoded(body.view(), form(None, None), &limits(fits, 63)).is_none());
        // Each exploded style-branch pair counts too.
        let encoding = Value::parse(
            format!(r#"{{"{}":{{"style":"form"}}}}"#, "n".repeat(1024)),
            Limits::default(),
        )
        .unwrap();
        assert!(
            urlencoded(
                body.view(),
                form(None, Some(&encoding)),
                &limits(4096, 1024)
            )
            .is_none()
        );
        assert!(urlencoded(body.view(), form(None, Some(&encoding)), &limits(fits, 64)).is_some());
        // Multipart parts are charged alike, with the name and media type each copies: 64
        // parts of 1,024 + 10 bytes of metadata.
        let metadata = |form_parts, form_metadata_bytes| Limits {
            form_parts,
            form_metadata_bytes,
            ..Limits::default()
        };
        let copied = 64 * (1024 + "text/plain".len());
        let parts = |fields: Vec<Field>| match &fields[0].content {
            FieldContent::Parts { parts, .. } => parts.len(),
            FieldContent::Styled(_) => 0,
        };
        let schema = Value::parse(
            format!(
                r#"{{"type":"object","properties":{{"{}":{{"type":"array","items":{{"type":"integer"}}}}}}}}"#,
                "n".repeat(1024)
            ),
            Limits::default(),
        )
        .unwrap();
        let schema = Some(&schema);
        assert_eq!(
            parts(multipart(body.view(), form(schema, None), &metadata(64, copied)).unwrap()),
            64
        );
        assert!(multipart(body.view(), form(schema, None), &metadata(63, copied)).is_none());
        assert!(multipart(body.view(), form(schema, None), &metadata(64, copied - 1)).is_none());
        // A style-branch member's parts are charged alike, each with the name it carries.
        let styled = 64 * 1024;
        assert!(
            multipart(
                body.view(),
                form(None, Some(&encoding)),
                &metadata(64, styled)
            )
            .is_some_and(|fields| matches!(fields[0].content, FieldContent::Styled(_)))
        );
        assert!(
            multipart(
                body.view(),
                form(None, Some(&encoding)),
                &metadata(63, styled)
            )
            .is_none()
        );
        assert!(
            multipart(
                body.view(),
                form(None, Some(&encoding)),
                &metadata(64, styled - 1)
            )
            .is_none()
        );
        // More contributing members than `form_fields` cannot be sent.
        let wide = JsonValue::parse(r#"{"a":1,"b":2,"c":null}"#).unwrap();
        let fields = |form_fields| Limits {
            form_fields,
            ..Limits::default()
        };
        assert!(urlencoded(wide.view(), form(None, None), &fields(1)).is_none());
        assert_eq!(
            urlencoded(wide.view(), form(None, None), &fields(2)).as_deref(),
            Some("a=1&b=2")
        );
    }

    #[test]
    fn compact_json_is_bounded_in_depth_and_length() {
        let nested = |levels: usize| format!("{}1{}", "[".repeat(levels), "]".repeat(levels));
        for (levels, depth, written) in [(200, 128, false), (128, 128, true), (129, 128, false)] {
            let value = JsonValue::parse(nested(levels)).unwrap();
            assert_eq!(
                compact(value.view(), 256, depth, usize::MAX).is_some(),
                written,
                "{levels} levels at depth {depth}"
            );
        }
        // A number's numeral can be far longer than its text; nothing past the limit is
        // written.
        let value = JsonValue::parse(format!("[{}]", vec!["1e200"; 100].join(","))).unwrap();
        let full = compact(value.view(), 256, 128, usize::MAX).unwrap();
        assert_eq!(full.len(), 2 + 100 * 201 + 99);
        assert_eq!(
            compact(value.view(), 256, 128, full.len()).as_deref(),
            Some(full.as_str())
        );
        assert!(compact(value.view(), 256, 128, full.len() - 1).is_none());
    }
}
