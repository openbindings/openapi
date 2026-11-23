//! Media types: request media, which media type a body is sent as, and the `Accept` field.
//!
//! A media type or range is read as RFC 9110 section 8.3.1 writes it. Type, subtype and
//! parameter names compare ignoring ASCII case, and so does a `charset` value; other values
//! compare exactly, a quoted value equal to the same unquoted one.
//!
//! A binding's `media` names a concrete media type. The applicable declared key is the most
//! specific one matching it (RFC 9110 section 12.5.1): a key matches when its type and
//! subtype equal `media`'s or are wildcards, and `media` carries each of the key's
//! parameters with an equal value. `type/subtype` ranks before `type/*`, which ranks before
//! `*/*`; within a rank, a key with more parameters is more specific, and a tie makes the
//! binding unusable for content. Without `media`, a single concrete declared key is used, a
//! single `*/*` or `application/*` resolves to `application/json`, and among several keys
//! exactly one concrete JSON type (`application/json` or any `+json` subtype) is used.
//! Otherwise a body cannot be sent. Two declared keys equal under these comparisons, and a
//! key that is not a media type or range, carries `boundary` or holds CR or LF, make the
//! request body unusable.
use crate::Error;
use dynamic_openapi_client::{
    exact::Value, inspect::RequestBodyDescription, schema::SchemaProfile,
};
use openbindings::WorkControl;

/// Whether `b` is a token character (RFC 9110 section 5.6.2).
fn token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}
fn token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(token_char)
}
/// Optional whitespace (RFC 9110 section 5.6.3).
fn ows(text: &str) -> &str {
    text.trim_start_matches([' ', '\t'])
}

