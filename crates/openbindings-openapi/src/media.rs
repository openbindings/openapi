//! Media types: request media, which media type a body is sent as, and the `Accept` field.
//!
//! A media type or range is read as RFC 9110 section 8.3.1 writes it. Type, subtype and
//! parameter names compare ignoring ASCII case, and so does a `charset` value; other values
//! compare exactly, a quoted value equal to the same unquoted one.
//!
//! A binding's `media` names a concrete media type. The applicable declared key is the most
//! specific one matching it (OA31-033). An exact subtype ranks before a matching
//! `type/*+suffix`, then `type/*`, then `*/*`. The concrete media type must carry each
//! of the key's parameters with an equal value. Within a rank, more parameters win.
//! A tie makes the binding unusable for content. Without `media`, a single concrete key
//! is used, a single `*/*` or `application/*` resolves to `application/json`, and among several keys
//! exactly one concrete JSON type (`application/json`, `text/json` or any `+json` subtype)
//! is used, a `text/json` key not counting beside an `application/json` key (OA31-033).
//! Otherwise a body cannot be sent. Two declared keys equal under these comparisons, and a
//! key that is not a media type or range, carries `boundary` or holds CR or LF, make the
//! request body unusable.
use crate::Message;
use crate::{Error, form_schema::Schema};
use dynamic_openapi_client::{exact::Value, inspect::RequestBodyDescription};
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
        !self.kind.contains('*') && !self.subtype.contains('*')
    }
    /// Whether the client reads this media type or ordinary wildcard range. RFC 9110 admits
    /// a parameter named twice, and a `*` inside a type or subtype token other than a range's
    /// own `*`, as in `application/x*y`, both of which the client refuses. Such a media type
    /// is one the kinds send, so a part, a binding `media` or a declared key holding one is
    /// this implementation's limit, refused before any challenge.
    pub fn client_reads(&self) -> bool {
        let inside = |token: &str| token != "*" && token.contains('*');
        !self.repeated && !inside(&self.kind) && !inside(&self.subtype)
    }
    /// The pinned client also reads structured-suffix keys in a declaration.
    fn readable_key(&self) -> bool {
        self.client_reads() || self.suffix_key() && !self.repeated
    }
    fn suffix_key(&self) -> bool {
        self.kind != "*"
            && !self.kind.contains('*')
            && self
                .subtype
                .strip_prefix("*+")
                .is_some_and(|suffix| !suffix.is_empty() && !suffix.contains(['*', '+']))
    }
    pub fn range(&self) -> bool {
        (self.kind == "*" || !self.kind.contains('*')) && self.subtype == "*" || self.suffix_key()
    }
    /// The lowercase top-level type.
    pub fn kind(&self) -> &str {
        &self.kind
    }
    /// Whether this is the concrete media type `kind/subtype`, compared ignoring case.
    pub fn is(&self, kind: &str, subtype: &str) -> bool {
        self.kind == kind && self.subtype == subtype
    }
    /// Whether this is a JSON media type: `application/json`, `text/json`, or any `+json`
    /// subtype (OA31-033, OA31-073, OA31-121). `text/json` is unregistered, and the kinds read
    /// it as JSON in requests and responses alike, as ASP.NET Core's formatters and the
    /// WHATWG MIME Sniffing Standard do.
    pub fn json(&self) -> bool {
        self.concrete()
            && (self.is("application", "json")
                || self.is("text", "json")
                || self.subtype.ends_with("+json"))
    }
    /// Whether content has the same OA31-121 reading under both declared media.
    pub fn same_response_reading(&self, other: &Self) -> bool {
        // A type/* range admits both JSON and non-JSON subtypes. A suffix
        // range constrains the reading just as a concrete subtype does.
        if [self, other]
            .iter()
            .any(|m| !m.concrete() && !m.suffix_key())
        {
            return false;
        }
        let json = |m: &Self| m.json() || m.subtype == "*+json";
        if json(self) || json(other) {
            return json(self) && json(other);
        }
        let charset = |m: &Self| m.parameter("charset").is_some() || m.kind() == "text";
        match (charset(self), charset(other)) {
            (true, true) => {
                self.parameter("charset").unwrap_or("utf-8")
                    == other.parameter("charset").unwrap_or("utf-8")
            }
            (false, false) => true,
            _ => false,
        }
    }
    /// Whether the client sends and reads this media type as JSON itself: a JSON media type
    /// other than `text/json`, which RFC 6839 does not make JSON. The client refuses JSON
    /// content, and represents no `content` parameter, under `text/json`.
    pub fn client_json(&self) -> bool {
        self.json() && !self.is("text", "json")
    }
    pub fn same_type(&self, kind: &[u8], subtype: &[u8]) -> bool {
        self.kind.as_bytes().eq_ignore_ascii_case(kind)
            && self.subtype.as_bytes().eq_ignore_ascii_case(subtype)
    }
    pub fn parameters(&self) -> impl Iterator<Item = (&str, &str)> {
        self.parameters
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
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
    pub fn rank(&self, media: &Self) -> Option<(u8, usize)> {
        #[cfg(test)]
        KEYS.with(|c| c.set(c.get() + 1));
        let rank = self.type_rank(media)?;
        self.parameters
            .iter()
            .all(|(n, v)| media.parameter(n) == Some(v.as_str()))
            .then_some((rank, self.parameters.len()))
    }
    fn type_rank(&self, media: &Self) -> Option<u8> {
        if self.kind == "*" {
            Some(0)
        } else if self.kind != media.kind {
            None
        } else if self.subtype == media.subtype {
            Some(3)
        } else if self.subtype == "*" {
            Some(1)
        } else if self.suffix_key() && media.subtype.ends_with(&self.subtype[1..]) {
            Some(2)
        } else {
            None
        }
    }
    /// A response selector constrains only the parameters it names (OA31-105).
    pub fn response_rank(&self, choice: &Self) -> Option<(u8, usize)> {
        let rank = self.type_rank(choice)?;
        choice
            .parameters()
            .all(|(name, value)| self.parameter(name).is_none_or(|v| v == value))
            .then_some((rank, self.parameters.len()))
    }
    /// A multipart choice must equal a concrete alternative, parameters included. A
    /// range can also match a choice that carries additional parameters (OA31-078).
    pub fn matches_part(&self, choice: &Self) -> bool {
        if self.concrete() {
            self.identity(choice).is_eq()
        } else {
            self.rank(choice).is_some()
        }
    }
    /// The one spelling `Accept` uses: lowercase type, subtype and parameter names, a
    /// lowercase `charset` value, parameters in ascending order of name, `; ` between, and a
    /// value quoted only when a token cannot hold it.
    pub fn canonical(&self) -> String {
        self.canonical_with(|_| true)
    }
    pub fn canonical_with(&self, keep: impl Fn(&str) -> bool) -> String {
        self.canonical_parameters(self.parameters().filter(|(name, _)| keep(name)))
    }
    fn canonical_parameters<'a>(
        &self,
        parameters: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> String {
        let mut out = format!("{}/{}", self.kind, self.subtype);
        let mut parameters: Vec<_> = parameters.collect();
        parameters.sort();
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

/// Whether binding data's `media` is a media type the kinds can read: one media type with no
/// `*` anywhere, so no range and no structured-syntax wildcard such as `application/*+json`,
/// with no `boundary` parameter and no CR or LF (OA31-024). Whether it matches a declared key
/// is the target's to say, and whether the client reads it ([`Media::client_reads`]) a
/// call's, when it sends a body under it.
pub(crate) fn valid(media: &str) -> bool {
    !media.contains('*') && Media::parse(media).is_some_and(|m| m.concrete() && !m.defective())
}

fn accept_field(ranges: std::collections::BTreeSet<String>) -> Option<String> {
    (!ranges.is_empty()).then(|| ranges.into_iter().collect::<Vec<_>>().join(", "))
}

/// Canonical response media by Responses Object key. Empty content is kept so an
/// exact response with no media still takes precedence over a range or default.
pub(crate) struct ResponseMedia {
    all: Option<String>,
    keys: std::collections::BTreeMap<String, Vec<String>>,
}
impl ResponseMedia {
    pub fn read(
        d: &dynamic_openapi_client::inspect::EffectiveOperationDescription,
    ) -> Result<Self, Message> {
        let mut keys = std::collections::BTreeMap::new();
        let mut all = std::collections::BTreeSet::new();
        for response in &d.responses {
            let mut ranges = Vec::new();
            let content = response.declaration.target.get("content");
            for (key, _) in content
                .iter()
                .flat_map(|v| v.members().into_iter().flatten())
            {
                if Media::parse(key).is_none() {
                    continue;
                }
                let canonical = Self::key(key).ok_or_else(|| {
                    Message::from("Response ")
                        .value(&response.status)
                        .fixed(" declares the unusable media key ")
                        .value(crate::stop::quoted(key))
                        .fixed(" (OA31-105).")
                })?;
                all.insert(canonical.clone());
                ranges.push(canonical);
            }
            keys.insert(response.status.clone(), ranges);
        }
        let all = accept_field(all);
        Ok(Self { all, keys })
    }
    pub fn key(key: &str) -> Option<String> {
        let media = Media::parse(key)?;
        if media.parameter("q").is_some() || !media.readable_key() {
            return None;
        }
        let canonical = media.canonical();
        crate::analysis::field_value(&canonical).then_some(canonical)
    }
    fn covering(&self, statuses: impl Iterator<Item = u16>) -> std::collections::BTreeSet<&str> {
        let mut declarations = std::collections::BTreeSet::new();
        for code in statuses {
            let exact = code.to_string();
            let class = format!("{}XX", code / 100);
            if let Some((key, _)) = [exact.as_str(), &class, "default"]
                .into_iter()
                .find_map(|key| self.keys.get_key_value(key))
            {
                declarations.insert(key);
            }
        }
        declarations
            .into_iter()
            .flat_map(|key| self.keys[key].iter().map(String::as_str))
            .collect()
    }
    /// The most specific declaration for this status and received media, made
    /// concrete when a range matched. Extra received parameters are unnecessary.
    pub fn representation(
        &self,
        status: u16,
        received: Media,
        has_parameter: impl Fn(&str, &str) -> bool,
    ) -> Option<Media> {
        if !received.concrete() {
            return None;
        }
        let (_, mut selector) = self
            .covering(std::iter::once(status))
            .into_iter()
            .filter_map(|key| {
                let media = Media::parse(key)?;
                let rank = media.type_rank(&received)?;
                let count = media
                    .parameters()
                    .filter(|(name, value)| has_parameter(name, value))
                    .count();
                let exact = count == media.parameters.len();
                Some(((exact, rank, count), media))
            })
            .max_by_key(|(rank, _)| *rank)?;
        selector.kind = received.kind;
        selector.subtype = received.subtype;
        // Keep the constraints that both the declaration and the received type satisfy.
        Media::parse(
            &selector.canonical_with(|name| has_parameter(name, selector.parameter(name).unwrap())),
        )
    }
    fn matching_keys(
        &self,
        statuses: impl Iterator<Item = u16>,
        selected: &Media,
    ) -> impl Iterator<Item = Media> {
        self.covering(statuses)
            .into_iter()
            .filter_map(Media::parse)
            .filter(move |key| key.response_rank(selected).is_some())
    }
    /// Whether the selector matches a success declaration that can contribute an output.
    pub fn matches_success_content(&self, selected: &Media) -> bool {
        self.matching_keys(
            (200..300).filter(|code| !matches!(code, 204 | 205)),
            selected,
        )
        .next()
        .is_some()
    }
    pub fn supports(&self, selected: &Media) -> bool {
        self.matching_keys(200..300, selected).next().is_some()
    }
    pub fn broadens_key(&self, selected: &Media) -> bool {
        self.matching_keys(200..300, selected).any(|key| {
            key.parameters()
                .any(|(name, _)| selected.parameter(name).is_none())
        })
    }
    pub fn retained_bytes(&self) -> usize {
        self.keys.iter().fold(
            self.all.as_ref().map_or(0, String::len),
            |n, (key, ranges)| {
                ranges
                    .iter()
                    .fold(n.saturating_add(key.len() + 64), |n, s| {
                        n.saturating_add(s.len() + 24)
                    })
            },
        )
    }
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
    formats: crate::formats::Choices,
    excluded: Option<&'static str>,
}
/// Whether a body under this declared key may be read as a form: a form media type, or a
/// range a binding's form `media` can apply.
fn form_read(media: &Media) -> bool {
    media.row() == Row::Form
        || media.is("multipart", "form-data")
        || (!media.concrete() && matches!(media.kind(), "*" | "application" | "multipart"))
}
/// A form body's Media Type Object, as the content writer reads it.
#[derive(Clone, Copy, Default)]
pub(crate) struct Form<'a> {
    /// The `schema`, when one is declared that this implementation reads.
    pub schema: Option<&'a Value>,
    /// The refusal class when the declared schema could not be read for a form.
    pub unreadable: Option<crate::form::FormProblem>,
    pub schema_issue: Option<&'a crate::form_schema::SchemaIssue>,
    pub encoding: Option<&'a Value>,
    pub part_media: Option<openbindings::JsonRef<'a>>,
    /// Whether the body is read under the 3.0 kind, whose form rules differ (OA30-014 to
    /// OA30-020): multipart has no style branch, and a member's default media type is keyed
    /// on `format` and its Schema Object's one `type` name.
    pub openapi30: bool,
    pub openapi32: bool,
    /// OA31-078 follows the entry document for binary strings in 3.1.0 and 3.1.1.
    pub binary_format_default: bool,
    pub conflicts: Option<&'a std::collections::BTreeMap<String, crate::form_schema::Conflict>>,
    pub adapter_framed: bool,
}

/// A declared request body's media keys.
pub(crate) struct RequestMedia {
    keys: Vec<Key>,
    body_pointer: String,
    pub(crate) sole_malformed: bool,
    /// A key is not a media type or range, carries `boundary` or repeats another, so no
    /// body can be sent.
    unusable: bool,
    unreadable_keys: Vec<(usize, String)>,
    /// Whether the body is read under the 3.0 kind.
    openapi30: bool,
    openapi32: bool,
    binary_format_default: bool,
}
impl RequestMedia {
    /// Read the request media and prepare the schema facts a form writer needs.
    pub fn declared(
        body: &RequestBodyDescription,
        query: bool,
        reader: &crate::form_schema::Reader<'_>,
        budget: &mut usize,
    ) -> Result<Result<Self, &'static str>, Error> {
        let control = reader.control;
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
        media.body_pointer = body.declaration.target.location().pointer;
        media.openapi30 = reader.openapi30;
        media.binary_format_default = !reader.openapi30
            && media.keys.iter().any(|key| form_read(&key.media))
            && matches!(
                reader.document.version().as_deref(),
                Some("3.1.0" | "3.1.1")
            );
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
            } else if key.media.readable_key() {
                media.unusable = true;
            }
        }
        media.unusable |= next != body.media.len();
        // With no declared key, content cannot be sent. An optional body still leaves
        // the operation a request without content (OA31-023, OA31-033, OA31-055).
        if media.keys.is_empty() && media.unreadable_keys.len() == 1 {
            let entry = content
                .as_ref()
                .and_then(|m| m.members()?.next())
                .map(|(_, value)| value);
            media.sole_malformed = true;
            let wildcard = Media::parse("*/*").unwrap();
            media.keys.push(Key {
                written: media.unreadable_keys[0].1.clone(),
                media: wildcard,
                schema: entry
                    .as_ref()
                    .and_then(|v| v.get("schema"))
                    .map_or(Schema::Absent, |v| Schema::Readable {
                        roots: vec![v.clone()],
                        wire: v,
                        conflicts: Default::default(),
                        adapter_framed: false,
                    }),
                encoding: entry.and_then(|v| v.get("encoding")),
                described: None,
                formats: Default::default(),
                excluded: None,
            });
        }
        let required = query || body.required;
        if required && media.keys.is_empty() && media.unreadable_keys.is_empty() {
            return Ok(Err("request-media-empty"));
        }
        let edition32 =
            reader.document.edition() == Ok(dynamic_openapi_client::inspect::Edition::OpenApi32);
        media.openapi32 = edition32;
        for key in &mut media.keys {
            let Some(declared) = key.described.map(|at| &body.media[at]) else {
                continue;
            };
            if edition32 {
                if matches!(key.media.row(), Row::Form | Row::Multipart)
                    && declared.encoding.is_some()
                    && (declared.prefix_encoding.is_some() || declared.item_encoding.is_some())
                {
                    media.unusable = true;
                }
                key.excluded = if declared.item_schema.is_some() || key.media.sequential() {
                    Some("sequential content has no single input value mapping (OA32-021)")
                } else if key.media.kind == "multipart"
                    && (declared.prefix_encoding.is_some() || declared.item_encoding.is_some())
                {
                    Some("positional form parts have no named input mapping (OA32-021)")
                } else if key.media.is("application", "linkset") {
                    Some(
                        "a modeled application/linkset request needs RFC 9264 text conversion (OA32-032)",
                    )
                } else {
                    None
                };
            }
            use dynamic_openapi_client::inspect::BodyFields;
            if let BodyFields::Declared { fields, .. } | BodyFields::Partial { fields, .. } =
                &declared.fields
            {
                let mut examples = crate::formats::Examples::default();
                for field in fields {
                    if let Some(choice) = crate::formats::Choice::read(
                        field.array_formats,
                        field.schemas.first().map(|s| &s.value),
                        reader.document,
                        reader.limits,
                        &mut examples,
                    ) {
                        key.formats.insert(field.name.clone(), choice);
                    }
                }
            }
            key.encoding = declared.encoding.clone();
            key.schema = reader.read(declared.schema.as_ref(), form_read(&key.media), budget)?;
        }
        // A QUERY needs a representation even when the Request Body Object is optional.
        // An open range or a sole malformed key can still admit an explicit media election.
        if required
            && !media.unusable
            && !media.keys.is_empty()
            && media.keys.iter().enumerate().all(|(index, key)| {
                key.media.excluded_multipart()
                    || (query
                        && (key.excluded.is_some()
                            || key.media.concrete() && key.media.charset_unsendable()
                            || media.non_object_form_key(index, key)))
            })
        {
            return Ok(Err(if query {
                crate::analysis::QUERY_BODY_EXCLUDED
            } else {
                crate::pull::MEDIA_EXCLUDED
            }));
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
        let mut unreadable_keys = Vec::new();
        for (position, written) in declared.enumerate() {
            crate::check(control)?;
            let Some(media) = Media::parse(written) else {
                unreadable_keys.push((position, written.to_owned()));
                continue;
            };
            unusable |= media.defective();
            keys.push(Key {
                written: written.to_owned(),
                media,
                schema: Schema::Absent,
                encoding: None,
                described: None,
                formats: Default::default(),
                excluded: None,
            });
        }
        unusable |= keys.is_empty() && unreadable_keys.len() > 1;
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
            body_pointer: String::new(),
            sole_malformed: false,
            unreadable_keys,
            unusable,
            openapi30: false,
            openapi32: false,
            binary_format_default: false,
        })
    }
    /// Whether a declared key makes the request body unusable (OA31-035): one that is not a
    /// media type or range, carries `boundary` or holds CR or LF, or one equal to another.
    pub fn unusable(&self) -> bool {
        self.unusable
    }
    /// The first declared key that is text in a charset other than UTF-8 or US-ASCII, which
    /// cannot be sent (OA31-074), as written.
    pub fn unsendable_charset(&self) -> Option<&str> {
        self.keys
            .iter()
            .find(|key| key.media.charset_unsendable())
            .map(|key| key.written.trim_matches([' ', '\t']))
    }
    /// Whether a declared key is a media type the client cannot read, such as
    /// `application/x*y`: a call that chooses it refuses, and a pull never writes it.
    pub fn unreadable(&self) -> bool {
        self.keys.iter().any(|key| !key.media.readable_key())
    }
    pub fn all_media_unreadable(&self) -> bool {
        !self.keys.is_empty() && self.keys.iter().all(|key| !key.media.readable_key())
    }
    /// Whether the form's root leaves every JSON type available under its type declaration.
    pub fn form_all_types(&self, index: usize) -> bool {
        let Some(ty) = self.form(index).schema.and_then(|s| s.get("type")) else {
            return true;
        };
        ty.elements().is_some_and(|names| {
            let names: std::collections::BTreeSet<_> = names
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            ["object", "array", "string", "number", "boolean", "null"]
                .iter()
                .all(|name| names.contains(*name))
        })
    }
    /// The selected form's schema problem, or one shared by every eligible media key.
    pub fn form_schema_issue(
        &self,
        media: Option<&str>,
    ) -> Option<&crate::form_schema::SchemaIssue> {
        if let Some((sent, index)) = self.elect_key(media) {
            return (form_read(&Media::parse(sent)?))
                .then(|| self.form(index).schema_issue)
                .flatten();
        }
        if media.is_some() || self.unusable {
            return None;
        }
        let mut carriers = self.keys.iter().enumerate().filter(|(_, key)| {
            key.media.readable_key()
                && !(key.media.concrete()
                    && key.media.kind == "multipart"
                    && key.media.subtype != "form-data")
        });
        let first = self.form(carriers.next()?.0).schema_issue?;
        carriers
            .all(|(index, _)| {
                self.form(index)
                    .schema_issue
                    .is_some_and(|issue| issue.reason == first.reason)
            })
            .then_some(first)
    }
    /// OA31-073 leaves no choice when every representation is a form whose
    /// schema excludes objects. A range may still admit another representation.
    pub fn only_non_object_forms(&self) -> bool {
        !self.keys.is_empty()
            && self
                .keys
                .iter()
                .enumerate()
                .all(|(index, key)| self.non_object_form_key(index, key))
    }

    fn non_object_form_key(&self, index: usize, key: &Key) -> bool {
        (key.media.row() == Row::Form || key.media.is("multipart", "form-data"))
            && crate::form::excludes_object(self.form(index))
    }
    /// The form declaration when the binding's explicit choice excludes objects.
    pub fn non_object_form(&self, (index, row): (usize, Row)) -> Option<Form<'_>> {
        if !matches!(row, Row::Form | Row::Multipart) {
            return None;
        }
        let form = self.form(index);
        crate::form::excludes_object(form).then_some(form)
    }

    /// Why the binding's choice cannot send the body, with the action that can help.
    pub fn non_object_form_choice(
        &self,
        media: Option<&str>,
        required: bool,
        omit: impl FnOnce() -> crate::Remedy,
    ) -> Option<(Message, crate::Remedy)> {
        let media = media?;
        let selected = self.selection(Some(media))?;
        let form = self.non_object_form(selected)?;
        let mut cause = Message::from("The binding selects ")
            .value(crate::stop::quoted(media))
            .fixed(", which requires an object body (OA31-073). The selected body schema ");
        cause = if let Some(ty) = form.schema.and_then(|schema| schema.get("type")) {
            cause.fixed("declares type ").value(ty.raw()).fixed(".")
        } else {
            cause.fixed("admits no object.")
        };
        let alternative = self
            .keys
            .iter()
            .filter(|key| key.media.concrete())
            .map(|key| key.written.as_str())
            .chain(["application/json", "text/plain"])
            .find(|media| {
                self.selection(Some(media)).is_some_and(|other| {
                    other != selected && self.projected_at(media, other.0, None).is_some()
                })
            });
        let remedy = if let Some(alternative) = alternative {
            cause = cause
                .fixed(" Choose ")
                .value(crate::stop::quoted(alternative))
                .fixed(" at /media");
            if required {
                cause = cause.fixed(".");
            } else {
                cause = cause.fixed(", or omit the body if the operation allows it.");
            }
            crate::Remedy::binding_data("/media")
        } else if !required {
            cause = cause.fixed(" Omit the optional body if the operation allows it.");
            omit()
        } else {
            cause = cause.fixed(" The description needs a usable request media.");
            crate::Remedy::description(self.body_pointer.clone())
        };
        Some((cause, remedy.stated()))
    }
    /// The position of the key at `index` among the keys the client describes, whose
    /// description holds its schema; `None` for a key the client cannot read.
    pub fn described(&self, index: usize) -> Option<usize> {
        self.keys.get(index).and_then(|key| key.described)
    }
    /// The original root schemas whose keywords contribute to this form.
    pub fn roots(&self, index: usize) -> Option<&[Value]> {
        match &self.keys.get(index)?.schema {
            Schema::Readable { roots, .. } if !roots.is_empty() => Some(roots),
            _ => None,
        }
    }
    /// What a kind rule says of the form body the media `media` elects, the binding's or the
    /// kinds' own choice, when no body is offered under it ([`crate::form::defect`]).
    pub fn form_defect(
        &self,
        media: Option<&str>,
        parts: Option<openbindings::JsonRef<'_>>,
    ) -> Option<crate::form::Defect> {
        let Some((sent, index)) = self.elect_key(media) else {
            return (media.is_none() && parts.is_none() && !self.unusable)
                .then(|| self.range_only_part())
                .flatten();
        };
        let parsed = Media::parse(sent)?;
        let multipart = match parsed.row() {
            Row::Form => false,
            Row::Multipart if parsed.is("multipart", "form-data") => true,
            _ => return None,
        };
        let mut form = self.form(index);
        form.part_media = parts;
        crate::form::defect(form, multipart)
    }
    pub fn range_only_part(&self) -> Option<crate::form::Defect> {
        self.keys
            .iter()
            .enumerate()
            .filter(|(_, key)| {
                key.media.is("multipart", "form-data") || key.media.row() == Row::Form
            })
            .find_map(|(index, key)| {
                crate::form::range_only_part(self.form(index), key.media.row() == Row::Multipart)
            })
    }
    /// Why no body is offered under the form the media `media` elects, naming the member at
    /// fault ([`crate::form::unprojected`]).
    pub fn form_unprojected(
        &self,
        media: Option<&str>,
        parts: Option<openbindings::JsonRef<'_>>,
    ) -> Option<Message> {
        let Some((sent, index)) = self.elect_key(media) else {
            return self.form_defect(media, parts).map(|defect| defect.sentence);
        };
        let parsed = Media::parse(sent)?;
        let multipart = match parsed.row() {
            Row::Form => false,
            Row::Multipart if parsed.is("multipart", "form-data") => true,
            _ => return None,
        };
        if multipart && !crate::form::client_charset(sent) {
            return Some(
                Message::from("The media type ")
                    .value(crate::stop::quoted(sent))
                    .fixed(concat!(
                        " names a charset other than UTF-8, and the client writes ",
                        "multipart content only in UTF-8.",
                    )),
            );
        }
        let mut form = self.form(index);
        form.part_media = parts;
        crate::form::unprojected(form, multipart)
    }
    /// Whether every declared key that could carry the body is text in a charset other than
    /// UTF-8 or US-ASCII, which cannot be sent (OA31-074), and there is one: every key the
    /// client reads, but a `multipart` type other than `multipart/form-data`, which the kinds
    /// exclude. When no media can be chosen for the body, that rule alone is then why.
    pub fn charsets_unsendable(&self) -> bool {
        let mut carriers = self
            .keys
            .iter()
            .filter(|key| {
                key.media.readable_key()
                    && !(key.media.kind == "multipart" && key.media.subtype != "form-data")
            })
            .peekable();
        carriers.peek().is_some() && carriers.all(|key| key.media.charset_unsendable())
    }
    /// Explain a declared selection the kind excludes, even when an omitted body can dispatch.
    pub fn excluded_choice(
        &self,
        media: Option<&str>,
        required: bool,
    ) -> Option<(Message, crate::Remedy)> {
        let (sent, index) = self.elect_key(media).or_else(|| {
            (media.is_none() && !self.unusable && self.keys.iter().all(|k| k.excluded.is_some()))
                .then(|| self.keys.first().map(|k| (k.written.as_str(), 0)))
                .flatten()
        })?;
        let parsed = Media::parse(sent)?;
        let reason = self.keys[index].excluded.or_else(|| {
            parsed
                .excluded_multipart()
                .then_some("the kind sends multipart bodies only as multipart/form-data (OA31-073)")
        })?;
        let mut message = Message::from("The selected request media ")
            .value(crate::stop::quoted(sent))
            .fixed(" is excluded because ")
            .fixed(reason)
            .fixed(".");
        let remedy = if let Some(alternative) = self.usable_media(None) {
            message = message
                .fixed(" Set the binding's media to ")
                .value(crate::stop::quoted(alternative))
                .fixed(" to send a body.");
            crate::Remedy::binding_data("/media").stated()
        } else {
            crate::Remedy::description(format!("{}/content", self.body_pointer))
        };
        if !required {
            message.push_str(" You can omit the optional body if the operation's input allows it.");
        }
        Some((message, remedy))
    }

    /// A concrete selector that can send content, optionally restricted to one representation.
    pub fn usable_media(&self, row: Option<Row>) -> Option<&str> {
        self.usable_media_where(row, |_| true)
    }

    /// Only suggest JSON for a rest slot when its declaration supports objects.
    pub fn object_json_media(&self) -> Option<&str> {
        self.usable_media_where(Some(Row::Json), |index| {
            let form = self.form(index);
            form.unreadable.is_none()
                && form.schema_issue.is_none()
                && form.schema.is_none_or(|schema| {
                    ![
                        "$ref",
                        "$dynamicRef",
                        "allOf",
                        "anyOf",
                        "oneOf",
                        "not",
                        "if",
                    ]
                    .into_iter()
                    .any(|k| schema.get(k).is_some())
                })
                && !crate::form::excludes_object(form)
        })
    }

    fn usable_media_where(&self, row: Option<Row>, admits: impl Fn(usize) -> bool) -> Option<&str> {
        for (index, key) in self.keys.iter().enumerate() {
            if admits(index)
                && row.is_none_or(|row| row == key.media.row())
                && self.selectable(index, key)
            {
                return Some(key.written.trim_matches([' ', '\t']));
            }
        }
        ["application/json", "text/plain", "multipart/form-data"]
            .into_iter()
            .find(|media| {
                self.selection(Some(media)).is_some_and(|(index, found)| {
                    self.keys[index].excluded.is_none()
                        && admits(index)
                        && row.is_none_or(|row| row == found)
                        && self.projected_at(media, index, None).is_some()
                })
            })
    }

    fn selectable(&self, index: usize, key: &Key) -> bool {
        !self.unusable
            && key.media.concrete()
            && key.media.client_reads()
            && !key.media.charset_unsendable()
            && key.excluded.is_none()
            && !key.media.excluded_multipart()
            && self.projected_at(&key.written, index, None).is_some()
    }

    /// The elected media, selectable alternatives, and any declarations that were excluded.
    pub fn election_note(
        &self,
        media: Option<&str>,
        index: usize,
    ) -> Option<(String, crate::Remedy)> {
        if self.keys.len() + self.unreadable_keys.len() < 2 {
            return None;
        }
        let (sent, _) = self.elect_key(media)?;
        let key = self.keys.get(index)?.written.trim();
        let via = if key == sent {
            String::new()
        } else {
            format!(" under the declared key {}", crate::stop::quoted(key))
        };
        let mut note = format!(
            "Pull chose {}{via} for the request body.",
            crate::stop::quoted(sent)
        );
        let mut selectable = Vec::new();
        let mut ranges = Vec::new();
        let mut excluded = Vec::new();
        let mut other = self
            .unreadable_keys
            .iter()
            .map(|(_, key)| crate::stop::quoted(key))
            .collect::<Vec<_>>();
        for (i, key) in self.keys.iter().enumerate() {
            let shown = crate::stop::quoted(&key.written);
            if key.media.range()
                && key.media.readable_key()
                && !key.media.charset_unsendable()
                && !(key.media.kind == "multipart" && key.media.suffix_key())
            {
                ranges.push(shown);
            } else if i == index {
                continue;
            } else if key.media.excluded_multipart() {
                excluded.push(shown);
            } else if self.selectable(i, key) {
                selectable.push(shown);
            } else {
                other.push(shown);
            }
        }
        if !selectable.is_empty() {
            note.push_str(&format!(
                " Set the binding's media to one of these selectable alternatives to use it: {}",
                selectable.join(", ")
            ));
        }
        if !ranges.is_empty() {
            note.push_str(if selectable.is_empty() {
                " Set the binding's media to a type under "
            } else {
                ", or to a type under "
            });
            note.push_str(&ranges.join(" or "));
        }
        let remedy = if selectable.is_empty() && ranges.is_empty() {
            crate::Remedy::description(format!("{}/content", self.body_pointer)).stated()
        } else {
            note.push('.');
            crate::Remedy::binding_data("/media").stated()
        };
        if !excluded.is_empty() {
            note.push_str(&format!(
                " The kind excludes these declared media (OA31-073): {}.",
                excluded.join(", ")
            ));
        }
        if !other.is_empty() {
            note.push_str(&format!(" Other declared keys: {}.", other.join(", ")));
        }
        Some((note, remedy))
    }

    /// The declared keys as written, each quoted, joined by `, `, as a refusal lists them.
    pub fn keys(&self) -> Message {
        if self.sole_malformed {
            return Message::default().value(crate::stop::quoted(&self.keys[0].written));
        }
        let mut readable = self.keys.iter();
        let mut unreadable = self.unreadable_keys.iter().peekable();
        Message::list(
            (0..self.keys.len() + self.unreadable_keys.len()).map(|position| {
                let name = match unreadable.next_if(|(at, _)| *at == position) {
                    Some((_, name)) => name,
                    None => &readable.next().expect("remaining declared key").written,
                };
                crate::stop::quoted(name)
            }),
            ", ",
        )
    }
    /// Why no body can be sent with `media`, the binding's or `None` for the kinds' own
    /// choice, as a refusal says it, when [`Self::elect`] chooses nothing.
    pub fn unchosen(&self, media: Option<&str>) -> Message {
        let keys = self.keys();
        if self.sole_malformed {
            return Message::from("The sole request content key ").part(&keys).fixed(
                r#" is malformed. Write a binding for this path and method with the intended concrete media type, for example "media": "application/json", or correct the content key and pull again (OA31-033)."#
            );
        }
        if self.unusable {
            return Message::from(concat!(
                "A key of the request body's content is not a media type, ",
                "carries boundary, holds CR or LF, or equals another, so no ",
                "body can be sent (OA31-035); the keys are ",
            ))
            .part(&keys)
            .fixed(".");
        }
        match media {
            Some(media) => {
                let cause = if Media::parse(media).is_some_and(|selected| self.applicable(&selected).is_err()) {
                    "matches equally specific declared request media keys"
                } else {
                    "matches no declared request media key"
                };
                Message::from("The binding's media ")
                    .value(crate::stop::quoted(media))
                    .fixed(" ").fixed(cause)
                    .fixed(" (OA31-033). The declared keys are ")
                    .part(&keys).fixed(".")
            }
            None if self.all_media_unreadable() => {
                Message::from("The request body declares ")
                    .part(&keys)
                    .fixed(if self.keys.iter().all(|key| key.media.repeated) {
                        ", whose media types repeat a parameter. This implementation cannot send that media."
                    } else if self.keys.iter().any(|key| key.media.repeated) {
                        ", whose media types repeat a parameter or contain a literal asterisk in their type or subtype. This implementation cannot send that media."
                    } else {
                        ", whose type or subtype contains a literal asterisk. This implementation cannot send that media."
                    })
            }
            None => Message::from(concat!(
                "The request body's media keys do not decide the media ",
                "type: there is neither a sole concrete key nor exactly one ",
                "concrete JSON type (OA31-033). Write a binding for this path and method with media set to ",
                "a concrete type admitted by one of the declared keys: ",
            ))
            .part(&keys)
            .fixed("."),
        }
    }
    pub fn retained_bytes(&self) -> usize {
        self.keys.iter().fold(
            self.unreadable_keys
                .iter()
                .map(|(_, key)| key.len() + 32)
                .sum::<usize>(),
            |n, key| n.saturating_add(2 * key.written.len() + 64),
        )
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
    pub fn formats(&self, media: Option<&str>) -> Option<&crate::formats::Choices> {
        let (_, i) = self.elect_key(media)?;
        Some(&self.keys[i].formats)
    }
    pub fn matches(&self, media: &str) -> bool {
        Media::parse(media)
            .is_some_and(|m| m.concrete() && !matches!(self.applicable(&m), Ok(None)))
    }
    /// A UTF-8 selector for the same text declaration, when that key permits it.
    pub fn utf8_text(&self, media: Option<&str>, sent: &Media) -> Option<String> {
        if sent.row() != Row::Text || sent.parameter("charset") == Some("utf-8") {
            return None;
        }
        let (_, index) = self.elect_key(media)?;
        if self.keys[index].media.parameter("charset").is_some() {
            return None;
        }
        let parameters = sent.parameters().filter(|(name, _)| *name != "charset");
        let selector = sent.canonical_parameters(parameters.chain([("charset", "utf-8")]));
        self.elect_key(Some(&selector))
            .filter(|(_, key)| *key == index)?;
        Some(selector)
    }
    /// Whether the binding sends the representation pull projected under the same key.
    /// Parameters may differ, as with `text/plain; charset=utf-8` for `text/plain`.
    pub fn applies_chosen(&self, media: &str, chosen: Option<&str>) -> bool {
        self.selection(Some(media))
            .is_some_and(|binding| self.selection(chosen) == Some(binding))
    }
    /// The `Content-Type` a body is sent with, from the binding's `media` when it names
    /// one, with the applicable key's position; or `None` when no body can be sent: the
    /// declarations decide nothing, the request body is unusable, or two keys tie.
    fn elect_key<'a>(&'a self, media: Option<&'a str>) -> Option<(&'a str, usize)> {
        if self.unusable {
            return None;
        }
        if self.sole_malformed {
            return media.map(|m| (m, 0));
        }
        match media {
            Some(media) => {
                let parsed = Media::parse(media)?;
                let key = self.applicable(&parsed).ok()??;
                Some((media.trim_matches([' ', '\t']), key))
            }
            None => {
                let eligible = || {
                    self.keys
                        .iter()
                        .enumerate()
                        .filter(|(_, k)| k.excluded.is_none())
                };
                let mut keys = eligible();
                match (keys.next(), keys.next()) {
                    (Some((i, only)), None) if only.media.concrete() => {
                        Some((only.written.trim_matches([' ', '\t']), i))
                    }
                    (Some((_, only)), None)
                        if only.media.subtype == "*"
                            && matches!(only.media.kind.as_str(), "*" | "application") =>
                    {
                        Some((
                            "application/json",
                            self.applicable(&Media::parse("application/json")?).ok()??,
                        ))
                    }
                    (_, None) => None,
                    _ => {
                        // Beside an `application/json` key, parameters aside, a `text/json` key
                        // names the same representation and does not count (OA31-033).
                        let beside = eligible().any(|(_, k)| k.media.is("application", "json"));
                        let mut concrete = eligible().filter(|(_, k)| {
                            k.media.json() && !(beside && k.media.is("text", "json"))
                        });
                        let (index, one) = concrete.next()?;
                        if concrete.next().is_some() {
                            return None;
                        }
                        Some((one.written.trim_matches([' ', '\t']), index))
                    }
                }
            }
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
        let (schema, unreadable, schema_issue, conflicts, adapter_framed) = match &key.schema {
            Schema::Absent => (None, None, None, None, false),
            Schema::Readable {
                wire,
                conflicts,
                adapter_framed,
                ..
            } => (Some(wire), None, None, Some(conflicts), *adapter_framed),
            Schema::Unreadable(class) => (
                None,
                Some(crate::form::FormProblem::unread_schema(*class)),
                None,
                None,
                false,
            ),
            Schema::Detailed(issue) => (None, None, Some(issue.as_ref()), None, false),
        };
        Form {
            schema,
            unreadable,
            schema_issue,
            encoding: key.encoding.as_ref(),
            part_media: None,
            openapi30: self.openapi30,
            openapi32: self.openapi32,
            binary_format_default: self.binary_format_default,
            conflicts,
            adapter_framed,
        }
    }
    /// How a pull projects each member a form body's schema declares, under the media
    /// `media` elects: `Some` of none for a body that is not a form, and `None` when the
    /// body is not offered. A body is offered always, but for a form body. A
    /// form-urlencoded body is offered unless this implementation sends nothing under it,
    /// whatever its members (its schema is unreadable here, or an
    /// Encoding Object it cannot use); a `multipart/form-data` body only when its media type
    /// names no charset but UTF-8 and every member its schema declares can be sent as a part
    /// ([`crate::form::projected`]); and another `multipart` type, which the kinds exclude,
    /// never. The one test a pull's choice and its projection make.
    pub fn projected(&self, media: Option<&str>) -> Option<crate::form::FormProjection> {
        self.projected_with_parts(media, None)
    }
    pub fn projected_with_parts<'a>(
        &'a self,
        media: Option<&'a str>,
        part_media: Option<openbindings::JsonRef<'a>>,
    ) -> Option<crate::form::FormProjection> {
        let (sent, index) = self.elect_key(media)?;
        self.projected_at(sent, index, part_media)
    }
    /// The applicable declared key and wire representation for an authored request.
    /// One wildcard key may select different content table rows.
    pub fn selection(&self, media: Option<&str>) -> Option<(usize, Row)> {
        let (sent, index) = self.elect_key(media)?;
        let parsed = Media::parse(sent)?;
        let row = parsed.row();
        (parsed.client_reads()
            && !parsed.charset_unsendable()
            && (row != Row::Multipart
                || parsed.is("multipart", "form-data") && crate::form::client_charset(sent)))
        .then_some((index, row))
    }
    pub fn range_only_selection(&self, (index, row): (usize, Row)) -> bool {
        matches!(row, Row::Form | Row::Multipart)
            && crate::form::range_only_part(self.form(index), row == Row::Multipart).is_some()
    }
    pub fn chooses_range_part(
        &self,
        (index, row): (usize, Row),
        parts: openbindings::JsonRef<'_>,
    ) -> bool {
        matches!(row, Row::Form | Row::Multipart)
            && crate::form::chooses_range_part(self.form(index), parts, row == Row::Multipart)
    }
    pub fn matches_part_media(&self, media: Option<&str>, name: &str, choice: &str) -> bool {
        self.elect(media).is_some_and(|(sent, form)| {
            let multipart = Media::parse(sent).is_some_and(|m| m.is("multipart", "form-data"));
            crate::form::check_part_media(form, multipart, name, choice).is_ok()
        })
    }
    /// How a pull projects each member under the `Content-Type` `sent`, whose applicable key
    /// is at `index`, as [`Self::projected`] says.
    fn projected_at(
        &self,
        sent: &str,
        index: usize,
        part_media: Option<openbindings::JsonRef<'_>>,
    ) -> Option<crate::form::FormProjection> {
        let mut form = self.form(index);
        form.part_media = part_media;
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
            _ => Some(crate::form::FormProjection::default()),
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
        skipped: &std::collections::BTreeSet<usize>,
    ) -> Result<Option<(Option<String>, usize, Row)>, Error> {
        if self.sole_malformed {
            return Ok(None);
        }
        if let Some((sent, index)) = self.elect_key(None)
            && !skipped.contains(&index)
        {
            let Some(parsed) = Media::parse(sent) else {
                return Ok(None);
            };
            let row = parsed.row();
            let excluded = row == Row::Multipart && !parsed.is("multipart", "form-data");
            return Ok(
                (!excluded && parsed.client_reads() && !parsed.charset_unsendable())
                    .then_some((None, index, row)),
            );
        }
        if self.unusable {
            return Ok(None);
        }
        // A form is written only when a body is offered under it, and text only in a charset
        // that can be sent (OA31-074).
        let offered = |sent: &str, index: usize, row: Row| match row {
            Row::Form | Row::Multipart => self.projected_at(sent, index, None).is_some(),
            _ => Media::parse(sent).is_some_and(|m| !m.charset_unsendable()),
        };
        for row in [Row::Json, Row::Form, Row::Multipart, Row::Text, Row::Other] {
            for (index, key) in self.keys.iter().enumerate() {
                if key.excluded.is_some()
                    || !(key.media.concrete() && key.media.client_reads() && key.media.row() == row)
                {
                    continue;
                }
                crate::check(control)?;
                let sent = key.written.trim_matches([' ', '\t']);
                if !skipped.contains(&index) && offered(sent, index, row) {
                    return Ok(Some((Some(sent.to_owned()), index, row)));
                }
            }
        }
        let mut tried: Vec<&str> = Vec::with_capacity(2);
        for key in &self.keys {
            let candidate = match key.media.kind.as_str() {
                _ if key.excluded.is_some() || key.media.concrete() => continue,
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
            if !skipped.contains(&index) && offered(sent, index, row) {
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
    /// `application/json`, `text/json` or a `+json` subtype.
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
    pub(crate) fn sequential(&self) -> bool {
        self.is("application", "jsonl")
            || self.is("application", "x-ndjson")
            || self.is("application", "json-seq")
            || self.subtype.ends_with("+json-seq")
            || self.is("text", "event-stream")
            || self.is("multipart", "mixed")
    }

    fn excluded_multipart(&self) -> bool {
        self.kind == "multipart" && !matches!(self.subtype.as_str(), "form-data" | "*")
    }

    /// Whether this is text, by the content table's row, in a charset other than UTF-8 or
    /// US-ASCII, which cannot be sent (OA31-074).
    pub fn charset_unsendable(&self) -> bool {
        self.row() == Row::Text
            && self
                .parameter("charset")
                .is_some_and(|c| !matches!(c, "utf-8" | "us-ascii"))
    }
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
    use super::{COMPARED, KEYS, Media, RequestMedia, ResponseMedia, accept_field, valid};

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
        assert!(matches!(
            declared.choose(&Running, &Default::default()),
            Ok(None)
        ));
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
        assert!(declared.choose(&Cancelled, &Default::default()).is_err());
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
    fn explicit_media_ranks_suffix_keys_in_both_kinds() {
        let mut body = media(&[
            "*/*",
            "application/*; v=1",
            "application/*+json",
            "application/vnd.lot+json",
        ]);
        for openapi30 in [true, false] {
            body.openapi30 = openapi30;
            let selected = |sent: &str| body.elect_key(Some(sent)).map(|(_, index)| index);
            assert!(!body.unreadable());
            assert_eq!(selected("application/vnd.lot+json; v=1"), Some(3));
            assert_eq!(selected("application/other+json; v=1"), Some(2));
            assert_eq!(selected("application/json; v=1"), Some(1));
            assert_eq!(selected("text/other+json"), Some(0));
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
            // `text/json` is JSON media, but beside `application/json`, parameters aside, it
            // names the same representation and does not count (OA31-033).
            (&["text/json", "text/plain"], Some("text/json")),
            (&["application/json", "text/json"], Some("application/json")),
            (
                &["Text/JSON", "application/json; charset=utf-8", "text/plain"],
                Some("application/json; charset=utf-8"),
            ),
            (&["text/json", "application/vnd.acme+json"], None),
            (
                &["application/json", "application/problem+json", "text/json"],
                None,
            ),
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
    fn a_csv_remedy_orders_the_charset_with_the_other_parameters() {
        let declared = media(&["text/csv"]);
        for sent in [
            "text/csv; version=2; a=1",
            "text/csv; version=2; charset=us-ascii; a=1",
        ] {
            assert_eq!(
                declared
                    .utf8_text(Some(sent), &Media::parse(sent).unwrap())
                    .as_deref(),
                Some("text/csv; a=1; charset=utf-8; version=2")
            );
        }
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
        assert_eq!(
            media(&["application/json", "multipart/form-data; boundary=x"])
                .sent(Some("application/json")),
            None
        );
        assert_eq!(
            media(&["application/json", "not a media type"]).sent(Some("application/json")),
            Some("application/json")
        );
    }

    #[test]
    fn accept_lists_canonical_ranges_in_ascending_order() {
        let accept = |keys: &[&str]| {
            keys.iter()
                .map(|key| ResponseMedia::key(key).ok_or(()))
                .collect::<Result<_, _>>()
                .map(accept_field)
        };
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
        // Such a media type is one the kinds send under a declared key, but a binding's
        // `media` holds no `*` (OA31-024).
        assert!(!valid("application/x*y"));
        assert!(!valid("application/*+json"));
        assert!(valid("application/vnd.todo+json"));
    }

    #[test]
    fn text_json_is_json_media_the_client_does_not_send_as_json() {
        for (text, json, client) in [
            ("application/json", true, true),
            ("application/problem+json; charset=utf-8", true, true),
            ("model/gltf+json", true, true),
            ("text/json", true, false),
            ("Text/JSON; charset=utf-8", true, false),
            ("text/plain", false, false),
            ("text/*", false, false),
        ] {
            let media = Media::parse(text).unwrap();
            assert_eq!(media.json(), json, "{text}");
            assert_eq!(media.client_json(), client, "{text}");
            assert_eq!(media.row() == super::Row::Json, json, "{text}");
        }
    }
}
