//! Members in the path, the query, the header and cookies: how each is written, and reading
//! them.
use crate::{
    At, Edition, Refused,
    exposed::Slot,
    text::{Keys, MIXED, Scalar, Texts, decoded, mixes_pipes, uncounted},
};
use dynamic_openapi_client::inspect::MediaType;
use http::{header::COOKIE, request::Parts};
use openbindings::{JsonLimits, JsonValue};
use serde_json::{Value, json};
use std::borrow::Cow;

/// The names of members, each with the JSON text of its value.
pub(crate) type Members = Vec<(String, String)>;
type Read<T> = Result<T, &'static str>;

const CODED: &str = "is no percent-encoded UTF-8";
const PLAIN: &str = "is not plain text";
const TWICE: &str = "is there twice";
const FORM: &str = "is not written as its style says";
const LARGE: &str = "exceeds the input limits";

/// The styles of OpenAPI, and the two kinds of `content` that a parameter can have here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Written {
    Form,
    Simple,
    Label,
    Matrix,
    SpaceDelimited,
    PipeDelimited,
    DeepObject,
    Cookie,
    Json,
    Text,
}
impl Written {
    const STYLES: [(Self, &'static str); 8] = [
        (Self::Form, "form"),
        (Self::Simple, "simple"),
        (Self::Label, "label"),
        (Self::Matrix, "matrix"),
        (Self::SpaceDelimited, "spaceDelimited"),
        (Self::PipeDelimited, "pipeDelimited"),
        (Self::DeepObject, "deepObject"),
        (Self::Cookie, "cookie"),
    ];
    /// The name of the style, and none for `content`.
    fn style(self) -> Option<&'static str> {
        let mut all = Self::STYLES.into_iter();
        all.find(|(it, _)| *it == self).map(|(_, name)| name)
    }
    /// Whether OpenAPI has this style there (3.1.2 section 4.8.12.3, 3.2.1 section 4.12.3).
    fn stands(self, at: At) -> bool {
        match self {
            Self::Form => matches!(at, At::Query | At::Cookie),
            Self::Simple => matches!(at, At::Path | At::Header),
            Self::Label | Self::Matrix => at == At::Path,
            Self::SpaceDelimited | Self::PipeDelimited | Self::DeepObject => at == At::Query,
            Self::Cookie => at == At::Cookie,
            Self::Json | Self::Text => true,
        }
    }
    /// What OpenAPI takes for `explode` where none is stated. For `deepObject` it is what the
    /// kind reads whatever is stated (OA31-059).
    fn explodes(self) -> bool {
        matches!(self, Self::Form | Self::Cookie | Self::DeepObject)
    }
}

/// How a member's value is written at its name. A new mapping and an existing binding give a
/// [`Slot`] the same one, so one reader serves both.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Codec {
    pub written: Written,
    pub explode: bool,
    /// `allowReserved`: reserved characters and percent-encoded triples stand as they are.
    pub reserved: bool,
    /// The value is the whole query, without a name (`in: querystring`).
    pub whole: bool,
    /// Somebody stated it, and it is not only what OpenAPI takes otherwise.
    pub chosen: bool,
    /// `deepObject` of OpenAPI 3.1, which has a form for one plain value too (OA31-059).
    pub lone: bool,
}