/// One media type or range, its names lowercase and its parameter values unquoted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Media {
    kind: String,
    subtype: String,
    /// Each parameter's lowercase name and its value, a `charset` value lowercase.
    parameters: Vec<(String, String)>,
    /// Each parameter name's first position in `parameters`, indexed as the text is read so
    /// that a lookup never scans the list.
    index: std::collections::BTreeMap<String, usize>,
    /// Whether a parameter name occurs more than once.
    repeated: bool,
}
impl Media {
    /// Read `type "/" subtype *( OWS ";" OWS parameter )`, where `type/*` and `*/*` are
    /// ranges. `None` when the text is not one media type or range, or holds CR or LF.
    pub fn parse(text: &str) -> Option<Self> {
        if text.contains(['\r', '\n']) {
            return None;
        }
        let text = text.trim_matches([' ', '\t']);
        let (head, mut rest) = text.split_once(';').map_or((text, ""), |(h, r)| (h, r));
        let (kind, subtype) = head.trim_end_matches([' ', '\t']).split_once('/')?;
        if !token(kind) || !token(subtype) || (kind == "*" && subtype != "*") {
            return None;
        }
        let mut parameters = Vec::new();
        let mut index = std::collections::BTreeMap::new();
        let mut repeated = false;
        loop {
            rest = ows(rest);
            if rest.is_empty() {
                break;
            }
            if let Some(after) = rest.strip_prefix(';') {
                rest = after;
                continue;
            }
            let (name, after) = rest.split_once('=')?;
            if !token(name) {
                return None;
            }
            let (value, after) = if let Some(quoted) = after.strip_prefix('"') {
                let mut value = String::new();
                let mut chars = quoted.char_indices();
                let mut end = None;
                while let Some((at, c)) = chars.next() {
                    let c = match c {
                        '"' => {
                            end = Some(at + 1);
                            break;
                        }
                        '\\' => chars.next()?.1,
                        c => c,
                    };
                    // A quoted string holds no control character but a tab, written or
                    // escaped (RFC 9110 section 5.6.4).
                    if c.is_ascii_control() && c != '\t' {
                        return None;
                    }
                    value.push(c);
                }
                (value, &quoted[end?..])
            } else {
                let end = after.find([';', ' ', '\t']).unwrap_or(after.len());
                if !token(&after[..end]) {
                    return None;
                }
                (after[..end].to_owned(), &after[end..])
            };
            let after = ows(after);
            if !after.is_empty() && !after.starts_with(';') {
                return None;
            }
            let name = name.to_ascii_lowercase();
            let value = if name == "charset" {
                value.to_ascii_lowercase()
            } else {
                value
            };
            #[cfg(test)]
            COMPARED.with(|c| c.set(c.get() + 1));
            match index.entry(name.clone()) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(parameters.len());
                }
                std::collections::btree_map::Entry::Occupied(_) => repeated = true,
            }
            parameters.push((name, value));
            rest = after;
        }
        Some(Self {
            kind: kind.to_ascii_lowercase(),
            subtype: subtype.to_ascii_lowercase(),
            parameters,
            index,
            repeated,
        })
    }
    pub fn concrete(&self) -> bool {
        self.kind != "*" && self.subtype != "*"
    }
    /// Whether the client's media parser reads this media type or range too. RFC 9110 admits
    /// a parameter named twice, and a `*` inside a type or subtype token other than a range's
    /// own `*`, as in `application/x*y`, both of which the client refuses. Such a media type
    /// is one the kinds send, so a part, a binding `media` or a declared key holding one is
    /// this implementation's limit, refused before any challenge.
    pub fn client_reads(&self) -> bool {
        let inside = |token: &str| token != "*" && token.contains('*');
        !self.repeated && !inside(&self.kind) && !inside(&self.subtype)
    }
    /// The lowercase top-level type.
    pub fn kind(&self) -> &str {
        &self.kind
    }
    /// Whether this is the concrete media type `kind/subtype`, compared ignoring case.
    pub fn is(&self, kind: &str, subtype: &str) -> bool {
        self.kind == kind && self.subtype == subtype
    }
    /// Whether this is a JSON media type: `application/json`, or any `+json` subtype.
    pub fn json(&self) -> bool {
        self.concrete()
            && ((self.kind == "application" && self.subtype == "json")
                || self.subtype.ends_with("+json"))
    }
    /// The first value of the parameter `name`, which is lowercase.
    pub fn parameter(&self, name: &str) -> Option<&str> {
        #[cfg(test)]
        COMPARED.with(|c| c.set(c.get() + 1));
        self.index
            .get(name)
            .map(|&at| self.parameters[at].1.as_str())
    }
    /// Whether a parameter names the same thing twice, or names the boundary, which the
    /// kinds choose themselves.
    fn defective(&self) -> bool {
        self.repeated || self.parameter("boundary").is_some()
    }
    /// An order of keys under which two keys are equal exactly when OA31-035's comparisons
    /// make them equal: by type, subtype, number of parameters, then the parameters in
    /// ascending order of name. A key repeating a parameter name is [`Self::defective`]
    /// and takes no part.
    fn identity(&self, other: &Self) -> std::cmp::Ordering {
        #[cfg(test)]
        KEYS.with(|c| c.set(c.get() + 1));
        self.kind
            .cmp(&other.kind)
            .then_with(|| self.subtype.cmp(&other.subtype))
            .then_with(|| self.parameters.len().cmp(&other.parameters.len()))
            .then_with(|| self.sorted().cmp(other.sorted()))
    }
    /// Each parameter's name and first value, in ascending order of name.
    fn sorted(&self) -> impl Iterator<Item = (&str, &str)> {
        self.index
            .iter()
            .map(|(name, &at)| (name.as_str(), self.parameters[at].1.as_str()))
    }
    /// How specifically this declared key matches the concrete `media`: its rank, a range
    /// below a concrete type, then its number of parameters. `None` when it does not match.
    fn rank(&self, media: &Self) -> Option<(u8, usize)> {
        #[cfg(test)]
        KEYS.with(|c| c.set(c.get() + 1));
        let matches = (self.kind == "*" || self.kind == media.kind)
            && (self.subtype == "*" || self.subtype == media.subtype)
            && self
                .parameters
                .iter()
                .all(|(n, v)| media.parameter(n) == Some(v.as_str()));
        matches.then(|| {
            (
                u8::from(self.kind != "*") + u8::from(self.subtype != "*"),
                self.parameters.len(),
            )
        })
    }
    /// The one spelling `Accept` uses: lowercase type, subtype and parameter names, a
    /// lowercase `charset` value, parameters in ascending order of name, `; ` between, and a
    /// value quoted only when a token cannot hold it.
    pub fn canonical(&self) -> String {
        let mut parameters: Vec<_> = self.parameters.iter().collect();
        parameters.sort();
        let mut out = format!("{}/{}", self.kind, self.subtype);
        for (name, value) in parameters {
            out.push_str("; ");
            out.push_str(name);
            out.push('=');
            if token(value) {
                out.push_str(value);
            } else {
                out.push('"');
                for c in value.chars() {
                    if matches!(c, '"' | '\\') {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push('"');
            }
        }
        out
    }
}

/// The members of a comma-separated list of media types, as an Encoding Object's
/// `contentType` may write one: split only at a comma outside a quoted parameter value,
/// inside which a comma, like a `\`-escaped character, is data (RFC 9110 sections 5.6.1 and
/// 5.6.4). One media type is a list of one.
pub(crate) fn list(text: &str) -> Vec<&str> {
    let mut members = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (at, b) in text.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b',' if !quoted => {
                members.push(&text[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    members.push(&text[start..]);
    members
}

/// Whether binding data's `media` is a media type the kinds can read: one concrete media
/// type, no range, with no `boundary` parameter and no CR or LF. Whether it matches a
/// declared key is the target's to say, and whether the client reads it ([`Media::client_reads`])
/// a call's, when it sends a body under it.
pub(crate) fn valid(media: &str) -> bool {
    Media::parse(media).is_some_and(|m| m.concrete() && !m.defective())
}

/// The `Accept` field from the target's response media keys, `Ok(None)` when none are
/// declared: each key in its canonical spelling, equal spellings once, in ascending order of
/// that spelling, joined by `, ` without weights. A key that is not a media range, or that
/// carries `q`, makes the target unusable.
pub(crate) fn accept<'k>(keys: impl Iterator<Item = &'k str>) -> Result<Option<String>, ()> {
    let mut ranges = std::collections::BTreeSet::new();
    for key in keys {
        let media = Media::parse(key).ok_or(())?;
        if media.parameter("q").is_some() {
            return Err(());
        }
        ranges.insert(media.canonical());
    }
    Ok((!ranges.is_empty()).then(|| ranges.into_iter().collect::<Vec<_>>().join(", ")))
}

/// One declared key: as written, and as read, with its Media Type Object's `schema` and
/// `encoding`, which a form body reads, and its position among the keys the client
/// describes, which are those its media parser reads.
struct Key {
    written: String,
    media: Media,
    schema: Schema,
    encoding: Option<Value>,
    described: Option<usize>,
}
/// A Media Type Object's `schema` as a form body reads it.
enum Schema {
    /// No `schema` is declared.
    Absent,
    /// A schema a form body reads: in OAS 3.1's own dialect or JSON Schema 2020-12 under the
    /// 3.1 kind, or an OAS 3.0 Schema Object under the 3.0 kind, which has no dialect.
    Readable(Value),
    /// A schema this implementation does not read a form body under, where OA31-079 is not
    /// known to apply: one of another dialect, whose default media types for form members
    /// are not OAS's, that declares no property or stands under a key no form is read
    /// under; or, under the 3.1 kind, one with a property schema, or its `items`, reached
    /// through a reference, which this implementation does not follow and which may be one
    /// OA31-079 makes the body unusable by. No form body is sent under it, whatever members
    /// a body holds, since a target depends on its request body whenever content is sent
    /// (OA31-023).
    Unreadable,
    /// Under the 3.1 kind, a schema whose members have property schemas of another dialect
    /// than those a form reads ([`DIALECTS`]), its own or an embedded resource's, which
    /// makes a form body unusable (OA31-079).
    Dialect,
}
/// The dialects a form body's schemas are read under in the 3.1 kind: OAS's own and JSON
/// Schema 2020-12 (OA31-079).
const DIALECTS: [&str; 3] = [
    "https://spec.openapis.org/oas/3.1/dialect/base",
    "https://spec.openapis.org/oas/3.1/dialect/2024-11-10",
    "https://json-schema.org/draft/2020-12/schema",
];
/// Whether a body under this declared key may be read as a form: a form media type, or a
/// range a binding's form `media` can apply.
fn form_read(media: &Media) -> bool {
    media.row() == Row::Form
        || media.is("multipart", "form-data")
        || (!media.concrete() && matches!(media.kind(), "*" | "application" | "multipart"))
}
/// What a form reads of a 3.1 form schema's property schemas, each with its `items`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Properties {
    /// Each is read here.
    Read,
    /// One is reached through a reference (`$ref` or `$dynamicRef`), which this
    /// implementation does not follow, so it cannot tell whether OA31-079 makes the body
    /// unusable by it.
    Referenced,
    /// One is an embedded resource (`$id`) whose `$schema` names a dialect other than those a
    /// form reads ([`DIALECTS`]), which makes the request body unusable (OA31-079).
    Dialect,
}
/// What a form reads of the property schemas of a form schema read under a dialect a form
/// reads, and of their `items` ([`Properties`]): a property schema of another dialect
/// decides, whatever the others are, since it makes the body unusable. `Err` when
/// `control` cancels the work, which is checked once per property.
fn properties(schema: &Value, control: &dyn WorkControl) -> Result<Properties, Error> {
    let other = |schema: &Value| {
        schema.get("$id").is_some()
            && schema
                .get("$schema")
                .is_some_and(|dialect| !dialect.as_str().is_some_and(|d| DIALECTS.contains(&d)))
    };
    let mut read = Properties::Read;
    let Some(properties) = schema.get("properties") else {
        return Ok(read);
    };
    for (_, property) in properties.members().into_iter().flatten() {
        crate::check(control)?;
        let items = property.get("items");
        if other(&property) || items.as_ref().is_some_and(other) {
            return Ok(Properties::Dialect);
        }
        if crate::form::referenced(&property, false)
            || items
                .as_ref()
                .is_some_and(|items| crate::form::referenced(items, false))
        {
            read = Properties::Referenced;
        }
    }
    Ok(read)
}
/// Whether a form schema of another dialect than those a form reads declares a property,
/// whose schema that dialect is then the effective dialect of (OA31-079).
fn declares_property(schema: &Value) -> bool {
    schema
        .get("properties")
        .and_then(|p| p.members().map(|mut m| m.next().is_some()))
        .unwrap_or(false)
}
/// A form body's Media Type Object, as the content writer reads it.
#[derive(Clone, Copy, Default)]
pub(crate) struct Form<'a> {
    /// The `schema`, when one is declared that this implementation reads.
    pub schema: Option<&'a Value>,
    /// Whether a declared `schema` is one this implementation does not read, under which
    /// no form body is sent.
    pub unreadable: bool,
    /// Whether that is because a member's property schema is of a dialect other than OAS's
    /// own or JSON Schema 2020-12, which makes the request body unusable (OA31-079).
    pub dialect: bool,
    pub encoding: Option<&'a Value>,
    /// Whether the body is read under the 3.0 kind, whose form rules differ (OA30-014 to
    /// OA30-020): multipart has no style branch, and a member's default media type is keyed
    /// on `format` and its Schema Object's one `type` name.
    pub openapi30: bool,
}

/// A declared request body's media keys.
pub(crate) struct RequestMedia {
    keys: Vec<Key>,
    /// A key is not a media type or range, carries `boundary` or repeats another, so no
    /// body can be sent.
    unusable: bool,
    /// Whether the body is read under the 3.0 kind.
    openapi30: bool,
}
impl RequestMedia {
    /// Admit a declared request body. Under the 3.1 kind a form body reads its Media Type
    /// Object's schema, and each member's property schema or its `items` that is an embedded
    /// resource, only under OAS's own dialect or JSON Schema 2020-12, and none whose
    /// property schema or `items` is reached through a reference ([`Properties`]); under
    /// the 3.0 kind (`openapi30`) its schema is an OAS 3.0 Schema Object, which has no
    /// dialect to choose, so `jsonSchemaDialect` and `$schema` carry no meaning, and the
    /// members beside a Reference Object's `$ref` are ignored (OA30-017). `Err` when
    /// `control` cancels the work, which is checked once per key and once per property.
    pub fn declared(
        body: &RequestBodyDescription,
        openapi30: bool,
        control: &dyn WorkControl,
    ) -> Result<Result<Self, &'static str>, Error> {
        if body.media_unrestricted {
            return Ok(Err("request-media-unimplemented"));
        }
        // The declared keys as written, the Request Body Object's `content` member names in
        // order, of which the client describes those its media parser reads.
        let content = body.declaration.target.get("content");
        let written: Vec<&str> = match content.as_ref().and_then(Value::members) {
            Some(members) => members.map(|(name, _)| name).collect(),
            None => body.media.iter().map(|m| m.media_type.as_str()).collect(),
        };
        let mut media = Self::from_keys(written.into_iter(), control)?;
        media.openapi30 = openapi30;
        // Each key the client describes, in order. A key it leaves out is not a media type,
        // which makes the request body unusable (OA31-035), or one it cannot read, such as
        // `application/x*y` ([`Media::client_reads`]), which is kept for the kinds' choice
        // and refused if chosen. When every key is a media type, the described keys are the
        // others in order; any other difference makes the parsers disagree, and no key is
        // chosen.
        let mut next = 0;
        for key in &mut media.keys {
            if body
                .media
                .get(next)
                .is_some_and(|described| described.media_type == key.written)
            {
                key.described = Some(next);
                next += 1;
            } else if key.media.client_reads() {
                media.unusable = true;
            }
        }
        media.unusable |= next != body.media.len();
        // A body declaring no media key this implementation reads cannot be sent; one whose
        // every key is unusable is a body no media can be chosen for, as any unusable one is.
        if media.keys.is_empty() && !media.unusable {
            return Ok(Err("request-media-unimplemented"));
        }
        // `multipart/*` types other than `multipart/form-data` are outside the kinds
        // (OA31-132, applied by OA31-073). A required body whose every key is such a type
        // cannot be sent, and its target is excluded under that rule. An optional one leaves
        // the target a request without content (OA31-055), and a body with a key that is not
        // a media type is unusable (OA31-035), which is no exclusion.
        if body.required
            && !media.unusable
            && media
                .keys
                .iter()
                .all(|key| key.media.kind == "multipart" && key.media.subtype != "form-data")
        {
            return Ok(Err(crate::pull::MEDIA_EXCLUDED));
        }
        for key in &mut media.keys {
            let Some(declared) = key.described.map(|at| &body.media[at]) else {
                continue;
            };
            key.encoding = declared.encoding.clone();
            key.schema = match &declared.schema {
                None => Schema::Absent,
                Some(schema) => match &schema.profile {
                    SchemaProfile::OpenApi30 if openapi30 => Schema::Readable(schema.value.clone()),
                    SchemaProfile::JsonSchema { dialect_uri }
                        if !openapi30 && DIALECTS.contains(&dialect_uri.as_str()) =>
                    {
                        // A form reads its members' property schemas under their own
                        // dialects too, and sends no body under one it cannot read.
                        let read = if form_read(&key.media) {
                            properties(&schema.value, control)?
                        } else {
                            Properties::Read
                        };
                        match read {
                            Properties::Read => Schema::Readable(schema.value.clone()),
                            Properties::Referenced => Schema::Unreadable,
                            Properties::Dialect => Schema::Dialect,
                        }
                    }
                    // Every property schema of a form schema of another dialect is of that
                    // dialect too.
                    SchemaProfile::JsonSchema { .. }
                        if !openapi30
                            && form_read(&key.media)
                            && declares_property(&schema.value) =>
                    {
                        Schema::Dialect
                    }
                    _ => Schema::Unreadable,
                },
            };
        }
        Ok(Ok(media))
    }
    /// The keys as read, with whether one makes the body unusable: a key that is not a media
    /// type or range, a defective one, or one equal to another. Equal keys are found by
    /// sorting the keys by [`Media::identity`], in `n log n` comparisons, never by comparing
    /// each key with every earlier one; no hash table keyed by document text is built.
    /// `Err` when `control` cancels the work, which is checked once per key.
    fn from_keys<'k>(
        declared: impl ExactSizeIterator<Item = &'k str>,
        control: &dyn WorkControl,
    ) -> Result<Self, Error> {
        let mut keys: Vec<Key> = Vec::with_capacity(declared.len());
        let mut unusable = false;
        for written in declared {
            crate::check(control)?;
            let Some(media) = Media::parse(written) else {
                unusable = true;
                continue;
            };
            unusable |= media.defective();
            keys.push(Key {
                written: written.to_owned(),
                media,
                schema: Schema::Absent,
                encoding: None,
                described: None,
            });
        }
        if !unusable {
            let mut order: Vec<&Media> = keys.iter().map(|key| &key.media).collect();
            order.sort_unstable_by(|a, b| a.identity(b));
            crate::check(control)?;
            unusable = order
                .windows(2)
                .any(|pair| pair[0].identity(pair[1]).is_eq());
        }
        Ok(Self {
            keys,
            unusable,
            openapi30: false,
        })
    }
    /// Whether a declared key makes the request body unusable (OA31-035): one that is not a
    /// media type or range, carries `boundary` or holds CR or LF, or one equal to another.
    pub fn unusable(&self) -> bool {
        self.unusable
    }
    /// Whether a declared key is a media type the client cannot read, such as
    /// `application/x*y`: a call that chooses it refuses, and a pull never writes it.
    pub fn unreadable(&self) -> bool {
        self.keys.iter().any(|key| !key.media.client_reads())
    }
    /// Whether a form body under the key at `index` is unusable because a member's property
    /// schema is of another dialect than OAS's own or JSON Schema 2020-12 (OA31-079).
    pub fn dialect(&self, index: usize) -> bool {
        self.keys
            .get(index)
            .is_some_and(|key| matches!(key.schema, Schema::Dialect))
    }
    /// Whether every declared key that could carry the body is one a property schema of
    /// another dialect makes unusable (OA31-079), and there is one: every key the client
    /// reads, a range a binding's `media` may apply included, but a `multipart` type other
    /// than `multipart/form-data`, which the kinds exclude. When no media can be chosen for
    /// the body, that rule alone is then why none could be; any other key, such as a
    /// `multipart/*` or `image/*` range over a schema read here, could carry it.
    pub fn forms_dialect(&self) -> bool {
        let mut carriers = self
            .keys
            .iter()
            .filter(|key| {
                key.media.client_reads()
                    && !(key.media.concrete()
                        && key.media.kind == "multipart"
                        && key.media.subtype != "form-data")
            })
            .peekable();
        carriers.peek().is_some() && carriers.all(|key| matches!(key.schema, Schema::Dialect))
    }
    /// The position of the key at `index` among the keys the client describes, whose
    /// description holds its schema; `None` for a key the client cannot read.
    pub fn described(&self, index: usize) -> Option<usize> {
        self.keys.get(index).and_then(|key| key.described)
    }
    pub fn retained_bytes(&self) -> usize {
        self.keys.iter().fold(0usize, |n, key| {
            n.saturating_add(2 * key.written.len() + 64)
        })
    }
    /// The position of the most specific declared key matching a concrete media type.
    /// `Err` for a tie between equally specific keys, `Ok(None)` when none matches.
    fn applicable(&self, media: &Media) -> Result<Option<usize>, ()> {
        let mut best: Option<((u8, usize), usize)> = None;
        let mut tied = false;
        for (index, key) in self.keys.iter().enumerate() {
            let Some(rank) = key.media.rank(media) else {
                continue;
            };
            match &best {
                Some((top, _)) if rank < *top => {}
                Some((top, _)) if rank == *top => tied = true,
                _ => {
                    best = Some((rank, index));
                    tied = false;
                }
            }
        }
        if tied {
            Err(())
        } else {
            Ok(best.map(|(_, index)| index))
        }
    }
    /// Whether a binding's `media` matches a declared key. A binding whose `media`
    /// matches none is unusable.
    pub fn matches(&self, media: &str) -> bool {
        Media::parse(media)
            .is_some_and(|m| m.concrete() && !matches!(self.applicable(&m), Ok(None)))
    }
    /// The `Content-Type` a body is sent with, from the binding's `media` when it names
    /// one, with the applicable key's position; or `None` when no body can be sent: the
    /// declarations decide nothing, the request body is unusable, or two keys tie.
    fn elect_key<'a>(&'a self, media: Option<&'a str>) -> Option<(&'a str, usize)> {
        if self.unusable {
            return None;
        }
        match media {
            Some(media) => {
                let parsed = Media::parse(media)?;
                let key = self.applicable(&parsed).ok()??;
                Some((media.trim_matches([' ', '\t']), key))
            }
            None => match self.keys.as_slice() {
                [only] if only.media.concrete() => {
                    Some((only.written.trim_matches([' ', '\t']), 0))
                }
                [only]
                    if only.media.subtype == "*"
                        && matches!(only.media.kind.as_str(), "*" | "application") =>
                {
                    Some(("application/json", 0))
                }
                [_] => None,
                keys => {
                    let mut concrete = keys.iter().enumerate().filter(|(_, k)| k.media.json());
                    let (index, one) = concrete.next()?;
                    if concrete.next().is_some() {
                        return None;
                    }
                    Some((one.written.trim_matches([' ', '\t']), index))
                }
            },
        }
    }
    /// The `Content-Type` a body is sent with, as [`Self::elect_key`] chooses it, with the
    /// applicable key's `schema` and `encoding`.
    pub fn elect<'a>(&'a self, media: Option<&'a str>) -> Option<(&'a str, Form<'a>)> {
        let (sent, index) = self.elect_key(media)?;
        Some((sent, self.form(index)))
    }
    /// The key at `index` as a form body reads it.
    fn form(&self, index: usize) -> Form<'_> {
        let key = &self.keys[index];
        let (schema, unreadable, dialect) = match &key.schema {
            Schema::Absent => (None, false, false),
            Schema::Readable(schema) => (Some(schema), false, false),
            Schema::Unreadable => (None, true, false),
            Schema::Dialect => (None, true, true),
        };
        Form {
            schema,
            unreadable,
            dialect,
            encoding: key.encoding.as_ref(),
            openapi30: self.openapi30,
        }
    }
    /// How a pull projects each member a form body's schema declares, under the media
    /// `media` elects: `Some` of none for a body that is not a form, and `None` when the
    /// body is not offered. A body is offered always, but for a form body. A
    /// form-urlencoded body is offered unless this implementation sends nothing under it,
    /// whatever its members (its schema reached through `$ref` or unreadable here, or an
    /// Encoding Object it cannot use); a `multipart/form-data` body only when its media type
    /// names no charset but UTF-8 and every member its schema declares can be sent as a part
    /// ([`crate::form::projected`]); and another `multipart` type, which the kinds exclude,
    /// never. The one test a pull's choice and its projection make.
    pub fn projected(&self, media: Option<&str>) -> Option<Vec<(String, crate::form::Projected)>> {
        let (sent, index) = self.elect_key(media)?;
        self.projected_at(sent, index)
    }
    /// How a pull projects each member under the `Content-Type` `sent`, whose applicable key
    /// is at `index`, as [`Self::projected`] says.
    fn projected_at(
        &self,
        sent: &str,
        index: usize,
    ) -> Option<Vec<(String, crate::form::Projected)>> {
        let form = self.form(index);
        let parsed = Media::parse(sent)?;
        match parsed.row() {
            Row::Form => crate::form::projected(form, false),
            Row::Multipart if parsed.is("multipart", "form-data") => {
                // The client frames multipart content only in UTF-8.
                crate::form::client_charset(sent)
                    .then(|| crate::form::projected(form, true))
                    .flatten()
            }
            Row::Multipart => None,
            _ => Some(Vec::new()),
        }
    }
    /// The request media a pull writes for a body: `None` in the first member when the
    /// declarations choose without `media`, else the `media` it writes; then the applicable
    /// key's position and the content table row of what is sent. Without `media`, the
    /// kinds' own choice stands. Otherwise the first concrete declared key that can be sent
    /// is written, a JSON type before a form-urlencoded, multipart, text or any other type,
    /// a form no body is offered under ([`Self::projected`]) passed over; then a range: a
    /// `*/*` or `application/*` as `application/json`, a `text/*` as `text/plain`. A
    /// `multipart` type other than `multipart/form-data`, which the kinds exclude, is never
    /// written, nor a key the client cannot read ([`Media::client_reads`]); when the kinds'
    /// own choice is one, no body can be chosen. `Ok(None)` when nothing can be chosen, and
    /// `Err` when `control` cancels the work, which is checked once per candidate.
    ///
    /// Its work is linear in the keys. A concrete key's own text applies that key, since no
    /// other key matches it as specifically unless the two are equal, which makes the body
    /// unusable; so no candidate is matched against every key, and only the two media types
    /// ranges stand for are, once each.
    pub fn choose(
        &self,
        control: &dyn WorkControl,
    ) -> Result<Option<(Option<String>, usize, Row)>, Error> {
        if let Some((sent, index)) = self.elect_key(None) {
            let Some(parsed) = Media::parse(sent) else {
                return Ok(None);
            };
            let row = parsed.row();
            let excluded = row == Row::Multipart && !parsed.is("multipart", "form-data");
            return Ok((!excluded && parsed.client_reads()).then_some((None, index, row)));
        }
        if self.unusable {
            return Ok(None);
        }
        // A form is written only when a body is offered under it.
        let offered = |sent: &str, index: usize, row: Row| {
            !matches!(row, Row::Form | Row::Multipart) || self.projected_at(sent, index).is_some()
        };
        for row in [Row::Json, Row::Form, Row::Multipart, Row::Text, Row::Other] {
            for (index, key) in self.keys.iter().enumerate() {
                if !(key.media.concrete() && key.media.client_reads() && key.media.row() == row) {
                    continue;
                }
                crate::check(control)?;
                let sent = key.written.trim_matches([' ', '\t']);
                if offered(sent, index, row) {
                    return Ok(Some((Some(sent.to_owned()), index, row)));
                }
            }
        }
        let mut tried: Vec<&str> = Vec::with_capacity(2);
        for key in &self.keys {
            let candidate = match key.media.kind.as_str() {
                _ if key.media.concrete() => continue,
                "*" | "application" => "application/json",
                "text" => "text/plain",
                _ => continue,
            };
            if tried.contains(&candidate) {
                continue;
            }
            tried.push(candidate);
            crate::check(control)?;
            let Some((sent, index)) = self.elect_key(Some(candidate)) else {
                continue;
            };
            let Some(row) = Media::parse(sent).map(|m| m.row()) else {
                continue;
            };
            if offered(sent, index, row) {
                return Ok(Some((Some(sent.to_owned()), index, row)));
            }
        }
        Ok(None)
    }
}

