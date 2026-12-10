//! Form request content: `application/x-www-form-urlencoded` and `multipart/form-data`.
//!
//! Each member of the body object is a field or part named by the member name, in
//! ascending order of the names' UTF-16 code units, a member's own fields or parts in their
//! order. A member whose Encoding Object sets `style`, `explode` or `allowReserved` takes
//! the style branch: it is serialized as a `query` parameter with those fields would be.
//! Each other member takes the media branch: its media type is its Encoding Object's
//! `contentType`, a binding's `partMedia` choice for a multipart list or range, or OAS's
//! default for its property schema. Its content is the value under the chosen type by the
//! content table. An array member is one field or part per
//! item, and a null member or item contributes nothing, whatever its media type.
//!
//! Content is written within the client's request limits as it is built: its octets within
//! `body_bytes`, its fields or parts within `form_parts`, contributing members within
//! `form_fields`, each part's copied name and media type within `form_metadata_bytes`, each
//! multipart part's header lines within `headers`, and JSON members within `depth` levels.
//! A multipart body is also charged as the client charges what it frames ([`Charges`]):
//! the boundary lines and part headers within `body_bytes`, a binary part's `filename`
//! within `form_metadata_bytes`, the work of planning, scanning and writing it within
//! `form_work`, and the boundary it chooses within `boundary_attempts`. Past any of them
//! the body refuses, and nothing past the limit is built.
//!
//! In `application/x-www-form-urlencoded`, a style-branch member's names and values are
//! percent-encoded as in a query. A media-branch member's name and value take the URL
//! Standard's `application/x-www-form-urlencoded` serializer: a space as `+`, ASCII
//! alphanumerics and `*-._` as themselves, every other octet `%HH`, and a line break in a
//! text value sent as `%0D%0A`. A member or item whose schema declares `contentEncoding`,
//! whatever its `type`, is its own text even beside a `contentType`, never decoded
//! (OA31-085, ruling R3-13), and so is each item of an array value whose `items` declares
//! `contentEncoding`, whatever the property's `type` (ruling R3-12). An array value's items
//! take their coding from `items` alone: under a property schema that declares
//! `contentEncoding` and `items` that do not, they take the member's media type, octets
//! beside an octet `contentType` or under the default for a coded `string` (Q299).
//! Text under a declared `charset` other than UTF-8 or US-ASCII cannot be sent, and
//! US-ASCII text holds only ASCII. An unlabelled text part uses the multipart form's
//! `_charset_`, if supplied. Otherwise unlabelled form text uses UTF-8 (OA31-074).
//!
//! In `multipart/form-data`, each media-branch field is a part carrying its media type,
//! with `filename="blob"` when that media type falls in the content table's last row; the
//! client frames the parts and chooses a boundary that occurs in none of them. Under OAS's
//! default the client chooses a part's media type itself, so it is given the part's value,
//! and a part whose media type it would choose otherwise than the kinds cannot be sent
//! here (see [`client_media`]). Nor can a media-branch member whose body schema, or whose
//! own part schema, the client cannot read ([`composed`], [`indexed`]). Each pair a
//! style-branch member emits is a part carrying its name and the value's octets, with no
//! `Content-Type` and no percent-encoding: the adapter checks and charges the pairs, and the
//! client serializes the member's value into them. A part name that is not ASCII, or holds
//! `"`, `\`, or a control character, and a part whose schema, the member's property schema
//! or, for a member whose value is an array, its `items`, declares a coding other than `7bit`, `8bit` or `binary`
//! in either branch (OA31-084, rulings R3-10 to R3-12), cannot be
//! sent. Identity-coded parts carry the decoded octets of canonical Base64. A required Encoding header other than `Content-Type` makes the request body
//! unusable.
//!
//! A `contentType` that is not a media type, or holds CR or LF, makes the request body
//! unusable, and so, under the 3.1 kind, does a property schema of another dialect than
//! OAS's own or JSON Schema 2020-12 (OA31-079): one, or its `items`, that is an embedded
//! resource of another, or any of a Media Type schema of another, which the declared key's
//! [`Form`] reports as unreadable, for that rule. [`crate::form_schema`] resolves static
//! references in the Media Type schema, its named properties and their items. Unreadable
//! references and 3.1 dynamic references retain their pre-send refusal. A 3.0 member's
//! unresolved reference affects that member alone (OA30-017). An Encoding header of
//! `multipart/form-data` reached through `$ref` is also refused since it may be required.
//!
//! Under the 3.0 kind the same rules apply with OAS 3.0.4's differences (OA30-014 to
//! OA30-020): in `multipart/form-data` an Encoding Object's `style`, `explode` and
//! `allowReserved` are ignored, so every member takes the media branch; a member's default
//! media type is keyed on its Schema Object's one `type` name and `format` (`binary` and
//! `byte` are octets), a schema without `type` following the value; a member whose schema
//! declares `format: byte`, whatever its `type`, is sent as its own text in form-urlencoded
//! content, whatever its `contentType`, as is each item of an array value whose `items`
//! declares it, whatever the property's `type`, and a multipart part whose schema declares
//! `format: byte` cannot be sent (OA30-019, OA30-020, rulings R3-12 and R3-13), an array
//! value's items again taking their coding from `items` alone; and `contentEncoding`,
//! `jsonSchemaDialect` and `$schema` carry no meaning.
use crate::{Message, RefusalClass};
use crate::{
    content::{Unsendable, ValueProblem, past},
    media::{self, Form, Media},
    stop::quoted,
};
use dynamic_openapi_client::{
    Limits,
    exact::{Value, ValueKind},
    form::{FormField, Part},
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
    Parts {
        parts: Vec<MediaPart>,
        array: bool,
    },
    /// A style-branch member's exact value, read from compact JSON text, its object members
    /// in order and its numbers canonical. The client serializes it by the member's Encoding
    /// Object, as a query would, into parts that carry no `Content-Type` and no
    /// percent-encoding (OA31-077, OA31-082); the adapter has checked the pairs it emits.
    Styled(Value),
    FramedStyle(Vec<(String, String)>),
}
/// One media-branch part of a `multipart/form-data` member: its media type, what the client
/// writes as its content, and whether it carries `filename="blob"`.
pub(crate) struct MediaPart {
    pub media: Option<String>,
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
        /// An identity-coded part in the style branch carries only its disposition.
        style_octets: bool,
        /// The client defaults a 3.1 binary string to text. Frame this form in the adapter.
        frame_binary_string: bool,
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
    /// The limit a charge passed, by its setting and bound, once one has.
    failed: Option<(&'static str, usize)>,
}
impl<'l> Budget<'l> {
    fn new(limits: &'l Limits) -> Self {
        Self {
            limits,
            bytes: 0,
            parts: 0,
            metadata: 0,
            headers: 0,
            failed: None,
        }
    }
    /// The content octets still available.
    fn remaining(&self) -> usize {
        self.limits.body_bytes.saturating_sub(self.bytes)
    }
    /// Charge `n` to `count` within `bound`, noting `setting` when it passes.
    fn charge(
        count: &mut usize,
        n: usize,
        bound: usize,
        setting: &'static str,
        failed: &mut Option<(&'static str, usize)>,
    ) -> Option<()> {
        match count.checked_add(n).filter(|c| *c <= bound) {
            Some(charged) => {
                *count = charged;
                Some(())
            }
            None => {
                failed.get_or_insert((setting, bound));
                None
            }
        }
    }
    fn bytes(&mut self, n: usize) -> Option<()> {
        let bound = self.limits.body_bytes;
        Self::charge(
            &mut self.bytes,
            n,
            bound,
            "limits.body_bytes",
            &mut self.failed,
        )
    }
    fn part(&mut self) -> Option<()> {
        let bound = self.limits.form_parts;
        Self::charge(
            &mut self.parts,
            1,
            bound,
            "limits.form_parts",
            &mut self.failed,
        )
    }
    fn metadata(&mut self, n: usize) -> Option<()> {
        let bound = self.limits.form_metadata_bytes;
        Self::charge(
            &mut self.metadata,
            n,
            bound,
            "limits.form_metadata_bytes",
            &mut self.failed,
        )
    }
    /// One multipart part's header lines, which the client writes within `headers`.
    fn headers(&mut self, n: usize) -> Option<()> {
        let bound = self.limits.headers;
        Self::charge(
            &mut self.headers,
            n,
            bound,
            "limits.headers",
            &mut self.failed,
        )
    }
    /// The reason the limit a charge passed gives, once one has.
    fn passed(&self) -> Option<ValueProblem> {
        self.failed.map(|(setting, bound)| past(setting, bound))
    }
    fn problem(&self) -> ValueProblem {
        self.passed().expect("a failed charge names its setting")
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
/// limits, or why it cannot be sent here.
pub(crate) fn urlencoded(
    body: JsonRef<'_>,
    form: Form<'_>,
    limits: &Limits,
) -> Result<String, Unsendable> {
    let mut out = Urlencoded {
        text: String::new(),
        budget: Budget::new(limits),
    };
    for (name, value, plan) in plan(body, form, limits, false)? {
        let failed = |out: &Urlencoded<'_>, reason: ValueProblem| {
            Unsendable::member(name, out.budget.passed().unwrap_or(reason))
        };
        match plan {
            Plan::Styled(encoding) => {
                styled_fields(name, value, &encoding, limits, &mut out)
                    .map_err(|why| failed(&out, why))?;
            }
            Plan::Media { declared, kind, .. } => {
                for (item, kind) in items(value, kind) {
                    let piece = piece(
                        item,
                        kind,
                        declared.as_ref(),
                        limits,
                        out.budget.remaining(),
                        true,
                    )
                    .map_err(|reason| Unsendable::member(name, reason))?;
                    check_text(&piece, name, false)?;
                    let written = out.field().and_then(|()| {
                        out.serialized(name.as_bytes())?;
                        out.raw("=")?;
                        out.serialized(&piece.octets)
                    });
                    if written.is_none() {
                        return Err(failed(&out, form_work_limit(limits)));
                    }
                }
            }
        }
    }
    Ok(out.text)
}

fn deep_object(encoding: &Value) -> bool {
    encoding
        .get("style")
        .is_some_and(|s| s.as_str() == Some("deepObject"))
}
/// The `multipart/form-data` fields of `body`, for the client or adapter to frame, within the client's
/// request limits as it charges them ([`Charges`]), or why they cannot be sent here. A
/// member that contributes no part is left out. A boundary attempt selects adapter framing.
pub(crate) fn multipart(
    body: JsonRef<'_>,
    form: Form<'_>,
    limits: &Limits,
) -> Result<(Vec<Field>, Option<usize>), Unsendable> {
    let ascii_default = match body.get("_charset_").and_then(|value| value.as_str()) {
        None => false,
        Some(charset) if charset.eq_ignore_ascii_case("utf-8") => false,
        Some(charset) if charset.eq_ignore_ascii_case("us-ascii") => true,
        Some(_) => {
            return Err(Unsendable::member(
                "_charset_",
                "the default charset of a multipart form must be UTF-8 or US-ASCII (OA31-074)",
            )
            .classified(crate::RefusalClass::CannotBeSent));
        }
    };
    let mut budget = Budget::new(limits);
    let mut charges = Charges::default();
    let mut fields = Vec::new();
    let plans = plan(body, form, limits, true)?;
    let adapter_framed = form.adapter_framed
        || (form.binary_format_default
            && plans.iter().any(|(_, _, plan)| {
                matches!(
                    plan,
                    Plan::Media {
                        frame_binary_string: true,
                        ..
                    }
                )
            }));
    for (name, value, plan) in plans {
        let failed = |budget: &Budget<'_>, charges: &Charges, reason: ValueProblem| {
            Unsendable::member(
                name,
                budget
                    .passed()
                    .or_else(|| charges.exceeded(limits))
                    .unwrap_or(reason),
            )
        };
        // The client resolves the Encoding headers once for this field.
        let (headers, resolved) = encoding_headers(form.encoding, name).ok_or_else(|| {
            Unsendable::member(name, "its Encoding Object's headers is not an object")
                .classified(crate::RefusalClass::Unusable)
        })?;
        let (declared, kind, client, style_octets) = match plan {
            Plan::Media {
                declared,
                kind,
                client,
                style_octets,
                ..
            } => (declared, kind, client, style_octets),
            Plan::Styled(encoding) => {
                let styled = styled_parts(
                    name,
                    value,
                    &encoding,
                    limits,
                    &mut budget,
                    &mut charges,
                    ascii_default,
                )
                .map_err(|why| Unsendable::member(name, why))?;
                if let Some(exact) = styled {
                    // The field and its one plan, which reads the headers once.
                    charges.plan = charges.plan.saturating_add(2).saturating_add(headers);
                    charges.resolutions = charges.resolutions.saturating_add(resolved);
                    charges
                        .field(name, limits)
                        .ok_or_else(|| failed(&budget, &charges, form_work_limit(limits)))?;
                    fields.push(Field {
                        name: name.to_owned(),
                        content: if adapter_framed {
                            FieldContent::FramedStyle(
                                framed_style(name, value, &encoding, limits)
                                    .map_err(|why| Unsendable::member(name, why))?,
                            )
                        } else {
                            FieldContent::Styled(exact)
                        },
                    });
                }
                continue;
            }
        };
        if !part_name(name) {
            return Err(Unsendable::member(name, part_name_problem(name)));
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
            )
            .map_err(|reason| Unsendable::member(name, reason))?;
            check_text(&piece, name, ascii_default)?;
            if !piece.binary() && !client_charset(&piece.media) {
                return Err(Unsendable::member(
                    name,
                    "the client writes a part's text only in UTF-8, and its media type names another charset",
                ).classified(crate::RefusalClass::NotSupported));
            }
            let media = (!style_octets).then_some(piece.media.as_str());
            let media_len = media.map_or(0, str::len);
            let binary = !style_octets
                && declared
                    .as_ref()
                    .map_or(piece.binary(), |(_, kind)| *kind == Kind::Octets);
            let filename = if binary { BLOB.len() } else { 0 };
            let charged = budget
                .part()
                // `Content-Disposition` and `Content-Type`.
                .and_then(|()| budget.headers(if style_octets { 1 } else { 2 }))
                .and_then(|()| {
                    budget.bytes(
                        PART_FRAMING
                            .saturating_add(name.len())
                            .saturating_add(if binary { FILENAME_FRAMING } else { 0 })
                            .saturating_add(if style_octets {
                                0
                            } else {
                                CONTENT_TYPE_FRAMING
                            })
                            .saturating_add(media_len)
                            .saturating_add(piece.octets.len()),
                    )
                })
                .and_then(|()| {
                    budget.metadata(
                        name.len()
                            .saturating_add(filename)
                            .saturating_add(media_len),
                    )
                })
                .and_then(|()| charges.part(filename.saturating_add(media_len), limits));
            if charged.is_none() {
                return Err(failed(&budget, &charges, form_work_limit(limits)));
            }
            // Its headers' and content's writes: the disposition and its closing quote,
            // the name, `filename="blob"` in three, the `Content-Type` line in two, the blank
            // line, and the content.
            charges.written(
                4usize
                    .saturating_add(units(name.len()))
                    .saturating_add(if binary { 3 } else { 0 })
                    .saturating_add(units(media_len))
                    .saturating_add(units(piece.octets.len())),
            );
            if let Some(media) = media {
                charges.collide(media.as_bytes(), limits.boundary_attempts);
            }
            charges.collide(&piece.octets, limits.boundary_attempts);
            let taken = |cause: &dynamic_openapi_client::Diagnostic| {
                let problem = if cause.code() == dynamic_openapi_client::diagnostics::Code::Limit {
                    ValueProblem::json_limit(cause, limits)
                } else {
                    ValueProblem::from("its JSON representation cannot be read")
                };
                Unsendable::member(name, problem)
            };
            let payload = match (adapter_framed || declared.is_some(), piece.kind) {
                (true, _) | (false, Kind::Octets) => Payload::Octets(piece.octets),
                (false, Kind::Json) => Payload::Value(
                    Value::parse(&piece.octets, limits.clone()).map_err(|cause| taken(&cause))?,
                ),
                (false, _) => {
                    let json = std::str::from_utf8(&piece.octets)
                        .ok()
                        .and_then(|text| serde_json_compat::to_string(text).ok())
                        .ok_or_else(|| Unsendable::member(name, "its text is not UTF-8"))?;
                    Payload::Value(
                        Value::parse(json.as_bytes(), limits.clone())
                            .map_err(|cause| taken(&cause))?,
                    )
                }
            };
            // Under OAS's default, the client chooses the part's media type itself; where
            // its choice is not the one the kinds make, the part cannot be sent here.
            if declared.is_none() && !adapter_framed {
                let given = match &payload {
                    Payload::Octets(_) => None,
                    Payload::Value(value) => Some(value.kind()),
                };
                if client_media(client.as_ref(), given, form.openapi30)
                    != Some(piece.media.as_str())
                {
                    return Err(Unsendable::member(
                        name,
                        "under OAS's default media type, the client would give its part another media type than the kind does",
                    ).classified(crate::RefusalClass::NotSupported));
                }
            }
            parts.push(MediaPart {
                media: (!style_octets).then_some(piece.media),
                payload,
                binary,
            });
        }
        if parts.is_empty() {
            continue;
        }
        // The client reads a declared `contentType` as written, its spaces and tabs around it
        // included, within `form_metadata_bytes` before it trims it.
        let written = form
            .encoding
            .and_then(|e| e.get(name))
            .and_then(|e| e.get("contentType"))
            .and_then(|t| t.as_str().map(str::len));
        if declared.is_some() && written.is_some_and(|n| n > limits.form_metadata_bytes) {
            return Err(Unsendable::member(
                name,
                past("limits.form_metadata_bytes", limits.form_metadata_bytes),
            ));
        }
        // Every part's header holds the name.
        charges.collide(name.as_bytes(), limits.boundary_attempts);
        let array = value.kind() == JsonKind::Array;
        // The field, then [`client_fields`]' choice: a member that is not an array and makes
        // one part is planned twice, the part as the field's value and again as itself;
        // otherwise each part once. The field's header declarations are read once.
        let units = if !array && parts.len() == 1 {
            4
        } else {
            parts.len().saturating_mul(3)
        };
        charges.plan = charges
            .plan
            .saturating_add(1)
            .saturating_add(units)
            .saturating_add(headers);
        charges.resolutions = charges.resolutions.saturating_add(resolved);
        charges
            .field(name, limits)
            .ok_or_else(|| failed(&budget, &charges, form_work_limit(limits)))?;
        fields.push(Field {
            name: name.to_owned(),
            content: FieldContent::Parts { parts, array },
        });
    }
    if fields.is_empty() {
        return Err(Unsendable::empty_multipart());
    }
    let boundary = budget
        .bytes(CLOSE_FRAMING)
        .and_then(|()| charges.finish(limits))
        .ok_or_else(|| {
            Unsendable::body(
                budget
                    .passed()
                    .or_else(|| charges.exceeded(limits))
                    .unwrap_or_else(|| form_work_limit(limits)),
            )
        })?;
    Ok((fields, adapter_framed.then_some(boundary)))
}

/// Frame checked multipart fields when the adapter must supply the headers and octets.
pub(crate) fn frame_parts(fields: Vec<Field>, attempt: usize) -> (Vec<u8>, String) {
    let boundary = format!("openapi-boundary-{attempt:016x}");
    let mut bytes = Vec::new();
    for field in fields {
        let parts = match field.content {
            FieldContent::Parts { parts, .. } => parts,
            FieldContent::FramedStyle(pairs) => {
                for (name, text) in pairs {
                    bytes.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{text}\r\n").as_bytes());
                }
                continue;
            }
            FieldContent::Styled(_) => unreachable!("composed bodies have preframed style parts"),
        };
        for part in parts {
            let Payload::Octets(octets) = part.payload else {
                unreachable!("the composed form planner serializes each part")
            };
            bytes.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"",
                    field.name,
                )
                .as_bytes(),
            );
            if part.binary {
                bytes.extend_from_slice(b"; filename=\"blob\"");
            }
            if let Some(media) = part.media {
                bytes.extend_from_slice(b"\r\nContent-Type: ");
                bytes.extend_from_slice(media.as_bytes());
            }
            bytes.extend_from_slice(b"\r\n\r\n");
            bytes.extend(octets);
            bytes.extend_from_slice(b"\r\n");
        }
    }
    bytes.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (bytes, boundary)
}