/// How a member is written in the path, the query, the header or a cookie: a `style` of
/// OpenAPI, or a `content` with one media type.
///
/// OpenAPI's table of styles says where each may stand, and [`crate::Exposures::new`] refuses
/// any other use by name. An object here has plain values only: a string, a number, an integer
/// or a boolean for each member. [`Style::json`] takes any value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style(pub(crate) Codec);
impl Style {
    fn of(written: Written) -> Self {
        Self(Codec {
            chosen: true,
            ..Codec::new(written)
        })
    }
    /// `form`, for the query and cookies. A list repeats the name, and an object gives each of
    /// its members a pair of its own, without the object's name. With `exploded(false)` the
    /// pieces stand in one pair with commas. A cookie takes one value or a list of one item, and
    /// no object.
    pub fn form() -> Self {
        Self::of(Written::Form)
    }
    /// `simple`, for the path and the header: `a,b`, and `k,v` for an object, or `k=v` with
    /// `exploded(true)`.
    pub fn simple() -> Self {
        Self::of(Written::Simple)
    }
    /// `label`, for the path: `.a,b`, or `.a.b` with `exploded(true)`.
    pub fn label() -> Self {
        Self::of(Written::Label)
    }
    /// `matrix`, for the path: `;name=a,b`, or `;name=a;name=b` with `exploded(true)`.
    pub fn matrix() -> Self {
        Self::of(Written::Matrix)
    }
    /// `spaceDelimited`, for a list or an object in the query: `name=a%20b`.
    pub fn space_delimited() -> Self {
        Self::of(Written::SpaceDelimited)
    }
    /// `pipeDelimited`, for a list or an object in the query: `name=a%7Cb`.
    pub fn pipe_delimited() -> Self {
        Self::of(Written::PipeDelimited)
    }
    /// `deepObject`, for an object in the query: `name[key]=value` for each of its members.
    pub fn deep_object() -> Self {
        Self::of(Written::DeepObject)
    }
    /// `cookie`, for cookies in OpenAPI 3.2. Nothing is percent-encoded, and each item of a
    /// list or member of an object is a cookie of its own.
    pub fn cookie() -> Self {
        Self::of(Written::Cookie)
    }
    /// `content` with `application/json`: the JSON text of any value.
    pub fn json() -> Self {
        Self::of(Written::Json)
    }
    /// `content` with `text/plain`: one text, number or boolean as it is.
    pub fn text() -> Self {
        Self::of(Written::Text)
    }
    /// States `explode`. It changes nothing for one text, number or boolean.
    pub fn exploded(mut self, explode: bool) -> Self {
        self.0.explode = explode;
        self
    }
    /// States `allowReserved`: characters such as `/` and `:` stand unencoded, and a percent
    /// sign with two hex digits stays as it is. So a text such as `%2F` arrives as `/`, which
    /// is [`crate::Loss::Escapes`]. OpenAPI 3.1 has it in the query only.
    pub fn reserved(mut self) -> Self {
        self.0.reserved = true;
        self
    }
}

impl Codec {
    /// What OpenAPI takes where a parameter states no style.
    pub fn usual(at: At) -> Self {
        Self::new(match at {
            At::Query | At::Cookie => Written::Form,
            _ => Written::Simple,
        })
    }
    fn new(written: Written) -> Self {
        Self {
            written,
            explode: written.explodes(),
            reserved: false,
            whole: false,
            chosen: false,
            lone: false,
        }
    }
    /// The whole query as one JSON value or one text.
    pub fn whole(written: Written) -> Self {
        Self {
            whole: true,
            ..Style::of(written).0
        }
    }

    /// The codec that a Parameter Object states, or why none here reads it. Its references are
    /// followed before. The edition settles what a later one adds. Whether the value fits the
    /// style is checked with the member's schema, for a new mapping and an existing binding
    /// alike. `allowEmptyValue` changes nothing that is sent (OA31-055).
    pub fn stated(parameter: &Value, at: At, edition: Edition) -> Read<Self> {
        let whole = parameter["in"] == "querystring";
        if let Some((media, _)) = content(parameter)? {
            let codec = Self::new(represented(media, edition)?);
            let codec = Self {
                whole,
                chosen: true,
                ..codec
            };
            return match edition {
                Edition::V31 if whole => Err("OpenAPI 3.1 has no querystring parameter"),
                _ => Ok(codec),
            };
        }
        if whole {
            return Err("a querystring parameter states its content");
        }
        let flag = |name: &str| match parameter.get(name) {
            None => Ok(None),
            Some(stated) => (stated.as_bool().map(Some))
                .ok_or("explode and allowReserved are each true or false"),
        };
        let mut codec = match parameter.get("style") {
            None => Self::usual(at),
            Some(name) => {
                let mut all = Written::STYLES.into_iter();
                let found = all.find(|(_, style)| name == style).map(|(it, _)| it);
                let old = edition == Edition::V31;
                found
                    .filter(|it| it.stands(at) && !(old && *it == Written::Cookie))
                    .map(Self::new)
                    .ok_or("this edition of OpenAPI has no such style for a parameter there")?
            }
        };
        if let Some(explode) = flag("explode")?.filter(|_| codec.written != Written::DeepObject) {
            codec.explode = explode;
        }
        // Elsewhere it has no effect, as nothing is percent-encoded there or the edition says so.
        codec.reserved = flag("allowReserved")? == Some(true) && codec.reserves(at, edition);
        codec.chosen = true;
        codec.lone = edition == Edition::V31 && codec.written == Written::DeepObject;
        match codec.told(at, edition) {
            None => Ok(codec),
            Some(why) => Err(why),
        }
    }

    /// Whether each member of an object has a pair under its own name.
    pub fn apart(self) -> bool {
        let named = matches!(
            self.written,
            Written::Form | Written::Cookie | Written::Matrix
        );
        named && self.explode
    }

