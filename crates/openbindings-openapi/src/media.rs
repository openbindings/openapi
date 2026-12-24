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
//! Under a sole `*/*`, a POST or PUT, and in Swagger 2.0 any method but PATCH, with a
//! declared string body needs explicit media to distinguish raw text from a JSON string.
//! Binary declarations likewise leave JSON versus raw bytes open, including under
//! `application/*`.
//! A PATCH body in any kind is sent without `media` only under a sole concrete key, or,
//! when every key is `application/json` or `text/json` with one schema and the same
//! parameters, `charset=utf-8` aside, under one of them, `application/json` first. A range,
//! a sole malformed key or any other second key leaves the patch format to the binding's
//! `media`. The same holds under any method where one of several keys is a patch document
//! type (OA31-033), and in 3.2 for a QUERY body and an additional method's (OA32-021).
//! Otherwise a body cannot be sent. Two declared keys equal under these comparisons, and a
//! key that is not a media type or range, carries `boundary` or holds CR or LF, make the
//! request body unusable.
use crate::Message;
use crate::{Error, form_schema::Schema};
use dynamic_openapi_client::{
    exact::Value,
    inspect::{MediaType, RequestBodyDescription},
};
use openbindings::WorkControl;

/// One media type or range, with what the kinds make of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Media(MediaType);
impl std::ops::Deref for Media {
    type Target = MediaType;
    fn deref(&self) -> &MediaType {
        &self.0
    }
}
impl Media {
    /// `None` when the text is not one media type or range.
    pub fn parse(text: &str) -> Option<Self> {
        MediaType::parse(text.trim_matches([' ', '\t']))
            .filter(|media| media.top_level() != "*" || media.subtype() == "*")
            .map(Self)
    }
    pub fn concrete(&self) -> bool {
        !self.essence().contains('*')
    }
    /// Whether the client reads this media type or ordinary wildcard range. RFC 9110 admits
    /// a parameter named twice, and a `*` inside a type or subtype token other than a range's
    /// own `*`, as in `application/x*y`, both of which the client refuses. Such a media type
    /// is one the kinds send, so a part, a binding `media` or a declared key holding one is
    /// this implementation's limit, refused before any challenge.
    pub fn client_reads(&self) -> bool {
        let inside = |token: &str| token != "*" && token.contains('*');
        !self.repeats_a_parameter() && !inside(self.top_level()) && !inside(self.subtype())
    }
    /// The pinned client also reads structured-suffix keys in a declaration.
    fn readable_key(&self) -> bool {
        self.client_reads() || self.suffix_key() && !self.repeats_a_parameter()
    }
    fn suffix_key(&self) -> bool {
        !self.top_level().contains('*')
            && self
                .subtype()
                .strip_prefix("*+")
                .is_some_and(|suffix| !suffix.is_empty() && !suffix.contains(['*', '+']))
    }
    pub fn range(&self) -> bool {
        (self.top_level() == "*" || !self.top_level().contains('*')) && self.subtype() == "*"
            || self.suffix_key()
    }
    /// Whether this is a range a content parameter is read as `text/plain` under (OA31-063).
    pub fn text_range(&self) -> bool {
        matches!(self.essence(), "*/*" | "text/*") && self.parameters().next().is_none()
    }
    /// The lowercase top-level type.
    pub fn kind(&self) -> &str {
        self.top_level()
    }
    /// Whether this is the concrete media type `kind/subtype`, compared ignoring case.
    pub fn is(&self, kind: &str, subtype: &str) -> bool {
        self.top_level() == kind && self.subtype() == subtype
    }
    /// Whether this is a JSON media type: `application/json`, `text/json`, or any `+json`
    /// subtype (OA31-033, OA31-073, OA31-121). `text/json` is unregistered, and the kinds read
    /// it as JSON in requests and responses alike, as ASP.NET Core's formatters and the
    /// WHATWG MIME Sniffing Standard do.
    pub fn json(&self) -> bool {
        self.concrete() && self.is_json()
    }
    /// Whether content has the same OA31-121 reading under both declared media.
    pub fn same_response_reading(&self, other: &Self, kind: crate::Kind) -> bool {
        if kind == crate::Kind::OpenApi32 && (sequence_array(self) || sequence_array(other)) {
            return sequence_array(self) && sequence_array(other);
        }
        // An event stream's events are no text a text type's string shares.
        if kind == crate::Kind::OpenApi32 && (event_stream(self) || event_stream(other)) {
            return event_stream(self) && event_stream(other);
        }
        // A type/* range admits both JSON and non-JSON subtypes. A suffix
        // range constrains the reading just as a concrete subtype does.
        if [self, other]
            .iter()
            .any(|m| !m.concrete() && !m.suffix_key())
        {
            return false;
        }
        let json = |m: &Self| m.json() || m.subtype() == "*+json";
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
    /// The first value of the parameter `name`, which is lowercase.
    pub fn parameter(&self, name: &str) -> Option<&str> {
        #[cfg(test)]
        COMPARED.with(|c| c.set(c.get() + 1));
        self.0.parameter(name)
    }
    /// Whether a parameter names the same thing twice, or names the boundary, which the
    /// kinds choose themselves.
    pub(crate) fn defective(&self) -> bool {
        self.repeats_a_parameter() || self.parameter("boundary").is_some()
    }
    /// An order of keys under which two keys are equal exactly when OA31-035's comparisons
    /// make them equal.
    pub(crate) fn identity(&self, other: &Self) -> std::cmp::Ordering {
        #[cfg(test)]
        KEYS.with(|c| c.set(c.get() + 1));
        self.essence()
            .cmp(other.essence())
            .then_with(|| self.parameters().cmp(other.parameters()))
    }
    /// How specifically this declared key matches the concrete `media`: its rank, a range
    /// below a concrete type, then its number of parameters. `None` when it does not match.
    pub fn rank(&self, media: &Self) -> Option<(u8, usize)> {
        #[cfg(test)]
        KEYS.with(|c| c.set(c.get() + 1));
        let rank = self.type_rank(media)?;
        self.parameters()
            .all(|(n, v)| media.parameter(n) == Some(v))
            .then(|| (rank, self.parameters().count()))
    }
    fn type_rank(&self, media: &Self) -> Option<u8> {
        if self.top_level() == "*" {
            Some(0)
        } else if self.top_level() != media.top_level() {
            None
        } else if self.subtype() == media.subtype() {
            Some(3)
        } else if self.subtype() == "*" {
            Some(1)
        } else if self.suffix_key() && media.subtype().ends_with(&self.subtype()[1..]) {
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
            .then(|| (rank, self.parameters().count()))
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
    /// The one spelling `Accept` uses.
    pub fn canonical(&self) -> String {
        self.to_string()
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

/// Whether two Media Type Objects declare the same schema: both none, or the same JSON value
/// in one source, whatever its member order, spacing or escapes. A value that cannot be
/// compared is not the same.
fn same_schema(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) if a.source_context().id == b.source_context().id => {
            let parse = |v: &Value| {
                openbindings::JsonValue::parse_with_limits(v.raw(), crate::admitted_json_limits())
                    .ok()
            };
            a.raw() == b.raw()
                || matches!(
                    (parse(a), parse(b)),
                    (Some(a), Some(b)) if a.semantic_eq(&b) == Some(true)
                )
        }
        _ => false,
    }
}

fn accept_field(ranges: std::collections::BTreeSet<String>) -> Option<String> {
    (!ranges.is_empty()).then(|| ranges.into_iter().collect::<Vec<_>>().join(", "))
}

/// Canonical response media by Responses Object key. Empty content is kept so an
/// exact response with no media still takes precedence over a range or default.
pub(crate) struct ResponseMedia {
    swagger: Option<SwaggerProduces>,
    all: Option<String>,
    /// Whether the 3.2 kind writes the field itself: it left out a declared key it cannot
    /// read, or names an event stream, which the client's field leaves out (OA32-021).
    narrowed: bool,
    keys: std::collections::BTreeMap<String, Vec<String>>,
}
// The same list applies to every response with a schema. Do not copy
// the list for every status, or reparse it for each response. `Accept` names it whether
// or not a response has one (OA20-041).
struct SwaggerProduces {
    statuses: std::collections::BTreeSet<String>,
    ranges: Vec<String>,
}
fn swagger_body(code: u16) -> bool {
    (200..600).contains(&code) && !matches!(code, 204 | 205 | 304)
}
impl ResponseMedia {
    pub fn missing_swagger_media(&self) -> bool {
        self.swagger
            .as_ref()
            .is_some_and(|s| !s.statuses.is_empty() && s.ranges.is_empty())
    }
    // Full inspection repeats the operation list on every response. Retain
    // only media that can actually contribute to a success body. Preserve
    // exact entries for precedence and for header-only mappings.
    pub fn project_success_media(
        &self,
        description: &mut dynamic_openapi_client::inspect::EffectiveOperationDescription,
    ) {
        let Some(shared) = &self.swagger else { return };
        for r in &mut description.responses {
            if !shared.statuses.contains(&r.status)
                || r.status == "default"
                    && !(200..300).any(|code| self.effective_status(code) == Some(&r.status))
            {
                r.media.clear();
            }
        }
    }

    pub fn read(
        d: &dynamic_openapi_client::inspect::NegotiationDescription,
        document: &dynamic_openapi_client::Document,
        kind: crate::Kind,
        operation: &dynamic_openapi_client::Operation,
    ) -> Result<Self, Message> {
        let mut keys = std::collections::BTreeMap::new();
        let mut all = std::collections::BTreeSet::new();
        if kind == crate::Kind::Swagger20 {
            let mut statuses = std::collections::BTreeSet::new();
            let head = operation.method() == dynamic_openapi_client::inspect::Method::Head;
            for (status, declaration) in &d.responses {
                // A bodyless exact declaration still shadows default.
                keys.insert(status.clone(), Vec::new());
                // Keep schema presence distinct from absence, even in a malformed
                // description. A non-object schema does not establish an empty body.
                if !head
                    && declaration.target.get("schema").is_some()
                    && (status == "default" || status.parse().is_ok_and(swagger_body))
                {
                    statuses.insert(status.clone());
                }
            }
            if statuses.contains("default")
                && !(200..600).any(|n| swagger_body(n) && !keys.contains_key(&n.to_string()))
            {
                statuses.remove("default");
            }
            let produces = operation
                .value()
                .get("produces")
                .or_else(|| document.root().get("produces"));
            for key in produces
                .as_ref()
                .and_then(Value::elements)
                .into_iter()
                .flatten()
            {
                // An entry that is no media range contributes nothing (OA31-105).
                let Some(key) = key.as_str() else { continue };
                if Media::parse(key).is_some_and(|media| media.parameter("q").is_some()) {
                    return Err("Swagger produces contains a media type with q (OA31-105).".into());
                }
                all.extend(Self::key(key));
            }
            let ranges = all.into_iter().collect();
            return Ok(Self {
                all: None,
                swagger: Some(SwaggerProduces { statuses, ranges }),
                narrowed: false,
                keys,
            });
        }
        let mut narrowed = false;
        // Whether a 2xx declares a content key, and whether one is a media range (OA31-105).
        let (mut success_keys, mut success_range) = (false, false);
        for (status, declaration) in &d.responses {
            let mut ranges = Vec::new();
            let content = declaration.target.get("content");
            for (key, _) in content
                .iter()
                .flat_map(|v| v.members().into_iter().flatten())
            {
                success_keys |= status.starts_with('2');
                let Some(media) = Media::parse(key) else {
                    continue;
                };
                success_range |= status.starts_with('2');
                // Under 3.2, sequential media the kind cannot read are not accepted (OA32-021).
                if kind == crate::Kind::OpenApi32 && media.sequential() && !item_sequence(&media) {
                    narrowed = true;
                    continue;
                }
                let canonical = Self::key(key).ok_or_else(|| {
                    message!(
                        "Response {} declares the unusable media key {:?} (OA31-105).",
                        status,
                        key
                    )
                })?;
                // The client names no 3.2 event stream, so the kind writes the field.
                narrowed |= kind == crate::Kind::OpenApi32 && event_stream(&media);
                all.insert(canonical.clone());
                ranges.push(canonical);
            }
            keys.insert(status.clone(), ranges);
        }
        if success_keys && !success_range {
            all.clear();
        }
        let all = accept_field(all);
        Ok(Self {
            all,
            swagger: None,
            narrowed,
            keys,
        })
    }
    /// The `Accept` field without a selection, only when the 3.2 kind left out a declared
    /// range it cannot read or keeps an event stream: every other declared range, if any.
    /// `None` leaves the field to the client, as for every other operation and kind.
    pub fn accept(&self) -> Option<Option<&str>> {
        self.narrowed.then_some(self.all.as_deref())
    }
    /// The `Accept` field with a selection, only when a status `failure` lists declares a 3.2
    /// event stream, which the client's field leaves out (OA31-105, OA32-039).
    pub fn accept_with_failures(&self, selected: &str, failures: &[u16]) -> Option<String> {
        if !self.narrowed {
            return None;
        }
        let mut ranges = self.covering(failures.iter().copied());
        if !ranges
            .iter()
            .any(|r| Media::parse(r).is_some_and(|m| event_stream(&m)))
        {
            return None;
        }
        ranges.insert(selected);
        accept_field(ranges.into_iter().map(str::to_owned).collect())
    }
    /// The Swagger 2.0 `Accept` field (OA20-041), `None` for another kind: the binding's
    /// `selected` type, and every effective `produces` range without one or beside an array
    /// `failure`.
    pub fn swagger_accept(&self, selected: Option<&str>, failure: bool) -> Option<Option<String>> {
        let ranges = &self.swagger.as_ref()?.ranges;
        let declared = ranges.iter().filter(|_| selected.is_none() || failure);
        let named = selected.map(str::to_owned);
        Some(accept_field(declared.cloned().chain(named).collect()))
    }
    pub fn key(key: &str) -> Option<String> {
        let media = Media::parse(key)?;
        if media.parameter("q").is_some() || !media.readable_key() {
            return None;
        }
        let canonical = media.canonical();
        crate::analysis::field_value(&canonical).then_some(canonical)
    }
    pub(crate) fn effective_status(&self, code: u16) -> Option<&String> {
        if self.swagger.is_some() && !swagger_body(code) {
            return None;
        }
        let exact = code.to_string();
        let class = format!("{}XX", code / 100);
        [exact.as_str(), &class, "default"]
            .into_iter()
            .find_map(|key| self.keys.get_key_value(key).map(|(k, _)| k))
    }
    fn covering(&self, statuses: impl Iterator<Item = u16>) -> std::collections::BTreeSet<&str> {
        let mut declarations = std::collections::BTreeSet::new();
        for code in statuses {
            if let Some(key) = self.effective_status(code) {
                declarations.insert(key);
            }
        }
        if let Some(shared) = &self.swagger {
            return if declarations.iter().any(|s| shared.statuses.contains(*s)) {
                shared.ranges.iter().map(String::as_str).collect()
            } else {
                Default::default()
            };
        }
        declarations
            .into_iter()
            .flat_map(|key| &self.keys[key])
            .map(String::as_str)
            .collect()
    }
    /// The most specific declaration for this status and received media, the binding's
    /// `selected` one included, made concrete when a range matched. Extra received
    /// parameters are unnecessary.
    pub fn representation(
        &self,
        status: u16,
        selected: &Media,
        received: MediaType,
        has_parameter: impl Fn(&str, &str) -> bool,
    ) -> Option<Media> {
        let received = Media(received);
        if !received.concrete() {
            return None;
        }
        let (_, selector) = self
            .covering(std::iter::once(status))
            .into_iter()
            .filter_map(Media::parse)
            .chain([selected.clone()])
            .filter_map(|media| {
                let rank = media.type_rank(&received)?;
                let missing = media.parameters().filter(|(n, v)| !has_parameter(n, v));
                let missing = missing.count();
                let count = media.parameters().count() - missing;
                Some(((missing == 0, rank, count), media))
            })
            .max_by_key(|(rank, _)| *rank)?;
        // Keep the constraints that both the declaration and the received type satisfy, but
        // for a `*`, which responseMedia cannot hold.
        let kept = (selector.parameters())
            .filter(|(n, v)| has_parameter(n, v) && !n.contains('*') && !v.contains('*'));
        received.with_parameters(kept).map(Media)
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
        use crate::analysis::kept;
        kept(&self.all, 0)
            + self.swagger.as_ref().map_or(0, |shared| {
                kept(&shared.statuses, 64) + kept(&shared.ranges, 24)
            })
            + kept(self.keys.keys(), 64)
            + kept(self.keys.values().flatten(), 24)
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
    excluded: Option<Exclusion>,
}
/// The code of a body whose media type this implementation does not write.
const MEDIA_UNIMPLEMENTED: &str = "request-media-unimplemented";
/// Why a body under a declared key is not sent.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Exclusion {
    /// The kind has no content for it, for this reason.
    Kind(&'static str),
    /// A 3.2 form whose parts may be a list, which this implementation does not write.
    ListForm,
    /// A 3.2 sequence of items, which this implementation does not write.
    Sequence,
}
/// A selection that is not sent: why, what to do, and a pull's code for it where the kind
/// admits it, so that only this implementation stands in the way.
pub(crate) struct ExcludedChoice {
    pub cause: Message,
    pub remedy: crate::Remedy,
    pub unsupported: Option<&'static str>,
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
    /// The names of the body's files, which [`crate::form::check_file_names`] admitted.
    pub file_names: Option<&'a crate::request::FileNames>,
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

/// Decide from the body declaration, never a particular input's runtime type.
/// Text is an alternative under */* only. A raw binary body can also be a
/// different representation from a JSON string under application/*. `lists` says whether
/// `type` may be a list, and `json_schema` whether the content keywords apply.
fn wildcard_ambiguous(
    roots: &[Value],
    range: &str,
    lists: bool,
    json_schema: bool,
    control: &dyn WorkControl,
) -> Result<bool, Error> {
    let mut typed = false;
    let mut binary = false;
    let mut media = false;
    let mut encoded = false;
    for root in roots {
        crate::check(control)?;
        if let Some(ty) = root.get("type") {
            // Each type restriction applies to the same body. An object or
            // other non-string type rules out the string representation.
            let mut string = ty.as_str() == Some("string");
            if lists && let Some(types) = ty.elements() {
                for name in types {
                    crate::check(control)?;
                    string |= name.as_str() == Some("string");
                }
            }
            if !string {
                return Ok(false);
            }
            typed = true;
        }
        binary |= root
            .get("format")
            .is_some_and(|v| v.as_str() == Some("binary"));
        if json_schema {
            encoded |= root.get("contentEncoding").is_some();
            media |= root.get("contentMediaType").is_some_and(|v| {
                v.as_str().and_then(Media::parse).is_some_and(|m| {
                    m.concrete() && !m.json() && (range == "*/*" || m.kind() == "application")
                })
            });
        }
    }
    Ok(typed && range == "*/*" || !encoded && (binary || !typed && media))
}

enum WildcardHold {
    Ambiguous,
    Unresolved,
}

/// How a supplied request body would be represented without an explicit binding
/// `media`. See [`crate::PreparedSource::implicit_request_media`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestMediaElection {
    /// A canonical media type. This describes the selection, not codec support.
    Format(String),
    /// The binding author must choose the format before sending content.
    Open,
}

/// Why a request body's media type decides what the body does (OA31-033 step 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ByFormat {
    /// The method is PATCH.
    Patch,
    /// The method is QUERY or one of a 3.2 Path Item's `additionalOperations` (OA32-021).
    Method,
    /// Another method declares a patch document type beside another key (OA31-033).
    PatchDocument,
}

/// A declared request body's media keys.
pub(crate) struct RequestMedia {
    keys: Vec<Key>,
    body_pointer: String,
    pub(crate) sole_malformed: bool,
    /// The Swagger preview can send the declared JSON alternatives only by election.
    pub(crate) explicit_swagger_json: bool,
    /// A body elected by format declares several, a sole range or a sole malformed key, and none
    /// is elected without `media`, whether or not the body is required. Pull never chooses one by order or by
    /// what this implementation can send, nor `application/json` for a range. Any other optional
    /// Swagger body under mixed consumes is unelected too.
    pub(crate) unelected: bool,
    /// The Swagger preview can send nothing under these declarations, and the body is
    /// optional: a call without it goes, and one that supplies it is refused.
    unsupported: bool,
    /// A POST or PUT, or in Swagger 2.0 any method but PATCH, under a sole wildcard admits
    /// representations with different effects for a declared string or binary body. Only the
    /// author can choose.
    wildcard_hold: Option<WildcardHold>,
    /// Why the media type decides what the body does, so that only a sole concrete key or
    /// JSON aliases of one schema are sent without `media`. `None` for any other body.
    by_format: Option<ByFormat>,
    /// The `application/json` or `text/json` key such a body is sent under without `media`
    /// when every key names that one representation.
    alias: Option<usize>,
    /// Whether the body is read under the Swagger 2.0 preview.
    swagger: bool,
    /// Whether the key is the `*/*` a Swagger PATCH body without consumes is read under.
    unrestricted: bool,
    /// A key is not a media type or range, carries `boundary` or repeats another, so no
    /// body can be sent.
    unusable: bool,
    unreadable_keys: Vec<(usize, String)>,
    /// Whether the body is read under the 3.0 kind.
    openapi30: bool,
    openapi32: bool,
    binary_format_default: bool,
    /// The Swagger 2.0 body parameter's Schema Object as authored, one for every media key,
    /// which a call reads for `readOnly` properties. `None` under 3.x.
    swagger_body: Option<Value>,
}
impl RequestMedia {
    /// Read the request media and prepare the schema facts a form writer needs.
    pub fn declared(
        operation: &dynamic_openapi_client::Operation,
        body: &RequestBodyDescription,
        query: bool,
        reader: &crate::form_schema::Reader<'_>,
        budget: &mut usize,
    ) -> Result<Result<Self, &'static str>, Error> {
        let control = reader.control;
        let patch = operation.method() == dynamic_openapi_client::inspect::Method::Patch;
        // A Swagger PATCH body whose effective consumes is absent or empty is read as a sole
        // `*/*` key under the body parameter's schema. Other methods keep the refusal.
        let unrestricted = body.media_unrestricted
            && patch
            && body.media.is_empty()
            && body.declaration.target.get("content").is_none();
        // The declared keys as written, the Request Body Object's `content` member names in
        // order, of which the client describes those its media parser reads.
        let swagger =
            reader.document.edition() == Ok(dynamic_openapi_client::inspect::Edition::Swagger20);
        if body.media_unrestricted && !unrestricted && (body.required || !swagger) {
            return Ok(Err(MEDIA_UNIMPLEMENTED));
        }
        let content = body.declaration.target.get("content");
        let written: Vec<&str> = match content.as_ref().and_then(Value::members) {
            Some(members) => members.map(|(name, _)| name).collect(),
            None if unrestricted => vec!["*/*"],
            None => body.media.iter().map(|m| m.media_type.as_str()).collect(),
        };
        let mut media = Self::from_keys(written.into_iter(), control)?;
        media.unrestricted = unrestricted;
        media.swagger = swagger;
        let edition32 =
            reader.document.edition() == Ok(dynamic_openapi_client::inspect::Edition::OpenApi32);
        let additional = matches!(
            operation.method(),
            dynamic_openapi_client::inspect::Method::Extension(_)
        );
        media.by_format = if patch {
            Some(ByFormat::Patch)
        } else if edition32 && (query || additional) {
            Some(ByFormat::Method)
        } else {
            media
                .patch_document_beside()
                .then_some(ByFormat::PatchDocument)
        };
        if swagger {
            // A stray 3.x content object never enables mixed consumes support.
            // Preserve the preview's existing checks for hybrid descriptions.
            let unsupported = if body.media.is_empty() && !unrestricted {
                true
            } else if content.is_some() {
                body.media.iter().any(|m| {
                    !(body.media.len() == 1 && m.media_type == "*/*"
                        || Media::parse(&m.media_type).is_some_and(|m| m.json()))
                })
            } else if !media.unreadable_keys.is_empty() {
                true
            } else if !(media.keys.len() == 1 && media.keys[0].written == "*/*"
                || patch && media.sole_application_range())
                && media.keys.iter().any(|k| !k.media.json())
            {
                // Effective consumes is authoritative. The preview only writes JSON,
                // and support for one codec is not permission to choose it. An optional
                // body elects nothing: it stays omissible, and a supplied one is sent only
                // under a JSON `media` the binding names.
                media.explicit_swagger_json = true;
                media.unelected = !body.required;
                media.unusable
                    || !media.keys.iter().any(|k| media.elects_json(k))
                    || !media.optional_swagger_json()
                        && media.keys.iter().any(|k| {
                            !k.media.concrete()
                                || matches!(k.media.row(), Row::Form | Row::Multipart)
                        })
            } else {
                false
            };
            if unsupported {
                if body.required {
                    return Ok(Err("swagger-profile-unimplemented"));
                }
                // No format is open to choose, so nothing more of the body is read.
                media.explicit_swagger_json = false;
                media.unelected = false;
                media.unsupported = true;
                return Ok(Ok(media));
            }
            let schema = body.media.iter().find_map(|m| m.schema.as_ref());
            media.swagger_body = schema.map(|schema| schema.value.clone());
            if unrestricted {
                // The client describes no key for this body, so its schema is never read as a
                // form and a form `media` is refused before any request. A pull projects the
                // body parameter's own schema ([`Self::unrestricted_schema`]).
                let schema = body.declaration.target.get("schema");
                if schema.is_some() {
                    media.keys[0].schema =
                        Schema::Unreadable(Some(crate::RefusalClass::NotSupported));
                }
                media.swagger_body = schema;
            }
        }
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
            } else if key.media.readable_key() && !unrestricted {
                media.unusable = true;
            }
        }
        media.unusable |= next != body.media.len();
        // A body elected by format elects none by order or by codec. A Swagger stray
        // content object listing consumes in its order is read as consumes here too, and in
        // any other order the body is unusable. Mixed Swagger consumes keep their own rule.
        if media.by_format.is_some() && !media.explicit_swagger_json {
            media.alias = media.json_alias(|key| {
                let declared = &body.media[key.described?];
                let schemas = [&declared.schema, &declared.item_schema];
                Some(schemas.map(|schema| schema.as_ref().map(|schema| &schema.value)))
            });
            media.hold_election(body.required);
        }
        // With no declared key, content cannot be sent. An optional body still leaves
        // the operation a request without content (OA31-023, OA31-033, OA31-055).
        if media.keys.is_empty() && media.unreadable_keys.len() == 1 {
            let entry = content
                .as_ref()
                .and_then(|m| m.members()?.next())
                .map(|(_, value)| value);
            media.sole_malformed = true;
            // A body elected by format keeps its election open, so an optional one stays omissible.
            media.unelected = media.by_format.is_some();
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
                // An `itemSchema` describes the items of a sequential type alone (OA32-041).
                key.excluded =
                    key.media
                        .sequential()
                        .then_some(if key.media.is("multipart", "mixed") {
                            Exclusion::Kind(
                                "sequential content has no single input value mapping (OA32-021)",
                            )
                        } else {
                            Exclusion::Sequence
                        });
            }
            use dynamic_openapi_client::inspect::BodyFields;
            if let BodyFields::Declared { fields, .. } | BodyFields::Partial { fields, .. } =
                &declared.fields
            {
                for field in fields {
                    if let Some(choice) = crate::formats::Choice::read(field.array_formats) {
                        key.formats.insert(field.name.clone(), choice);
                    }
                }
            }
            key.encoding = declared.encoding.clone();
            if edition32
                && key.media.concrete()
                && matches!(key.media.row(), Row::Form | Row::Multipart)
            {
                for (name, _) in key
                    .encoding
                    .as_ref()
                    .and_then(Value::members)
                    .into_iter()
                    .flatten()
                {
                    if !key.formats.contains_key(name)
                        && let Ok(field) = operation.describe_form_field(&key.written, name)
                        && let Some(choice) = crate::formats::Choice::read(field.array_formats)
                    {
                        key.formats.insert(name.to_owned(), choice);
                    }
                }
            }
            key.schema = reader.read(
                declared.schema.as_ref(),
                form_read(&key.media),
                key.media.is("multipart", "form-data"),
                budget,
            )?;
            // These fields describe the items of an array (OA32-042). A form given as an array
            // is not sent here, and only an object schema says that the form is none.
            if edition32
                && key.media.kind() == "multipart"
                && (declared.prefix_encoding.is_some()
                    || declared.item_encoding.is_some()
                    || declared.item_schema.is_some())
                && !matches!(&key.schema, Schema::Readable { wire, .. }
                    if crate::form::describes_object(wire))
            {
                key.excluded = key.excluded.or(Some(Exclusion::ListForm));
            }
        }
        use dynamic_openapi_client::inspect::Method;
        // Swagger 2.0's convention covers every method but PATCH (OA20-048).
        if (matches!(operation.method(), Method::Post | Method::Put)
            || swagger && operation.method() != Method::Patch)
            && let Some((range, index)) = media.wildcard_json()
            && let Some(schema) = media
                .described(index)
                .and_then(|i| body.media[i].schema.as_ref())
        {
            let value = &schema.value;
            // The applicable key can differ from the first declared one. Form
            // inspection need not have succeeded for us to read the root.
            let resolved;
            let roots = if value.get("$ref").is_some() || value.get("allOf").is_some() {
                resolved = reader.body_roots(value, swagger)?;
                resolved.as_deref()
            } else {
                Some(std::slice::from_ref(value))
            };
            media.wildcard_hold = match roots {
                None => Some(WildcardHold::Unresolved),
                Some(roots)
                    if wildcard_ambiguous(
                        roots,
                        range,
                        !reader.openapi30,
                        !swagger && !reader.openapi30,
                        control,
                    )? =>
                {
                    Some(WildcardHold::Ambiguous)
                }
                Some(_) => None,
            };
        }
        // A QUERY needs a representation even when the Request Body Object is optional.
        // An open range or a sole malformed key can still admit an explicit media election.
        if required
            && !media.unusable
            && !media.keys.is_empty()
            && media.keys.iter().enumerate().all(|(index, key)| {
                key.media.excluded_multipart()
                    || (query
                        && (matches!(key.excluded, Some(Exclusion::Kind(_) | Exclusion::Sequence))
                            || key.media.concrete() && key.media.charset_unsendable()
                            || media.non_object_form_key(index, key)))
            })
        {
            let sequence = |key: &Key| key.excluded == Some(Exclusion::Sequence);
            return Ok(Err(if media.keys.iter().any(sequence) {
                MEDIA_UNIMPLEMENTED
            } else if query {
                crate::analysis::QUERY_BODY_EXCLUDED
            } else {
                crate::pull::MEDIA_EXCLUDED
            }));
        }
        Ok(Ok(media))
    }
    /// Whether a patch document type stands beside another key, malformed ones included, so
    /// that what a caller's value does is open under any method (OA31-033).
    fn patch_document_beside(&self) -> bool {
        self.keys.len() + self.unreadable_keys.len() > 1
            && self.keys.iter().any(|key| key.media.patch_document())
    }
    /// Pull must not choose such a format by declaration order or by what this
    /// implementation can send. An optional body stays omissible, and a supplied one still
    /// needs the binding's media. Under a sole range the election is matched as any other.
    /// Only the Swagger preview holds a required body's election to JSON.
    fn hold_election(&mut self, required: bool) {
        // A sole concrete key is the one format, whatever the kind makes of it.
        let sole = self.unreadable_keys.is_empty()
            && matches!(self.keys.as_slice(), [only] if only.media.concrete());
        if !self.unusable && !self.keys.is_empty() && !sole && self.elect_key(None).is_none() {
            self.unelected = true;
            self.explicit_swagger_json =
                self.swagger && self.patch() && required && self.keys.len() > 1;
        }
    }
    /// The key such a body is sent under without `media` when the declared keys are
    /// demonstrably one representation: each `application/json` or `text/json`, with the
    /// same parameters but for `charset=utf-8`, which JSON text always is (RFC 8259 section
    /// 8.1), and the same `schema` and `itemSchema`. `schemas` gives each key's, or `None` when it
    /// has none to compare. Swagger keys share the body parameter's schema. The
    /// `application/json` key is chosen before `text/json`, then the one with fewer
    /// parameters, and never by declaration order.
    fn json_alias<'v>(
        &self,
        schemas: impl Fn(&Key) -> Option<[Option<&'v Value>; 2]>,
    ) -> Option<usize> {
        if self.unusable || !self.unreadable_keys.is_empty() || self.keys.len() < 2 {
            return None;
        }
        let plain = |media: &Media| {
            (media.parameters())
                .filter(|&(name, value)| !(name == "charset" && value == "utf-8"))
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect::<Vec<_>>()
        };
        let first = &self.keys[0];
        let (parameters, shared) = (plain(&first.media), schemas(first)?);
        for key in &self.keys {
            if !(key.media.is("application", "json") || key.media.is("text", "json"))
                || plain(&key.media) != parameters
            {
                return None;
            }
            let own = schemas(key)?;
            if !self.swagger && !(0..2).all(|at| same_schema(own[at], shared[at])) {
                return None;
            }
        }
        let (index, _) = self.keys.iter().enumerate().min_by_key(|(_, key)| {
            let text = !key.media.is("application", "json");
            (text, key.media.parameters().count())
        })?;
        Some(index)
    }
    /// Whether this is an optional Swagger body, not a PATCH's, under mixed consumes. Its
    /// `media` elects a concrete JSON entry, whatever stands beside it.
    fn optional_swagger_json(&self) -> bool {
        self.explicit_swagger_json && self.unelected && !self.patch()
    }
    /// Whether a Swagger binding's `media` can elect this entry of mixed consumes. The
    /// Swagger draft sends `text/json` as text outside PATCH, which the preview does not
    /// write, so an optional body is not sent under it.
    fn elects_json(&self, key: &Key) -> bool {
        key.media.json() && !(self.optional_swagger_json() && key.media.is("text", "json"))
    }
    /// Why the Swagger preview cannot send a body it leaves omissible, or one under the
    /// declared type `media` names, whatever the binding changes. `None` when it can, or
    /// when another `media` is what is missing ([`Self::unchosen`]).
    pub fn unimplemented(&self, media: Option<&str>) -> Option<(Message, crate::Remedy)> {
        let said = if !self.unsupported {
            let media = media.filter(|media| {
                self.explicit_swagger_json
                    && self.matches(media)
                    && self.selection(Some(media)).is_none()
            })?;
            message!(
                "Swagger consumes admits {:?}, but the preview cannot send this request body under it.",
                media
            )
        } else if self.keys.is_empty() && self.unreadable_keys.is_empty() {
            "Swagger consumes names no media type for the request body, and the preview cannot send one without it.".into()
        } else {
            message!(
                "The preview cannot send a request body under the declared media {}.",
                self.keys()
            )
        };
        Some((
            said,
            crate::Remedy::implementation("the declared Swagger request media"),
        ))
    }
    pub(crate) fn wildcard_unelected(&self) -> bool {
        self.wildcard_hold.is_some()
    }

    /// Whether a required body refuses for its missing `media` before any input is read: a
    /// PATCH's, or one under a sole wildcard. Any other is weighed as content (OA31-033).
    pub(crate) fn unelected_before_input(&self) -> bool {
        self.unelected && self.patch() || self.wildcard_unelected()
    }

    pub(crate) fn needs_election(&self) -> bool {
        self.unelected || self.wildcard_unelected()
    }

    /// Disclose the convention only when it is the actual election without media.
    pub(crate) fn wildcard_json(&self) -> Option<(&str, usize)> {
        // The elected key need not be first. A malformed key or an excluded
        // representation beside a range is not itself an eligible alternative.
        let (sent, index) = self.elect_key(None)?;
        let key = &self.keys[index];
        (sent == "application/json"
            && key.excluded.is_none()
            && matches!(key.media.essence(), "*/*" | "application/*")
            && key.media.parameters().next().is_none())
        .then_some((key.media.essence(), index))
    }

    /// Whether the keys are one `application/*` with no parameter, and nothing else.
    fn sole_application_range(&self) -> bool {
        self.unreadable_keys.is_empty()
            && matches!(self.keys.as_slice(), [only] if only.media.essence() == "application/*"
                && only.media.parameters().next().is_none())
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
            explicit_swagger_json: false,
            unelected: false,
            unsupported: false,
            wildcard_hold: None,
            by_format: None,
            alias: None,
            swagger: false,
            unrestricted: false,
            unreadable_keys,
            unusable,
            openapi30: false,
            openapi32: false,
            binary_format_default: false,
            swagger_body: None,
        })
    }
    /// Whether the body is a PATCH's.
    pub fn patch(&self) -> bool {
        self.by_format == Some(ByFormat::Patch)
    }
    /// Whether the media type decides what the body does, so that nothing but a sole concrete
    /// key or JSON aliases of one schema is sent without `media`.
    pub fn by_format(&self) -> bool {
        self.by_format.is_some()
    }
    /// Whether this implementation cannot write the key at `index`, whose election stands.
    pub fn excluded(&self, index: usize) -> bool {
        self.keys
            .get(index)
            .is_some_and(|key| key.excluded.is_some())
    }
    /// Whether a declared key makes the request body unusable (OA31-035): one that is not a
    /// media type or range, carries `boundary` or holds CR or LF, or one equal to another.
    pub fn unusable(&self) -> bool {
        self.unusable
    }
    /// Whether the declaration itself leaves no media type or no object form to choose.
    pub fn faulty(&self) -> bool {
        !self.unsupported && (self.unusable || self.keys.is_empty() || self.only_non_object_forms())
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
                    && key.media.kind() == "multipart"
                    && key.media.subtype() != "form-data")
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
        let schema = match form.schema.and_then(|schema| schema.get("type")) {
            Some(ty) => message!("declares type {}", ty.raw()),
            None => "admits no object".into(),
        };
        let cause = message!(
            "The binding selects {:?}, which requires an object body (OA31-073), and the schema {}.",
            media,
            schema
        );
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
        Some(match alternative {
            Some(media) => (
                message!("{} Set the binding's media to {:?}.", cause, media),
                crate::Remedy::binding_data("/media").stated(),
            ),
            None if required => (cause, crate::Remedy::description(self.body_pointer.clone())),
            None => (cause.fixed(" Leave the body out."), omit().stated()),
        })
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
    /// fault, and what to do ([`crate::form::unprojected`]).
    pub fn form_unprojected(
        &self,
        media: Option<&str>,
        parts: Option<openbindings::JsonRef<'_>>,
    ) -> Option<crate::form::Unprojected> {
        let Some((sent, index)) = self.elect_key(media) else {
            let defect = self.form_defect(media, parts)?;
            return Some((defect.sentence, Some(defect.remedy)));
        };
        let parsed = Media::parse(sent)?;
        let multipart = match parsed.row() {
            Row::Form => false,
            Row::Multipart if parsed.is("multipart", "form-data") => true,
            _ => return None,
        };
        if multipart && !crate::form::client_charset(sent) {
            let message = message!(
                "The media type {:?} names a charset other than UTF-8, which the client does not write.",
                sent
            );
            return Some((
                message,
                Some(crate::Remedy::implementation("the declared form")),
            ));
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
                    && !(key.media.kind() == "multipart" && key.media.subtype() != "form-data")
            })
            .peekable();
        carriers.peek().is_some() && carriers.all(|key| key.media.charset_unsendable())
    }
    /// Explain a declared selection the kind excludes, even when an omitted body can dispatch.
    pub fn excluded_choice(&self, media: Option<&str>) -> Option<ExcludedChoice> {
        let (sent, index) = self.elect_key(media).or_else(|| {
            (media.is_none() && !self.unusable && self.keys.iter().all(|k| k.excluded.is_some()))
                .then(|| self.keys.first().map(|k| (k.written.as_str(), 0)))
                .flatten()
        })?;
        let parsed = Media::parse(sent)?;
        let reason = self.keys[index].excluded.or_else(|| {
            parsed.excluded_multipart().then_some(Exclusion::Kind(
                "the kind sends multipart bodies only as multipart/form-data (OA31-073)",
            ))
        })?;
        let (cause, unsupported) = match reason {
            Exclusion::Kind(reason) => (
                message!(
                    "The selected request media {:?} is excluded because {}.",
                    sent,
                    Message::from(reason)
                ),
                None,
            ),
            Exclusion::Sequence => (
                message!(
                    "This implementation does not send {:?}, whose content is a sequence of items (OA32-041).",
                    sent
                ),
                Some((
                    MEDIA_UNIMPLEMENTED,
                    "request content that is a sequence of items",
                )),
            ),
            Exclusion::ListForm => (
                message!(
                    "This implementation does not send a {:?} form whose parts may be a list. It sends one whose schema describes an object (OA32-042).",
                    sent
                ),
                Some((
                    crate::projection::FORM_UNIMPLEMENTED,
                    "multipart forms whose parts are a list",
                )),
            ),
        };
        let (cause, remedy) = match self.usable_media(None) {
            Some(media) => (
                message!("{} Set the binding's media to {:?}.", cause, media),
                crate::Remedy::binding_data("/media").stated(),
            ),
            None => (
                cause,
                match unsupported {
                    Some((_, what)) => crate::Remedy::implementation(what),
                    None => crate::Remedy::description(format!("{}/content", self.body_pointer)),
                },
            ),
        };
        Some(ExcludedChoice {
            cause,
            remedy,
            unsupported: unsupported.map(|(code, _)| code),
        })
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

    /// The elected media and the declared keys a binding can choose from instead.
    pub fn election_note(
        &self,
        media: Option<&str>,
        index: usize,
    ) -> Option<(Message, crate::Remedy)> {
        if self.keys.len() + self.unreadable_keys.len() < 2 {
            return None;
        }
        let (sent, _) = self.elect_key(media)?;
        let key = self.keys.get(index)?.written.trim();
        let mut note = message!("Pull chose {:?}", sent);
        if key != sent {
            note.push(&message!(" under the declared key {:?}", key));
        }
        note.push_str(" for the request body.");
        let mut others = self
            .keys
            .iter()
            .enumerate()
            .filter(|&(at, key)| {
                if key.media.range() {
                    key.media.readable_key()
                        && !key.media.charset_unsendable()
                        && !(key.media.kind() == "multipart" && key.media.suffix_key())
                } else {
                    at != index && self.selectable(at, key)
                }
            })
            .map(|(_, key)| &key.written)
            .peekable();
        let remedy = if others.peek().is_some() {
            note.push(&message!(
                " The binding's media can also choose from {}.",
                Message::list(others)
            ));
            crate::Remedy::binding_data("/media")
        } else {
            crate::Remedy::description(format!("{}/content", self.body_pointer))
        };
        let excluded = |(at, key): &(usize, &Key)| *at != index && key.media.excluded_multipart();
        let excluded: Vec<_> = self.keys.iter().enumerate().filter(excluded).collect();
        if !excluded.is_empty() {
            let keys = Message::list(excluded.iter().map(|(_, key)| &key.written));
            note.push(&message!(" The kind excludes {} (OA31-073).", keys));
        }
        Some((note, remedy.stated()))
    }

    /// The declared keys as written, as a refusal lists them.
    pub fn keys(&self) -> Message {
        if self.sole_malformed {
            return Message::list([&self.keys[0].written]);
        }
        let mut readable = self.keys.iter();
        let mut unreadable = self.unreadable_keys.iter().peekable();
        Message::list(
            (0..self.keys.len() + self.unreadable_keys.len()).map(|position| {
                match unreadable.next_if(|(at, _)| *at == position) {
                    Some((_, name)) => name,
                    None => &readable.next().expect("remaining declared key").written,
                }
            }),
        )
    }
    /// Why no body can be sent with `media`, the binding's or `None` for the kinds' own
    /// choice, as a refusal says it, when [`Self::elect`] chooses nothing.
    pub fn unchosen(&self, media: Option<&str>) -> Message {
        let keys = self.keys();
        if self.explicit_swagger_json && media.is_none() {
            let choices = Message::list(
                self.keys
                    .iter()
                    .filter(|k| self.elects_json(k))
                    .map(|k| &k.written),
            );
            return message!(
                "Swagger consumes declares {}. Set the binding's media to one of the supported JSON types {}.",
                keys,
                choices
            );
        }
        if self.keys.is_empty() && self.unreadable_keys.is_empty() {
            return "The request body declares no media type (OA31-033).".into();
        }
        if self.sole_malformed {
            return message!(
                "The only request content key {} is malformed, so a binding's media must name the type (OA31-033).",
                keys
            );
        }
        if self.unusable {
            return message!(
                "The request content keys {} hold a malformed or repeated media type (OA31-035).",
                keys
            );
        }
        match media {
            Some(media) => message!(
                "The binding's media {:?} matches {} (OA31-033). The request body declares {}.",
                media,
                Message::from(
                    if Media::parse(media).is_some_and(|m| self.applicable(&m).is_err()) {
                        "several declared types alike"
                    } else {
                        "no declared type"
                    }
                ),
                keys
            ),
            None if self.all_media_unreadable() => message!(
                "This implementation cannot send the request media types {}.",
                keys
            ),
            None if self.unrestricted => {
                "Swagger consumes names no media type for the PATCH request body, so the binding's media must name a concrete type.".into()
            }
            None if matches!(self.wildcard_hold, Some(WildcardHold::Unresolved)) => message!(
                "The body schema reference under {} could not be resolved to determine a representation. Check the reference or name a concrete request type in the binding's media.",
                keys
            ),
            None if self.wildcard_unelected() => message!(
                "The declared request body under {} can have different wire representations. Name a concrete type in the binding's media to choose how to send it.",
                keys
            ),
            None if self.unelected && self.by_format == Some(ByFormat::Method) => message!(
                "The request body declares {}, and the type decides what this method does, so the binding's media must name a concrete type (OA32-021).",
                keys
            ),
            None if self.unelected && self.by_format == Some(ByFormat::PatchDocument) => message!(
                "The request body declares {}, and a patch document changes a resource where another type can replace it, so the binding's media must name a concrete type (OA31-033).",
                keys
            ),
            None if self.unelected => message!(
                "The PATCH request body declares {}, and no single patch format follows from the declaration, so the binding's media must name a concrete type.",
                keys
            ),
            None => message!(
                "The request body declares {}, so a binding's media must name a concrete type (OA31-033).",
                keys
            ),
        }
    }
    pub fn retained_bytes(&self) -> usize {
        use crate::analysis::kept;
        let keys = self.keys.iter().map(|key| 2 * key.written.len() + 64);
        kept(self.unreadable_keys.iter().map(|(_, key)| key), 32) + keys.sum::<usize>()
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
    /// Whether a concrete `media` matches two declared keys equally specifically, which
    /// leaves no key to send it under (OA31-033).
    pub fn ties(&self, media: &str) -> bool {
        Media::parse(media).is_some_and(|m| m.concrete() && self.applicable(&m).is_err())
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
        let selector = sent
            .with_parameters(parameters.chain([("charset", "utf-8")]))?
            .to_string();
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
        if self.unusable || self.unsupported {
            return None;
        }
        if self.sole_malformed {
            return media.map(|m| (m, 0));
        }
        match media {
            Some(media) => {
                let parsed = Media::parse(media)?;
                if self.explicit_swagger_json && !parsed.json() {
                    return None;
                }
                let key = self.applicable(&parsed).ok()??;
                if self.optional_swagger_json() && !self.elects_json(&self.keys[key]) {
                    return None;
                }
                Some((media.trim_matches([' ', '\t']), key))
            }
            None if self.explicit_swagger_json || self.needs_election() => None,
            // A body elected by format takes a sole concrete key, or the JSON alias of one schema.
            None if self.by_format.is_some() => match self.keys.as_slice() {
                [only] if self.unreadable_keys.is_empty() && only.media.concrete() => {
                    Some((only.written.trim_matches([' ', '\t']), 0))
                }
                keys => {
                    let index = self.alias?;
                    Some((keys[index].written.trim_matches([' ', '\t']), index))
                }
            },
            None => {
                // A key this implementation cannot write counts too, since leaving it out
                // would let what can be written decide (OA32-021, OA32-041).
                let mut keys = self.keys.iter().enumerate();
                match (keys.next(), keys.next()) {
                    (Some((i, only)), None) if only.media.concrete() => {
                        Some((only.written.trim_matches([' ', '\t']), i))
                    }
                    (Some((_, only)), None)
                        if matches!(only.media.essence(), "*/*" | "application/*") =>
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
                        let beside = (self.keys.iter()).any(|k| k.media.is("application", "json"));
                        let mut concrete = self.keys.iter().enumerate().filter(|(_, k)| {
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
    /// Use the same selector as dispatch, including the final most-specific key.
    pub fn implicit_election(&self) -> Option<RequestMediaElection> {
        match self.elect_key(None) {
            Some((sent, _)) => Some(RequestMediaElection::Format(
                Media::parse(sent)?.canonical(),
            )),
            None if !self.unusable
                && !self.unsupported
                && (self.unelected
                    || !self.by_format() && self.keys.iter().any(|key| key.excluded.is_none())) =>
            {
                Some(RequestMediaElection::Open)
            }
            _ => None,
        }
    }
    /// Whether the declaration leaves a PATCH body's format to the binding's `media`. No
    /// type is elected without `media`, and the body is usable. `false` for another method.
    pub fn patch_format_open(&self) -> bool {
        self.patch() && self.unelected && !self.unusable
    }
    /// The authored Swagger 2.0 body Schema Object, whichever key is elected; `None` under 3.x.
    pub fn swagger_body(&self) -> Option<&Value> {
        self.swagger_body.as_ref()
    }
    /// The Swagger body parameter's Schema Object as authored when the key at `index` is the
    /// sole `*/*` a PATCH body without consumes is read under, which the client describes
    /// under no key.
    pub fn unrestricted_schema(&self, index: usize) -> Option<&Value> {
        (self.unrestricted && index == 0)
            .then_some(self.swagger_body.as_ref())
            .flatten()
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
            file_names: None,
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
    /// is at `index`, as [`Self::projected_with_parts`] says.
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
    /// a form no body is offered under ([`Self::projected_with_parts`]) passed over; then a range: a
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
        if self.sole_malformed
            || self.unsupported
            || self.explicit_swagger_json
            || self.needs_election()
        {
            return Ok(None);
        }
        if let Some((sent, index)) = self.elect_key(None)
            && !skipped.contains(&index)
            && !self.excluded(index)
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
        // Pull writes no format the declarations leave open, by order or by codec.
        if self.unusable || self.by_format() {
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
            let candidate = match key.media.kind() {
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
        sequential(self)
    }

    /// Whether this is one of the registered types defined for a PATCH method (OA31-033),
    /// parameters aside. Its content is changes to apply, not the resource.
    fn patch_document(&self) -> bool {
        self.kind() == "application"
            && matches!(
                self.subtype(),
                "json-patch+json"
                    | "json-patch-query+json"
                    | "merge-patch+json"
                    | "senml-etch+json"
                    | "xml-patch+xml"
                    | "yang-patch+json"
                    | "yang-patch+xml"
            )
    }

    fn excluded_multipart(&self) -> bool {
        self.kind() == "multipart" && !matches!(self.subtype(), "form-data" | "*")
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
        } else if self.kind() == "multipart" {
            Row::Multipart
        } else if self.kind() == "text" || self.parameter("charset").is_some() {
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

pub(crate) fn json_sequence(media: &MediaType) -> bool {
    media.essence() == "application/json-seq" || media.subtype().ends_with("+json-seq")
}

pub(crate) fn sequence_array(media: &MediaType) -> bool {
    json_sequence(media)
        || matches!(
            media.essence(),
            "application/jsonl" | "application/x-ndjson"
        )
}
/// Whether this is the event stream media type, whose final 2xx content the 3.2 kind reads
/// event by event. Any other response in it under that kind cannot be read.
pub(crate) fn event_stream(media: &MediaType) -> bool {
    media.essence() == "text/event-stream"
}
/// Whether a final 2xx in this media is read one item at a time under the 3.2 kind, or where
/// `responseRecords` asks for it under 3.0 and 3.1: a JSON sequence's records or an event
/// stream's dispatched events.
pub(crate) fn item_sequence(media: &MediaType) -> bool {
    sequence_array(media) || event_stream(media)
}
pub(crate) fn sequential(media: &MediaType) -> bool {
    sequence_array(media) || event_stream(media) || media.essence() == "multipart/mixed"
}

#[cfg(test)]
mod tests {
    use super::{
        ByFormat, COMPARED, KEYS, Media, RequestMedia, RequestMediaElection, ResponseMedia,
        accept_field, valid,
    };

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
    fn a_held_patch_election_under_application_range_matches_as_under_any_range() {
        for required in [true, false] {
            let mut range = media(&["application/*"]);
            range.by_format = Some(ByFormat::Patch);
            range.hold_election(required);
            let mut any = media(&["*/*"]);
            any.by_format = Some(ByFormat::Patch);
            any.hold_election(required);
            for held in [&range, &any] {
                assert!(held.unelected && !held.explicit_swagger_json, "{required}");
                // Nothing is chosen without an election, `application/json` included.
                assert_eq!(held.sent(None), None);
            }
            // A concrete type inside both ranges is sent as elected under either, JSON or not.
            for elected in ["application/merge-patch+json", "application/xml"] {
                assert_eq!(range.sent(Some(elected)), Some(elected), "{elected}");
                assert_eq!(any.sent(Some(elected)), Some(elected), "{elected}");
            }
            // A type outside `application/*` matches nothing there, UTF-8 text included.
            for outside in ["text/plain; charset=utf-8", "text/json"] {
                assert!(!range.matches(outside), "{outside}");
                assert_eq!(range.sent(Some(outside)), None, "{outside}");
                assert!(any.matches(outside), "{outside}");
            }
            // A range names no concrete type, and is no binding's media (OA31-024).
            for wildcard in ["application/*", "*/*"] {
                assert!(
                    !range.matches(wildcard) && !any.matches(wildcard),
                    "{wildcard}"
                );
                assert!(!valid(wildcard), "{wildcard}");
            }
        }
        // Only the sole unparameterized `application/*` is the range so read.
        assert!(media(&["application/*"]).sole_application_range());
        for keys in [
            &["application/*; v=1"][..],
            &["*/*"],
            &["application/*", "application/json"],
        ] {
            assert!(!media(keys).sole_application_range(), "{keys:?}");
        }
    }

    #[test]
    fn a_patch_body_is_elected_only_when_one_format_remains() {
        // The keys as a PATCH body declares them, every schema absent or none comparable.
        let patch = |keys: &[&str], comparable: bool| {
            let mut body = media(keys);
            body.by_format = Some(ByFormat::Patch);
            body.alias = body.json_alias(|_| comparable.then_some([None; 2]));
            body.hold_election(false);
            body
        };
        let (json_patch, merge) = (
            "application/json-patch+json",
            "application/merge-patch+json",
        );
        for (keys, sent) in [
            (&[merge][..], Some(merge)),
            (&["text/json"], Some("text/json")),
            (&["application/json", "text/json"], Some("application/json")),
            (&["text/json", "application/json"], Some("application/json")),
            (
                &["Text/JSON; charset=utf-8", "application/json"],
                Some("application/json"),
            ),
            (
                &[
                    "application/json; charset=utf-8",
                    "text/json",
                    "application/json",
                ],
                Some("application/json"),
            ),
            // A range names no format by itself.
            (&["*/*"], None),
            (&["application/*"], None),
            (&["text/*"], None),
            (&["application/*+json"], None),
            // Every other second key is a format of its own, in either order.
            (&[json_patch, "text/plain"], None),
            (&["text/plain", json_patch], None),
            (&[json_patch, merge], None),
            (&[merge, json_patch], None),
            (&[json_patch, "*/*"], None),
            (&["application/json", json_patch], None),
            (&["application/json", "text/json; v=1"], None),
            (&["application/json; charset=iso-8859-1", "text/json"], None),
            // So is one this implementation cannot send or read.
            (&[json_patch, "application/x*y"], None),
            (&[json_patch, "multipart/mixed"], None),
            (&[json_patch, "text/plain; charset=iso-8859-1"], None),
            (&[json_patch, "not a media type"], None),
        ] {
            let body = patch(keys, true);
            assert_eq!(body.sent(None), sent, "{keys:?}");
            assert_eq!(body.unelected, sent.is_none(), "{keys:?}");
            // An election and an open format exclude each other.
            assert_eq!(body.patch_format_open(), sent.is_none(), "{keys:?}");
            assert_eq!(
                matches!(
                    body.implicit_election(),
                    Some(RequestMediaElection::Format(_))
                ),
                sent.is_some(),
                "{keys:?}"
            );
            // Pull writes no media either way, and chooses nothing for an open format.
            let chosen = body.choose(&Running, &Default::default());
            let written = match sent {
                None => matches!(chosen, Ok(None)),
                Some(_) => matches!(chosen, Ok(Some((None, _, _)))),
            };
            assert!(written, "{keys:?}");
        }
        // JSON aliases whose schemas are not shown equal are two formats.
        assert_eq!(
            patch(&["application/json", "text/json"], false).sent(None),
            None
        );
        // The alias chosen is the same in every order of the keys, whatever their case.
        let aliases = [
            "Application/JSON",
            "TEXT/JSON; charset=UTF-8",
            "application/json; Charset=utf-8",
            "text/json",
        ];
        for at in 0..256usize {
            let order: Vec<usize> = (0..4).map(|digit| (at >> (2 * digit)) & 3).collect();
            if (0..4).any(|key| !order.contains(&key)) {
                continue;
            }
            let keys: Vec<&str> = order.iter().map(|&key| aliases[key]).collect();
            assert_eq!(
                patch(&keys, true).sent(None),
                Some("Application/JSON"),
                "{keys:?}"
            );
        }
        // An unusable body leaves no format open, and neither does another method.
        assert!(!patch(&["application/json", "Application/JSON"], true).patch_format_open());
        assert!(!media(&[json_patch, merge]).patch_format_open());
        assert_eq!(media(&["*/*"]).sent(None), Some("application/json"));
        // An explicit election applies the most specific key, a range included.
        let ranged = patch(&[json_patch, "*/*"], true);
        assert_eq!(ranged.elect_key(Some(merge)), Some((merge, 1)));
        assert_eq!(ranged.elect_key(Some(json_patch)), Some((json_patch, 0)));
        let open = patch(&[json_patch, merge], true);
        assert_eq!(open.sent(Some(merge)), Some(merge));
        assert!(!open.matches("text/plain"));
        assert!(open.unchosen(None).to_string().contains("PATCH"));
        // Only the Swagger preview holds a required body's election to JSON.
        for swagger in [false, true] {
            let mut body = media(&[json_patch, merge]);
            body.swagger = swagger;
            body.by_format = Some(ByFormat::Patch);
            body.hold_election(true);
            assert!(body.unelected, "{swagger}");
            assert_eq!(body.explicit_swagger_json, swagger);
        }
    }

    #[test]
    fn a_patch_document_type_beside_another_key_is_recognized_whatever_its_parameters() {
        for (keys, beside) in [
            (&["application/json-patch+json", "text/plain"][..], true),
            (
                &["application/json", "Application/XML-Patch+XML; v=1"],
                true,
            ),
            (&["application/merge-patch+json", "not a media type"], true),
            (&["application/senml-etch+json", "*/*"], true),
            (
                &["application/yang-patch+xml", "application/yang-patch+json"],
                true,
            ),
            (&["application/json-patch-query+json", "text/plain"], true),
            // Alone it is the one representation, and a vendor's own type is not recognized.
            (&["application/json-patch+json"], false),
            (
                &["application/strategic-merge-patch+json", "text/plain"],
                false,
            ),
            (&["text/json-patch+json", "text/plain"], false),
        ] {
            assert_eq!(media(keys).patch_document_beside(), beside, "{keys:?}");
        }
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
    fn json_media_matches_the_content_table() {
        for (text, json) in [
            ("application/json", true),
            ("application/problem+json; charset=utf-8", true),
            ("model/gltf+json", true),
            ("text/json", true),
            ("Text/JSON; charset=utf-8", true),
            ("text/plain", false),
            ("text/*", false),
        ] {
            let media = Media::parse(text).unwrap();
            assert_eq!(media.json(), json, "{text}");
            assert_eq!(media.row() == super::Row::Json, json, "{text}");
        }
    }
}
