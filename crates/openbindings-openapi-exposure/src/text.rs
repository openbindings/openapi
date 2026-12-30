//! Values as texts, and the paths that hold them.
use openbindings::{JsonKind, JsonLimits, JsonRef, JsonValue};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeMap};

const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// A type whose every value one text can hold, and be read back from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Scalar {
    String,
    Integer,
    Number,
    Boolean,
}

impl Scalar {
    pub fn named(name: &str) -> Option<Self> {
        let all = [Self::String, Self::Integer, Self::Number, Self::Boolean];
        all.into_iter().find(|scalar| scalar.name() == name)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
        }
    }
    /// The type of a list that holds both. An integer is a number too.
    pub fn with(self, other: Self) -> Option<Self> {
        match (self, other) {
            _ if self == other => Some(self),
            (Self::Integer, Self::Number) | (Self::Number, Self::Integer) => Some(Self::Number),
            _ => None,
        }
    }
    /// The JSON text of what a text says. A number keeps its digits.
    pub fn read(self, text: &str) -> Option<String> {
        let number = || {
            let value = JsonValue::parse(text).ok()?;
            Some(text.trim() == text && value.kind() == JsonKind::Number)
        };
        match self {
            Self::String => return serde_json::to_string(text).ok(),
            Self::Boolean => matches!(text, "true" | "false"),
            Self::Integer | Self::Number => number()?,
        }
        .then(|| text.to_owned())
    }
}

/// What a member's value is, as far as texts can hold it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Texts {
    One(Scalar),
    List(Scalar),
    Object(Keys),
    /// Any value, as its JSON text.
    Json,
}
/// The members of an object that texts can hold.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Keys {
    pub fields: BTreeMap<String, Scalar>,
    /// What every other member is, where the schema gives them one type.
    pub others: Option<Scalar>,
    /// No member beyond those.
    pub closed: bool,
}
type Piece<'t> = Result<Cow<'t, str>, &'static str>;
type Named<'t> = Result<(Cow<'t, str>, Cow<'t, str>), &'static str>;
const OTHER: &str = "is not of its type";
impl Keys {
    pub fn scalar(&self, name: &str) -> Option<Scalar> {
        self.fields.get(name).copied().or(self.others)
    }
}
impl Texts {
    /// A schema that says this and no more.
    pub fn schema(&self) -> Value {
        let plain = |scalar: &Scalar| json!({"type": scalar.name()});
        match self {
            Self::One(scalar) => plain(scalar),
            Self::List(scalar) => json!({"type": "array", "items": plain(scalar)}),
            Self::Object(keys) => {
                let fields = keys.fields.iter();
                let fields = fields.map(|(name, scalar)| (name.clone(), plain(scalar)));
                let others = keys
                    .others
                    .as_ref()
                    .map(plain)
                    .unwrap_or((!keys.closed).into());
                json!({"type": "object", "properties": Value::Object(fields.collect()), "additionalProperties": others})
            }
            Self::Json => json!({}),
        }
    }
    /// The JSON text of one value or a list, from the decoded text of each of its pieces.
    pub fn read<'t>(
        &self,
        pieces: impl IntoIterator<Item = Piece<'t>>,
    ) -> Result<String, &'static str> {
        let (Self::One(scalar) | Self::List(scalar)) = self else {
            return Err(OTHER);
        };
        let mut read = String::new();
        for piece in pieces {
            if !read.is_empty() {
                read.push(',');
            }
            read.push_str(&scalar.read(&piece?).ok_or(OTHER)?);
        }
        Ok(match self {
            Self::List(_) => format!("[{read}]"),
            _ => read,
        })
    }
    /// The JSON text of an object, from the decoded name and text of each of its members.
    pub fn keyed<'t>(
        &self,
        pairs: impl IntoIterator<Item = Named<'t>>,
    ) -> Result<String, &'static str> {
        let Self::Object(keys) = self else {
            return Err(OTHER);
        };
        let mut read = BTreeMap::new();
        for pair in pairs {
            let (name, text) = pair?;
            let scalar = keys
                .scalar(&name)
                .ok_or("has a member that is not described")?;
            let value = scalar
                .read(&text)
                .ok_or("has a member that is not of its type")?;
            if read.insert(name.into_owned(), value).is_some() {
                return Err("has a member twice");
            }
        }
        Ok(object(&read.into_iter().collect::<Vec<_>>()))
    }
}