    /// Whether `allowReserved` has an effect there (OA31-065, OA32-016).
    fn reserves(self, at: At, edition: Edition) -> bool {
        self.written.style().is_some()
            && match at {
                At::Query => true,
                At::Path => edition != Edition::V31,
                At::Cookie => edition != Edition::V31 && self.written == Written::Form,
                _ => false,
            }
    }

    /// Why this edition of OpenAPI cannot say it, if it cannot.
    pub fn told(self, at: At, edition: Edition) -> Option<&'static str> {
        let old = edition == Edition::V31;
        if self.whole && old {
            Some("OpenAPI 3.1 has no querystring parameter")
        } else if self.written == Written::Cookie && old {
            Some("OpenAPI 3.1 has no style cookie")
        } else if self.reserved && !self.reserves(at, edition) {
            Some("OpenAPI 3.1 has allowReserved in the query only")
        } else if at == At::Cookie && self.written.style().is_some() && !self.explode && !old {
            Some("OpenAPI 3.2 has no explode: false for a cookie")
        } else {
            None
        }
    }

    /// The schema of a parameter's value, wherever the parameter states it.
    pub fn schema(parameter: &Value) -> Option<&Value> {
        match content(parameter).ok()? {
            Some((_, media)) => media.get("schema"),
            None => parameter.get("schema"),
        }
    }

    /// What a Parameter Object says of this codec, with the schema of its value.
    pub fn describe(self, at: At, schema: Value) -> Value {
        let mut said = json!({});
        let Some(style) = self.written.style() else {
            let media = match self.written {
                Written::Json => "application/json",
                _ => "text/plain",
            };
            said["content"] = json!({(media): {"schema": schema}});
            return said;
        };
        said["schema"] = schema;
        if self.written != Self::usual(at).written {
            said["style"] = style.into();
        }
        // The same words in both editions: 3.1 has no result for deepObject without it.
        if self.explode != self.written.explodes() || self.written == Written::DeepObject {
            said["explode"] = self.explode.into();
        }
        if self.reserved {
            said["allowReserved"] = true.into();
        }
        said
    }

    /// Why OpenAPI has no way to write such a value there in this style.
    pub fn fits(self, at: At, value: &Texts) -> Result<(), String> {
        let Some(style) = self.written.style() else {
            return match (self.written, value) {
                _ if self.explode || self.reserved => {
                    Err("content has neither explode nor allowReserved".into())
                }
                (Written::Text, Texts::List(_) | Texts::Object(_)) => {
                    Err("content as text holds one text, number or boolean".into())
                }
                _ => Ok(()),
            };
        };
        let one = matches!(value, Texts::One(_));
        if !self.written.stands(at) {
            return Err(format!("OpenAPI has no style {style} there"));
        }
        match self.written {
            Written::SpaceDelimited | Written::PipeDelimited if self.explode => {
                Err(format!("OpenAPI gives {style} no result with explode"))
            }
            Written::SpaceDelimited | Written::PipeDelimited if one => {
                Err(format!("{style} takes a list or an object"))
            }
            Written::DeepObject if self.lone && one => Ok(()),
            Written::DeepObject if !matches!(value, Texts::Object(_)) => {
                Err(format!("{style} takes an object"))
            }
            Written::DeepObject if !self.explode => {
                Err(format!("{style} always writes each member apart"))
            }
            // Several pairs, or commas. Neither is one cookie (OA31-072).
            Written::Form if at == At::Cookie && matches!(value, Texts::Object(_)) => Err(
                "form cannot write an object as one cookie. Take Style::cookie or Style::json"
                    .into(),
            ),
            _ if self.reserved && !self.reserves(at, Edition::V32) => Err(format!(
                "allowReserved has no effect for {style} there, as nothing is percent-encoded"
            )),
            _ => Ok(()),
        }
    }

    /// What callers cannot send here although the value's type has it. Their own reader refuses
    /// it before it sends anything (OA31-067, OA31-071, OA31-072).
    pub fn unsent(self, at: At, value: &Texts) -> Vec<&'static str> {
        let list = matches!(value, Texts::List(_) | Texts::Object(_));
        let mut found = vec![];
        let mut add = |when: bool, what| found.extend(when.then_some(what));
        add(
            self.written == Written::SpaceDelimited,
            "with a space inside a piece of it",
        );
        add(
            self.written == Written::PipeDelimited,
            "with a | inside a piece of it",
        );
        add(
            self.written == Written::DeepObject && list,
            "with [ or ] in the name of a member",
        );
        add(
            self.written == Written::Label && self.explode && list,
            "with a . inside a piece of it, also in a number",
        );
        add(
            at == At::Header && list && self.written == Written::Simple,
            "with a comma or = inside a piece of it",
        );
        let comma = matches!(
            self.written,
            Written::Form | Written::Simple | Written::Label | Written::Matrix
        );
        add(
            self.reserved && list && comma && (!self.explode || self.written == Written::Simple),
            "with a comma inside a piece of it",
        );
        add(
            at == At::Cookie && list && self.written == Written::Form,
            "with more than one item",
        );
        add(
            at == At::Cookie && self.written != Written::Form,
            "with a character that a cookie cannot hold, such as a space, a quotation mark or a comma",
        );
        found
    }

    /// Whether the written text of such a value can hold this piece, as [`crate::text::says`]
    /// gives it. The spelling does not count: `%2E` is the point of a number. Only a text writes
    /// an octet that has to stay in a triple.
    pub fn writes(self, value: &Texts, (triple, octet): (bool, u8)) -> bool {
        let scalar = |scalar: Scalar| match scalar {
            Scalar::String => triple || self.reserved || crate::text::unreserved(octet),
            // OA31-060: no exponent, and a point only in what is no integer.
            Scalar::Integer => octet.is_ascii_digit() || octet == b'-',
            Scalar::Number => octet.is_ascii_digit() || b"-.".contains(&octet),
            Scalar::Boolean => b"truefalse".contains(&octet),
        };
        let marks: &[u8] = match self.written {
            Written::Label => b".,=",
            Written::Matrix => b";,=",
            _ => b",=",
        };
        let mark = !triple && marks.contains(&octet);
        match (self.written, value) {
            // The name of the parameter stands in it.
            (Written::Matrix, _) => scalar(Scalar::String) || mark,
            (Written::Json | Written::Text, _) | (_, Texts::Json) => scalar(Scalar::String),
            (Written::Label, Texts::One(it)) => scalar(*it) || octet == b'.',
            (_, Texts::One(it)) => scalar(*it),
            (_, Texts::List(it)) => scalar(*it) || mark,
            (_, Texts::Object(_)) => scalar(Scalar::String) || mark,
        }
    }
}