/// Why a part cannot carry a member's name (OA31-082).
const PART_NAME: &str = "its name cannot name a multipart part: it is not ASCII, or holds a quote, a backslash or a control character (OA31-082)";
/// A form writer whose work count overflows still refuses under the work bound.
fn form_work_limit(limits: &Limits) -> ValueProblem {
    past("limits.form_work", limits.form_work)
}
/// The octets the client frames a multipart part with beside its name, media type,
/// filename and content: the delimiter line, `--`, the boundary and CR LF;
/// `Content-Disposition: form-data; name="` and the closing `"`; the blank line's CR LF CR
/// LF; and the CR LF ending the part.
const PART_FRAMING: usize = 2 + BOUNDARY + 2 + 38 + 1 + 4 + 2;
/// The boundary's octets, whichever attempt the client chooses: `openapi-boundary-` and the
/// attempt's 16 lowercase hexadecimal digits.
const BOUNDARY: usize = 33;
/// The filename a binary part carries, and `; filename="` with its closing `"` around it.
const BLOB: &str = "blob";
const FILENAME_FRAMING: usize = 12 + BLOB.len() + 1;
/// CR LF and `Content-Type: ` before a media-branch part's media type.
const CONTENT_TYPE_FRAMING: usize = 16;
/// The close delimiter: `--`, the boundary, `--` and CR LF.
const CLOSE_FRAMING: usize = 2 + BOUNDARY + 4;

/// The units of form work one `put` of `octets` octets costs the client: one for each 4,096
/// octets, none for none.
fn units(octets: usize) -> usize {
    octets.div_ceil(4096)
}

/// The member's Encoding `headers`, read once for the logical field: how many there are,
/// and how many name a field other than `Content-Type`, which the client
/// resolves. `None` when `headers` is not an object.
fn encoding_headers(encoding: Option<&Value>, name: &str) -> Option<(usize, usize)> {
    let Some(headers) = encoding
        .and_then(|e| e.get(name))
        .and_then(|e| e.get("headers"))
    else {
        return Some((0, 0));
    };
    let (mut all, mut resolved) = (0usize, 0usize);
    for (header, _) in headers.members()? {
        all += 1;
        if !header.eq_ignore_ascii_case("content-type") {
            resolved += 1;
        }
    }
    Some((all, resolved))
}

/// What the client charges as it takes, plans and writes a multipart body, beside the
/// content octets, parts, header lines and copied names [`Budget`] holds.
///
/// Its form writer counts units of `form_work`: one for each field; for each plan of a part,
/// one and one for each Encoding header it reads, and for a media-branch part one more and
/// two choosing its media type; for a style-branch member one for each event of its walk and
/// one for each piece it stores. Then for each boundary it tries, one and a scan of every
/// part, and a count and an output pass of the whole body, each `put` of each piece costing
/// one unit for each 4,096 octets ([`units`]). It resolves each Encoding header but
/// `Content-Type` for each plan within `descriptor_work` and `nodes`, and tries the boundaries
/// `openapi-boundary-` and 16 hexadecimal digits in turn, within `boundary_attempts`, taking
/// the first the parts do not hold. On taking the fields it charges, in a budget of its own,
/// one unit for each field, each explicit part and each earlier field it compares a name
/// with, and the field names, filenames and media types within `form_metadata_bytes`.
#[derive(Default)]
struct Charges {
    /// Units planning the fields.
    plan: usize,
    /// Units of one scan of every part for a boundary, beside its own unit.
    scan: usize,
    /// Units of one count or output pass of every part, beside the close delimiter's.
    pass: usize,
    /// Encoding headers resolved.
    resolutions: usize,
    /// Fields and explicit parts taken, and the names, filenames and media types taken.
    fields: usize,
    parts: usize,
    taken: usize,
    /// The boundary attempts whose boundary the parts hold.
    collisions: BTreeSet<u64>,
}
impl Charges {
    /// The units of form work in all, with `failed` boundaries tried before the one chosen.
    fn total(&self, failed: usize) -> Option<usize> {
        let scans = failed
            .checked_add(1)?
            .checked_mul(self.scan.checked_add(1)?)?;
        let passes = self.pass.checked_add(3)?.checked_mul(2)?;
        self.plan.checked_add(scans)?.checked_add(passes)
    }
    /// Whether the work so far, with the first boundary chosen, which no later one makes
    /// cheaper, is within `form_work`, so that nothing is built past it.
    fn within(&self, limits: &Limits) -> Option<()> {
        (self.total(0)? <= limits.form_work && self.taken <= limits.form_metadata_bytes)
            .then_some(())
    }
    /// One field taken, under `name`.
    fn field(&mut self, name: &str, limits: &Limits) -> Option<()> {
        self.fields += 1;
        self.taken = self.taken.saturating_add(name.len());
        self.within(limits)
    }
    /// One explicit part taken, with its filename and media type.
    fn part(&mut self, metadata: usize, limits: &Limits) -> Option<()> {
        self.parts += 1;
        self.taken = self.taken.saturating_add(metadata);
        self.within(limits)
    }
    /// One part written in `units` units: once in each scan, with the CR LF after it, and
    /// once in each pass, with its delimiter line and the CR LF ending it.
    fn written(&mut self, units: usize) {
        self.scan = self.scan.saturating_add(units).saturating_add(1);
        self.pass = self.pass.saturating_add(units).saturating_add(4);
    }
    /// Note each boundary of an attempt below `attempts` that `octets` hold. Two never
    /// overlap, since a boundary's only `o` are its 1st and 10th characters and its digits
    /// hold none, so each found is passed over whole, and the work is linear.
    fn collide(&mut self, octets: &[u8], attempts: usize) {
        const PREFIX: &[u8] = b"openapi-boundary-";
        let mut at = 0;
        while let Some(found) = octets[at..].iter().position(|&b| b == b'o') {
            let start = at + found;
            let candidate = &octets[start..];
            if candidate.len() >= BOUNDARY && candidate.starts_with(PREFIX) {
                let digits = &candidate[PREFIX.len()..BOUNDARY];
                if digits
                    .iter()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                {
                    let attempt = digits.iter().fold(0u64, |n, &d| {
                        let digit = if d.is_ascii_digit() {
                            d - b'0'
                        } else {
                            d - b'a' + 10
                        };
                        (n << 4) | u64::from(digit)
                    });
                    if usize::try_from(attempt).is_ok_and(|a| a < attempts) {
                        self.collisions.insert(attempt);
                    }
                    at = start + BOUNDARY;
                    continue;
                }
            }
            at = start + 1;
        }
    }
    /// The reason the first of the client's limits the charges so far pass gives, if one
    /// is passed: the names, filenames and media types taken, the form work, the Encoding
    /// headers resolved, and the boundaries tried.
    fn exceeded(&self, limits: &Limits) -> Option<ValueProblem> {
        let compared = self.fields.saturating_mul(self.fields.saturating_sub(1)) / 2;
        let taken = self
            .fields
            .saturating_add(compared)
            .saturating_add(self.parts);
        let mut failed = 0usize;
        while self.collisions.contains(&(failed as u64)) {
            failed += 1;
        }
        if self.taken > limits.form_metadata_bytes {
            Some(past(
                "limits.form_metadata_bytes",
                limits.form_metadata_bytes,
            ))
        } else if self.resolutions > limits.nodes && limits.nodes < limits.descriptor_work {
            Some(past("limits.nodes", limits.nodes))
        } else if self.resolutions > limits.descriptor_work {
            Some(past("limits.descriptor_work", limits.descriptor_work))
        } else if failed >= limits.boundary_attempts {
            Some(past("limits.boundary_attempts", limits.boundary_attempts))
        } else if taken > limits.form_work
            || self.total(failed).is_none_or(|t| t > limits.form_work)
        {
            Some(past("limits.form_work", limits.form_work))
        } else {
            None
        }
    }
    /// Whether the client takes and writes the body within its limits: taking the fields,
    /// resolving the headers, choosing a boundary and the form work in all.
    fn finish(&self, limits: &Limits) -> Option<usize> {
        let compared = self.fields.checked_mul(self.fields.saturating_sub(1))? / 2;
        let taken = self.fields.checked_add(compared)?.checked_add(self.parts)?;
        if taken > limits.form_work
            || self.taken > limits.form_metadata_bytes
            || self.resolutions > limits.descriptor_work.min(limits.nodes)
        {
            return None;
        }
        let mut failed = 0u64;
        while self.collisions.contains(&failed) {
            failed += 1;
        }
        let failed = usize::try_from(failed)
            .ok()
            .filter(|failed| *failed < limits.boundary_attempts)?;
        (self.total(failed)? <= limits.form_work).then_some(failed)
    }
}

/// Each media-branch field's parts as the client takes them, none for a style-branch field:
/// a part carries its media type, and a binary one `filename="blob"`; its content is
/// octets, or under OAS's default a value whose media type the client chooses as the
/// adapter did.
pub(crate) fn client_parts(fields: &[Field]) -> Vec<Vec<Part<'_>>> {
    fields
        .iter()
        .map(|field| match &field.content {
            FieldContent::Parts { parts, .. } => parts
                .iter()
                .map(|piece| {
                    let part = match &piece.payload {
                        Payload::Octets(octets) => Part::bytes(octets.as_slice()),
                        Payload::Value(value) => Part::value(value.clone()),
                    }
                    .media_type(
                        piece
                            .media
                            .as_deref()
                            .expect("client media parts carry Content-Type"),
                    );
                    if piece.binary {
                        part.filename(BLOB)
                    } else {
                        part
                    }
                })
                .collect(),
            FieldContent::Styled(_) | FieldContent::FramedStyle(_) => Vec::new(),
        })
        .collect()
}