pub(crate) fn segment(key: &str) -> String {
    utf8_percent_encode(key, UNRESERVED).to_string()
}
/// Nothing where a percent sign has no two hex digits (RFC 3986 section 2.1), or where the
/// octets are not UTF-8.
pub(crate) fn decoded(raw: &str) -> Option<String> {
    let hex = |rest: &str| {
        let two = rest.as_bytes().get(..2);
        two.is_some_and(|two| two.iter().all(u8::is_ascii_hexdigit))
    };
    if !raw.split('%').skip(1).all(hex) {
        return None;
    }
    percent_decode_str(raw).decode_utf8().ok().map(Into::into)
}
/// Why [`mixes_pipes`] refuses.
pub(crate) const MIXED: &str = "has both a | and a %7C, and nothing says which of them is data";
/// Whether a raw text in the style `pipeDelimited` has its delimiter in both ways. OpenAPI
/// writes it as `%7C`, and many callers send a plain `|`. Each is read where it stands alone.
pub(crate) fn mixes_pipes(raw: &str) -> bool {
    raw.contains('|') && (raw.contains("%7C") || raw.contains("%7c"))
}
/// An object whose members keep the texts they have. Of a member that is there twice the last
/// one counts.
pub(crate) fn object(members: &[(String, String)]) -> String {
    let members: BTreeMap<_, _> = members.iter().map(|(name, text)| (name, text)).collect();
    let members = members.into_iter();
    let members = members.map(|(name, text)| format!("{}:{text}", Value::from(&**name)));
    format!("{{{}}}", members.collect::<Vec<_>>().join(","))
}

/// Why callers cannot read this JSON back as it is, if they cannot. The kind reads no text with
/// half a surrogate pair, and of a member name that is there twice it keeps the last (OA31-122).
pub(crate) fn unread(value: JsonRef<'_>) -> Option<&'static str> {
    if value.to_owned().has_duplicate_names() {
        return Some(
            "it has an object with one member name twice, of which callers keep the last only",
        );
    }
    halved(value).then_some("it has a text with half a surrogate pair, which callers cannot read")
}
/// Why JSON that was sent is refused, though it follows the grammar: no two readers have to
/// agree on it (RFC 8259 sections 4 and 8.2), and no caller of the kind sends such a text
/// (OA31-053).
pub(crate) fn unsound(value: &JsonValue) -> Option<&'static str> {
    if value.has_duplicate_names() {
        return Some("has a member twice");
    }
    halved(value.view()).then_some("has a text with half of a surrogate pair")
}
/// Whether a text or a member's name has half of a surrogate pair, at any depth.
fn halved(value: JsonRef<'_>) -> bool {
    let mut left = vec![value];
    while let Some(one) = left.pop() {
        // Bytes are Base64 to callers.
        let text = one.kind() == JsonKind::String && one.native_octets().is_none();
        let mut halved = text && one.as_str().is_none();
        for member in one.members().into_iter().flatten() {
            halved |= member.name.as_str().is_none();
            left.push(member.value);
        }
        if halved {
            return true;
        }
        left.extend(one.elements().into_iter().flatten());
    }
    false
}

/// Limits for a text that is written here, from bytes whose number was compared as they came.
pub(crate) fn uncounted(mut limits: JsonLimits) -> JsonLimits {
    limits.max_bytes = usize::MAX;
    limits
}

/// What a fixed name or value in the query of a path says, and nothing where it is no such text.
pub(crate) fn query_text(raw: &str) -> Option<String> {
    // RFC 3986 section 3.4.
    let query = |octet: u8| unreserved(octet) || b"%!$&'()*+,;=:@/?".contains(&octet);
    raw.bytes()
        .all(query)
        .then(|| decoded(&raw.replace('+', " ")))?
}