/// The one media type of a parameter with `content`.
fn content(parameter: &Value) -> Read<Option<(&str, &Value)>> {
    let Some(content) = parameter.get("content") else {
        return Ok(None);
    };
    let mut all = content.as_object().into_iter().flatten();
    match (all.next(), all.next()) {
        (Some((media, value)), None) => Ok(Some((media, value))),
        _ => Err("the content of a parameter has exactly one media type"),
    }
}

/// How a media type writes one value (OA31-063 and OA31-073).
fn represented(media: &str, edition: Edition) -> Read<Written> {
    const OTHER: &str = "the parameter's content is neither JSON nor text in UTF-8";
    let media = MediaType::parse(media).ok_or("the parameter's media type cannot be read")?;
    let charset = media.parameter("charset").map(str::to_ascii_lowercase);
    if !matches!(charset.as_deref(), None | Some("utf-8" | "us-ascii")) {
        return Err(OTHER);
    }
    match media.essence() {
        "*/*" | "text/*" if media.parameters().next().is_none() => Ok(Written::Text),
        essence if essence.contains('*') => Err(OTHER),
        _ if media.is_json() => Ok(Written::Json),
        // Each holds one value after another (OAS 3.2.1 section 4.14.1).
        "text/event-stream" if edition != Edition::V31 => Err(OTHER),
        "application/jsonpath" => Ok(Written::Text),
        _ if media.top_level() == "text" => Ok(Written::Text),
        _ => Err(OTHER),
    }
}

/// An API key that callers put into the query. It belongs to the host's check of the login, and
/// is no part of an input.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Key {
    /// The name of the security scheme.
    pub scheme: String,
    /// The name in the query.
    pub name: String,
}

/// One value as it was sent, under its decoded name.
struct Pair<'a> {
    name: Cow<'a, str>,
    /// `None` for a name without `=`.
    raw: Option<&'a str>,
}