/// The fields the client takes, with each media-branch field's parts ([`client_parts`]): a
/// style-branch field is its exact value, which the client serializes into parts without
/// `Content-Type`; a member that is not an array and makes one part is that part; and any
/// other is its parts.
pub(crate) fn client_fields<'a>(
    fields: &'a [Field],
    parts: &'a [Vec<Part<'a>>],
) -> impl Iterator<Item = FormField<'a>> + 'a {
    fields
        .iter()
        .zip(parts)
        .map(|(field, parts)| match &field.content {
            FieldContent::FramedStyle(_) => unreachable!("composed bodies are already framed"),
            FieldContent::Styled(value) => FormField::exact(field.name.as_str(), value.clone()),
            FieldContent::Parts { array: false, .. } if parts.len() == 1 => {
                FormField::part(field.name.as_str(), parts[0].clone())
            }
            FieldContent::Parts { .. } => FormField::parts(field.name.as_str(), parts.as_slice()),
        })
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

fn part_name_problem(name: &str) -> ValueProblem {
    if name.bytes().any(|b| !(0x20..0x7f).contains(&b)) {
        ValueProblem::excluded(
            "its part name contains a character outside printable ASCII (OA31-082)",
        )
    } else {
        "its part name holds a quote or backslash (OA31-082)".into()
    }
}

const MULTIPART_ASCII: &str = "it holds non-ASCII text without a charset, and the form's _charset_ sets the default to US-ASCII (OA31-074). Declare charset=utf-8 on the part or use UTF-8 as the form default";

/// A style-branch `multipart/form-data` member's exact value for the client to serialize,
/// after checking and charging each part its pairs make: its name, `name[key]` for a
/// `deepObject` member, can be sent; each part counts against `form_parts`, its one header
/// line against `headers`, its framing and content against `body_bytes` and its name
/// against `form_metadata_bytes`; and the client's work walking the value and writing each
/// part, and the boundaries the part holds, are charged ([`Charges`]). Each piece of a
/// pair's value is charged as it is produced, so nothing past a limit is built. Its content
/// is the value's UTF-8 octets, which a part without `Content-Type` carries in the form's
/// charset (OA31-077, RFC 7578 sections 4.4 and 5.1.2). `Ok(None)` when the member emits
/// no pair. The error identifies a refused part name, charset or client limit when known.
fn styled_parts(
    name: &str,
    value: JsonRef<'_>,
    encoding: &Value,
    limits: &Limits,
    budget: &mut Budget<'_>,
    charges: &mut Charges,
    ascii_default: bool,
) -> Result<Option<Value>, ValueProblem> {
    let attempts = limits.boundary_attempts;
    let deep = encoding
        .get("style")
        .is_some_and(|style| style.as_str() == Some("deepObject"));
    // The walk's events not yet charged: its first, and under `deepObject` one for each
    // 4,096 octets of the name it checks for brackets, charged with the first pair.
    let mut walk = 1usize.saturating_add(if deep { units(name.len()) } else { 0 });
    let mut emitted = false;
    // The part being charged: its emitted name's octets, its pieces so far, the units of its
    // content's writes, and whether the delimiter is checked in each piece.
    let joined = matches!(value.kind(), JsonKind::Array | JsonKind::Object)
        && encoding.get("explode").and_then(|flag| flag.as_bool()) == Some(false);
    let (mut emitted_name, mut pieces, mut written, mut scan_delimiter) =
        (0usize, 0usize, 0usize, false);
    styled_pairs(name, value, encoding, limits, true, |event| {
        match event {
            Emitted::Pair {
                name,
                key,
                delimiter,
                ..
            } => {
                let key_text = key.unwrap_or_default();
                if let Some(invalid) = [name, key_text].into_iter().find(|part| !part_name(part)) {
                    return Err(part_name_problem(invalid));
                }
                let brackets = if key.is_some() { 2 } else { 0 };
                emitted_name = name
                    .len()
                    .saturating_add(key_text.len())
                    .saturating_add(brackets);
                (pieces, written) = (0, 0);
                scan_delimiter = joined || matches!(delimiter, Delimiter::Space | Delimiter::Pipe);
                // `Content-Disposition` alone.
                budget
                    .part()
                    .and_then(|()| budget.headers(1))
                    .and_then(|()| budget.bytes(PART_FRAMING.saturating_add(emitted_name)))
                    .and_then(|()| budget.metadata(emitted_name))
                    .ok_or_else(|| budget.problem())?;
                // Under `deepObject` the walk checks the key for brackets, one event for
                // each 4,096 octets.
                if key.is_some() {
                    walk = walk.saturating_add(units(key_text.len()));
                }
                charges.collide(name.as_bytes(), attempts);
                charges.collide(key_text.as_bytes(), attempts);
            }
            Emitted::Piece(piece, _) => {
                if ascii_default && !piece.is_ascii() {
                    return Err(MULTIPART_ASCII.into());
                }
                // Each piece after the first follows a delimiter, one octet written alone.
                let delimiter = usize::from(pieces > 0);
                budget
                    .bytes(delimiter.saturating_add(piece.len()))
                    .ok_or_else(|| budget.problem())?;
                written = written
                    .saturating_add(delimiter)
                    .saturating_add(units(piece.len()));
                // The walk's events for the piece, which is stored too, and one for each
                // 4,096 octets examined for its delimiter.
                let looked = if scan_delimiter {
                    units(piece.len())
                } else {
                    0
                };
                walk = walk.saturating_add(4).saturating_add(looked);
                pieces += 1;
                charges.collide(piece.as_bytes(), attempts);
                charges.plan = charges.plan.saturating_add(walk);
                walk = 0;
                charges.within(limits).ok_or_else(|| {
                    charges
                        .exceeded(limits)
                        .unwrap_or_else(|| form_work_limit(limits))
                })?;
            }
            Emitted::End => {
                // Its writes: the disposition and its closing quote, the name, the blank
                // line and the content.
                charges.written(
                    3usize
                        .saturating_add(units(emitted_name))
                        .saturating_add(written),
                );
                charges.plan = charges.plan.saturating_add(walk);
                walk = 0;
                emitted = true;
                charges.within(limits).ok_or_else(|| {
                    charges
                        .exceeded(limits)
                        .unwrap_or_else(|| form_work_limit(limits))
                })?;
            }
        }
        Ok(())
    })?;
    if !emitted {
        return Ok(None);
    }
    // The JSON text the client reads is no content itself: the client holds it, as every
    // value it takes, to `document_bytes` and to the call's totals, which the caller sums,
    // not to `body_bytes`, which the content charged above is held to.
    let text = compact(
        value,
        limits.number_conversion_chars,
        limits.depth,
        limits.document_bytes,
    )
    .map_err(|why| match why {
        Unwritten::Depth => past("limits.depth", limits.depth),
        Unwritten::Length => past("limits.document_bytes", limits.document_bytes),
        Unwritten::Numeral => past(
            "limits.number_conversion_chars",
            limits.number_conversion_chars,
        ),
        Unwritten::Undecoded => crate::request::SURROGATE.into(),
    })?;
    Value::parse(text.as_bytes(), limits.clone())
        .map(Some)
        .map_err(|why| ValueProblem::json_limit(&why, limits))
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

/// Whether a member that is not null sends a field or part, or must be planned to be
/// refused: in the style branch (`styled`) every value but `[]` and `{}`, which are undefined
/// and emit no pair ([`styled_pairs`]); in the media branch every value but an array with no
/// item that is not null, since a null item contributes nothing ([`items`]).
fn sends(value: JsonRef<'_>, styled: bool) -> bool {
    match value.kind() {
        JsonKind::Array if styled => value.elements().is_none_or(|mut e| e.next().is_some()),
        JsonKind::Object if styled => value.members().is_none_or(|mut m| m.next().is_some()),
        JsonKind::Array => value
            .elements()
            .is_none_or(|mut e| e.any(|item| item.kind() != JsonKind::Null)),
        _ => true,
    }
}

/// Why a media-branch field or part cannot be sent under its media type when that type
/// falls in the content table's text row: a declared `charset` other than UTF-8 or US-ASCII
/// cannot be, and US-ASCII text holds only ASCII (OA31-074). Without a `charset`, a form
/// member's text is sent as UTF-8 (ruling R3-7): the URL Standard's serializer encodes UTF-8,
/// and RFC 7578 gives a part the form's charset, UTF-8 when nothing names one, in place of
/// RFC 2046's US-ASCII. A media type in another row can be sent; one that does not parse
/// cannot.
fn check_text(piece: &Piece, name: &str, ascii_default: bool) -> Result<(), Unsendable> {
    if piece.binary() {
        return Ok(());
    }
    let media = Media::parse(&piece.media).ok_or_else(|| {
        Unsendable::member(name, "its media type does not parse")
            .classified(crate::RefusalClass::Unusable)
    })?;
    if media.row() != crate::media::Row::Text {
        return Ok(());
    }
    let charset = media.parameter("charset");
    let ascii = piece.octets.is_ascii();
    if ascii_default && charset.is_none() && !ascii {
        return Err(
            Unsendable::member(name, MULTIPART_ASCII).classified(crate::RefusalClass::CannotBeSent)
        );
    }
    crate::content::charset(charset, ascii, true)
        .map_or(Ok(()), |reason| Err(Unsendable::member(name, reason)))
}

/// The members of a form body that send a field or part ([`sends`]), in ascending order of
/// their names' UTF-16 code units, each with how it is written, or why the body cannot be
/// sent here: a body that is not an object, an unreadable Media Type schema, including an
/// unresolved reference, an Encoding Object that makes the body unusable, or a member
/// [`member`] cannot plan. More such members than the client's `form_fields`, which counts
/// each field it takes, cannot be sent; a member that sends nothing is no field and is not
/// planned.
fn plan<'a>(
    body: JsonRef<'a>,
    form: Form<'_>,
    limits: &Limits,
    multipart: bool,
) -> Result<Vec<(&'a str, JsonRef<'a>, Plan)>, Unsendable> {
    let members = body.members().ok_or_else(|| {
        Unsendable::body("a form body is an object, and the body is not one (OA31-073)")
    })?;
    let (rules, schema, properties) = readable(form, multipart).map_err(Unsendable::body)?;
    // Nothing past `form_fields` members that send something is listed.
    let mut sending = Vec::new();
    for member in members {
        if member.value.kind() == JsonKind::Null {
            continue;
        }
        let Some(name) = member.name.as_str() else {
            continue;
        };
        let encoding = form.encoding.and_then(|e| e.get(name));
        let property = properties.as_ref().and_then(|p| p.get(name));
        let styled = rules.styled(encoding.as_ref());
        let array = member.value.kind() == JsonKind::Array;
        let items = property
            .as_ref()
            .filter(|_| array)
            .and_then(|p| p.get("items"));
        let part_schema = if array {
            items.as_ref()
        } else {
            property.as_ref()
        };
        let identity = multipart && !form.openapi30 && styled && identity_part(part_schema);
        if !sends(member.value, styled && !identity) {
            continue;
        }
        if sending.len() == limits.form_fields {
            return Err(Unsendable::body(past(
                "limits.form_fields",
                limits.form_fields,
            )));
        }
        sending.push((name, member.value, encoding, property));
    }
    sending.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    let mut out = Vec::with_capacity(sending.len());
    for (name, value, encoding, property) in sending {
        let conflict = form.conflicts.and_then(|conflicts| conflicts.get(name));
        if let Some(issue) = conflict.and_then(|facts| facts.identity_issue.as_ref()) {
            return Err(Unsendable::member(
                name,
                ValueProblem {
                    message: issue.message.clone(),
                    class: issue.class,
                    limit: None,
                    remedy: Some(Box::new(issue.remedy.clone())),
                },
            ));
        }
        let plan = member(
            property.as_ref(),
            encoding,
            value.kind() == JsonKind::Array,
            rules,
            conflict,
            form.part_media.and_then(|parts| parts.get(name)?.as_str()),
            || selected(schema, property.as_ref(), rules),
        )
        .map_err(|why| {
            let problem = if why.message == PART_MEDIA_REQUIRED.message {
                ValueProblem::from(why).with_remedy(
                    crate::Remedy::binding_data(format!(
                        "/partMedia/{}",
                        crate::request::pointer_token(name)
                    ))
                    .stated(),
                )
            } else {
                part_schema_problem(
                    why,
                    schema,
                    property.as_ref(),
                    value.kind() == JsonKind::Array,
                    rules,
                )
            };
            Unsendable::member(name, problem)
        })?;
        out.push((name, value, plan));
    }
    Ok(out)
}

/// The rules a form body is written under, its schema and the schema's `properties`, or
/// `None` when no body can be sent under it: a Media Type schema this implementation does
/// not read, including an unresolved reference ([`referenced`]), or an Encoding Object that
/// makes the body unusable.
fn readable(
    form: Form<'_>,
    multipart: bool,
) -> Result<(Rules, Option<&Value>, Option<Value>), ValueProblem> {
    let rules = form.rules(multipart);
    if let Some(issue) = form.schema_issue {
        return Err(ValueProblem {
            message: issue.message.clone(),
            class: issue.class,
            limit: None,
            remedy: Some(Box::new(issue.remedy.clone())),
        });
    }
    if let Some(problem) = form.unreadable {
        return Err(problem.into());
    }
    if form.schema.is_some_and(|s| referenced(s, form.openapi30)) {
        return Err(UNRESOLVED.into());
    }
    check_encodings(form.encoding, rules)?;
    Ok((
        rules,
        form.schema,
        form.schema.and_then(|s| s.get("properties")),
    ))
}
/// Why a form body or member cannot be sent here, as a refusal and a pull's report say it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FormProblem {
    message: &'static str,
    class: Option<RefusalClass>,
}
impl FormProblem {
    const fn new(class: RefusalClass, message: &'static str) -> Self {
        Self {
            message,
            class: Some(class),
        }
    }
    pub(crate) fn unresolved(class: Option<RefusalClass>) -> Self {
        Self {
            class,
            ..UNRESOLVED
        }
    }

    pub(crate) fn unread_schema(class: Option<RefusalClass>) -> Self {
        Self {
            class,
            message: "its Media Type schema is one this implementation does not read",
        }
    }
}
impl From<FormProblem> for ValueProblem {
    fn from(why: FormProblem) -> Self {
        Self {
            message: why.message.into(),
            class: why.class,
            limit: None,
            remedy: None,
        }
    }
}
fn part_schema_problem(
    problem: FormProblem,
    schema: Option<&Value>,
    property: Option<&Value>,
    array: bool,
    rules: Rules,
) -> ValueProblem {
    if let Some(declaration) = misplaced_part_dialect(problem, schema, property, array, rules) {
        return ValueProblem {
            message: crate::form_schema::misplaced_dialect_message(&declaration),
            class: Some(RefusalClass::Unusable),
            limit: None,
            remedy: Some(Box::new(
                crate::Remedy::description(declaration.location().pointer).stated(),
            )),
        };
    }
    problem.into()
}

fn misplaced_part_dialect(
    problem: FormProblem,
    schema: Option<&Value>,
    property: Option<&Value>,
    array: bool,
    rules: Rules,
) -> Option<Value> {
    if !rules.openapi30
        && (problem.message == UNINDEXED.message || problem.message == PART_SCHEMA.message)
    {
        let selected = property
            .cloned()
            .or_else(|| schema?.get("additionalProperties"));
        let items = selected
            .as_ref()
            .filter(|_| array)
            .and_then(|property| property.get("items"));
        return selected.iter().chain(items.iter()).find_map(|schema| {
            schema
                .get("$schema")
                .filter(|_| schema.get("$id").is_none())
        });
    }
    None
}
const UNRESOLVED: FormProblem = FormProblem::new(
    RefusalClass::Unusable,
    "its schema holds a reference that does not resolve here",
);
const MALFORMED_ENCODING: FormProblem = FormProblem::new(
    RefusalClass::Unusable,
    "an Encoding Object is not an object (OA31-023)",
);
const MALFORMED_CONTENT_TYPE: FormProblem = FormProblem::new(
    RefusalClass::Unusable,
    "an Encoding Object has a malformed contentType (OA31-078)",
);
const PART_SCHEMA: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the client does not read the schema of each part it makes: an array's prefixItems, an items that is not a schema, a reference that does not resolve, allOf, anyOf, oneOf, not, if, then or else, or under OpenAPI 3.0 a format that is not a string",
);
const PART_TYPE: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the type of each part's schema is one the client does not read to choose a part's media type",
);
const CONTENT_TYPE_LIST: FormProblem = FormProblem::new(
    RefusalClass::Excluded,
    "its Encoding Object declares a contentType list or range (OA31-078, OA31-132)",
);
const NESTED_FORM: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the writer does not support nested form content (OA31-078, OA31-135)",
);
const PART_MEDIA_REQUIRED: FormProblem = FormProblem::new(
    RefusalClass::Excluded,
    "its Encoding Object declares a contentType list or range. Supply a matching partMedia entry for this member (OA31-078, OA31-132)",
);
const CLIENT_MEDIA: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "its Encoding Object's contentType is one the client cannot read as a media type",
);
const STYLE: &str = "its Encoding Object names a style and explode OAS marks n/a, which a part cannot carry (OA31-059)";
const PART_CHARSET: &str =
    "its contentType names a charset other than UTF-8, and the client writes a part only in UTF-8";
const CONFLICTED_DEFAULT: FormProblem = FormProblem::new(
    RefusalClass::CannotBeSent,
    "its schema's type or format constraints give no default media type (OA30-017)",
);

/// The schema the client selects for a media-branch member of a `multipart/form-data` body
/// (`property`, its entry in `properties`), from which it chooses the member's default media
/// type: that entry, or else an `additionalProperties` schema; `Some(None)` when it selects
/// none, and `None` when it refuses the member: a body schema it cannot read ([`composed`]),
/// which it reads for every media-branch member, under the 3.1 kind one with
/// `patternProperties` or `unevaluatedProperties`, whose members it does not resolve, an
/// `additionalProperties` that is neither a schema nor a boolean, and a selected schema it
/// cannot read ([`composed`], [`indexed`]).
fn selected(
    schema: Option<&Value>,
    property: Option<&Value>,
    rules: Rules,
) -> Result<Option<Value>, FormProblem> {
    let Some(schema) = schema else {
        return Ok(None);
    };
    if composed(schema) {
        return Err(BODY_COMPOSED);
    }
    if !indexed(schema, rules.openapi30, true) {
        return Err(UNINDEXED);
    }
    if !rules.openapi30
        && (schema
            .get("patternProperties")
            .is_some_and(|p| p.members().is_none_or(|mut m| m.next().is_some()))
            || schema.get("unevaluatedProperties").is_some())
    {
        return Err(UNRESOLVED_MEMBERS);
    }
    let read = |chosen: Value| {
        if composed(&chosen) {
            Err(MEMBER_COMPOSED)
        } else if !indexed(&chosen, rules.openapi30, false) {
            Err(UNINDEXED)
        } else {
            Ok(Some(chosen))
        }
    };
    if let Some(property) = property {
        return read(property.clone());
    }
    match schema.get("additionalProperties") {
        Some(additional) if additional.kind() == ValueKind::Object => read(additional),
        Some(additional) if additional.kind() != ValueKind::Boolean => Err(UNINDEXED),
        _ => Ok(None),
    }
}
/// Why the client does not read the schema it selects for a part ([`selected`]).
const BODY_COMPOSED: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the client reads the body schema for every part, and it holds allOf, anyOf, oneOf, not, if, then or else, whose facts the client does not compose",
);
const MEMBER_COMPOSED: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "its property schema holds allOf, anyOf, oneOf, not, if, then or else, whose facts the client does not compose for a part's media type",
);
const UNINDEXED: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the client's schema index does not admit the schema it reads for the part: a $schema it does not read, an $id or anchor it does not admit, or a schema that is not one",
);
const UNRESOLVED_MEMBERS: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the body schema has patternProperties or unevaluatedProperties, whose members the client does not resolve for a part",
);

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

/// The dialects the client reads a schema under: JSON Schema 2020-12, OAS 3.1's two and OAS
/// 3.2's. It refuses a fact of a schema of any other.
const CLIENT_DIALECTS: [&str; 6] = [
    "https://json-schema.org/draft/2020-12/schema",
    "https://spec.openapis.org/oas/3.1/dialect/base",
    "https://spec.openapis.org/oas/3.2/dialect/base",
    "https://spec.openapis.org/oas/3.2/dialect/2025-09-17",
    "https://spec.openapis.org/oas/3.1/dialect/2024-11-10",
    "https://spec.openapis.org/oas/3.2/dialect/2026-02-26",
];