/// The content table's rows (OA31-073, OA31-121): how a body value becomes content and how
/// content becomes a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    /// `application/json` or a `+json` subtype.
    Json,
    /// `application/x-www-form-urlencoded`.
    Form,
    /// Any `multipart` type.
    Multipart,
    /// `text/*`, or any type with a `charset` parameter.
    Text,
    /// Any other type, whose content is Base64.
    Other,
}
impl Media {
    /// The content table row of a concrete media type, in the table's order.
    pub fn row(&self) -> Row {
        if self.json() {
            Row::Json
        } else if self.is("application", "x-www-form-urlencoded") {
            Row::Form
        } else if self.kind == "multipart" {
            Row::Multipart
        } else if self.kind == "text" || self.parameter("charset").is_some() {
            Row::Text
        } else {
            Row::Other
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Parameter names compared or looked up while reading and matching media types.
    static COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Declared keys compared with another key or with a media type.
    static KEYS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::{COMPARED, KEYS, Media, RequestMedia, accept, valid};

    #[test]
    fn many_parameters_are_read_and_matched_in_linear_work() {
        const N: usize = 3000;
        let parameters: String = (0..N).map(|i| format!("; p{i}=v")).collect();
        let concrete = format!("application/json{parameters}");
        COMPARED.with(|c| c.set(0));
        assert!(valid(&concrete));
        let declared = media(&[&concrete, "application/*"]);
        assert!(declared.matches(&concrete));
        let compared = COMPARED.with(std::cell::Cell::get);
        assert!(
            compared <= 8 * N,
            "{compared} comparisons for {N} parameters"
        );
        // A repeated name is still a defect, wherever it is.
        assert!(!valid(&format!("{concrete}; p{}=w", N / 2)));
    }

    #[test]
    fn many_declared_keys_are_compared_in_n_log_n_work() {
        // A document within the client's default limits can declare over 100,000 request
        // media keys. Each is compared with the others by sorting, never with every earlier
        // one, and a pull passes over each form no body is offered under in constant work.
        const K: usize = 4096;
        let keys: Vec<String> = (0..K)
            .map(|i| format!("multipart/form-data; charset=latin1; v={i}"))
            .collect();
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        KEYS.with(|c| c.set(0));
        let declared = media(&keys);
        assert!(!declared.unusable());
        let compared = KEYS.with(std::cell::Cell::get);
        let bound = 2 * K * (K.ilog2() as usize + 1);
        assert!(compared <= bound, "{compared} comparisons for {K} keys");
        KEYS.with(|c| c.set(0));
        assert!(matches!(declared.choose(&Running), Ok(None)));
        let chosen = KEYS.with(std::cell::Cell::get);
        assert!(
            chosen <= 4 * K,
            "{chosen} comparisons choosing among {K} keys"
        );
        // A key equal to another, wherever it is, still makes the body unusable.
        let mut repeated = keys.clone();
        repeated.push("Multipart/Form-Data; v=\"17\"; charset=LATIN1");
        assert!(media(&repeated).unusable());
        // Both stop when the caller cancels.
        assert!(RequestMedia::from_keys(keys.iter().copied(), &Cancelled).is_err());
        assert!(declared.choose(&Cancelled).is_err());
    }

    fn media(keys: &[&str]) -> RequestMedia {
        RequestMedia::from_keys(keys.iter().copied(), &Running).unwrap()
    }
    /// Work no caller cancels.
    struct Running;
    impl openbindings::WorkControl for Running {
        fn is_cancelled(&self) -> bool {
            false
        }
    }
    /// Work its caller has cancelled.
    struct Cancelled;
    impl openbindings::WorkControl for Cancelled {
        fn is_cancelled(&self) -> bool {
            true
        }
    }
    impl RequestMedia {
        /// The `Content-Type` alone.
        fn sent<'a>(&'a self, media: Option<&'a str>) -> Option<&'a str> {
            self.elect(media).map(|(sent, _)| sent)
        }
    }

    #[test]
    fn without_media_the_declarations_decide_or_no_body_is_sent() {
        for (keys, sent) in [
            (&["application/json"][..], Some("application/json")),
            (&["Application/JSON"], Some("Application/JSON")),
            (
                &["application/json; charset=utf-8"],
                Some("application/json; charset=utf-8"),
            ),
            (&["*/*"], Some("application/json")),
            (&["application/*"], Some("application/json")),
            (
                &["application/vnd.acme+json", "*/*"],
                Some("application/vnd.acme+json"),
            ),
            (
                &["text/plain", "application/json"],
                Some("application/json"),
            ),
            (&["text/plain", "*/*"], None),
            (&["application/json", "application/merge-patch+json"], None),
            // Every `+json` key counts, whatever its type.
            (&["application/json", "model/gltf+json"], None),
            // One media type declared twice makes the body unusable.
            (&["application/json", "Application/JSON"], None),
            (
                &[
                    "application/json; charset=UTF-8",
                    "application/json;charset=\"utf-8\"",
                ],
                None,
            ),
        ] {
            assert_eq!(media(keys).sent(None), sent, "{keys:?}");
        }
        // Keys that differ in a parameter are distinct keys.
        let profiles = media(&[
            "application/ld+json; profile=\"https://a.test/P\"",
            "application/ld+json; profile=\"https://a.test/p\"",
        ]);
        assert_eq!(profiles.sent(None), None);
        assert_eq!(
            profiles.sent(Some("application/ld+json; profile=\"https://a.test/p\"")),
            Some("application/ld+json; profile=\"https://a.test/p\"")
        );
    }

    #[test]
    fn media_applies_the_most_specific_declared_key() {
        let declared = media(&["text/plain", "application/*", "*/*"]);
        assert_eq!(
            declared.sent(Some("application/json")),
            Some("application/json")
        );
        assert_eq!(
            declared.sent(Some("application/vnd.acme+json")),
            Some("application/vnd.acme+json")
        );
        // Any concrete media type a key matches is sent as written.
        assert!(declared.matches("text/plain"));
        assert_eq!(declared.sent(Some("text/plain")), Some("text/plain"));
        // Ranges and malformed media name no concrete type.
        for media in ["*/*", "application/*", "json", ""] {
            assert!(!declared.matches(media), "{media}");
        }
        let json_only = media(&["application/json"]);
        assert!(!json_only.matches("application/xml"));
        assert_eq!(json_only.sent(Some("application/xml")), None);
        assert_eq!(
            json_only.sent(Some("Application/JSON")),
            Some("Application/JSON")
        );
        // A sole concrete key is sent without `media`, whatever its type.
        assert_eq!(media(&["text/plain"]).sent(None), Some("text/plain"));
        assert_eq!(media(&["text/*", "application/xml"]).sent(None), None);
    }

    #[test]
    fn declared_parameters_take_part_in_matching() {
        let declared = media(&["application/json; v=2", "application/*"]);
        // `media` carries the key's parameter, so the more specific key applies.
        assert!(declared.matches("application/json; v=2"));
        // Without it only the range matches.
        assert!(declared.matches("application/json"));
        // A key whose parameter `media` lacks does not match.
        let only = media(&["application/json; v=2"]);
        assert!(!only.matches("application/json"));
        assert!(!only.matches("application/json; v=3"));
        assert!(only.matches("application/json; v=\"2\"; x=1"));
        // `charset` compares ignoring case; other values exactly.
        let charset = media(&["application/json; charset=utf-8"]);
        assert!(charset.matches("application/json; charset=UTF-8"));
        // Two equally specific keys tie, so no body is sent.
        let tied = media(&["application/json; a=1", "application/json; b=2"]);
        assert!(tied.matches("application/json; a=1; b=2"));
        assert_eq!(tied.sent(Some("application/json; a=1; b=2")), None);
        assert_eq!(
            tied.sent(Some("application/json; a=1")),
            Some("application/json; a=1")
        );
    }

    #[test]
    fn a_key_with_boundary_or_one_that_does_not_parse_makes_the_body_unusable() {
        for keys in [
            &["application/json", "multipart/form-data; boundary=x"][..],
            &["application/json", "not a media type"],
        ] {
            assert_eq!(media(keys).sent(Some("application/json")), None, "{keys:?}");
        }
    }

    #[test]
    fn accept_lists_canonical_ranges_in_ascending_order() {
        let accept = |keys: &[&str]| accept(keys.iter().copied());
        assert_eq!(
            accept(&[
                "text/plain",
                "application/problem+json",
                "application/json",
                "TEXT/PLAIN",
                "application/octet-stream",
            ]),
            Ok(Some(
                "application/json, application/octet-stream, application/problem+json, text/plain"
                    .into()
            ))
        );
        assert_eq!(
            accept(&["Text/HTML;Charset=\"UTF-8\";Level=1"]),
            Ok(Some("text/html; charset=utf-8; level=1".into()))
        );
        assert_eq!(
            accept(&["application/json; profile=\"a b\""]),
            Ok(Some("application/json; profile=\"a b\"".into()))
        );
        assert_eq!(accept(&[]), Ok(None));
        for keys in [
            &["application/json; q=0.5"][..],
            &["json"],
            &["a/b\r\nX: y"],
            // A quoted string holds no control character but a tab (RFC 9110 section 5.6.4).
            &["text/plain; a=\"x\u{1}y\""],
            &["text/plain; a=\"x\\\u{7f}\""],
        ] {
            assert_eq!(accept(keys), Err(()), "{keys:?}");
        }
        assert_eq!(
            Media::parse("*/*").map(|m| m.canonical()).as_deref(),
            Some("*/*")
        );
        assert!(Media::parse("*/json").is_none());
        assert!(Media::parse("text/plain; a=\"x\ty\"").is_some());
    }

    #[test]
    fn the_client_reads_ranges_but_no_star_inside_a_token() {
        for (text, read) in [
            ("application/json", true),
            ("application/*", true),
            ("*/*", true),
            ("application/x*y", false),
            ("ap*p/json", false),
            ("application/*x", false),
            ("te*xt/*", false),
            ("text/plain; a=1; A=2", false),
        ] {
            let media = Media::parse(text).unwrap();
            assert_eq!(media.client_reads(), read, "{text}");
        }
        // Such a media type is one the kinds read: valid binding data.
        assert!(valid("application/x*y"));
    }
}