/// Every member that stands outside the body. `path` is what the fields of the path hold, and
/// `fixed` the pairs of the query that belong to the address itself.
pub(crate) fn read(
    slots: &[Slot],
    fixed: &[(String, String)],
    keys: &[Key],
    path: &[Cow<'_, str>],
    request: &Parts,
    limits: JsonLimits,
) -> Result<Members, Refused> {
    let mut path = path.iter();
    let cookies = cookies(request);
    let mut query = query(slots, fixed, keys, request)?;
    let mut cookie = crumbs(slots, cookies.as_deref().unwrap_or_default())?;
    let mut members = Members::new();
    for (at, slot) in slots.iter().enumerate() {
        let no = |why: &str| refused(slot, why);
        let list;
        let sent = |raw| Pair {
            name: Cow::Borrowed(&*slot.wire),
            raw: Some(raw),
        };
        let pairs = match slot.at {
            At::Path => {
                let raw = path.next().ok_or_else(|| no("is missing"))?;
                slot.expanded(raw).map_err(no)?
            }
            At::Query => std::mem::take(&mut query[at]),
            At::Cookie => std::mem::take(&mut cookie[at]),
            // The whole field, whose lines are one (see `cookies`).
            _ if slot.wire.eq_ignore_ascii_case(COOKIE.as_str()) => {
                let whole = cookies
                    .as_deref()
                    .map(|it| visible(it).ok_or_else(|| no(PLAIN)));
                whole.transpose()?.map(sent).into_iter().collect()
            }
            _ => {
                let lines = request.headers.get_all(&*slot.wire).iter();
                let lines: Result<Vec<_>, _> = lines.map(|it| it.to_str()).collect();
                let mut lines = lines.map_err(|_| no(PLAIN))?;
                // Several lines of a list with commas are one list (RFC 9110 section 5.3).
                let listed = matches!(slot.value, Texts::List(_) | Texts::Object(_));
                if lines.len() > 1 && listed && slot.codec.written == Written::Simple {
                    list = lines.join(",");
                    lines = vec![list.as_str()];
                }
                lines.into_iter().map(sent).collect()
            }
        };
        let value = slot.read(&pairs, limits).map_err(no)?;
        members.extend(value.map(|value| (slot.member.clone(), value)));
    }
    Ok(members)
}
/// What a field can hold as text, by the rule of `HeaderValue::to_str`.
fn visible(field: &[u8]) -> Option<&str> {
    let text = |octet: &u8| *octet == b'\t' || (b' '..=b'~').contains(octet);
    let all = field.iter().all(text);
    std::str::from_utf8(field).ok().filter(|_| all)
}
fn refused(slot: &Slot, why: &str) -> Refused {
    let place = match slot.codec.whole {
        true => "the query".into(),
        false => format!("{} in the {}", slot.wire, slot.at.name()),
    };
    Refused::new(slot.at, format!("{place} {why}"))
}

/// The API keys in the query: the name of each security scheme, with the text that was sent for
/// it. It is what the caller claims, and nobody has checked it.
pub(crate) fn logins<'a>(keys: &'a [Key], request: &Parts) -> Vec<(&'a str, String)> {
    let mut found = Vec::new();
    for (name, raw) in pairs(request) {
        let Some((name, text)) = form(name).zip(form(raw.unwrap_or_default())) else {
            continue;
        };
        let these = keys.iter().filter(|key| key.name == name);
        found.extend(these.map(|key| (&*key.scheme, text.clone())));
    }
    found
}

/// The decoded names in the query.
pub(crate) fn names(request: &Parts) -> impl Iterator<Item = String> + '_ {
    pairs(request).filter_map(|(name, _)| form(name))
}
/// Objects whose members have names of their own there, each with a key that has such a name,
/// and whether the reader takes a pair of that name for the object. If not, it is the key: a
/// member of another parameter supplies nothing for it (OA31-098).
pub(crate) fn shared<'a>(
    slots: &'a [Slot],
    at: At,
    keys: &'a [Key],
) -> impl Iterator<Item = (&'a Slot, &'a Key, bool)> {
    let here = slots.iter().filter(move |slot| slot.at == at);
    here.flat_map(move |slot| {
        let these = keys.iter().filter(|key| slot.may_name(&key.name));
        these.map(move |key| (slot, key, slot.takes(&key.name)))
    })
}