/// Whether the client's schema index admits a schema it reads for a `multipart/form-data`
/// part, the Media Type schema (`entry`) included, which it refuses after any challenge
/// otherwise: under the 3.0 kind an object; under the 3.1 kind an object or a boolean, whose
/// `$id`, when present, is a string naming a URI reference with no user information and no
/// fragment, and whose `$anchor` and `$dynamicAnchor` are anchor names. `$schema` may stand
/// only where a resource begins, at the Media Type schema or beside `$id`, and there names a
/// dialect the client reads ([`CLIENT_DIALECTS`]). The client resolves relative identifiers.
pub(super) fn indexed(schema: &Value, openapi30: bool, entry: bool) -> bool {
    match schema.kind() {
        ValueKind::Object => {}
        ValueKind::Boolean => return !openapi30,
        _ => return false,
    }
    if openapi30 {
        return true;
    }
    let named = |id: &str| {
        fluent_uri::UriRef::parse(id).is_ok_and(|uri| {
            uri.authority().is_none_or(|a| a.userinfo().is_none())
                && uri.fragment().is_none_or(|f| f.as_str().is_empty())
        })
    };
    let resource = match schema.get("$id") {
        None => false,
        Some(id) if id.as_str().is_some_and(named) => true,
        Some(_) => return false,
    };
    // An anchor name: a letter or `_`, then letters, digits, `-`, `_` and `.`.
    let anchor = |name: &str| {
        let mut chars = name.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let dialect = schema.get("$schema").is_none_or(|dialect| {
        (entry || resource)
            && dialect
                .as_str()
                .is_some_and(|d| CLIENT_DIALECTS.contains(&d))
    });
    dialect
        && ["$anchor", "$dynamicAnchor"].into_iter().all(|keyword| {
            schema
                .get(keyword)
                .is_none_or(|a| a.as_str().is_some_and(anchor))
        })
}

/// Whether this schema has a reference. Planning only sees one when it could not be resolved.
pub(crate) fn referenced(schema: &Value, openapi30: bool) -> bool {
    schema.get("$ref").is_some() || (!openapi30 && schema.get("$dynamicRef").is_some())
}

/// How one member is written, from its property schema and Encoding Object, `array` when
/// its value is an array, or `None` when it cannot be sent here with such a value: a
/// property or `items` schema retaining an unresolved reference ([`referenced`]), in multipart in either branch (under the 3.1 kind no body
/// with one is planned at all: see [`Form`]); a `contentType` that is a
/// list, a range or a form, except beside a content coding in form-urlencoded content, which
/// sends the member's own text whatever its `contentType` (ruling R3-13);
/// in multipart a part whose schema declares an excluded content coding ([`coded`]), the property
/// schema's or, for an array value, its `items`' alone, in either branch (rulings R3-11 and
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
    conflict: Option<&crate::form_schema::Conflict>,
    chosen_media: Option<&str>,
    selected: impl FnOnce() -> Result<Option<Value>, FormProblem>,
) -> Result<Plan, FormProblem> {
    let Rules {
        multipart,
        openapi30,
        ..
    } = rules;
    // The schema of each part an array member makes: a member whose value is an array,
    // whatever its property schema's `type` (ruling R3-12).
    let array_items = property.filter(|_| array).and_then(|p| p.get("items"));
    // Whether each field or part the member makes declares a content coding: the property
    // schema's own, or for an array value its `items`' alone, whatever `type` either
    // declares, since JSON Schema applies `contentEncoding` to a string and never to an
    // array's items (OA31-084, OA30-019, ruling R3-12, Q299).
    let part_schema = if array {
        array_items.as_ref()
    } else {
        property
    };
    let coded_member = coded(part_schema, openapi30);
    let identity = multipart && !openapi30 && identity_part(part_schema);
    if multipart && coded_member && !identity {
        return Ok(Plan::Media {
            declared: None,
            kind: Kind::Text,
            client: None,
            style_octets: false,
            frame_binary_string: false,
        });
    }
    let unread = |schema: Option<&Value>| schema.is_some_and(|s| referenced(s, openapi30));
    let unresolved = conflict
        .and_then(|facts| facts.unresolved)
        .unwrap_or(UNRESOLVED);
    if rules.styled(encoding.as_ref()) {
        // A style-branch part's schema is read for its coding alone, so one reached through a
        // reference that remains unresolved cannot be sent in multipart.
        if multipart && (unread(property) || unread(array_items.as_ref())) {
            return Err(unresolved);
        }
        if identity {
            return Ok(Plan::Media {
                declared: None,
                kind: Kind::Octets,
                client: None,
                style_octets: true,
                frame_binary_string: false,
            });
        }
        return encoding.map(Plan::Styled).ok_or(MALFORMED_ENCODING);
    }
    if encoding
        .as_ref()
        .and_then(|e| e.get("contentType"))
        .is_none()
        && conflict.is_some_and(|facts| {
            facts.property
                || (array && rules.property_type(property) == Some("array") && facts.items)
        })
    {
        return Err(CONFLICTED_DEFAULT);
    }
    if unread(property) {
        return Err(unresolved);
    }
    // The client selects a schema for every media-branch part, whatever its media type.
    // A declared `contentType` applies to the member, and to each item of an array.
    // Otherwise an array's items take the media type its `items` schema gives them under an
    // array property schema, and the property schema's own otherwise. Items whose schema
    // declares a coding are their own text in form-urlencoded content whatever the
    // property's `type` (OA31-085, OA30-020, ruling R3-12), so their `items` govern them
    // too.
    let governing = if array && (rules.property_type(property) == Some("array") || coded_member) {
        if unread(array_items.as_ref()) {
            return Err(unresolved);
        }
        array_items.as_ref()
    } else {
        property
    };
    // A member or item whose schema declares a content coding, whatever `type` it declares,
    // is encoded text, which form-urlencoded content sends as its own text, even beside a
    // `contentType`, and never decodes (OA31-085, OA30-019, OA30-020, ruling R3-13): that row
    // changes the representation after choosing a concrete type. A range always needs a choice.
    // Multipart identity codings take the octet path below. The items of an array value under a
    // property schema that declares a coding, but whose `items` declares none, are not
    // such items: they take the member's `contentType`, or the default for that property
    // schema ([`Rules::default_kind`]).
    let (declared, kind, binary_string) = if coded_member && !multipart {
        if chosen_media.is_none()
            && let Some(content_type) = encoding.as_ref().and_then(|e| e.get("contentType"))
            && media::list(content_type.as_str().ok_or(MALFORMED_CONTENT_TYPE)?)
                .iter()
                .any(|entry| Media::parse(entry).is_some_and(|media| media.range()))
        {
            return Err(PART_MEDIA_REQUIRED);
        }
        (None, Kind::Text, false)
    } else {
        let declared = match encoding.as_ref().and_then(|e| e.get("contentType")) {
            Some(declared) => {
                let declared = declared.as_str().ok_or(MALFORMED_CONTENT_TYPE)?;
                let types = media::list(declared);
                if chosen_media.is_none() && choice_required(&types, multipart) {
                    return Err(PART_MEDIA_REQUIRED);
                }
                let text = chosen_media.unwrap_or_else(|| {
                    types
                        .first()
                        .copied()
                        .unwrap_or(declared)
                        .trim_matches([' ', '\t'])
                });
                let kind = content_type(text)?;
                // The client parses a part's declared media type more strictly than the
                // kinds read it, and refuses the part after any challenge.
                if multipart && !Media::parse(text).is_some_and(|m| m.client_reads()) {
                    return Err(CLIENT_MEDIA);
                }
                Some((text.to_owned(), kind))
            }
            None => None,
        };
        let (kind, binary_string) = match &declared {
            Some((_, kind)) => (*kind, false),
            None if rules.binary_format_default
                && governing.is_some_and(|s| binary_format(s) && uncoded_string(s)) =>
            {
                (Kind::Octets, true)
            }
            None => (rules.default_kind(governing), false),
        };
        (declared, kind, binary_string)
    };
    if identity {
        // OA31-082 chooses the headers by media. OA31-084 chooses the payload independently.
        let declared = declared.or_else(|| match kind {
            Kind::Octets => None,
            Kind::Json => Some(("application/json".into(), Kind::Json)),
            Kind::Text | Kind::ByValue => Some(("text/plain".into(), Kind::Text)),
        });
        return Ok(Plan::Media {
            declared,
            kind: Kind::Octets,
            client: None,
            style_octets: false,
            frame_binary_string: false,
        });
    }
    // The client reads a schema for each part, which must be one it reads, and refuses a
    // part whose schema declares a content coding, whatever its media type. Under OAS's
    // default it chooses the part's media type from that schema's `type`; whether its choice
    // is the kinds' is decided for each part, by its value ([`client_media`]).
    let client = if multipart {
        let selected = selected()?;
        let client = client_schema(selected.as_ref(), array, openapi30).ok_or(PART_SCHEMA)?;
        if declared.is_none()
            && client
                .as_ref()
                .is_some_and(|s| client_types(s, openapi30) == ClientTypes::Unread)
        {
            return Err(PART_TYPE);
        }
        client.filter(|_| declared.is_none())
    } else {
        None
    };
    Ok(Plan::Media {
        declared,
        kind,
        client,
        style_octets: false,
        frame_binary_string: binary_string,
    })
}

/// The schema the client reads to choose one part's default media type, from the schema it
/// selects for the member (`selected`): that schema, or for an array value, whose items are
/// each a part, its `items`, whatever its `type`. `Some(None)` when there is none, and the
/// client goes by the value. `None` when the client refuses the parts: under the 3.1 kind
/// an array member with `prefixItems`, whose items it does not type alike, an `items` that
/// is not a schema or that it cannot read ([`composed`], [`indexed`]), under the 3.0 kind a schema whose
/// `format` is not a string, which its coding fact reads for every part, and a schema it
/// cannot read because a reference remains unresolved.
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
        || !indexed(&schema, openapi30, false)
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
    Omitted,
    Base64 {
        nullable: bool,
    },
    Base64Items {
        nullable: bool,
        nullable_items: bool,
    },
}

/// Whether the resolved body schema rules out the object OA31-073 needs.
pub(crate) fn excludes_object(form: Form<'_>) -> bool {
    let Some(schema) = form.schema else {
        return false;
    };
    if !form.openapi30
        && (schema.as_bool() == Some(false)
            || schema
                .get("const")
                .is_some_and(|v| v.kind() != ValueKind::Object))
    {
        return true;
    }
    if schema.get("enum").is_some_and(|v| {
        v.elements().is_some_and(|mut items| {
            items.len() > 0 && items.all(|v| v.kind() != ValueKind::Object)
        })
    }) {
        return true;
    }
    let Some(ty) = schema.get("type") else {
        return false;
    };
    let non_object = |v: &Value| {
        matches!(
            v.as_str(),
            Some("string" | "array" | "integer" | "number" | "boolean" | "null")
        )
    };
    non_object(&ty)
        || !form.openapi30
            && ty
                .elements()
                .is_some_and(|mut types| types.len() > 0 && types.all(|t| non_object(&t)))
}
/// How a pull projects each member a form body's schema declares, by name, or `None` when
/// the body is not one a pull offers. In form-urlencoded content that is a body no value can
/// be sent under ([`plan`] refuses every one), and each declared member is projected by how
/// [`member`] writes it, an array-typed one taking an array and another a value that is not,
/// which it can carry even where an array value would refuse (ruling R3-12). In `multipart/form-data` every
/// declared member must also be one a part can carry, its media type one the client
/// chooses: so every member must plan, a style-branch member must name a combination OAS
/// defines under a part name that can be sent, and a media-branch member's name must be one
/// a part can carry. A multipart schema that declares no member, with no `properties` or
/// an empty one, holds only members whose values choose their media types, so the client
/// must select for them a schema it reads ([`selected`]), or every member is refused.
pub(crate) fn projected(form: Form<'_>, multipart: bool) -> Option<FormProjection> {
    projection(form, multipart).ok()
}

#[derive(Default)]
pub(crate) struct FormProjection {
    pub transfer: Vec<(String, String)>,
    pub members: Vec<(String, Projected)>,
    /// String schemas annotated for binary data whose form media defaults to text/plain.
    pub legacy_binary: Vec<String>,
    /// Index, deepObject style and required flag of each styled member.
    pub styled_members: Vec<(usize, bool, bool)>,
    pub choices: Vec<PartChoice>,
    pub missing_part_media: Vec<String>,
    pub unusable_members: Vec<(String, Message, crate::Remedy)>,
}

#[derive(Clone)]
pub(crate) struct PartChoice {
    multipart: bool,
    pub name: String,
    pub media: String,
    pub other: Vec<String>,
}

impl PartChoice {
    pub fn message(&self) -> String {
        let other = self
            .other
            .iter()
            .map(|media| quoted(media))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Pull chose {} for the {} member {}. The other declared types are {other}. You can change the binding's partMedia choice (OA31-078).",
            quoted(&self.media),
            if self.multipart { "multipart" } else { "form" },
            quoted(&self.name)
        )
    }
}

/// Why no body is offered under a form ([`projected`]), as a pull's report says it: the
/// member at fault and why it cannot be sent here, or why the form as a whole cannot.
/// `None` when a body is offered.
pub(crate) fn unprojected(form: Form<'_>, multipart: bool) -> Option<Message> {
    let kind = if multipart { "multipart" } else { "form" };
    let (member, why) = match projection(form, multipart).err()? {
        ProjectionProblem::Body(why) => (None, why),
        ProjectionProblem::Member(name, why) => (Some(name), why),
        ProjectionProblem::MissingPartMedia(name) => {
            (Some(name), PART_MEDIA_REQUIRED.message.into())
        }
        ProjectionProblem::MisplacedDialect(at) => {
            return Some(crate::form_schema::misplaced_dialect_message(&at));
        }
    };
    if why.starts_with("The ") {
        return Some(why);
    }
    let mut message = Message::from("The ").fixed(kind);
    if let Some(name) = member {
        message = message.fixed(" member ").value(quoted(&name));
    } else {
        message.push_str(" body");
    }
    Some(
        message
            .fixed(" cannot be sent here: ")
            .part(&why)
            .fixed("."),
    )
}

enum ProjectionProblem {
    Body(Message),
    Member(String, Message),
    MissingPartMedia(String),
    MisplacedDialect(Value),
}

impl ProjectionProblem {
    fn schema(
        problem: FormProblem,
        schema: Option<&Value>,
        property: Option<(&str, &Value)>,
        array: bool,
        rules: Rules,
    ) -> Self {
        match misplaced_part_dialect(problem, schema, property.map(|(_, v)| v), array, rules) {
            Some(at) => Self::MisplacedDialect(at),
            None => match property {
                Some((name, _)) => Self::Member(name.to_owned(), problem.message.into()),
                None => Self::Body(problem.message.into()),
            },
        }
    }
}