/// What stands in one part of a path: fixed text and fields, one after the other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Bit<'a> {
    Text(&'a str),
    Field(&'a str),
}
pub(crate) fn bits(part: &str) -> Vec<Bit<'_>> {
    let (mut found, mut rest) = (vec![], part);
    while let Some(start) = rest.find('{') {
        let Some(length) = rest[start..].find('}') else {
            break; // No field, and `fields` refuses the brace.
        };
        if start > 0 {
            found.push(Bit::Text(&rest[..start]));
        }
        found.push(Bit::Field(&rest[start + 1..start + length]));
        rest = &rest[start + length + 1..];
    }
    if !rest.is_empty() {
        found.push(Bit::Text(rest));
    }
    found
}
pub(crate) fn unreserved(octet: u8) -> bool {
    octet.is_ascii_alphanumeric() || b"-._~".contains(&octet)
}
/// Whether a path can hold this character both as itself and percent-encoded, and says two
/// different things so (RFC 3986 sections 2.2 and 3.3).
pub(crate) fn delimits(octet: u8) -> bool {
    b"!$&'()*+,;=:@".contains(&octet)
}
/// What each piece of a raw text says, and where it starts, with the end of the text as the last
/// place. Two spellings are one address exactly where they say the same, and nothing else here
/// decides that. RFC 3986 has three cases:
/// - An unreserved character is itself with and without a percent sign (section 6.2.2.2).
/// - A delimiter in a triple is data, and marked. The character itself is not (section 2.2).
/// - A path holds everything else in a triple only, so it is marked without one too. A key of
///   a source can have it so, and callers encode it, as a percent sign that starts no triple
///   (OA31-091).
pub(crate) fn says(raw: &str) -> (Vec<(bool, u8)>, Vec<usize>) {
    let octets = raw.as_bytes();
    let hex = |at: usize| char::from(*octets.get(at)?).to_digit(16);
    let (mut found, mut places) = (vec![], vec![0]);
    let mut at = 0;
    while let Some(octet) = octets.get(at) {
        let digits = hex(at + 1).zip(hex(at + 2)).filter(|_| *octet == b'%');
        let triple = digits.and_then(|(high, low)| u8::try_from(high * 16 + low).ok());
        found.push(match triple {
            Some(octet) => (!unreserved(octet), octet),
            None => (!unreserved(*octet) && !delimits(*octet), *octet),
        });
        at += if triple.is_some() { 3 } else { 1 };
        places.push(at);
    }
    (found, places)
}

/// The value of a raw text, also where a percent sign starts no triple.
fn said(raw: &str) -> Option<String> {
    let octets = says(raw).0.into_iter().map(|(_, octet)| octet);
    String::from_utf8(octets.collect()).ok()
}
/// Whether two raw texts say the same.
pub(crate) fn same(one: &str, other: &str) -> bool {
    says(one).0 == says(other).0
}

/// The fields of a path, or why it is no path that this can serve.
pub(crate) fn fields(path: &str) -> Result<Vec<&str>, String> {
    const PART: &str = "each part of a path here is fixed text, one {name}, or both";
    let parts = path.strip_prefix('/').ok_or("a path starts with /")?;
    let real = |text: &str| decoded(text).is_some_and(|it| !matches!(&*it, "" | "." | ".."));
    let name = |octet: u8| unreserved(octet) || octet == b'%';
    // What RFC 3986 section 3.3 lets a segment hold.
    let fixed = |octet: u8| name(octet) || delimits(octet);
    let mut found = Vec::new();
    for part in parts.split('/') {
        let bits = bits(part);
        let good = |bit: &Bit| match bit {
            Bit::Text(text) => text.bytes().all(fixed) && decoded(text).is_some(),
            Bit::Field(field) => field.bytes().all(name) && real(field),
        };
        let whole = match &bits[..] {
            [] => false,
            [Bit::Text(text)] => real(text),
            _ => true,
        };
        if !whole || !bits.iter().all(good) {
            return Err(PART.into());
        }
        let both = |two: &[Bit]| matches!(two, [Bit::Field(_), Bit::Field(_)]);
        if bits.windows(2).any(both) {
            return Err("two fields in one part of a path need fixed text between them".into());
        }
        found.extend(bits.into_iter().filter_map(|bit| match bit {
            Bit::Field(name) => Some(name),
            Bit::Text(_) => None,
        }));
    }
    Ok(found)
}