/// What the query holds for each slot. Every other pair of it belongs to the address, or
/// carries an API key.
fn query<'a>(
    slots: &[Slot],
    fixed: &[(String, String)],
    keys: &[Key],
    request: &'a Parts,
) -> Result<Vec<Vec<Pair<'a>>>, Refused> {
    let no = |why: &str| Refused::new(At::Query, why);
    let mut found: Vec<Vec<Pair>> = slots.iter().map(|_| vec![]).collect();
    let coded = || no("the query is no percent-encoded UTF-8");
    if let Some(at) = slots.iter().position(|slot| slot.codec.whole) {
        // `?` alone is an empty value, and no `?` is none (OA32-014).
        found[at].extend(request.uri.query().map(|raw| Pair {
            name: Cow::Borrowed(""),
            raw: Some(raw),
        }));
        return Ok(found);
    }
    let mut met = vec![false; fixed.len()];
    let mut signed: Vec<&str> = vec![];
    for (name, raw) in pairs(request) {
        let name = form(name).ok_or_else(coded)?;
        if let Some(at) = fixed.iter().position(|(it, _)| *it == name) {
            let same = form(raw.unwrap_or_default()).is_some_and(|it| it == fixed[at].1);
            if !same || std::mem::replace(&mut met[at], true) {
                return Err(no("the query does not have what this address fixes"));
            }
            continue;
        }
        if let Some(key) = keys.iter().find(|key| key.name == name) {
            form(raw.unwrap_or_default()).ok_or_else(coded)?;
            // The kind sends it once. A second one could be a member of an object.
            if signed.contains(&&*key.name) {
                return Err(no(&format!("{name} in the query {TWICE}")));
            }
            signed.push(&key.name);
            continue;
        }
        let slot = slots
            .iter()
            .position(|slot| slot.at == At::Query && slot.takes(&name))
            .ok_or_else(|| no("the query names a parameter that is not there"))?;
        let name = Cow::Owned(name);
        found[slot].push(Pair { name, raw });
    }
    match met.contains(&false) {
        true => Err(no("the query does not have what this address fixes")),
        false => Ok(found),
    }
}
/// The pairs of the query as they were sent.
fn pairs(request: &Parts) -> impl Iterator<Item = (&str, Option<&str>)> {
    let query = request.uri.query().unwrap_or_default();
    let pairs = query.split('&').filter(|pair| !pair.is_empty());
    pairs.map(named)
}
fn named(pair: &str) -> (&str, Option<&str>) {
    match pair.split_once('=') {
        Some((name, raw)) => (name, Some(raw)),
        None => (pair, None),
    }
}

/// The request's `Cookie` field. A client may send it as several lines, and a server that gets
/// them so has to make one of them: RFC 9113 section 8.2.3 has them joined with "; " before
/// "a generic HTTP server application" sees them. RFC 6265 section 5.4 has a user agent send
/// one line in HTTP/1.1 and does not say what the receiver of more does. Its revision
/// (draft-ietf-httpbis-rfc6265bis section 4.2.1) does: "Servers MUST be tolerant of multiple
/// cookie headers." So they are joined whatever the version.
fn cookies(request: &Parts) -> Option<Cow<'_, [u8]>> {
    let mut lines = request.headers.get_all(COOKIE).iter();
    let first = lines.next()?.as_bytes();
    let mut joined = Cow::Borrowed(first);
    for line in lines {
        let whole = joined.to_mut();
        whole.extend_from_slice(b"; ");
        whole.extend_from_slice(line.as_bytes());
    }
    Some(joined)
}

/// What the cookies hold for each slot. A browser sends every cookie of the site, so one that
/// is not described is nobody's mistake.
fn crumbs<'a>(slots: &[Slot], cookies: &'a [u8]) -> Result<Vec<Vec<Pair<'a>>>, Refused> {
    let mut found: Vec<Vec<Pair>> = slots.iter().map(|_| vec![]).collect();
    if !slots.iter().any(|slot| slot.at == At::Cookie) {
        return Ok(found);
    }
    for crumb in cookies.split(|octet| *octet == b';') {
        let crumb = crumb.trim_ascii();
        let Some(end) = crumb.iter().position(|octet| *octet == b'=') else {
            continue;
        };
        let Ok(name) = std::str::from_utf8(&crumb[..end]) else {
            continue;
        };
        let slot = |slot: &Slot| slot.at == At::Cookie && slot.takes(name);
        if let Some(at) = slots.iter().position(slot) {
            let raw = std::str::from_utf8(&crumb[end + 1..]);
            let raw = Some(raw.map_err(|_| refused(&slots[at], PLAIN))?);
            let name = Cow::Borrowed(name);
            found[at].push(Pair { name, raw });
        }
    }
    Ok(found)
}

/// A name or value of the query. OpenAPI 3.1.2 section 4.8.12.4 has a query decoded as a form,
/// where a `+` that is not percent-encoded is a space.
fn form(raw: &str) -> Option<String> {
    decoded(&raw.replace('+', " "))
}

/// Which members outside the body, or fixed pairs, could not be told apart.
pub(crate) fn clashes(slots: &[Slot], fixed: &[(String, String)]) -> Vec<String> {
    let mut found = vec![];
    for at in [At::Query, At::Cookie] {
        let here: Vec<_> = slots.iter().filter(|slot| slot.at == at).collect();
        for (i, one) in here.iter().enumerate() {
            for other in &here[..i] {
                if one.wire == other.wire && !one.codec.whole && !other.codec.whole {
                    continue; // It has been refused as there twice.
                }
                if one.codec.whole || other.codec.whole {
                    found.push(format!(
                        "{} and {} cannot stand together, as one is the whole query",
                        other.member, one.member
                    ));
                } else if let Some(name) = one.meets(other).or_else(|| other.meets(one)) {
                    found.push(format!(
                        "{} and {} cannot be told apart in the {}: {name} can belong to either. Choose another name or style, or close the object's schema with additionalProperties: false",
                        other.member, one.member, at.name()
                    ));
                }
            }
            for (name, _) in fixed.iter().filter(|_| at == At::Query) {
                if one.codec.whole || one.may_name(name) {
                    found.push(format!(
                        "{} cannot be told from {name}, which the query of the path fixes",
                        one.member
                    ));
                }
            }
        }
    }
    found
}