/// [`projected`], or the member at fault, when one is, and why no body is offered.
fn projection(form: Form<'_>, multipart: bool) -> Result<FormProjection, ProjectionProblem> {
    if excludes_object(form) {
        return Err(ProjectionProblem::Body(
            "its schema admits no object (OA31-073)".into(),
        ));
    }
    let (rules, schema, properties) =
        readable(form, multipart).map_err(|why| ProjectionProblem::Body(why.message))?;
    let declared = match properties.as_ref().map(Value::members) {
        Some(Some(declared)) if declared.len() > 0 => declared,
        Some(None) if multipart => {
            return Err(ProjectionProblem::Body(
                "its schema's properties is not an object".into(),
            ));
        }
        Some(None) => return Ok(FormProjection::default()),
        // With no member declared, every member a body holds is one whose value chooses its
        // media type, so in multipart the client must select a schema it reads for it.
        _ => {
            if multipart {
                let additional = selected(schema, None, rules)
                    .map_err(|why| ProjectionProblem::schema(why, schema, None, false, rules))?;
                let array = rules.property_type(additional.as_ref()) == Some("array");
                member(None, None, array, rules, None, None, || Ok(additional))
                    .map_err(|why| ProjectionProblem::schema(why, schema, None, array, rules))?;
            }
            return Ok(FormProjection::default());
        }
    };
    let mut out = FormProjection::default();
    let mut can_send_part = false;
    for (name, property) in declared {
        let fault = |why: &'static str| ProjectionProblem::Member(name.to_owned(), why.into());
        let encoding = form.encoding.and_then(|e| e.get(name));
        let property_type = rules.property_type(Some(&property));
        let array = property_type == Some("array");
        let conflict = form.conflicts.and_then(|conflicts| conflicts.get(name));
        if let Some(issue) = conflict.and_then(|facts| facts.identity_issue.as_ref()) {
            if requires_member(schema, name) {
                return Err(ProjectionProblem::Member(
                    name.to_owned(),
                    issue.message.clone(),
                ));
            }
            out.members.push((name.to_owned(), Projected::Omitted));
            out.unusable_members.push((
                name.to_owned(),
                issue.message.clone(),
                issue.remedy.clone(),
            ));
            continue;
        }
        if multipart && let Some(coding) = transfer(Some(&property), form.openapi30, array) {
            out.transfer.push((name.into(), coding));
        }
        let authored = form.part_media.and_then(|parts| parts.get(name)?.as_str());
        let choice = if authored.is_none() {
            first_part_media(name, encoding.as_ref(), rules)
        } else {
            None
        };
        let chosen = authored.or(choice.as_ref().map(|part| part.media.as_str()));
        let plan = member(
            Some(&property),
            encoding,
            array,
            rules,
            conflict,
            chosen,
            || selected(schema, Some(&property), rules),
        );
        let projected = match plan {
            Ok(Plan::Styled(encoding)) => {
                let required = requires_member(schema, name);
                out.styled_members
                    .push((out.members.len(), deep_object(&encoding), required));
                if multipart && !part_name(name) {
                    return Err(fault(PART_NAME));
                }
                if multipart && !style_defined(name, &encoding) {
                    return Err(fault(STYLE));
                }
                Projected::AsDeclared
            }
            Ok(Plan::Media { kind, declared, .. }) => {
                if multipart && !part_name(name) {
                    return Err(fault(PART_NAME));
                }
                if multipart
                    && kind != Kind::Octets
                    && declared
                        .as_ref()
                        .is_some_and(|(media, _)| !client_charset(media))
                {
                    return Err(fault(PART_CHARSET));
                }
                match kind {
                    Kind::Octets if array => Projected::Base64Items {
                        nullable: rules.nullable(&property),
                        nullable_items: property
                            .get("items")
                            .map_or(!rules.openapi30, |i| rules.nullable(&i)),
                    },
                    Kind::Octets => Projected::Base64 {
                        nullable: rules.nullable(&property),
                    },
                    Kind::Text if !rules.openapi30 && declared.is_none() => {
                        let schema = if array {
                            property.get("items")
                        } else {
                            Some(property)
                        };
                        if schema.is_some_and(|s| {
                            (s.get("contentMediaType").is_some() || binary_format(&s))
                                && uncoded_string(&s)
                        }) {
                            out.legacy_binary.push(name.to_owned());
                        }
                        Projected::AsDeclared
                    }
                    _ => Projected::AsDeclared,
                }
            }
            Err(why)
                if why.message == PART_MEDIA_REQUIRED.message
                    && !requires_member(schema, name)
                    && form
                        .encoding
                        .and_then(|e| e.get(name))
                        .is_some_and(|entry| range_only_encoding(name, &entry, rules)) =>
            {
                out.missing_part_media.push(name.to_owned());
                out.members.push((name.to_owned(), Projected::AsDeclared));
                continue;
            }
            Err(why) if multipart => {
                return Err(ProjectionProblem::schema(
                    why,
                    schema,
                    Some((name, &property)),
                    array,
                    rules,
                ));
            }
            Err(_) => Projected::AsDeclared,
        };
        can_send_part |= property_type != Some("null");
        out.members.push((name.to_owned(), projected));
        out.choices.extend(choice);
    }
    if !can_send_part && let Some(name) = out.missing_part_media.first() {
        return Err(ProjectionProblem::MissingPartMedia(name.clone()));
    }
    Ok(out)
}

fn requires_member(schema: Option<&Value>, name: &str) -> bool {
    schema.and_then(|s| s.get("required")).is_some_and(|r| {
        r.elements()
            .is_some_and(|mut names| names.any(|n| n.as_str() == Some(name)))
    })
}

fn needs_part_media(types: &[&str]) -> bool {
    types.len() > 1
        || types
            .first()
            .is_some_and(|text| Media::parse(text).is_some_and(|m| m.range()))
}

fn choice_required(types: &[&str], multipart: bool) -> bool {
    if multipart {
        return needs_part_media(types);
    }
    if types
        .iter()
        .any(|t| Media::parse(t).is_some_and(|m| m.range()))
    {
        return true;
    }
    let mut rows = types.iter().map(|t| content_type(t).ok());
    rows.next()
        .is_some_and(|first| rows.any(|row| row != first))
}

fn first_part_media(name: &str, encoding: Option<&Value>, rules: Rules) -> Option<PartChoice> {
    if rules.styled(encoding) {
        return None;
    }
    let declared = encoding?.get("contentType")?;
    let types = media::list(declared.as_str()?);
    if !choice_required(&types, rules.multipart) {
        return None;
    }
    let (chosen, media) = types.iter().enumerate().find(|(_, text)| {
        Media::parse(text).is_some_and(|m| m.concrete() && !text.contains('*'))
    })?;
    let other = types
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != chosen)
        .map(|(_, text)| text.trim_matches([' ', '\t']).to_owned())
        .collect();
    Some(PartChoice {
        multipart: rules.multipart,
        name: name.to_owned(),
        media: media.trim_matches([' ', '\t']).to_owned(),
        other,
    })
}

fn valid_content_type(declared: &Value) -> bool {
    declared.as_str().is_some_and(|text| {
        media::list(text)
            .iter()
            .all(|media| Media::parse(media).is_some())
    })
}

/// The first malformed media-branch contentType makes the request body unusable.
pub(crate) fn malformed_content_type(
    form: Form<'_>,
    multipart: bool,
) -> Option<(Message, crate::Remedy)> {
    let rules = form.rules(multipart);
    form.encoding
        .and_then(Value::members)?
        .find_map(|(name, entry)| {
            let declared = entry
                .get("contentType")
                .filter(|_| !rules.styled(Some(&entry)))?;
            (!valid_content_type(&declared)).then(|| {
                let cause = match declared.as_str() {
                    None => "must be a string",
                    Some(text) if text.contains(['\r', '\n']) => "contains CR or LF",
                    Some(_) => "contains a malformed media type",
                };
                (
                    Message::from("The Encoding Object of the form member ")
                        .value(quoted(name))
                        .fixed(" has a contentType that ")
                        .fixed(cause)
                        .fixed(", which makes the request body unusable (OA31-078)."),
                    crate::Remedy::description(declared.location().pointer),
                )
            })
        })
}

/// Check a well-formed binding choice against the selected Media Type Object, including
/// when that member is absent from the request's value.
pub(crate) fn check_part_media(
    form: Form<'_>,
    multipart: bool,
    name: &str,
    choice: &str,
) -> Result<(), Message> {
    let rules = form.rules(multipart);
    let encoding = form.encoding.and_then(|e| e.get(name));
    let declared = encoding
        .as_ref()
        .filter(|e| !rules.styled(Some(e)))
        .and_then(|e| e.get("contentType"));
    let types = declared
        .as_ref()
        .and_then(Value::as_str)
        .map(media::list)
        .unwrap_or_default();
    if !needs_part_media(&types) {
        return Err(Message::from("The binding's partMedia entry for ")
            .value(quoted(name))
            .fixed(concat!(
                " names no media-branch form member with a contentType ",
                "list or range under the selected request media ",
                "(OA31-078).",
            )));
    }
    let chosen = Media::parse(choice).expect("validated partMedia");
    if types
        .iter()
        .filter_map(|text| Media::parse(text))
        .any(|declared| declared.matches_part(&chosen))
    {
        return Ok(());
    }
    Err(Message::from("The binding's partMedia choice ")
        .value(quoted(choice))
        .fixed(" for ")
        .value(quoted(name))
        .fixed(" matches no type in its declared contentType (OA31-078)."))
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
    binary_format_default: bool,
}
impl Form<'_> {
    fn rules(self, multipart: bool) -> Rules {
        Rules {
            multipart,
            openapi30: self.openapi30,
            binary_format_default: self.binary_format_default,
        }
    }
}
impl Rules {
    fn nullable(self, schema: &Value) -> bool {
        if self.openapi30 {
            schema
                .get("nullable")
                .is_some_and(|v| v.as_bool() == Some(true))
        } else {
            // OA31-079 may leave the wire type open. Pull also checks the authored
            // assertions before including null in an octet input.
            schema.as_bool() != Some(false)
                && schema.get("type").is_none_or(|t| {
                    t.as_str() == Some("null")
                        || t.elements()
                            .is_some_and(|mut names| names.any(|v| v.as_str() == Some("null")))
                })
        }
    }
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
    /// matches, as its kind. A member or item whose own schema declares a content coding is
    /// its own text in form-urlencoded content and never a multipart part ([`member`],
    /// [`coded`]), so a coded schema reaches this only as the property schema of an array
    /// value whose `items` declares no coding. Under the 3.1 kind (OA31-078): `object` is
    /// JSON; `string` with `contentEncoding` is octets; `string`, `number`, `integer` or
    /// `boolean` is text; any other schema present without `type` is octets; none, or another
    /// type form, follows the value. Under the 3.0 kind (OA30-016): `object` is JSON;
    /// `string` with `format` `binary` or `byte` is octets; `string`, `number`, `integer` or
    /// `boolean` is text; none, no `type`, or one naming no other row follows the value.
    /// `array` is decided per item by the caller.
    fn default_kind(self, property: Option<&Value>) -> Kind {
        let Some(property) = property else {
            return Kind::ByValue;
        };
        match self.property_type(Some(property)) {
            Some("object") => Kind::Json,
            Some("string")
                if self.openapi30
                    && matches!(format(property).as_deref(), Some("binary" | "byte")) =>
            {
                Kind::Octets
            }
            Some("string") if !self.openapi30 && property.get("contentEncoding").is_some() => {
                Kind::Octets
            }
            Some("string" | "number" | "integer" | "boolean") => Kind::Text,
            Some(_) => Kind::ByValue,
            None if !self.openapi30 && property.get("type").is_none() => Kind::Octets,
            None => Kind::ByValue,
        }
    }
}

/// OA31-078 reads the binary annotation on a string, after OA31-079 schema inspection.
fn binary_format(schema: &Value) -> bool {
    schema
        .get("format")
        .is_some_and(|f| f.as_str() == Some("binary"))
}

fn uncoded_string(schema: &Value) -> bool {
    schema.get("contentEncoding").is_none()
        && property_type(Some(schema)).as_deref() == Some("string")
}

/// A 3.0 Schema Object's `format`, when it is a string.
fn format(property: &Value) -> Option<String> {
    property
        .get("format")
        .and_then(|f| f.as_str().map(str::to_owned))
}

/// Whether a part's schema declares a content coding, whatever its `type`: `contentEncoding`
/// under the 3.1 kind (OA31-084), `format: byte` under the 3.0 kind (OA30-019). Such a part
/// is excluded from multipart unless it declares an identity coding. A coded field is its own text in
/// `application/x-www-form-urlencoded`, whatever its `contentType` (OA31-085, OA30-020,
/// ruling R3-13).
fn coded(schema: Option<&Value>, openapi30: bool) -> bool {
    schema.is_some_and(|s| {
        if openapi30 {
            format(s).as_deref() == Some("byte")
        } else {
            s.get("contentEncoding").is_some()
        }
    })
}

fn transfer(property: Option<&Value>, openapi30: bool, array: bool) -> Option<String> {
    let schema = property?;
    let items = schema.get("items");
    let part = if array { items.as_ref()? } else { schema };
    if openapi30 {
        return (format(part).as_deref() == Some("byte")).then(|| "base64".into());
    }
    let coding = part.get("contentEncoding")?;
    (!identity_coding(&coding))
        .then(|| coding.as_str().map(str::to_owned))
        .flatten()
}

/// Prepare logical fields for shapes and codings the client serializes itself.
pub(crate) fn logical_fields(
    body: JsonRef<'_>,
    form: Form<'_>,
    limits: &Limits,
    multipart: bool,
    per_item: bool,
    formats: Option<JsonRef<'_>>,
) -> Result<Option<Vec<(String, Value)>>, Unsendable> {
    let properties = form.schema.and_then(|s| s.get("properties"));
    let declares_transfer = multipart
        && form
            .encoding
            .and_then(Value::members)
            .is_some_and(|mut entries| {
                entries.any(|(_, e)| {
                    e.get("headers")
                        .and_then(|h| {
                            Some(h.members()?.any(|(key, _)| {
                                key.eq_ignore_ascii_case("content-transfer-encoding")
                            }))
                        })
                        .unwrap_or(false)
                })
            });
    let use_client = per_item
        || declares_transfer
        || formats.and_then(|f| f.get("body")).is_some()
        || (multipart
            && body.members().into_iter().flatten().any(|m| {
                m.name.as_str().is_some_and(|name| {
                    let property = properties.as_ref().and_then(|p| p.get(name));
                    transfer(
                        property.as_ref(),
                        form.openapi30,
                        m.value.kind() == JsonKind::Array,
                    )
                    .is_some()
                })
            }));
    if !use_client {
        return Ok(None);
    }
    let mut fields = Vec::new();
    for (name, value, _) in plan(body, form, limits, multipart)? {
        if multipart && !part_name(name) {
            return Err(Unsendable::member(name, part_name_problem(name)));
        }
        let exact = Value::parse(value.text(), limits.clone()).map_err(|_| {
            Unsendable::member(name, "its logical form value exceeds the request limits")
        })?;
        fields.push((name.into(), exact));
    }
    Ok(Some(fields))
}

pub(crate) fn identity_coding(coding: &Value) -> bool {
    coding.as_str().is_some_and(|name| {
        ["7bit", "8bit", "binary"]
            .iter()
            .any(|id| name.eq_ignore_ascii_case(id))
    })
}

fn identity_part(schema: Option<&Value>) -> bool {
    schema
        .and_then(|s| s.get("contentEncoding"))
        .as_ref()
        .is_some_and(identity_coding)
}

/// What a kind rule says of a form body no body is offered under: the rule, what a report
/// says, naming the member or Encoding Object at fault, and whether the rule makes the
/// request body unusable, so that a required body leaves its target unusable, rather than
/// only a member's field or part unsendable.
pub(crate) struct Defect {
    pub rule: &'static str,
    pub sentence: Message,
    pub body_unusable: bool,
    pub needs_part_media: bool,
    pub remedy: crate::Remedy,
}

/// A multipart declaration for which pull cannot supply a concrete choice.
pub(crate) fn range_only_part(form: Form<'_>, multipart: bool) -> Option<Defect> {
    let rules = form.rules(multipart);
    let (name, _) = form
        .encoding
        .and_then(Value::members)?
        .filter(|(name, entry)| {
            form.part_media.and_then(|parts| parts.get(name)).is_none()
                && range_only_encoding(name, entry, rules)
        })
        .min_by_key(|(name, _)| !requires_member(form.schema, name))?;
    let optional;
    let name = if requires_member(form.schema, name) {
        name
    } else {
        // The same check that blocked the offer must identify the media choice
        // as the cause. Another member may have stopped the projection first.
        let Err(ProjectionProblem::MissingPartMedia(member)) = projection(form, multipart) else {
            return None;
        };
        optional = member;
        &optional
    };
    Some(Defect {
        rule: "OA31-078",
        sentence: multipart_media_choice(name),
        body_unusable: true,
        needs_part_media: true,
        remedy: crate::Remedy::binding_data(format!(
            "/partMedia/{}",
            crate::request::pointer_token(name)
        ))
        .stated(),
    })
}

fn range_only_encoding(name: &str, entry: &Value, rules: Rules) -> bool {
    !rules.styled(Some(entry))
        && entry.get("contentType").is_some_and(|declared| {
            declared.as_str().is_some_and(|declared| {
                let types = media::list(declared);
                needs_part_media(&types)
                    && types.iter().all(|text| Media::parse(text).is_some())
                    && first_part_media(name, Some(entry), rules).is_none()
            })
        })
}

/// Whether a valid authored choice fills a part's range-only declaration.
pub(crate) fn chooses_range_part(form: Form<'_>, parts: JsonRef<'_>, multipart: bool) -> bool {
    let rules = form.rules(multipart);
    form.encoding
        .and_then(Value::members)
        .is_some_and(|mut entries| {
            entries.any(|(name, entry)| {
                parts.get(name).is_some() && range_only_encoding(name, &entry, rules)
            })
        })
}

pub(crate) fn multipart_media_choice(name: &str) -> Message {
    Message::from("The form member ")
        .value(quoted(name))
        .fixed(concat!(
            " has a contentType with no concrete type. A binding whose ",
            "partMedia names a concrete type matching the range for ",
            "this member admits it (OA31-078, OA31-132).",
        ))
}

