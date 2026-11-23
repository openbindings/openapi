use crate::{Error, ErrorKind, Kind, Options, check, json};
use dynamic_openapi_client::{
    Cancellation, Diagnostic, Document, Operation, ParameterLocation,
    diagnostics::Code,
    exact::{Value, ValueKind},
    graph::{DocumentBuilder, ResourceInput},
    inspect::Method,
    schema::SchemaProfile,
    source::SourceFormat,
};
use openbindings::{JsonKind, JsonLimits, JsonRef, JsonValue, WorkControl};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(crate) struct Prepared {
    pub kind: Kind,
    /// The source data, holding its own exact text alone: see [`detached`].
    pub data: JsonValue,
    pub document: Document,
    pub units: Vec<Unit>,
    /// Each unit's position, ordered by its binding data's path and method, so a target
    /// is found by binary search however many operations the source has.
    index: Vec<usize>,
    pub exhaustive: bool,
    pub extra_interactions: bool,
    /// The entry document's Paths keys that hold no template, which a request matches
    /// before any templated key: a templated target whose path expands to one of them
    /// cannot be sent. Kept as the URL Standard serializes a path, with each
    /// percent-encoded triple's digits in uppercase, as the target's path is compared.
    pub concrete: BTreeSet<String>,
    /// Server declarations examined while preparing.
    #[cfg(test)]
    pub servers_examined: usize,
    /// Server descriptions the client built while preparing.
    #[cfg(test)]
    pub servers_described: usize,
    /// Targets examined by lookups.
    #[cfg(test)]
    pub targets_examined: std::sync::atomic::AtomicUsize,
}
pub(crate) struct Unit {
    pub operation: Operation,
    /// The JSON Pointer of the Operation Object in the entry document.
    pub source_ref: String,
    /// The binding data that targets this operation: `{path, method}`.
    pub binding: JsonValue,
    pub profile: Result<Profile, &'static str>,
    /// Generated operation and binding key. `None` only for a suffixed key that
    /// still collides; see [`crate::naming::operation_keys`].
    pub key: Option<String>,
    /// Operation Object documentation, read only for a supported profile.
    pub metadata: Metadata,
}
impl Unit {
    /// The profile a pull describes the target with, or why it cannot: the target is
    /// unsupported, or its native request cannot be projected.
    pub fn projected(&self) -> Result<&Profile, &'static str> {
        let profile = self.profile.as_ref().map_err(|reason| *reason)?;
        match profile.unprojected {
            Some(reason) => Err(reason),
            None => Ok(profile),
        }
    }
    /// The path and lowercase method its binding data names.
    fn target(&self) -> (&str, &str) {
        let member = |name| self.binding.get(name).and_then(|v| v.as_str());
        (member("path").unwrap_or(""), member("method").unwrap_or(""))
    }
}
/// Documentation carried from the Operation Object's own fields, never the Path Item's.
#[derive(Default)]
pub(crate) struct Metadata {
    pub description: Option<String>,
    pub deprecated: Option<bool>,
    pub tags: Option<Vec<String>>,
}
impl Metadata {
    /// A non-empty `summary` and `description` join with a blank line; either alone
    /// is used as is. `deprecated` is carried only when it is `true`. String `tags`
    /// keep their order without duplicates. Nothing else is carried.
    fn read(operation: &Value) -> Self {
        let text = |name| {
            operation
                .get(name)
                .and_then(|v| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
        };
        let description = match (text("summary"), text("description")) {
            (Some(summary), Some(description)) => Some(format!("{summary}\n\n{description}")),
            (summary, description) => summary.or(description),
        };
        let deprecated = operation
            .get("deprecated")
            .is_some_and(|v| v.as_bool() == Some(true))
            .then_some(true);
        let mut tags = Vec::new();
        let listed = operation.get("tags");
        if let Some(elements) = listed.as_ref().and_then(Value::elements) {
            let mut seen = BTreeSet::new();
            for tag in elements {
                if let Some(tag) = tag.as_str()
                    && !seen.contains(tag)
                {
                    seen.insert(tag.to_owned());
                    tags.push(tag.to_owned());
                }
            }
        }
        Self {
            description,
            deprecated,
            tags: (!tags.is_empty()).then_some(tags),
        }
    }
    fn retained_bytes(&self) -> usize {
        self.tags.iter().flatten().fold(
            self.description.as_ref().map_or(0, String::len),
            |n, tag| n.saturating_add(tag.len()).saturating_add(32),
        )
    }
}
pub(crate) struct Profile {
    /// The effective servers, one per distinct URL, at least one of them usable, shared
    /// with every operation whose effective list they are and charged once with it.
    pub servers: Arc<[crate::server::Server]>,
    /// Each location's declared parameters by name, with whether each is required. Header
    /// names are kept in lowercase, as they compare ignoring ASCII case.
    pub parameters: BTreeMap<&'static str, BTreeMap<String, bool>>,
    /// The optional header and cookie parameters, by location and compared name, a value
    /// for which cannot be sent.
    pub unsendable: BTreeSet<(&'static str, String)>,
    /// The path parameters in `simple` style, whose expansion can be empty.
    pub simple_paths: BTreeSet<String>,
    /// The declared request body's media, when the operation has a request body.
    pub body: Option<crate::media::RequestMedia>,
    /// Whether the declared request body is required.
    pub body_required: bool,
    /// The `Accept` field: the distinct media ranges of the Response Objects in their one
    /// canonical spelling, in ascending order, joined by `, `; `None` when none are declared.
    pub accept: Option<String>,
    pub input_schema: JsonValue,
    /// Why a pull cannot describe the native request, when it cannot: a parameter whose
    /// schema the projection cannot read. A call does not depend on it.
    pub unprojected: Option<&'static str>,
    /// Whether the input schema leaves out source value constraints.
    pub input_loss: bool,
    /// Whether the responses declare schemas or headers that no output carries.
    pub output_loss: bool,
    pub security: Vec<crate::security::Alternative>,
}
impl Profile {
    /// Whether any source schema contract is left out of the projection.
    pub fn schema_loss(&self) -> bool {
        self.input_loss || self.output_loss
    }
    /// Whether the target declares a parameter of this name in `location`.
    pub fn declares(&self, location: &str, name: &str) -> bool {
        self.parameters.get(location).is_some_and(|declared| {
            if location == "header" {
                declared.contains_key(&name.to_ascii_lowercase())
            } else {
                declared.contains_key(name)
            }
        })
    }
    /// The required parameters, by location and name.
    pub fn required(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.parameters.iter().flat_map(|(location, declared)| {
            declared
                .iter()
                .filter(|(_, required)| **required)
                .map(|(name, _)| (*location, name.as_str()))
        })
    }
    /// What the operation retains of its own; its shared servers are charged with their list.
    fn retained_bytes(&self) -> usize {
        let media = self
            .body
            .as_ref()
            .map_or(0, crate::media::RequestMedia::retained_bytes)
            .saturating_add(self.accept.as_ref().map_or(0, String::len));
        let security = self.security.iter().fold(media, |n, a| {
            let annotations = a.oauth2.values().map(String::len).sum::<usize>();
            a.schemes
                .keys()
                .fold(n.saturating_add(64 + annotations), |n, k| {
                    n.saturating_add(k.len()).saturating_add(64)
                })
        });
        self.parameters.values().flat_map(|p| p.keys()).fold(
            security.saturating_add(self.input_schema.bytes().len()),
            |n, name| n.saturating_add(name.len()).saturating_add(128),
        )
    }
}
impl Prepared {
    /// The target a binding names by its exact Paths key and lowercase method. A method
    /// with an uppercase letter names none.
    pub fn unit(&self, path: &str, method: &str) -> Option<(usize, &Unit)> {
        let at = self
            .index
            .binary_search_by(|&i| {
                #[cfg(test)]
                self.targets_examined
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.units[i].target().cmp(&(path, method))
            })
            .ok()?;
        let i = self.index[at];
        Some((i, &self.units[i]))
    }
    /// Whether the source's whole inventory was read and represented as targets.
    pub fn complete(&self) -> bool {
        self.exhaustive && !self.extra_interactions
    }
    /// Each target's pointer, key and input schema, for comparing two analyses.
    #[cfg(test)]
    pub fn summary(&self) -> Vec<(String, Option<String>, Result<String, &'static str>)> {
        self.units
            .iter()
            .map(|u| {
                let profile = u.profile.as_ref().map(|p| p.input_schema.text().to_owned());
                (u.source_ref.clone(), u.key.clone(), profile.map_err(|e| *e))
            })
            .collect()
    }
}
/// Check source data's members: `document` and `location`, each once, and members whose
/// names begin `x-`, which carry no meaning. Any other member makes the data not valid
/// under the kind.
fn source_members(value: JsonRef<'_>) -> Result<(), Error> {
    let members = value
        .members()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "expected-object"))?;
    let mut names = BTreeSet::new();
    for member in members {
        let name = member
            .name
            .as_str()
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "invalid-member-name"))?;
        if !names.insert(name) {
            return Err(Error::new(ErrorKind::InvalidInput, "duplicate-member"));
        }
        if !matches!(name, "document" | "location") && !name.starts_with("x-") {
            return Err(Error::new(ErrorKind::InvalidInput, "undefined-member"));
        }
    }
    Ok(())
}
/// The entry document's text: a string's decoded text, or an embedded object's own
/// exact JSON text. The object is never re-serialized, so its numbers stay exact.
fn document_text(document: JsonRef<'_>) -> Result<&str, Error> {
    let invalid = || Error::new(ErrorKind::InvalidInput, "document-invalid");
    match document.kind() {
        JsonKind::String => document.as_str().ok_or_else(invalid),
        JsonKind::Object => Ok(document.text()),
        _ => Err(invalid()),
    }
}
/// Analyze one source. `control` is checked between the adapter's own steps;
/// `cancellation` follows it into the client's parsing, graph building and description.
pub(crate) fn prepare(
    kind: Kind,
    data: &JsonValue,
    options: &Options,
    control: &dyn WorkControl,
    cancellation: &Cancellation,
) -> Result<Prepared, Error> {
    source_members(data.view())?;
    // The kinds say `location` is an absolute URI: a scheme and no fragment (RFC 3986
    // section 4.3). Anything else is invalid source data, not merely unsupported.
    let location = data
        .get("location")
        .map(|v| {
            v.as_str()
                .filter(|uri| {
                    fluent_uri::UriRef::parse(*uri)
                        .is_ok_and(|u| u.scheme().is_some() && u.fragment().is_none())
                })
                .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "location-invalid"))
        })
        .transpose()?;
    let text = match data.get("document") {
        Some(document) => document_text(document)?,
        // The adapter never fetches: without `document`, nothing is analyzed.
        None if location.is_some() => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "document-retrieval-unimplemented",
            ));
        }
        None => return Err(Error::new(ErrorKind::InvalidInput, "document-required")),
    };
    // `location` is the entry document's identity and the base of its relative references
    // and relative server URLs. An absolute URI the client cannot use is unsupported.
    let input = match location {
        Some(uri) => ResourceInput::at(uri, text.as_bytes())
            .map_err(|_| Error::new(ErrorKind::Unsupported, "location-unsupported"))?,
        None => ResourceInput::anonymous(text.as_bytes()),
    };
    // The kinds follow at most 20 redirects; a lower host setting still applies. Every
    // request prepared from this document, and every hop it leads to, keeps this limit.
    let mut limits = options.limits.clone();
    limits.redirects = limits.redirects.min(crate::redirect::MAX);
    let mut builder = DocumentBuilder::new(limits, options.graph_limits.clone());
    let entry = builder
        .add_with_cancellation(input, cancellation)
        .map_err(|diagnostic| {
            stopped(&diagnostic, "document-limit")
                .unwrap_or_else(|| Error::new(ErrorKind::InvalidInput, "document-admission"))
        })?;
    for resource in &options.resources {
        check(control)?;
        builder
            .add_with_cancellation(resource.clone(), cancellation)
            .map_err(|diagnostic| {
                cancelled(&diagnostic)
                    .unwrap_or_else(|| Error::new(ErrorKind::Unreadable, "resource-admission"))
            })?;
    }
    let document = builder
        .build_with_cancellation(entry, cancellation)
        .map_err(|diagnostic| {
            cancelled(&diagnostic)
                .unwrap_or_else(|| Error::new(ErrorKind::Unreadable, "graph-admission"))
        })?;
    if document.format() == SourceFormat::Yaml {
        // YAML is within both kinds' domain; this implementation reads JSON only.
        return Err(Error::new(
            ErrorKind::Unsupported,
            "yaml-document-unimplemented",
        ));
    }
    // A document that is not OpenAPI of the kind's minor version is outside the kind.
    if document.format() != SourceFormat::Json || document.edition().ok() != Some(kind.edition()) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "unqualified-description",
        ));
    }
    let root = document.root();
    let mut exhaustive = document.discovery_complete()
        && root
            .get("paths")
            .is_none_or(|p| p.kind() == ValueKind::Object);
    let mut extra_interactions = root
        .get("webhooks")
        .is_some_and(|v| v.members().is_none_or(|mut m| m.next().is_some()));
    let mut remaining = options.result_bytes;
    let mut servers = crate::server::Lists::new(options.limits.target_bytes);
    let mut seen = BTreeSet::new();
    let mut units = Vec::new();
    // Naming inputs per unit: lowercase method and the raw `operationId` value.
    let mut names = Vec::new();
    for operation in document.operations() {
        check(control)?;
        let method = operation.method().as_str().to_ascii_lowercase();
        if !matches!(
            method.as_str(),
            "get" | "post" | "put" | "patch" | "delete" | "head" | "options" | "trace"
        ) || !operation.path().starts_with('/')
        {
            exhaustive = false;
            continue;
        }
        let item_pointer = format!(
            "/paths/{}",
            operation.path().replace('~', "~0").replace('/', "~1")
        );
        let established = document
            .protocol_at(
                &item_pointer,
                dynamic_openapi_client::graph::ReferenceKind::PathItem,
            )
            .and_then(|site| document.resolve_protocol(&site));
        if let Ok(item) = &established
            && !item.chain.iter().any(|v| {
                v.get(&method)
                    .is_some_and(|v| v.kind() == ValueKind::Object)
            })
        {
            exhaustive = false;
            continue;
        }
        let ambiguous = established.as_ref().is_ok_and(|item| {
            [&*method, "parameters", "servers"]
                .iter()
                .any(|key| item.chain.iter().filter(|v| v.get(key).is_some()).count() > 1)
        });
        if !seen.insert((operation.path().to_owned(), method.clone())) {
            exhaustive = false;
            continue;
        }
        let source_ref = format!(
            "/paths/{}/{}",
            operation.path().replace('~', "~0").replace('/', "~1"),
            method
        );
        let binding = json(&serde_json_compat::json!({"path":operation.path(),"method":method}))?;
        extra_interactions |= operation
            .value()
            .get("callbacks")
            .is_some_and(|v| v.members().is_none_or(|mut m| m.next().is_some()));
        let profile = if ambiguous {
            Err("ambiguous-path-item-merge")
        } else {
            match profile(
                &document,
                &operation,
                established.as_ref().ok().map(|item| item.chain.as_slice()),
                kind,
                &mut servers,
                &mut remaining,
                Stop {
                    control,
                    cancellation,
                },
            ) {
                Ok(profile) => Ok(profile),
                Err(NoProfile::Unsupported(reason)) => Err(reason),
                Err(NoProfile::Stopped(error)) => return Err(error),
            }
        };
        let value = operation.value();
        let metadata = if profile.is_ok() {
            Metadata::read(&value)
        } else {
            Metadata::default()
        };
        let cost = source_ref
            .len()
            .saturating_add(binding.bytes().len())
            .saturating_add(profile.as_ref().map_or(0, Profile::retained_bytes))
            .saturating_add(metadata.retained_bytes())
            .saturating_add(512);
        remaining = remaining
            .checked_sub(cost)
            .ok_or_else(|| Error::new(ErrorKind::Limit, "result-limit"))?;
        names.push((method, value.get("operationId")));
        units.push(Unit {
            operation,
            source_ref,
            binding,
            profile,
            key: None,
            metadata,
        });
    }
    check(control)?;
    let keys = {
        let candidates: Vec<_> = units
            .iter()
            .zip(&names)
            .map(|(unit, (method, id))| crate::naming::Candidate {
                method,
                path: unit.operation.path(),
                operation_id: id.as_ref().and_then(Value::as_str),
            })
            .collect();
        crate::naming::operation_keys(&candidates)
    };
    for (unit, key) in units.iter_mut().zip(keys) {
        remaining = remaining
            .checked_sub(key.as_ref().map_or(0, String::len))
            .ok_or_else(|| Error::new(ErrorKind::Limit, "result-limit"))?;
        unit.key = key;
    }
    // Two Paths keys with the same template hierarchy are the same path to a server, so
    // neither can be told apart from the other; their targets are unusable.
    let mut hierarchies = BTreeMap::<String, usize>::new();
    let mut concrete = BTreeSet::new();
    let paths = root.get("paths");
    for (key, _) in paths.iter().flat_map(|p| p.members().into_iter().flatten()) {
        if key.contains('{') {
            *hierarchies.entry(hierarchy(key)).or_default() += 1;
        } else if let Ok(url) = url::Url::parse(&format!("http://paths.invalid{key}")) {
            // The key as the URL Standard serializes a path, as the target's path is.
            concrete.insert(uppercase_escapes(url.path()));
        }
    }
    for unit in &mut units {
        let path = unit.operation.path();
        if path.contains('{') && hierarchies.get(&hierarchy(path)).is_some_and(|n| *n > 1) {
            unit.profile = Err("path-template-ambiguous");
        }
    }
    // Each target is enumerated once, so every path and method is in the index once.
    let mut index: Vec<usize> = (0..units.len()).collect();
    index.sort_unstable_by(|&a, &b| units[a].target().cmp(&units[b].target()));
    Ok(Prepared {
        kind,
        data: detached(data)?,
        document,
        units,
        index,
        exhaustive,
        extra_interactions,
        concrete,
        #[cfg(test)]
        servers_examined: servers.examined,
        #[cfg(test)]
        servers_described: servers.described,
        #[cfg(test)]
        targets_examined: Default::default(),
    })
}
/// The scalar type a pull projects for a parameter, and whether its schema restricts values
/// the projection leaves out; or why the parameter cannot be projected.
fn projected_type(
    kind: Kind,
    param: &dynamic_openapi_client::inspect::Parameter,
) -> Result<(String, bool), &'static str> {
    let description = param
        .schema_description()
        .ok_or("parameter-shape-unestablished")?;
    if kind == Kind::OpenApi31
        && !matches!(&description.profile, SchemaProfile::JsonSchema { dialect_uri }
            if matches!(dialect_uri.as_str(),
                "https://spec.openapis.org/oas/3.1/dialect/base"
                | "https://spec.openapis.org/oas/3.1/dialect/2024-11-10"
                | "https://json-schema.org/draft/2020-12/schema"))
    {
        // Use the client's lexical context, including schema-level overrides.
        // Other dialects may ignore or reinterpret the apparent type keyword.
        return Err("parameter-schema-dialect-unimplemented");
    }
    let schema = description.value;
    // The projection carries the type alone; any member that restricts a value is a
    // source constraint it leaves out.
    let constrained = schema
        .members()
        .is_none_or(|mut m| m.any(|(k, v)| !restricts_nothing(kind, k, &v)));
    if kind == Kind::OpenApi30 {
        // A 3.0 Schema Reference Object's siblings do not establish a type.
        // Resolving/translating schema contracts remains outside this profile.
        if schema.get("$ref").is_some() {
            return Err("parameter-schema-reference-unimplemented");
        }
        // This implementation has no caller-to-wire mapping for null parameters, so it
        // projects no narrower contract than the source declares.
        if schema
            .get("nullable")
            .is_some_and(|v| v.as_bool() != Some(false))
        {
            return Err("nullable-parameter-unimplemented");
        }
    }
    let scalar = schema
        .get("type")
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or("parameter-shape-unestablished")?;
    if !matches!(scalar.as_str(), "string" | "integer" | "number" | "boolean") {
        return Err("parameter-shape-unimplemented");
    }
    Ok((scalar, constrained))
}
/// A Paths key's template hierarchy: the key with each template expression's name left
/// out, so `/pets/{petId}` and `/pets/{name}` have the same one.
fn hierarchy(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut inside = false;
    for c in key.chars() {
        match c {
            '{' => {
                inside = true;
                out.push('{');
            }
            '}' => {
                inside = false;
                out.push('}');
            }
            _ if inside => {}
            c => out.push(c),
        }
    }
    out
}
/// A path with each percent-encoded triple's hexadecimal digits in uppercase, so two
/// spellings of one encoded octet compare equal.
pub(crate) fn uppercase_escapes(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = String::with_capacity(path.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
            && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            out.push('%');
            out.push(char::from(bytes[i + 1].to_ascii_uppercase()));
            out.push(char::from(bytes[i + 2].to_ascii_uppercase()));
            i += 3;
        } else {
            let c = path[i..].chars().next().unwrap_or_default();
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}
/// Whether a parameter schema member restricts no value, so leaving it out of the native
/// request projection loses no constraint: `type`, which is projected; the JSON Schema
/// annotations and OpenAPI's own annotation keywords; specification extensions; and 3.0's
/// `nullable: false`, its default. Any other member counts as a constraint left out.
fn restricts_nothing(kind: Kind, keyword: &str, value: &Value) -> bool {
    matches!(
        keyword,
        "type"
            | "title"
            | "description"
            | "$comment"
            | "default"
            | "examples"
            | "deprecated"
            | "readOnly"
            | "writeOnly"
            | "example"
            | "externalDocs"
            | "xml"
    ) || keyword.starts_with("x-")
        || (kind == Kind::OpenApi30 && keyword == "nullable" && value.as_bool() == Some(false))
}
/// A client diagnostic that stops the analysis rather than judging the source: an
/// exhausted budget, as this adapter's operational failure with the fixed `code`, or the
/// caller's cancellation. `None` for any other.
pub(crate) fn stopped(diagnostic: &Diagnostic, code: &'static str) -> Option<Error> {
    match diagnostic.code() {
        Code::Limit => Some(Error::new(ErrorKind::Limit, code)),
        _ => cancelled(diagnostic),
    }
}
/// A client diagnostic of the caller's cancellation, as this adapter's.
fn cancelled(diagnostic: &Diagnostic) -> Option<Error> {
    (diagnostic.code() == Code::Cancelled).then(|| Error::new(ErrorKind::Cancelled, "cancelled"))
}
/// The source data as the prepared source keeps it: a value holding its own exact text
/// alone. Data taken from a larger value shares that value's storage (a source check
/// request's data shares it with the request's context, a source with its whole
/// document), and a cached analysis must not keep the rest alive, so it is copied out.
/// The text was admitted already, so it is parsed again without further limits.
fn detached(data: &JsonValue) -> Result<JsonValue, Error> {
    if data.original_source().len() == data.bytes().len() {
        return Ok(data.clone());
    }
    let unbounded = JsonLimits {
        max_bytes: usize::MAX,
        max_depth: usize::MAX,
        max_nodes: u32::MAX as usize,
    };
    JsonValue::parse_with_limits(data.bytes(), unbounded)
        .map_err(|_| Error::new(ErrorKind::Limit, "source-limit"))
}
/// The caller's cancellation in the two forms an analysis observes: checked between the
/// adapter's own steps, and the client token that follows it into the client's stages.
#[derive(Clone, Copy)]
struct Stop<'a> {
    control: &'a dyn WorkControl,
    cancellation: &'a Cancellation,
}
/// Why [`profile`] has no profile for an operation.
enum NoProfile {
    /// The operation is unsupported, for this reason.
    Unsupported(&'static str),
    /// The whole source's analysis stops: its budget is spent or it was cancelled.
    Stopped(Error),
}
impl From<&'static str> for NoProfile {
    fn from(reason: &'static str) -> Self {
        Self::Unsupported(reason)
    }
}
fn profile(
    document: &Document,
    operation: &Operation,
    path_item: Option<&[Value]>,
    kind: Kind,
    servers: &mut crate::server::Lists,
    budget: &mut usize,
    stop: Stop<'_>,
) -> Result<Profile, NoProfile> {
    if !operation.path().is_ascii() {
        return Err("literal-unicode-path-unimplemented".into());
    }
    // A Paths key holding a `.` or `..` segment, plain or percent-encoded, or a `\`, makes
    // its targets unusable: the URL Standard's parser would remove the segment or read the
    // backslash as a slash, so the target sent would not be the one the key names. A
    // segment formed by substitution is checked on the target built.
    if operation.path().contains('\\')
        || operation.path().split('/').any(|segment| {
            let decoded = segment.to_ascii_lowercase().replace("%2e", ".");
            matches!(decoded.as_str(), "." | "..")
        })
    {
        return Err("path-dot-segment-unusable".into());
    }
    if !matches!(
        operation.method(),
        Method::Get
            | Method::Post
            | Method::Put
            | Method::Patch
            | Method::Delete
            | Method::Head
            | Method::Options
    ) {
        return Err("unqualified-method".into());
    }
    if operation
        .value()
        .get("callbacks")
        .is_some_and(|v| v.members().is_none_or(|mut m| m.next().is_some()))
    {
        return Err("callbacks-unimplemented".into());
    }
    let d = operation
        .describe_with_cancellation(stop.cancellation)
        .map_err(|diagnostic| {
            stopped(&diagnostic, "description-limit").map_or(
                NoProfile::Unsupported("operation-description-unavailable"),
                NoProfile::Stopped,
            )
        })?;
    let security = d
        .security
        .iter()
        .map(|a| {
            use crate::security::{Alternative, Family};
            use dynamic_openapi_client::inspect::SecurityScheme;
            let mut alternative = Alternative::default();
            for r in &a.requirements {
                // A requirement's scope or role names never change the request; an OAuth
                // or OpenID Connect scheme's facts go to the challenge's `oauth2` annotation.
                let (family, location, name) = match &r.scheme {
                    SecurityScheme::Bearer { .. } => (Family::Bearer, "header", "authorization"),
                    SecurityScheme::OAuth2 { flows } => {
                        alternative
                            .oauth2
                            .insert(r.name.clone(), oauth2(flows, None, &r.scopes));
                        (Family::Bearer, "header", "authorization")
                    }
                    SecurityScheme::OpenIdConnect { url } => {
                        alternative
                            .oauth2
                            .insert(r.name.clone(), oauth2(&[], Some(url), &r.scopes));
                        (Family::Bearer, "header", "authorization")
                    }
                    SecurityScheme::Basic => (Family::Basic, "header", "authorization"),
                    SecurityScheme::ApiKey { name, location } => {
                        let location = match location {
                            ParameterLocation::Header => "header",
                            ParameterLocation::Query => "query",
                            ParameterLocation::Cookie => "cookie",
                            _ => return Err("security-unimplemented"),
                        };
                        (Family::Key(location), location, name.as_str())
                    }
                    _ => return Err("security-unimplemented"),
                };
                // An API key whose name is not a token, a header API key at a field that
                // cannot be sent or that the kinds own, and two credentials at one name of a
                // location, make the alternative unusable; other alternatives stay usable.
                // Header names compare ignoring case; query and cookie names exactly.
                let compared = if location == "header" {
                    name.to_ascii_lowercase()
                } else {
                    name.to_owned()
                };
                alternative.defective |= (matches!(family, Family::Key(_))
                    && (!token(name)
                        || (location == "header"
                            && (unsendable_header(name) || owned_header(name)))))
                    || !alternative.fields.insert((location, compared));
                alternative.schemes.insert(r.name.clone(), family);
                // The client re-adds a query API key on a same-origin redirect and removes
                // its pairs from a `Location`, where the kinds add and remove none, and it
                // percent-encodes a cookie API key's name and value, which the kinds send
                // unchanged. Such an alternative is refused when elected.
                alternative.unimplemented |=
                    location == "query" || (location == "cookie" && !unreserved(name));
            }
            Ok(alternative)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let servers = servers
        .effective(
            document,
            operation,
            path_item,
            budget,
            stop.control,
            stop.cancellation,
        )
        .map_err(NoProfile::Stopped)??;
    let mut locations =
        BTreeMap::<&str, serde_json_compat::Map<String, serde_json_compat::Value>>::from([
            ("path", Default::default()),
            ("query", Default::default()),
        ]);
    let mut required = BTreeMap::<&str, Vec<String>>::new();
    let mut input_loss = false;
    let mut output_loss = false;
    let mut parameters: BTreeMap<&'static str, BTreeMap<String, bool>> = BTreeMap::new();
    let mut unsendable = BTreeSet::new();
    let mut simple_paths = BTreeSet::new();
    // The reason a pull cannot project the native request's schema, when it cannot. No
    // schema of the description is evaluated on the request side, so a parameter's schema
    // only decides what a pull can describe, never whether a call can be made.
    let mut unprojected = None;
    for param in d.parameters.iter() {
        let location = match param.location() {
            ParameterLocation::Path => "path",
            ParameterLocation::Query => "query",
            ParameterLocation::Header => "header",
            ParameterLocation::Cookie => "cookie",
        };
        let raw = param.resolved().target;
        // The styles OAS defines for the location; `simple` and `form` are the defaults.
        let style = raw
            .get("style")
            .map(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| {
                Some(
                    (if matches!(location, "query" | "cookie") {
                        "form"
                    } else {
                        "simple"
                    })
                    .into(),
                )
            });
        let styled = style.as_deref().is_some_and(|style| match location {
            "path" => matches!(style, "simple" | "label" | "matrix"),
            "query" => matches!(
                style,
                "form" | "spaceDelimited" | "pipeDelimited" | "deepObject"
            ),
            "cookie" => style == "form",
            _ => style == "simple",
        });
        // Header names compare ignoring ASCII case. A header parameter naming a field the
        // kinds own about content makes the target unusable; one naming a field that cannot
        // be sent, or whose name is not a token, does too when it is required, and
        // otherwise a value supplied for it cannot be sent.
        let name = if location == "header" {
            let lower = param.name().to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "accept-encoding" | "content-encoding" | "content-length"
            ) {
                return Err("header-parameter-unusable".into());
            }
            if unsendable_header(&lower) || !token(&lower) {
                if param.required() {
                    return Err("header-parameter-unusable".into());
                }
                unsendable.insert(("header", lower.clone()));
            }
            lower
        } else {
            // A cookie pair carries its declared name unchanged, which must be a token. The
            // client percent-encodes a cookie name outside RFC 3986's unreserved set, so a
            // value for such a cookie is refused here too.
            if location == "cookie" && !(token(param.name()) && unreserved(param.name())) {
                if param.required() {
                    return Err("cookie-parameter-unusable".into());
                }
                unsendable.insert(("cookie", param.name().to_owned()));
            }
            param.name().to_owned()
        };
        if raw.get("content").is_some()
            || !styled
            || raw
                .get("allowReserved")
                .is_some_and(|v| v.as_bool() == Some(true))
        {
            return Err("parameter-representation-unimplemented".into());
        }
        if location == "path" && style.as_deref() == Some("simple") {
            simple_paths.insert(name.clone());
        }
        parameters
            .entry(location)
            .or_default()
            .insert(name, param.required());
        if unprojected.is_some() {
            continue;
        }
        match projected_type(kind, param) {
            Ok((scalar, constrained)) => {
                locations.entry(location).or_default().insert(
                    param.name().into(),
                    serde_json_compat::json!({"type":scalar}),
                );
                if param.required() {
                    required
                        .entry(location)
                        .or_default()
                        .push(param.name().into());
                }
                input_loss |= constrained;
            }
            Err(reason) => unprojected = Some(reason),
        }
    }
    // A credential sharing a name with a declared parameter of its location makes its
    // alternative unusable; with every alternative unusable, no call can be made.
    let mut security = security;
    for alternative in &mut security {
        alternative.defective |= alternative.fields.iter().any(|(location, name)| {
            parameters
                .get(location)
                .is_some_and(|p| p.contains_key(name))
        });
    }
    if !security.is_empty() && security.iter().all(|a| a.defective) {
        return Err("security-header-unusable".into());
    }
    let body = d
        .request_body
        .as_ref()
        .map(|body| {
            input_loss |= body.media.iter().any(|m| m.schema.is_some());
            crate::media::RequestMedia::declared(body)
        })
        .transpose()?;
    // The received response alone decides how it is read, so response declarations only
    // inform coverage and `Accept`. A media key that is not a media range, or that carries
    // `q`, makes the target unusable, since `Accept` lists every declared key.
    for response in &d.responses {
        let declared_keys = response
            .declaration
            .target
            .get("content")
            .and_then(|content| content.members().map(|m| m.count()))
            .unwrap_or(0);
        if declared_keys != response.media.len() {
            return Err("response-media-key-unusable".into());
        }
    }
    let accept = crate::media::accept(
        d.responses
            .iter()
            .flat_map(|r| r.media.iter().map(|m| m.media_type.as_str())),
    )
    .map_err(|()| "response-media-key-unusable")?;
    if accept.as_deref().is_some_and(|a| !field_value(a)) {
        return Err("response-media-key-unusable".into());
    }
    for response in &d.responses {
        let declared = &response.declaration.target;
        output_loss |= if response.status.starts_with('2') || response.status == "default" {
            // Headers never become values, and no output schema is projected.
            declared
                .get("headers")
                .is_some_and(|v| v.members().is_none_or(|mut m| m.next().is_some()))
                || response.media.iter().any(|m| m.schema.is_some())
        } else {
            // A non-2xx completes unsuccessfully with no data, so nothing it declares
            // reaches the caller.
            !response.media.is_empty() || declared.get("headers").is_some()
        };
    }
    // The native request: one member per supported parameter location, then `body`. It
    // carries no `$ref`; a pull's schema comparisons rely on that (see `pull.rs`).
    let mut properties = serde_json_compat::Map::new();
    let mut required_fields = Vec::new();
    for (location, props) in locations {
        let needed = required.remove(location).unwrap_or_default();
        if !needed.is_empty() {
            required_fields.push(location);
        }
        properties.insert(location.into(), serde_json_compat::json!({"type":"object","properties":props,"required":needed,"additionalProperties":false}));
    }
    if let Some(body) = &d.request_body {
        properties.insert("body".into(), serde_json_compat::Value::Bool(true));
        if body.required {
            required_fields.push("body");
        }
    }
    let input_schema = json(&serde_json_compat::json!({"type":"object","properties":properties,"required":required_fields,"additionalProperties":false})).map_err(|_| "schema-budget")?;
    Ok(Profile {
        security,
        body_required: d.request_body.as_ref().is_some_and(|b| b.required),
        body,
        accept,
        servers,
        parameters,
        unsendable,
        simple_paths,
        input_schema,
        unprojected,
        input_loss,
        output_loss,
    })
}
/// Header names an API key cannot be sent at: connection-specific fields, framing and
/// protocol negotiation, `Host`, `Cookie`, and every `Proxy-` field.
fn unsendable_header(name: &str) -> bool {
    const NAMES: [&str; 11] = [
        "connection",
        "keep-alive",
        "proxy-connection",
        "host",
        "content-length",
        "transfer-encoding",
        "te",
        "trailer",
        "upgrade",
        "expect",
        "cookie",
    ];
    let lower = name.to_ascii_lowercase();
    NAMES.contains(&lower.as_str()) || lower.starts_with("proxy-")
}
/// Header names the kinds own, so an API key cannot be sent at one: the representation
/// fields and the fields Fetch removes with content when a redirect changes the method.
fn owned_header(name: &str) -> bool {
    const NAMES: [&str; 7] = [
        "accept",
        "accept-encoding",
        "content-type",
        "content-encoding",
        "content-length",
        "content-language",
        "content-location",
    ];
    NAMES.contains(&name.to_ascii_lowercase().as_str())
}
/// The context interface's `oauth2` annotation for an OAuth 2.0 or OpenID Connect scheme,
/// as JSON text: the authorization server's endpoints from the scheme's flows (the
/// authorization code flow's, else the implicit flow's authorization endpoint and the
/// client credentials or password flow's token endpoint), OpenID Connect's discovery
/// document as `metadataUrl`, and the scopes the alternative names, each with the
/// description a flow gives it. These are the document's facts; nothing is fetched.
fn oauth2(
    flows: &[dynamic_openapi_client::inspect::OAuthFlowDescription],
    metadata: Option<&str>,
    scopes: &[String],
) -> String {
    let flow = |name: &str| flows.iter().find(|f| f.flow == name);
    let authorization = ["authorizationCode", "implicit"]
        .into_iter()
        .find_map(|name| flow(name)?.authorization_url.clone());
    let token = ["authorizationCode", "clientCredentials", "password"]
        .into_iter()
        .find_map(|name| flow(name)?.token_url.clone());
    let mut annotation = serde_json_compat::Map::new();
    if let Some(url) = authorization {
        annotation.insert("authorizationUrl".into(), url.into());
    }
    if let Some(url) = token {
        annotation.insert("tokenUrl".into(), url.into());
    }
    if let Some(url) = metadata {
        annotation.insert("metadataUrl".into(), url.into());
    }
    if !scopes.is_empty() {
        let described: serde_json_compat::Map<_, _> = scopes
            .iter()
            .map(|scope| {
                let description = flows
                    .iter()
                    .find_map(|f| f.scopes.get(scope))
                    .cloned()
                    .unwrap_or_default();
                (scope.clone(), description.into())
            })
            .collect();
        annotation.insert("scopes".into(), described.into());
    }
    serde_json_compat::Value::Object(annotation).to_string()
}
/// Whether every character of `text` is in RFC 3986's unreserved set, which the client's
/// percent-encoding leaves unchanged.
pub(crate) fn unreserved(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}
/// Whether `name` is a token (RFC 9110 section 5.6.2).
pub(crate) fn token(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}
/// Whether `value` is an HTTP field value (RFC 9110 section 5.5): visible characters,
/// space and tab, obs-text, and no leading or trailing space or tab. Empty is one.
pub(crate) fn field_value(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes
        .iter()
        .all(|&b| b == b'\t' || b == b' ' || (0x21..=0x7E).contains(&b) || b >= 0x80)
        && !bytes.first().is_some_and(|b| b" \t".contains(b))
        && !bytes.last().is_some_and(|b| b" \t".contains(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn a_target_is_found_without_examining_every_operation() {
        const OPERATIONS: usize = 2000;
        let get =
            serde_json_compat::json!({"get": {"responses": {"204": {"description": "empty"}}}});
        let paths: serde_json_compat::Map<_, _> = (0..OPERATIONS)
            .map(|n| (format!("/p{n}"), get.clone()))
            .collect();
        let document = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Many", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": paths
        });
        let data = json(&serde_json_compat::json!({"document": document.to_string()})).unwrap();
        let control = std::sync::atomic::AtomicBool::new(false);
        let prepared = prepare(
            Kind::OpenApi31,
            &data,
            &Options::default(),
            &control,
            &Cancellation::default(),
        )
        .unwrap();
        for n in [0, OPERATIONS / 2, OPERATIONS - 1] {
            let path = format!("/p{n}");
            let before = prepared.targets_examined.load(Ordering::Relaxed);
            let (index, unit) = prepared.unit(&path, "get").unwrap();
            assert_eq!(unit.operation.path(), path);
            assert_eq!(prepared.units[index].operation.path(), path);
            // A warm lookup examines a logarithmic number of targets, not every one.
            let examined = prepared.targets_examined.load(Ordering::Relaxed) - before;
            assert!(
                examined <= 2 * 11 + 2,
                "{examined} targets examined for {path}"
            );
        }
        assert!(prepared.unit("/p0", "GET").is_none());
        assert!(prepared.unit("/p0", "put").is_none());
        assert!(prepared.unit("/absent", "get").is_none());
    }
}