impl Slot {
    /// Where OpenAPI says that it stands.
    pub fn location(&self) -> &'static str {
        match self.codec.whole {
            true => "querystring",
            false => self.at.name(),
        }
    }
    /// The members of an object that each have a pair under their own name.
    fn spread(&self) -> Option<&Keys> {
        match &self.value {
            Texts::Object(keys) if self.codec.apart() => Some(keys),
            _ => None,
        }
    }
    /// Whether each member has a pair named `wire[member]`. In OpenAPI 3.1 one plain value under
    /// the same style is `wire=value` (OA31-059).
    fn deep(&self) -> bool {
        self.codec.written == Written::DeepObject && matches!(self.value, Texts::Object(_))
    }
    /// The member's name in `wire[member]`. No member has a bracket in its name (OA31-067).
    fn key<'n>(&self, name: &'n str) -> Option<&'n str> {
        name.strip_prefix(&*self.wire)?
            .strip_prefix('[')?
            .strip_suffix(']')
            .filter(|key| !key.contains(['[', ']']))
    }
    /// Whether the reader gives a pair of this name to the member. This is the question for a
    /// request. A whole query (`codec.whole`) can hold any name, and is not asked here.
    pub(crate) fn takes(&self, name: &str) -> bool {
        match self.spread() {
            Some(keys) => keys.scalar(name).is_some(),
            _ if self.deep() => self.key(name).is_some(),
            _ => self.wire == name,
        }
    }
    /// The same, and also a name that the schema of an open object allows, which the reader
    /// answers with 400. This is the question when a mapping is made. A whole query is not asked
    /// here either.
    pub fn may_name(&self, name: &str) -> bool {
        self.takes(name) || self.spread().is_some_and(|keys| !keys.closed)
    }
    /// A name that both could send, as far as this one's own names show it.
    fn meets(&self, other: &Self) -> Option<String> {
        let names: Vec<String> = match self.spread() {
            Some(keys) if !keys.closed && other.spread().is_some_and(|it| !it.closed) => {
                return Some("any other name".into());
            }
            Some(keys) => keys.fields.keys().cloned().collect(),
            None if self.deep() => vec![format!("{}[]", self.wire)],
            _ => vec![self.wire.clone()],
        };
        names.into_iter().find(|name| other.may_name(name))
    }

    /// The pairs of a part of the path. Only `matrix` writes names there.
    fn expanded<'a>(&self, raw: &'a str) -> Read<Vec<Pair<'a>>> {
        let own = |raw| Pair {
            name: Cow::Owned(self.wire.clone()),
            raw: Some(raw),
        };
        match self.codec.written {
            Written::Label => Ok(vec![own(raw.strip_prefix('.').ok_or(FORM)?)]),
            Written::Matrix => {
                let pairs = raw.strip_prefix(';').ok_or(FORM)?.split(';');
                let pairs = pairs.map(|pair| {
                    let (name, raw) = named(pair);
                    let name = Cow::Owned(decoded(name).ok_or(CODED)?);
                    let known = self.takes(&name);
                    known.then_some(Pair { name, raw }).ok_or(FORM)
                });
                pairs.collect()
            }
            _ => Ok(vec![own(raw)]),
        }
    }
    /// What a text says once its own escapes are undone.
    fn text<'a>(&self, raw: &'a str) -> Read<Cow<'a, str>> {
        let plain =
            self.at == At::Header || (self.at == At::Cookie && self.codec.written != Written::Form);
        match self.at {
            _ if plain => Some(Cow::Borrowed(raw)),
            // The content of a whole query says itself what a + is, and neither does so.
            At::Query if !self.codec.whole => form(raw).map(Cow::Owned),
            _ => decoded(raw).map(Cow::Owned),
        }
        .ok_or(CODED)
    }
    /// The JSON text of a member, from everything that the request has for it.
    fn read(&self, pairs: &[Pair<'_>], limits: JsonLimits) -> Read<Option<String>> {
        if pairs.is_empty() {
            return match self.required {
                true => Err("is missing"),
                false => Ok(None),
            };
        }
        // The limits hold for what was sent. The name of a pair counts where it is a member's.
        let named = self.spread().is_some() || self.deep();
        let sent = pairs.iter().map(|it| {
            let name = if named { it.name.len() } else { 0 };
            name + it.raw.unwrap_or_default().len()
        });
        if sent.sum::<usize>() > limits.max_bytes {
            return Err(LARGE);
        }
        let value = self.value(pairs, limits)?;
        match JsonValue::parse_with_limits(&value, uncounted(limits)) {
            Ok(_) => Ok(Some(value)),
            Err(_) => Err(LARGE),
        }
    }
    fn value(&self, pairs: &[Pair<'_>], limits: JsonLimits) -> Read<String> {
        let Codec {
            written,
            explode,
            reserved,
            ..
        } = self.codec;
        let deep = self.deep();
        if self.spread().is_some() || deep {
            let member = |pair: &Pair<'_>| {
                let name = match deep {
                    true => self.key(&pair.name).ok_or(FORM)?,
                    false => &*pair.name,
                };
                let value = self.text(pair.raw.unwrap_or_default())?.into_owned();
                Ok((Cow::Owned(name.to_owned()), Cow::Owned(value)))
            };
            return self.value.keyed(pairs.iter().map(member));
        }
        let list = matches!(self.value, Texts::List(_));
        // A cookie holds one pair of this style, and so one item of a list (OA31-072).
        let single = self.at == At::Cookie && written == Written::Form;
        let apart = matches!(written, Written::Form | Written::Cookie | Written::Matrix);
        if list && explode && apart && !single {
            let texts = pairs.iter().map(|it| self.text(it.raw.unwrap_or_default()));
            return self.value.read(texts);
        }
        let [pair] = pairs else { return Err(TWICE) };
        let raw = pair.raw.unwrap_or_default();
        match (&self.value, written) {
            (Texts::Json, _) => {
                let value = JsonValue::parse_with_limits(&*self.text(raw)?, limits);
                let value = value.map_err(|_| "cannot be read as JSON")?;
                match value.has_duplicate_names() {
                    true => Err("has a member twice"),
                    false => Ok(value.text().into_owned()),
                }
            }
            (Texts::One(_), _) => self.value.read([self.text(raw)]),
            (_, Written::SpaceDelimited | Written::PipeDelimited) => {
                // OA31-064 and OA31-067 reserve %7C and %20 for the delimiter. After decoding
                // once, %257C is still the three literal characters %7C. A + is a space as
                // everywhere in a query.
                let space = written == Written::SpaceDelimited;
                if !space && mixes_pipes(raw) {
                    return Err(MIXED);
                }
                let text = self.text(raw)?;
                let pieces = text.split(if space { ' ' } else { '|' });
                self.joined(pieces.map(|it| Ok(Cow::Borrowed(it))))
            }
            // With allowReserved an & in the one value is data (OA32-016).
            _ if single && explode => match raw.contains('&') && !reserved {
                true => Err("holds several values, and a cookie in this style holds one"),
                false => self.value.read([self.text(raw)]),
            },
            // A delimiter in data is percent-encoded, so split first and decode after
            // (OpenAPI 3.1.2, Appendix C).
            _ => {
                let dots = written == Written::Label && explode;
                let pieces = raw.split(if dots { '.' } else { ',' });
                if explode && !list {
                    let strict = self.at == At::Header;
                    return self.value.keyed(pieces.map(|piece| {
                        let (name, value) = piece.split_once('=').ok_or(FORM)?;
                        // Nothing says there which = is the delimiter.
                        if strict && value.contains('=') {
                            return Err(FORM);
                        }
                        Ok((self.text(name)?, self.text(value)?))
                    }));
                }
                // RFC 9110 section 5.6.1 has optional space around the comma of a header list.
                // In a text it can be data, and callers send it so.
                let loose = self.at == At::Header
                    && matches!(&self.value, Texts::List(it) if *it != Scalar::String);
                let pieces = pieces.map(|it| match loose {
                    true => it.trim_matches([' ', '\t']),
                    false => it,
                });
                self.joined(pieces.map(|it| self.text(it)))
            }
        }
    }
    /// The items of a list, or the names and values of an object in turn.
    fn joined<'t>(&self, mut pieces: impl Iterator<Item = Read<Cow<'t, str>>>) -> Read<String> {
        if matches!(self.value, Texts::List(_)) {
            return self.value.read(pieces);
        }
        self.value.keyed(std::iter::from_fn(|| {
            let name = pieces.next()?;
            let value = pieces.next().unwrap_or(Err("has a name without a value"));
            Some(name.and_then(|name| Ok((name, value?))))
        }))
    }
}

#[cfg(test)]
mod tests;