/// The first defect a kind rule decides in a form body under its Media Type Object `form`,
/// `multipart` for `multipart/form-data`: an Encoding Object's `contentType` that is not a
/// media type or holds CR or LF, which makes the request body unusable, or that is a list or
/// a range, which the kinds exclude for the member it names (OA31-078); in multipart, a
/// required Encoding header other than `Content-Type`, which makes the body unusable
/// (OA31-083), and a member whose property schema, or for an array its `items`, declares a
/// excluded content coding, whose part cannot be sent (OA31-084; OA30-019 under the 3.0 kind). A
/// member's defect makes the body unusable only when the body schema requires the member.
/// What is read through a reference is not judged here. `None` when no such defect is found.
pub(crate) fn defect(form: Form<'_>, multipart: bool) -> Option<Defect> {
    use crate::stop::quoted;
    if let Some((sentence, remedy)) = malformed_content_type(form, multipart) {
        return Some(Defect {
            rule: "OA31-078",
            sentence,
            body_unusable: true,
            needs_part_media: false,
            remedy,
        });
    }
    if multipart
        && !form.openapi30
        && let Err(ProjectionProblem::MisplacedDialect(at)) = projection(form, true)
    {
        return Some(Defect {
            rule: "OA31-019",
            sentence: crate::form_schema::misplaced_dialect_message(&at),
            body_unusable: true,
            needs_part_media: false,
            remedy: crate::Remedy::description(at.location().pointer).stated(),
        });
    }
    if let Some(defect) = range_only_part(form, multipart) {
        return Some(defect);
    }
    let rules = form.rules(multipart);
    for (name, entry) in form.encoding.and_then(Value::members).into_iter().flatten() {
        if entry.kind() != ValueKind::Object {
            continue;
        }
        if multipart && let Some(headers) = entry.get("headers") {
            for (header, declaration) in headers.members().into_iter().flatten() {
                if !header.eq_ignore_ascii_case("content-type")
                    && !header.eq_ignore_ascii_case("content-transfer-encoding")
                    && declaration.get("required").and_then(|r| r.as_bool()) == Some(true)
                {
                    return Some(Defect {
                        rule: "OA31-083",
                        sentence: Message::from("The Encoding Object of the multipart member ")
                            .value(quoted(name))
                            .fixed(" requires the part header ")
                            .value(quoted(header))
                            .fixed(concat!(
                                ", which nothing supplies, so the request body is unusable ",
                                "(OA31-083).",
                            )),
                        body_unusable: true,
                        needs_part_media: false,
                        remedy: crate::Remedy::description(declaration.location().pointer),
                    });
                }
            }
        }
    }
    if let Err(problem) = check_encodings(form.encoding, rules)
        && problem.class == Some(RefusalClass::Unusable)
        && let Some(remedy) = problem.remedy
    {
        return Some(Defect {
            rule: "OA31-023",
            sentence: problem.message,
            body_unusable: true,
            needs_part_media: false,
            remedy: *remedy,
        });
    }
    None
}

/// Report the first encoding declaration that prevents writing the body. A multipart
/// header reference may resolve to a required header, which this writer cannot check.
fn check_encodings(encoding: Option<&Value>, rules: Rules) -> Result<(), ValueProblem> {
    let Some(encoding) = encoding else {
        return Ok(());
    };
    let entries = encoding.members().ok_or_else(|| {
        ValueProblem::from(FormProblem::new(
            RefusalClass::Unusable,
            "the encoding map is not an object (OA31-023)",
        ))
        .with_remedy(crate::Remedy::description(encoding.location().pointer))
    })?;
    for (_, entry) in entries {
        if entry.kind() != ValueKind::Object {
            return Err(ValueProblem::from(MALFORMED_ENCODING)
                .with_remedy(crate::Remedy::description(entry.location().pointer)));
        }
        if !rules.styled(Some(&entry))
            && let Some(declared) = entry.get("contentType")
            && !valid_content_type(&declared)
        {
            return Err(MALFORMED_CONTENT_TYPE.into());
        }
        if rules.multipart
            && let Some(headers) = entry.get("headers")
        {
            check_part_headers(&headers)?;
        }
    }
    Ok(())
}

fn boolean_field(field: &'static str, value: &Value) -> ValueProblem {
    ValueProblem {
        class: Some(RefusalClass::Unusable),
        message: Message::from(field)
            .fixed(" is ")
            .part(&crate::analysis::non_boolean(value))
            .fixed(", but must be a boolean (OA31-023)"),
        limit: None,
        remedy: Some(Box::new(crate::Remedy::description(
            value.location().pointer,
        ))),
    }
}

fn check_part_headers(headers: &Value) -> Result<(), ValueProblem> {
    let unusable = |at: &Value, why| {
        ValueProblem::from(FormProblem::new(RefusalClass::Unusable, why))
            .with_remedy(crate::Remedy::description(at.location().pointer))
    };
    let headers = headers.members().ok_or_else(|| {
        unusable(
            headers,
            "an Encoding Object's headers field is not an object (OA31-023)",
        )
    })?;
    for (name, header) in headers {
        if name.eq_ignore_ascii_case("content-type")
            || name.eq_ignore_ascii_case("content-transfer-encoding")
        {
            continue;
        }
        if let Some(reference) = header.get("$ref") {
            if reference.as_str().is_none() {
                return Err(unusable(
                    &reference,
                    "a part header's $ref is not a string (OA31-023)",
                ));
            }
            return Err(FormProblem::new(
                RefusalClass::NotSupported,
                "this implementation does not resolve part header references (OA31-135)",
            )
            .into());
        }
        if header.kind() != ValueKind::Object
            || header.get("name").is_some()
            || header.get("in").is_some()
        {
            return Err(unusable(
                &header,
                "a part header is not a Header Object (OA31-023)",
            ));
        }
        if let Some(required) = header.get("required") {
            match required.as_bool() {
                Some(true) => {
                    return Err(unusable(
                        &required,
                        "a part header is required but nothing supplies its value (OA31-083)",
                    ));
                }
                None => {
                    return Err(boolean_field("a part header's required field", &required));
                }
                Some(false) => {}
            }
        }
    }
    Ok(())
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
    urlencoded: bool,
) -> Result<Piece, ValueProblem> {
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
    let octets = member_octets(value, kind, limits, remaining, urlencoded)?;
    if octets.len() > remaining {
        return Err(past("limits.body_bytes", limits.body_bytes));
    }
    Ok(Piece {
        media,
        octets,
        kind,
    })
}

/// A property schema's one type name, or the one beside `"null"`; `None` for any other
/// type form or none.
pub(crate) fn property_type(property: Option<&Value>) -> Option<String> {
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
/// content table's rows. A list, a range, or text that is not a media type cannot be sent; a
/// comma inside a quoted parameter value makes no list ([`crate::media::list`]).
fn content_type(declared: &str) -> Result<Kind, FormProblem> {
    if crate::media::list(declared).len() > 1 {
        return Err(CONTENT_TYPE_LIST);
    }
    let media = Media::parse(declared).ok_or(MALFORMED_CONTENT_TYPE)?;
    if media.range() {
        return Err(CONTENT_TYPE_LIST);
    }
    if !media.concrete() {
        return Err(CLIENT_MEDIA);
    }
    if media.kind() == "multipart" && !media.is("multipart", "form-data") {
        return Err(FormProblem::new(
            RefusalClass::Excluded,
            "its contentType is a multipart type other than multipart/form-data (OA31-073, OA31-132)",
        ));
    }
    match media.row() {
        media::Row::Json => Ok(Kind::Json),
        media::Row::Multipart | media::Row::Form => Err(NESTED_FORM),
        media::Row::Text => Ok(Kind::Text),
        media::Row::Other => Ok(Kind::Octets),
    }
}

/// A media-branch value's octets under a decided `kind`, at most `remaining` of them; in
/// a URL-encoded field, a line break in text, CR LF or a CR or LF alone, is made CR LF.
fn member_octets(
    value: JsonRef<'_>,
    kind: Kind,
    limits: &Limits,
    remaining: usize,
    urlencoded: bool,
) -> Result<Vec<u8>, ValueProblem> {
    let chars = limits.number_conversion_chars;
    match kind {
        Kind::Json => compact(value, chars, limits.depth, remaining)
            .map(String::into_bytes)
            .map_err(|stopped| match stopped {
                Unwritten::Depth => ValueProblem::limited(
                    "limits.depth",
                    Message::from(
                        "its JSON text is nested deeper than the client's limits.depth, ",
                    )
                    .value(limits.depth),
                ),
                Unwritten::Length => past("limits.body_bytes", limits.body_bytes),
                Unwritten::Numeral => ValueProblem::limited(
                    "limits.number_conversion_chars",
                    Message::from(concat!(
                        "a number's numeral is longer than the client's ",
                        "limits.number_conversion_chars, ",
                    ))
                    .value(limits.number_conversion_chars),
                ),
                Unwritten::Undecoded => crate::request::SURROGATE.into(),
            }),
        Kind::Text => {
            let text = match value.kind() {
                JsonKind::Object | JsonKind::Array => {
                    return Err(
                        "as text it takes a string, a number or a boolean, and it is not one (OA31-073)"
                            .into(),
                    );
                }
                _ => scalar(value, chars).ok_or_else(|| {
                    ValueProblem::limited(
                        "limits.number_conversion_chars",
                        Message::from(concat!(
                            "its number has more than the client's ",
                            "limits.number_conversion_chars, ",
                        ))
                        .value(chars)
                        .fixed(", characters"),
                    )
                })?,
            };
            let text = if urlencoded && text.contains(['\r', '\n']) {
                Cow::Owned(
                    text.replace("\r\n", "\n")
                        .replace('\r', "\n")
                        .replace('\n', "\r\n"),
                )
            } else {
                text
            };
            if text.len() > remaining {
                return Err(past("limits.body_bytes", limits.body_bytes));
            }
            Ok(text.into_owned().into_bytes())
        }
        Kind::Octets if urlencoded => {
            let text = value.as_str().filter(|_| value.kind() == JsonKind::String)
                .ok_or("a URL-encoded binary field requires a canonical Base64 string (OA31-085, OA30-020)")?;
            if text.len() > remaining {
                return Err(past("limits.body_bytes", limits.body_bytes));
            }
            crate::content::decoded(value, remaining, limits.body_bytes)
                .map_err(|_| "a URL-encoded binary field requires a canonical Base64 string (OA31-085, OA30-020)")?;
            Ok(text.as_bytes().to_vec())
        }
        Kind::Octets => crate::content::decoded(value, remaining, limits.body_bytes),
        Kind::ByValue => Err("this implementation does not decide how it is written".into()),
    }
}

/// A scalar as text: a string's characters, a boolean, or a number's canonical numeral.
fn scalar(value: JsonRef<'_>, number_chars: usize) -> Option<Cow<'_, str>> {
    match value.kind() {
        JsonKind::String => value.as_str().map(Cow::Borrowed),
        JsonKind::Boolean => Some(Cow::Borrowed(value.text())),
        JsonKind::Number => value.as_number()?.canonical_text(number_chars),
        _ => None,
    }
}

/// Why compact JSON text was not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unwritten {
    /// It nests arrays and objects deeper than the client's `Limits::depth`.
    Depth,
    /// Its text passes the byte budget.
    Length,
    /// A number's numeral is longer than the client's numeral limit.
    Numeral,
    /// A string or member name holds an unpaired surrogate.
    Undecoded,
}

/// Compact JSON text: no insignificant whitespace, object members in ascending order of
/// their names' UTF-16 code units, strings escaped as RFC 8785 escapes them, and numbers as
/// their canonical numerals. `Err` with why past `depth` nested arrays and objects (the
/// client's `Limits::depth`), past `limit` bytes of text, for a numeral past `number_chars`
/// or for a string holding an unpaired surrogate: nothing is built beyond any of them.
pub(crate) fn compact(
    value: JsonRef<'_>,
    number_chars: usize,
    depth: usize,
    limit: usize,
) -> Result<String, Unwritten> {
    let mut out = Compact {
        text: String::new(),
        limit,
        number_chars,
    };
    out.write(value, depth)?;
    Ok(out.text)
}
/// Compact JSON text written within a byte budget.
struct Compact {
    text: String,
    limit: usize,
    number_chars: usize,
}
impl Compact {
    fn push(&mut self, text: &str) -> Result<(), Unwritten> {
        if self
            .text
            .len()
            .checked_add(text.len())
            .is_none_or(|n| n > self.limit)
        {
            return Err(Unwritten::Length);
        }
        self.text.push_str(text);
        Ok(())
    }
    /// One value, with `depth` more levels of arrays and objects allowed inside it.
    fn write(&mut self, value: JsonRef<'_>, depth: usize) -> Result<(), Unwritten> {
        match value.kind() {
            JsonKind::Null | JsonKind::Boolean => self.push(value.text()),
            JsonKind::Number => {
                let numeral = value
                    .as_number()
                    .and_then(|n| n.canonical_text(self.number_chars))
                    .ok_or(Unwritten::Numeral)?;
                self.push(&numeral)
            }
            JsonKind::String => {
                let escaped = value
                    .as_str()
                    .and_then(|s| serde_json_compat::to_string(s).ok())
                    .ok_or(Unwritten::Undecoded)?;
                self.push(&escaped)
            }
            JsonKind::Array => {
                let depth = depth.checked_sub(1).ok_or(Unwritten::Depth)?;
                self.push("[")?;
                for (i, item) in value.elements().into_iter().flatten().enumerate() {
                    if i > 0 {
                        self.push(",")?;
                    }
                    self.write(item, depth)?;
                }
                self.push("]")
            }
            JsonKind::Object => {
                let depth = depth.checked_sub(1).ok_or(Unwritten::Depth)?;
                let mut members: Vec<_> = value.members().into_iter().flatten().collect();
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
                    let name = member
                        .name
                        .as_str()
                        .and_then(|n| serde_json_compat::to_string(n).ok())
                        .ok_or(Unwritten::Undecoded)?;
                    self.push(&name)?;
                    self.push(":")?;
                    self.write(member.value, depth)?;
                }
                self.push("}")
            }
        }
    }
}

/// What a style-branch member's serialization emits (OA31-077), in order: each name/value
/// pair begins, gives its value's pieces one at a time, and ends. A pair's value is one
/// scalar's text, or several joined by its delimiter; each piece is given as soon as it is
/// produced, so a writer charges it before the next is built.
enum Emitted<'e> {
    /// A pair begins: its name, with a `deepObject` member's name in brackets after it as
    /// `key`, the delimiter joining its pieces, and whether `allowReserved` lets reserved
    /// characters and valid triples in its value pass unencoded in a query.
    Pair {
        name: &'e str,
        key: Option<&'e str>,
        delimiter: Delimiter,
        reserved: bool,
    },
    /// One piece of the pair's value, `true` when it is a value rather than an object
    /// member's name, which is always percent-encoded.
    Piece(&'e str, bool),
    /// The pair ends.
    End,
}
/// Collect style pairs after the multipart budget has admitted every piece.
fn framed_style(
    name: &str,
    value: JsonRef<'_>,
    encoding: &Value,
    limits: &Limits,
) -> Result<Vec<(String, String)>, ValueProblem> {
    let mut pairs = Vec::new();
    let mut join = Delimiter::Comma;
    let mut first = true;
    styled_pairs(name, value, encoding, limits, true, |event| {
        match event {
            Emitted::Pair {
                name,
                key,
                delimiter,
                ..
            } => {
                pairs.push((
                    key.map_or_else(|| name.to_owned(), |k| format!("{name}[{k}]")),
                    String::new(),
                ));
                first = true;
                join = delimiter;
            }
            Emitted::Piece(text, _) => {
                let value = &mut pairs.last_mut().expect("a piece follows its pair").1;
                if !first {
                    value.push(join.raw());
                }
                first = false;
                value.push_str(text);
            }
            Emitted::End => {}
        }
        Ok(())
    })?;
    Ok(pairs)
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

/// Write a scalar or identify the exact item or member the style cannot write.
fn styled_scalar<'a>(
    value: JsonRef<'a>,
    limits: &Limits,
    style: &str,
    subject: impl FnOnce() -> Message,
) -> Result<Cow<'a, str>, ValueProblem> {
    scalar(value, limits.number_conversion_chars).ok_or_else(|| {
        let shape = match value.kind() {
            JsonKind::Array => "an array",
            JsonKind::Object => "an object",
            JsonKind::Null => "null",
            JsonKind::Number => {
                return past(
                    "limits.number_conversion_chars",
                    limits.number_conversion_chars,
                );
            }
            _ => return crate::request::SURROGATE.into(),
        };
        ValueProblem::excluded(
            subject()
                .fixed(" holds ")
                .fixed(shape)
                .fixed(", which ")
                .value(style)
                .fixed(" cannot write (OA31-059)"),
        )
    })
}