/// What the fields of `template` hold in `path`, still percent-encoded.
pub(crate) fn fits<'a>(template: &str, path: &'a str) -> Option<Vec<Cow<'a, str>>> {
    let (mut asked, mut given) = (template.split('/'), path.split('/'));
    let mut found = Vec::new();
    loop {
        match (asked.next(), given.next()) {
            (None, None) => return Some(found),
            (Some(asked), Some(given)) => found.extend(fit(asked, given)?),
            _ => return None,
        }
    }
}
/// The same for one part, cut from the raw text, whose escapes are read once by whoever reads
/// the fields. Text before a field ends it at its first occurrence, which is right
/// because no mapping is made where the field could hold that text itself.
fn fit<'a>(asked: &str, given: &'a str) -> Option<Vec<Cow<'a, str>>> {
    let bits = bits(asked);
    match &bits[..] {
        [Bit::Field(_)] => return (!given.is_empty()).then(|| vec![Cow::Borrowed(given)]),
        [] | [Bit::Text(_)] => return same(asked, given).then(Vec::new),
        _ => {}
    }
    let (all, places) = says(given);
    let raw = |from: usize, to: usize| Cow::Borrowed(&given[places[from]..places[to]]);
    let (mut from, mut open, mut found) = (0, false, vec![]);
    for (at, bit) in bits.iter().enumerate() {
        let Bit::Text(text) = bit else {
            open = true;
            continue;
        };
        let (text, _) = says(text);
        let rest = &all[from..];
        let length = match open {
            false => rest.starts_with(&text).then_some(0),
            true if at + 1 == bits.len() => rest.strip_suffix(&*text).map(<[_]>::len),
            true => rest.windows(text.len()).position(|it| it == text),
        }?;
        if open {
            found.push(raw(from, from + length));
        }
        from += length + text.len();
        open = false;
    }
    if open {
        found.push(raw(from, all.len()));
    } else if from < all.len() {
        return None;
    }
    (!found.iter().any(|it| it.is_empty())).then_some(found)
}

/// The fixed parts, which decide where a request fits several paths.
pub(crate) fn fixed(path: &str) -> Vec<bool> {
    path.split('/').map(|part| !part.contains('{')).collect()
}

/// What fields of one path hold where a request fits another path too.
pub(crate) type Pins = Vec<(String, String)>;

/// Whether some request fits both paths, and what the fields of each then hold, as far as the
/// other's fixed parts say it.
pub(crate) fn common(one: &str, other: &str) -> Option<(Pins, Pins)> {
    let (a, b): (Vec<_>, Vec<_>) = (one.split('/').collect(), other.split('/').collect());
    let (mut of_a, mut of_b) = (vec![], vec![]);
    if a.len() != b.len() {
        return None;
    }
    // Fixed text fills the fields of the other path, or does not fit it.
    let fill = |pins: &mut Pins, part: &str, text: &str| {
        let names = bits(part).into_iter().filter_map(|bit| match bit {
            Bit::Field(name) => Some(name.to_owned()),
            Bit::Text(_) => None,
        });
        for (name, raw) in names.zip(fit(part, text)?) {
            // Octets that are no text are no value, and the paths meet all the same.
            pins.extend(said(&raw).map(|text| (name, text)));
        }
        Some(())
    };
    for (a, b) in a.into_iter().zip(b) {
        match (a.contains('{'), b.contains('{')) {
            (true, false) => fill(&mut of_a, a, b)?,
            (false, true) => fill(&mut of_b, b, a)?,
            (false, false) => same(a, b).then_some(())?,
            (true, true) => meet(&bits(a), &bits(b)).then_some(())?,
        }
    }
    Some((of_a, of_b))
}
/// Whether one text could fit both parts, by the fixed text at their ends.
fn meet(a: &[Bit], b: &[Bit]) -> bool {
    let text = |bit: Option<&Bit>| match bit {
        Some(Bit::Text(text)) => says(text).0,
        _ => vec![],
    };
    let (a1, b1) = (text(a.first()), text(b.first()));
    let (a2, b2) = (text(a.last()), text(b.last()));
    (a1.starts_with(&b1) || b1.starts_with(&a1)) && (a2.ends_with(&b2) || b2.ends_with(&a2))
}

/// Whether every request for `path` fits `kept` too.
pub(crate) fn within(path: &str, kept: &str) -> bool {
    one_path(path, kept) || (!path.contains('{') && fits(kept, path).is_some())
}
/// Whether two paths differ at most in the names of their fields.
pub(crate) fn one_path(one: &str, other: &str) -> bool {
    let alike = |(a, b): (&str, &str)| {
        let (a, b) = (bits(a), bits(b));
        let alike = |(a, b): (&Bit, &Bit)| match (a, b) {
            (Bit::Text(a), Bit::Text(b)) => same(a, b),
            (a, b) => matches!((a, b), (Bit::Field(_), Bit::Field(_))),
        };
        a.len() == b.len() && a.iter().zip(&b).all(alike)
    };
    one.split('/').count() == other.split('/').count()
        && one.split('/').zip(other.split('/')).all(alike)
}