/// The pairs a style-branch member emits, in order, each given to `emit` as it begins, then
/// each piece of its value as soon as that piece is produced, then its end ([`Emitted`]):
/// serialized as a `query` parameter with its Encoding Object's `style`, `explode` and
/// `allowReserved` would be (OA31-076), an object's members in ascending order of their
/// names' UTF-16 code units and each number its canonical numeral. Undefined values, `[]`
/// and `{}`, emit none. An error when `emit` refuses, which it does past a limit so that no
/// piece past it is built, or when the member cannot be sent: a nested or null item or
/// member value, a combination OAS marks `n/a` or a value shape it has no row for, and data
/// whose written form holds its style's delimiter's written form (OA31-067): `[` or `]` in a
/// `deepObject` member's name or in an object member's name under it, and, in a joined
/// value, a piece holding its delimiter as written. In `application/x-www-form-urlencoded` a
/// piece is percent-encoded as in a query, so a space under `spaceDelimited` and `|` under
/// `pipeDelimited` are such data, and so, under `allowReserved`, are the delimiter's `%20` or
/// `%7C` triple and, in a `form` value, a `,`. In `multipart/form-data` (`multipart`) nothing
/// is percent-encoded and `allowReserved` does not apply, so any piece holding the delimiter
/// itself, `,` included, is such data, and a triple is not.
fn styled_pairs<'v>(
    name: &'v str,
    value: JsonRef<'v>,
    encoding: &Value,
    limits: &Limits,
    multipart: bool,
    mut emit: impl FnMut(Emitted<'_>) -> Result<(), ValueProblem>,
) -> Result<(), ValueProblem> {
    let bad_encoding = |why| FormProblem::new(RefusalClass::Unusable, why);
    // `allowReserved` changes only percent-encoding, which a multipart part never has.
    let reserved = match encoding.get("allowReserved") {
        Some(reserved) => {
            reserved
                .as_bool()
                .ok_or_else(|| boolean_field("its Encoding Object's allowReserved", &reserved))?
                && !multipart
        }
        None => false,
    };
    let style = match encoding.get("style") {
        Some(style) => style
            .as_str()
            .ok_or_else(|| bad_encoding("its Encoding Object's style must be a string (OA31-023)"))?
            .to_owned(),
        None => "form".to_owned(),
    };
    let explode = match encoding.get("explode") {
        Some(explode) => explode
            .as_bool()
            .ok_or_else(|| boolean_field("its Encoding Object's explode", &explode))?,
        None => style == "form",
    };
    // Undefined values contribute nothing.
    let empty = match value.kind() {
        JsonKind::Array => value.elements().expect("array").next().is_none(),
        JsonKind::Object => value.members().expect("object").next().is_none(),
        _ => false,
    };
    if empty {
        return Ok(());
    }
    // An object's members in ascending order of their names' UTF-16 code units.
    let members = match value.kind() {
        JsonKind::Object => {
            let mut members: Vec<_> = value.members().expect("object").collect();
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
    let delimiter_cause = || Message::from("its data holds a delimiter of ").value(&style);
    let delimiter_problem = || ValueProblem::delimiter(delimiter_cause());
    let member_name = |name: &str| Message::from("the member ").value(quoted(name));
    let item_at = |index: usize| Message::from("item ").value(index);
    // A pair of one scalar's text.
    let mut one = |name: &str, key: Option<&str>, piece: &str| -> Result<(), ValueProblem> {
        #[cfg(test)]
        BUILT.with(|b| b.set(b.get() + piece.len()));
        emit(Emitted::Pair {
            name,
            key,
            delimiter: Delimiter::Comma,
            reserved,
        })?;
        emit(Emitted::Piece(piece, true))?;
        emit(Emitted::End)
    };
    match (style.as_str(), explode) {
        ("form", _) if !collection => one(
            name,
            None,
            &styled_scalar(value, limits, &style, || Message::from("the value"))?,
        ),
        ("form", true) if value.kind() == JsonKind::Array => {
            for (index, item) in value.elements().expect("array").enumerate() {
                one(
                    name,
                    None,
                    &styled_scalar(item, limits, &style, || item_at(index))?,
                )?;
            }
            Ok(())
        }
        ("form", true) => {
            for member in members.expect("object") {
                let key = member.name.as_str().ok_or(crate::request::SURROGATE)?;
                one(
                    key,
                    None,
                    &styled_scalar(member.value, limits, &style, || member_name(key))?,
                )?;
            }
            Ok(())
        }
        (joined @ ("form" | "spaceDelimited" | "pipeDelimited"), false) => {
            let delimiter = match joined {
                "spaceDelimited" => Delimiter::Space,
                "pipeDelimited" => Delimiter::Pipe,
                _ => Delimiter::Comma,
            };
            if !collection {
                return Err(ValueProblem::excluded(
                    Message::from("its style ")
                        .value(&style)
                        .fixed(" takes an array or object (OA31-059)"),
                ));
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
            emit(Emitted::Pair {
                name,
                key: None,
                delimiter,
                reserved,
            })?;
            match &members {
                Some(members) => {
                    for member in members {
                        let name = member.name.as_str().ok_or(crate::request::SURROGATE)?;
                        let value =
                            styled_scalar(member.value, limits, &style, || member_name(name))?;
                        #[cfg(test)]
                        BUILT.with(|b| b.set(b.get() + name.len() + value.len()));
                        if raw(name) || raw(&value) || passes(&value) {
                            return Err(delimiter_problem());
                        }
                        emit(Emitted::Piece(name, false))?;
                        emit(Emitted::Piece(&value, true))?;
                    }
                }
                None => {
                    for (index, item) in value.elements().expect("array").enumerate() {
                        let item = styled_scalar(item, limits, &style, || item_at(index))?;
                        #[cfg(test)]
                        BUILT.with(|b| b.set(b.get() + item.len()));
                        if raw(&item) || passes(&item) {
                            return Err(delimiter_problem());
                        }
                        emit(Emitted::Piece(&item, true))?;
                    }
                }
            }
            emit(Emitted::End)
        }
        ("deepObject", true) => {
            if name.contains(['[', ']']) {
                return Err(delimiter_cause().fixed(" (OA31-067)").into());
            }
            for member in members
                .ok_or_else(|| ValueProblem::excluded("deepObject takes an object (OA31-059)"))?
            {
                let key = member.name.as_str().ok_or(crate::request::SURROGATE)?;
                if key.contains(['[', ']']) {
                    return Err(delimiter_problem());
                }
                one(
                    name,
                    Some(key),
                    &styled_scalar(member.value, limits, &style, || member_name(key))?,
                )?;
            }
            Ok(())
        }
        ("deepObject", false) | ("spaceDelimited" | "pipeDelimited", true) => {
            Err(ValueProblem::excluded(
                Message::from("its style ")
                    .value(&style)
                    .fixed(" with explode set to ")
                    .value(explode)
                    .fixed(" has no serialization (OA31-059)"),
            ))
        }
        _ => Err(bad_encoding(
            "its Encoding Object names a style not defined for a query parameter (OA31-023)",
        )
        .into()),
    }
}

/// The fields a style-branch member contributes to `application/x-www-form-urlencoded`
/// content: each pair it emits, its name and value encoded as in a query (OA31-081), a
/// `deepObject` name's brackets and a joined value's space or `|` delimiter
/// percent-encoded, and under `allowReserved` a value's reserved characters and valid
/// triples passed as OA31-066 says. Each piece is written, and charged, as it is produced.
fn styled_fields(
    name: &str,
    value: JsonRef<'_>,
    encoding: &Value,
    limits: &Limits,
    out: &mut Urlencoded<'_>,
) -> Result<(), ValueProblem> {
    // The pair being written: its delimiter, whether `allowReserved` applies, and whether a
    // piece of it has been written.
    let mut pair = (Delimiter::Comma, false, false);
    let mut write = |emitted: Emitted<'_>| {
        match emitted {
            Emitted::Pair {
                name,
                key,
                delimiter,
                reserved,
            } => {
                pair = (delimiter, reserved, false);
                out.field()?;
                out.encoded(name.as_bytes())?;
                if let Some(key) = key {
                    out.raw("%5B")?;
                    out.encoded(key.as_bytes())?;
                    out.raw("%5D")?;
                }
                out.raw("=")?;
            }
            Emitted::Piece(piece, value) => {
                let (delimiter, reserved, written) = &mut pair;
                if *written {
                    out.raw(delimiter.in_query())?;
                }
                *written = true;
                if *reserved && value {
                    out.reserved(piece.as_bytes())?;
                } else {
                    out.encoded(piece.as_bytes())?;
                }
            }
            Emitted::End => {}
        }
        Some(())
    };
    styled_pairs(name, value, encoding, limits, false, |event| {
        write(event).ok_or_else(|| form_work_limit(limits))
    })
}

#[cfg(test)]
thread_local! {
    /// The octets of the pieces a style-branch member's serialization has produced.
    static BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn multipart(
        body: JsonRef<'_>,
        form: Form<'_>,
        limits: &Limits,
    ) -> Result<Vec<Field>, Unsendable> {
        super::multipart(body, form, limits).map(|(fields, _)| fields)
    }
    use openbindings::JsonValue;

    #[test]
    fn private_form_converters_identify_the_invalid_media_and_kind() {
        let invalid_part = Piece {
            media: "invalid".into(),
            octets: Vec::new(),
            kind: Kind::Text,
        };
        let problem = check_text(&invalid_part, "photo", false).unwrap_err();
        assert_eq!(problem.reason.class, Some(RefusalClass::Unusable));
        assert_eq!(&*problem.reason.message, "its media type does not parse");

        let limits = Limits::default();
        let value = JsonValue::parse("null").unwrap();
        let problem = member_octets(
            value.view(),
            Kind::ByValue,
            &limits,
            limits.body_bytes,
            false,
        )
        .unwrap_err();
        assert_eq!(
            &*problem.message,
            "this implementation does not decide how it is written"
        );
        let Err(problem) =
            crate::content::content("invalid", value.view(), form(None, None), &limits)
        else {
            panic!("expected failure for an invalid media type");
        };
        assert_eq!(problem.reason.class, Some(RefusalClass::NotSupported));
        assert_eq!(
            &*problem.reason.message,
            "this implementation does not read its media type"
        );
    }

    #[test]
    fn a_raw_part_type_and_style_keep_their_own_causes() {
        let limits = Limits::default();
        let raw_schema = Value::parse(
            r#"{"type":"object","properties":{"part":{"type":"unexpected"}}}"#,
            limits.clone(),
        )
        .unwrap();
        let message = unprojected(form(Some(&raw_schema), None), true).unwrap();
        assert!(message.contains(PART_TYPE.message), "{message}");

        let schema = Value::parse(
            r#"{"type":"object","properties":{"part":{"type":"array","items":{"type":"string"}}}}"#,
            limits.clone(),
        )
        .unwrap();
        let encoding = Value::parse(
            r#"{"part":{"style":"pipeDelimited","explode":true}}"#,
            limits,
        )
        .unwrap();
        let message = unprojected(form(Some(&schema), Some(&encoding)), true).unwrap();
        assert!(message.contains(STYLE), "{message}");
    }

    #[test]
    fn converting_a_part_preserves_the_json_budget_that_stopped_it() {
        let limits = Limits {
            depth: 1,
            ..Limits::default()
        };
        let cause = Value::parse("[[null]]", limits.clone()).unwrap_err();
        let problem = ValueProblem::json_limit(&cause, &limits);
        assert_eq!(problem.limit, Some("limits.depth"));
        assert_eq!(problem.class, Some(RefusalClass::NotSupported));
        assert!(problem.message.contains("maximum 1"));
    }

    #[test]
    fn the_form_writer_reports_the_first_cause_that_stops_serialization() {
        use crate::RefusalClass::{CannotBeSent, Excluded, NotSupported};
        let limits = Limits::default();
        for (encoding, input, class, cause) in [
            (
                r#"{"style":"pipeDelimited"}"#,
                r#"["bad|item", []]"#,
                CannotBeSent,
                "its data holds a delimiter of pipeDelimited (OA31-067). Send it without that character; this style cannot carry it in a value",
            ),
            (
                r#"{"style":"pipeDelimited"}"#,
                r#"[[], "bad|item"]"#,
                Excluded,
                "item 0 holds an array",
            ),
            (
                r#"{"style":"form","explode":true}"#,
                r#"{"bad\"":"ok"}"#,
                CannotBeSent,
                "name",
            ),
            (
                r#"{"contentType":"text/*"}"#,
                r#""ok""#,
                Excluded,
                "list or range",
            ),
            (
                r#"{"contentType":"multipart/mixed"}"#,
                r#""ok""#,
                Excluded,
                "(OA31-073, OA31-132)",
            ),
            (
                r#"{"contentType":"multipart/example+json"}"#,
                r#""ok""#,
                Excluded,
                "(OA31-073, OA31-132)",
            ),
            (
                r#"{"contentType":"multipart/form-data"}"#,
                r#""ok""#,
                NotSupported,
                "nested form content (OA31-078, OA31-135)",
            ),
            (
                r#"{"contentType":"application/x-www-form-urlencoded"}"#,
                r#""ok""#,
                NotSupported,
                "nested form content (OA31-078, OA31-135)",
            ),
        ] {
            let encoding = Value::parse(format!(r#"{{"v":{encoding}}}"#), limits.clone()).unwrap();
            let input = JsonValue::parse(format!(r#"{{"v":{input}}}"#)).unwrap();
            for multi in [false, true] {
                if !multi && cause == "name" {
                    continue;
                }
                let form = form(None, Some(&encoding));
                let error = if multi {
                    multipart(input.view(), form, &limits).err()
                } else {
                    urlencoded(input.view(), form, &limits).err()
                }
                .expect("form refusal");
                assert_eq!(error.reason.class, Some(class), "{error:?}");
                assert!(error.reason.message.contains(cause), "{error:?}");
            }
        }
    }

    #[test]
    fn deep_object_delimiter_remedy_applies_to_data_keys() {
        let limits = Limits::default();
        for (name, key, reason) in [
            (
                "f[x]",
                "a",
                "its data holds a delimiter of deepObject (OA31-067)",
            ),
            (
                "f",
                "a[x]",
                "its data holds a delimiter of deepObject (OA31-067). Send it without that character; this style cannot carry it in a value",
            ),
        ] {
            let encoding = Value::parse(
                format!(r#"{{"{name}":{{"style":"deepObject","explode":true}}}}"#),
                limits.clone(),
            )
            .unwrap();
            let input = JsonValue::parse(format!(r#"{{"{name}":{{"{key}":"1"}}}}"#)).unwrap();
            let why = urlencoded(input.view(), form(None, Some(&encoding)), &limits).unwrap_err();
            assert_eq!(&*why.reason.message, reason);
        }
    }

    #[test]
    fn encoding_refusals_identify_the_declaration_or_writer_limit() {
        use crate::RefusalClass::{NotSupported, Unusable};
        let limits = Limits::default();
        let input = JsonValue::parse(r#"{"v":"ok"}"#).unwrap();
        for (encoding, class, cause) in [
            (
                "[]",
                Unusable,
                "the encoding map is not an object (OA31-023)",
            ),
            (
                r#"{"v":5}"#,
                Unusable,
                "an Encoding Object is not an object (OA31-023)",
            ),
            (
                r#"{"v":{"contentType":5}}"#,
                Unusable,
                "a malformed contentType (OA31-078)",
            ),
            (
                r#"{"v":{"contentType":"text/"}}"#,
                Unusable,
                "a malformed contentType (OA31-078)",
            ),
            (
                r#"{"v":{"explode":"yes"}}"#,
                Unusable,
                r#"its Encoding Object's explode is the string "yes", but must be a boolean (OA31-023)"#,
            ),
            (
                r#"{"v":{"allowReserved":1}}"#,
                Unusable,
                "its Encoding Object's allowReserved is 1, but must be a boolean (OA31-023)",
            ),
            (
                r#"{"v":{"headers":[]}}"#,
                Unusable,
                "headers field is not an object (OA31-023)",
            ),
            (
                r#"{"v":{"headers":{"X":5}}}"#,
                Unusable,
                "not a Header Object (OA31-023)",
            ),
            (
                r#"{"v":{"headers":{"X":{"in":"header"}}}}"#,
                Unusable,
                "not a Header Object (OA31-023)",
            ),
            (
                r#"{"v":{"headers":{"X":{"required":"true"}}}}"#,
                Unusable,
                r#"required field is the string "true", but must be a boolean (OA31-023)"#,
            ),
            (
                r#"{"v":{"headers":{"X":{"required":true}}}}"#,
                Unusable,
                "nothing supplies its value (OA31-083)",
            ),
            (
                r#"{"v":{"headers":{"X":{"$ref":5}}}}"#,
                Unusable,
                "$ref is not a string (OA31-023)",
            ),
            (
                r##"{"v":{"headers":{"X":{"$ref":"#/components/headers/X"}}}}"##,
                NotSupported,
                "does not resolve part header references (OA31-135)",
            ),
        ] {
            let encoding = Value::parse(encoding, limits.clone()).unwrap();
            let why = multipart(input.view(), form(None, Some(&encoding)), &limits)
                .err()
                .expect("expected encoding refusal");
            assert_eq!(why.reason.class, Some(class), "{why:?}");
            assert!(why.reason.message.contains(cause), "{why:?}");
        }
    }

    #[test]
    fn projection_cites_the_part_name_rule_in_both_encoding_branches() {
        let limits = Limits::default();
        let schema = Value::parse(
            r#"{"type":"object","properties":{"é":{"type":"string"}}}"#,
            limits.clone(),
        )
        .unwrap();
        let styled = Value::parse(r#"{"é":{"style":"form"}}"#, limits).unwrap();
        for encoding in [None, Some(&styled)] {
            let message = unprojected(form(Some(&schema), encoding), true).unwrap();
            assert!(message.ends_with("(OA31-082)."), "{message}");
        }
    }

    #[test]
    fn an_overflowing_form_work_count_names_its_bound() {
        let why = Unsendable::body(form_work_limit(&Limits::default()));
        assert_eq!(why.reason.limit, Some("limits.form_work"));
        assert_eq!(Some(crate::RefusalClass::NotSupported), why.reason.class);
    }

    #[test]
    fn a_joined_style_value_is_charged_as_each_piece_is_built() {
        // `1e255` is five octets of input and a 256-character numeral. A joined value of
        // 2,000 of them would build 512,000 octets of pieces; within a 4 KiB body budget,
        // each piece is charged as it is produced, so at most one piece past the budget is
        // ever built, in either form media type and for an array or an object.
        const LIMIT: usize = 4096;
        let numeral = 256;
        let array = format!("[{}]", vec!["1e255"; 2000].join(","));
        let object = format!(
            "{{{}}}",
            (0..2000)
                .map(|i| format!(r#""k{i:04}":1e255"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        let limits = Limits {
            body_bytes: LIMIT,
            ..Limits::default()
        };
        for value in [array, object] {
            let body = JsonValue::parse(format!(r#"{{"v":{value}}}"#)).unwrap();
            for style in ["form", "spaceDelimited", "pipeDelimited"] {
                let encoding = Value::parse(
                    format!(r#"{{"v":{{"style":"{style}","explode":false}}}}"#),
                    Limits::default(),
                )
                .unwrap();
                for multipart in [false, true] {
                    BUILT.with(|b| b.set(0));
                    let written = if multipart {
                        super::multipart(body.view(), form(None, Some(&encoding)), &limits).is_ok()
                    } else {
                        urlencoded(body.view(), form(None, Some(&encoding)), &limits).is_ok()
                    };
                    assert!(!written, "{style} {multipart}");
                    let built = BUILT.with(std::cell::Cell::get);
                    assert!(
                        built <= LIMIT + 2 * numeral,
                        "{style} {multipart}: {built} octets built"
                    );
                }
            }
        }
    }

    fn form<'a>(schema: Option<&'a Value>, encoding: Option<&'a Value>) -> Form<'a> {
        Form {
            schema,
            unreadable: None,
            schema_issue: None,
            encoding,
            openapi30: false,
            ..Form::default()
        }
    }

    #[test]
    fn multipart_default_applies_to_text_parts_without_an_explicit_charset() {
        // OA31-074. The corpus exercises the style branch. The text row of the media
        // branch also takes the form default when the part's own charset is absent.
        let limits = Limits::default();
        let body = JsonValue::parse(r#"{"_charset_":"Us-AsCiI","note":"café"}"#).unwrap();
        let schema = Value::parse(
            r#"{"type":"object","properties":{"_charset_":{"type":"string"},"note":{"type":"string"}}}"#,
            limits.clone(),
        ).unwrap();
        let error = multipart(body.view(), form(Some(&schema), None), &limits)
            .err()
            .unwrap();
        assert!(
            matches!(&error.subject, crate::content::BodySubject::Member(name) if name == "note")
        );
        assert_eq!(error.reason.class, Some(crate::RefusalClass::CannotBeSent));
        assert!(error.reason.message.contains("_charset_"));
        assert!(urlencoded(body.view(), form(Some(&schema), None), &limits).is_ok());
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
        assert!(urlencoded(body.view(), form(None, None), &limits(4096, 1024)).is_err());
        // The same budget for each limit: 64 fields of 1,026 bytes, with the 63 `&`.
        let fits = 64 * 1026 + 63;
        let text = urlencoded(body.view(), form(None, None), &limits(fits, 64)).unwrap();
        assert_eq!(text.len(), fits);
        assert!(urlencoded(body.view(), form(None, None), &limits(fits - 1, 64)).is_err());
        assert!(urlencoded(body.view(), form(None, None), &limits(fits, 63)).is_err());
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
            .is_err()
        );
        assert!(urlencoded(body.view(), form(None, Some(&encoding)), &limits(fits, 64)).is_ok());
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
            FieldContent::Styled(_) | FieldContent::FramedStyle(_) => 0,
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
        assert!(multipart(body.view(), form(schema, None), &metadata(63, copied)).is_err());
        assert!(multipart(body.view(), form(schema, None), &metadata(64, copied - 1)).is_err());
        // A style-branch member's parts are charged alike, each with the name it carries.
        let styled = 64 * 1024;
        assert!(
            multipart(
                body.view(),
                form(None, Some(&encoding)),
                &metadata(64, styled)
            )
            .is_ok_and(|fields| matches!(fields[0].content, FieldContent::Styled(_)))
        );
        assert!(
            multipart(
                body.view(),
                form(None, Some(&encoding)),
                &metadata(63, styled)
            )
            .is_err()
        );
        assert!(
            multipart(
                body.view(),
                form(None, Some(&encoding)),
                &metadata(64, styled - 1)
            )
            .is_err()
        );
        // More contributing members than `form_fields` cannot be sent.
        let wide = JsonValue::parse(r#"{"a":1,"b":2,"c":null}"#).unwrap();
        let fields = |form_fields| Limits {
            form_fields,
            ..Limits::default()
        };
        assert!(urlencoded(wide.view(), form(None, None), &fields(1)).is_err());
        assert_eq!(
            urlencoded(wide.view(), form(None, None), &fields(2))
                .as_deref()
                .ok(),
            Some("a=1&b=2")
        );
    }

    /// Whether the client prepares `fields` for the `multipart/form-data` body of
    /// `document`'s one target under `limits`.
    fn prepared(document: &str, fields: &[Field], limits: Limits) -> bool {
        let document = dynamic_openapi_client::Document::parse(document, None, limits).unwrap();
        let operation = document
            .operation("/upload", dynamic_openapi_client::inspect::Method::Post)
            .unwrap();
        let parts = client_parts(fields);
        operation
            .request()
            .media("multipart/form-data")
            .form_fields(client_fields(fields, &parts))
            .prepare()
            .is_ok()
    }
    /// The least value of a limit at most `upper` under which `holds`, which holds for every
    /// greater value, or `None` when it does not hold at `upper`.
    fn least(upper: usize, holds: impl Fn(usize) -> bool) -> Option<usize> {
        if !holds(upper) {
            return None;
        }
        let (mut low, mut high) = (0, upper);
        while low < high {
            let middle = low + (high - low) / 2;
            if holds(middle) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        Some(low)
    }

    #[test]
    fn multipart_content_is_charged_as_the_client_charges_it() {
        // For each body, the least `body_bytes`, `form_work`, `form_metadata_bytes` and
        // `boundary_attempts` under which the adapter writes it are the least under which
        // the client frames it: the boundary lines and part headers, a binary part's
        // filename, the work of planning, scanning and writing every part, reading each
        // member's Encoding headers, and each boundary the parts hold.
        let long = "x".repeat(10_000);
        let boundary = |k: usize| format!("openapi-boundary-{k:016x}");
        let all: String = (0..16).map(boundary).collect::<Vec<_>>().join(" ");
        let string = serde_json_compat::json!({"type": "string"});
        let strings = serde_json_compat::json!({"type": "array", "items": {"type": "string"}});
        let style = |style: &str, explode: bool| serde_json_compat::json!({"style": style, "explode": explode});
        let cases = [
            (
                "3.1.2",
                serde_json_compat::json!({"a": string, "": string}),
                serde_json_compat::json!({}),
                serde_json_compat::json!({"a": "hello", "": "x"}),
            ),
            (
                "3.1.2",
                serde_json_compat::json!({"f": {}, "o": {"type": "object"}}),
                serde_json_compat::json!({}),
                serde_json_compat::json!({"f": "AAEC", "o": {"k": 1, "j": [true]}}),
            ),
            (
                "3.1.2",
                serde_json_compat::json!({"tags": strings, "t": string}),
                serde_json_compat::json!({
                    "tags": {"headers": {"X-A": {}, "Content-Type": {}, "X-B": {"required": false}}},
                    "t": {"headers": {"content-type": {}}}
                }),
                serde_json_compat::json!({"tags": ["x", "", long], "t": long}),
            ),
            (
                "3.1.2",
                serde_json_compat::json!({"s": strings, "j": strings, "n": {"type": "array"}}),
                serde_json_compat::json!({
                    "s": style("form", true),
                    "j": style("form", false),
                    "n": {"style": "form", "headers": {"X-A": {}}}
                }),
                serde_json_compat::json!({"s": ["a", "", long], "j": ["a", long], "n": [1, 2.50, true]}),
            ),
            (
                "3.1.2",
                serde_json_compat::json!({}),
                serde_json_compat::json!({
                    "sp": style("spaceDelimited", false),
                    "pi": style("pipeDelimited", false),
                    "d": style("deepObject", true),
                    "o": style("form", true),
                    "c": style("form", false)
                }),
                serde_json_compat::json!({
                    "sp": {"k": "v", "x": long},
                    "pi": ["a", long, "b"],
                    "d": {"a": "1", "b": long},
                    "o": {"m": "1", "n": "2"},
                    "c": {"m": "1", "n": "2"}
                }),
            ),
            (
                "3.0.4",
                serde_json_compat::json!({"a": string, "f": {"type": "string", "format": "binary"}}),
                serde_json_compat::json!({"a": {"headers": {"X-A": {}, "X-B": {}}}}),
                serde_json_compat::json!({"a": long, "f": "AAEC"}),
            ),
            // Parts that hold the first boundaries, so the client tries the next.
            (
                "3.1.2",
                serde_json_compat::json!({"a": string, "f": {}}),
                serde_json_compat::json!({}),
                serde_json_compat::json!({
                    "a": format!("{} and {}", boundary(0), boundary(2)),
                    "f": "b3BlbmFwaS1ib3VuZGFyeS0wMDAwMDAwMDAwMDAwMDAx"
                }),
            ),
            (
                "3.1.2",
                serde_json_compat::json!({}),
                serde_json_compat::json!({"s": style("form", true)}),
                serde_json_compat::json!({"s": [boundary(0), boundary(1)], "t": "x"}),
            ),
            // A name holds a boundary only where a part carries it.
            (
                "3.1.2",
                serde_json_compat::json!({}),
                serde_json_compat::json!({}),
                serde_json_compat::json!({boundary(0): "x", boundary(1): [null], "t": "y"}),
            ),
        ];
        for (version, properties, encoding, body) in cases {
            let media = serde_json_compat::json!({
                "schema": {"type": "object", "properties": properties},
                "encoding": encoding
            });
            let document = serde_json_compat::json!({
                "openapi": version,
                "info": {"title": "Upload", "version": "1"},
                "servers": [{"url": "https://api.example"}],
                "paths": {"/upload": {"post": {
                    "requestBody": {"content": {"multipart/form-data": media}},
                    "responses": {"204": {"description": "empty"}}
                }}}
            })
            .to_string();
            let schema = Value::parse(media["schema"].to_string(), Limits::default()).unwrap();
            let encoding = Value::parse(media["encoding"].to_string(), Limits::default()).unwrap();
            let form = Form {
                schema: Some(&schema),
                unreadable: None,
                schema_issue: None,
                encoding: Some(&encoding),
                openapi30: version.starts_with("3.0"),
                ..Form::default()
            };
            let body = JsonValue::parse(body.to_string()).unwrap();
            let fields = multipart(body.view(), form, &Limits::default()).unwrap();
            let defaults = Limits::default();
            let limits = |set: &dyn Fn(&mut Limits)| {
                let mut limits = Limits::default();
                set(&mut limits);
                limits
            };
            type Set = fn(&mut Limits, usize);
            let settings: [(&str, usize, Set); 4] = [
                ("body_bytes", defaults.body_bytes, |l, v| l.body_bytes = v),
                ("form_work", defaults.form_work, |l, v| l.form_work = v),
                (
                    "form_metadata_bytes",
                    defaults.form_metadata_bytes,
                    |l, v| l.form_metadata_bytes = v,
                ),
                ("boundary_attempts", defaults.boundary_attempts, |l, v| {
                    l.boundary_attempts = v
                }),
            ];
            for (name, upper, set) in settings {
                let adapter = least(upper, |value| {
                    multipart(body.view(), form, &limits(&|l| set(l, value))).is_ok()
                });
                let client = least(upper, |value| {
                    prepared(&document, &fields, limits(&|l| set(l, value)))
                });
                assert!(client.is_some(), "{version} {media} {name}");
                assert_eq!(adapter, client, "{version} {media} {name}");
            }
        }
        // Parts holding every boundary the client tries leave it none: both refuse.
        let schema = Value::parse(r#"{"type":"object"}"#, Limits::default()).unwrap();
        let body = JsonValue::parse(serde_json_compat::json!({"a": all}).to_string()).unwrap();
        let empty = Value::parse("{}", Limits::default()).unwrap();
        let form = Form {
            schema: Some(&schema),
            unreadable: None,
            schema_issue: None,
            encoding: Some(&empty),
            openapi30: false,
            ..Form::default()
        };
        assert!(multipart(body.view(), form, &Limits::default()).is_err());
    }

    #[test]
    fn form_fields_counts_only_members_that_send_a_field() {
        // The client counts against `form_fields` each field it takes, and a member that sends
        // nothing gives it none: a null member, a media-branch array with no item that is not
        // null, and a style-branch `[]` or `{}`, which are undefined. So the least
        // `form_fields` under which the adapter writes a multipart body is the least under
        // which the client prepares it, the number of members that send a part; and in
        // form-urlencoded content, members that send a pair.
        let properties = serde_json_compat::json!({
            "a": {"type": "string"},
            "b": {"type": "array", "items": {"type": "string"}},
            "e": {"type": "array", "items": {"type": "string"}},
            "n": {"type": "array", "items": {"type": "string"}}
        });
        let style = serde_json_compat::json!({"style": "form", "explode": true});
        let encoding = serde_json_compat::json!({"s": style, "se": style, "so": style});
        let body = serde_json_compat::json!({
            "a": "x", "b": ["y", null], "m": {}, "s": ["1"],
            "e": [], "n": [null, null], "z": null, "se": [], "so": {}
        });
        let sending = 4;
        let media = serde_json_compat::json!({
            "schema": {"type": "object", "properties": properties},
            "encoding": encoding
        });
        let document = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Upload", "version": "1"},
            "servers": [{"url": "https://api.example"}],
            "paths": {"/upload": {"post": {
                "requestBody": {"content": {"multipart/form-data": media}},
                "responses": {"204": {"description": "empty"}}
            }}}
        })
        .to_string();
        let schema = Value::parse(media["schema"].to_string(), Limits::default()).unwrap();
        let encoding = Value::parse(media["encoding"].to_string(), Limits::default()).unwrap();
        let form = Form {
            schema: Some(&schema),
            unreadable: None,
            schema_issue: None,
            encoding: Some(&encoding),
            openapi30: false,
            ..Form::default()
        };
        let body = JsonValue::parse(body.to_string()).unwrap();
        let fields = |form_fields| Limits {
            form_fields,
            ..Limits::default()
        };
        let written = multipart(body.view(), form, &Limits::default()).unwrap();
        assert_eq!(written.len(), sending);
        let adapter = least(16, |n| multipart(body.view(), form, &fields(n)).is_ok());
        let client = least(16, |n| prepared(&document, &written, fields(n)));
        assert_eq!(client, Some(sending));
        assert_eq!(adapter, client);
        assert_eq!(
            least(16, |n| urlencoded(body.view(), form, &fields(n)).is_ok()),
            Some(sending)
        );
        // Empty and null items send no part. An encoded string sends one part (OA31-084).
        let coded = Value::parse(
            r#"{"type":"object","properties":{"c":{"type":"array","items":{"contentEncoding":"base64"}}}}"#,
            Limits::default(),
        )
        .unwrap();
        let coded = Form {
            schema: Some(&coded),
            unreadable: None,
            schema_issue: None,
            encoding: None,
            openapi30: false,
            ..Form::default()
        };
        for (text, count) in [
            (r#"{"a":"x","c":[]}"#, 1),
            (r#"{"a":"x","c":[null]}"#, 1),
            (r#"{"a":"x","c":["AA=="]}"#, 2),
        ] {
            let body = JsonValue::parse(text).unwrap();
            let written = multipart(body.view(), coded, &Limits::default()).unwrap();
            assert_eq!(written.len(), count, "{text}");
        }
    }

    #[test]
    fn compact_json_is_bounded_in_depth_and_length() {
        let nested = |levels: usize| format!("{}1{}", "[".repeat(levels), "]".repeat(levels));
        for (levels, depth, written) in [(200, 128, false), (128, 128, true), (129, 128, false)] {
            let value = JsonValue::parse(nested(levels)).unwrap();
            assert_eq!(
                compact(value.view(), 256, depth, usize::MAX).map(|_| ()),
                if written {
                    Ok(())
                } else {
                    Err(Unwritten::Depth)
                },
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
            Ok(full.as_str())
        );
        assert_eq!(
            compact(value.view(), 256, 128, full.len() - 1),
            Err(Unwritten::Length)
        );
        assert_eq!(
            compact(value.view(), 200, 128, usize::MAX),
            Err(Unwritten::Numeral)
        );
    }
}
