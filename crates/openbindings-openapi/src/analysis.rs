use crate::Message;
use crate::{
    Error, ErrorKind, Kind, Options, Remedy,
    binding::{FORM_DATA, MediaChoice},
    check, json,
};
use dynamic_openapi_client::{
    Cancellation, Diagnostic, Document, Operation, ParameterLocation,
    diagnostics::{Code, DiagnosticReason},
    exact::{Value, ValueKind},
    graph::{DocumentBuilder, ReferenceKind, ResourceInput, ResourceLayout},
    inspect::Method,
};
use openbindings::{JsonKind, JsonRef, JsonValue, WorkControl};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(crate) struct SourceGraph {
    pub kind: Kind,
    /// Exact cache key, detached from the rest of the caller's document.
    pub source_text: Box<str>,
    pub location_origin: Option<String>,
    pub retrieved: bool,
    pub document: Document,
    /// The objects [`referenced_objects`] gave no kind although a local reference names them,
    /// by source and pointer, with the kinds those references expect. That is this
    /// implementation's limit, not a wrong reference.
    unread: BTreeMap<(usize, String), Vec<ReferenceKind>>,
}
pub(crate) struct Prepared {
    pub graph: Arc<SourceGraph>,
    pub target_only: bool,
    pub caller_base_url: bool,
    pub units: Vec<Unit>,
    /// Each unit's position, ordered by its binding data's path and method, so a target
    /// is found by binary search however many operations the source has.
    index: Vec<usize>,
    /// The Paths keys of each template, even without methods, for a pull.
    pub(crate) path_templates: BTreeMap<String, Vec<String>>,
    pub exhaustive: bool,
    /// The names of the entry document's webhooks, which are never targets.
    pub webhooks: Vec<String>,
    /// Server declarations examined while preparing.
    #[cfg(test)]
    pub servers_examined: usize,
    /// Targets examined by lookups.
    #[cfg(test)]
    pub targets_examined: std::sync::atomic::AtomicUsize,
}
impl std::ops::Deref for Prepared {
    type Target = SourceGraph;
    fn deref(&self) -> &SourceGraph {
        &self.graph
    }
}
impl SourceGraph {
    /// Whether `error` is that a reference expecting `kind` leads to an object in `unread`.
    fn left_unread(&self, error: &Diagnostic, kind: ReferenceKind) -> bool {
        error.code() == Code::WrongReferenceKind
            && (error.source_context().zip(error.location()))
                .and_then(|(source, at)| self.unread.get(&(source.id, at.pointer.clone())))
                .is_some_and(|kinds| kinds.contains(&kind))
    }
    /// The first parameter, request body or response of `operation` that leads to an object in
    /// `unread`, with what it is.
    fn unread_declaration(&self, operation: &Operation) -> Option<(Value, &'static str)> {
        if self.unread.is_empty() {
            return None;
        }
        let lists = operation.inspect();
        let parameters = [lists.path_parameters, lists.parameters];
        let parameters = (parameters.iter().flatten())
            .flat_map(|list| list.elements().into_iter().flatten())
            .map(|entry| (entry, ReferenceKind::Parameter, "parameter"));
        let body = (operation.value().get("requestBody"))
            .map(|entry| (entry, ReferenceKind::RequestBody, "request body"));
        let responses = operation.value().get("responses");
        let responses = (responses
            .as_ref()
            .and_then(Value::members)
            .into_iter()
            .flatten())
        .map(|(_, entry)| (entry, ReferenceKind::Response, "response"));
        (parameters.chain(body).chain(responses))
            .find(|(entry, kind, _)| {
                resolved(&self.document, entry, *kind)
                    .is_err_and(|error| self.left_unread(&error, *kind))
            })
            .map(|(entry, _, what)| (entry, what))
    }
    pub(crate) fn unread_path_item(&self, path: &str) -> Option<crate::needs::Needs> {
        let item = self.document.root().get("paths")?.get(path)?;
        crate::needs::path_item(&self.document, &item)
    }
    /// What keeps the target at a declared Paths key from being read when it gives no unit.
    /// Only a Path Item pull can read, without the method, shows that the target is absent.
    pub(crate) fn unread_target(
        &self,
        path: &str,
        method: &str,
        additional: bool,
    ) -> Option<crate::needs::Needs> {
        let item = self.document.root().get("paths")?.get(path)?;
        let pointer = item.location().pointer;
        let resolved = self
            .document
            .protocol_at(&pointer, ReferenceKind::PathItem)
            .and_then(|site| self.document.resolve_protocol(&site));
        let mut needs = crate::needs::Needs::default();
        match resolved {
            Err(diagnostic) => {
                // A chain can break at a later reference than the Path Item's own.
                let root = self.document.root();
                let failed = diagnostic.location().and_then(|at| {
                    let here = diagnostic.source_context() == Some(root.source_context());
                    let edge = here && at.pointer.ends_with("/$ref");
                    root.pointer(&at.pointer).ok().filter(|_| edge)
                });
                needs.note(&diagnostic, failed.or(item.get("$ref")).as_ref());
            }
            Ok(item) => {
                let unread = item.chain.iter().find_map(|layer| {
                    let methods = match additional {
                        true => layer.get("additionalOperations")?,
                        false => layer.clone(),
                    };
                    match methods.kind() {
                        ValueKind::Object => methods.get(method),
                        _ => Some(methods),
                    }
                })?;
                needs.unread(&unread.location().pointer);
            }
        }
        if needs.pointer().is_none() {
            needs.unread(&pointer);
        }
        Some(needs)
    }
}
pub(crate) struct Unit {
    pub operation: Operation,
    /// The JSON Pointer of the Operation Object in the entry document.
    pub source_ref: String,
    /// The binding data that targets this operation: `{path, method}`.
    pub binding: JsonValue,
    /// The quoted Paths keys sharing this template hierarchy, in declaration order.
    pub conflicting_paths: Option<Arc<Message>>,
    pub profile: Result<Profile, ProfileFailure>,
    /// Generated operation and binding key. `None` only for a suffixed key that
    /// still collides; see [`crate::naming::operation_keys`].
    pub key: Option<String>,
    /// Why the key is not the Operation Object's `operationId` as written, when it has one,
    /// as a pull's report says it.
    pub key_note: Option<String>,
    /// Operation Object documentation, read only for a supported profile.
    pub metadata: Metadata,
}
impl Unit {
    pub(crate) fn pull_profile(&self) -> Result<&Profile, &ProfileFailure> {
        let profile = self.profile.as_ref()?;
        match profile
            .security_failure
            .as_ref()
            .or(profile.server_failure.as_ref())
        {
            Some(failure) => Err(failure),
            None => Ok(profile),
        }
    }

    /// The place to change a declared request body that a string or form cannot carry.
    pub(crate) fn body_content(&self) -> crate::Remedy {
        crate::Remedy::description(format!("{}/requestBody/content", self.source_ref))
    }

    /// Whether the source marks this operation deprecated, including unsupported targets.
    pub(crate) fn deprecated(&self) -> bool {
        self.operation
            .value()
            .get("deprecated")
            .is_some_and(|v| v.as_bool() == Some(true))
    }

    pub(crate) fn additional(&self) -> bool {
        matches!(self.operation.method(), Method::Extension(_))
    }
    /// The path and exact method selector its binding data names.
    pub(crate) fn target(&self) -> (&str, &str) {
        // The binding is parsed text, whose strings always borrow.
        let member = |name| match self.binding.get(name)?.as_str()? {
            Cow::Borrowed(text) => Some(text),
            Cow::Owned(_) => None,
        };
        (
            member("path").unwrap_or(""),
            member("method")
                .or_else(|| member("additionalMethod"))
                .unwrap_or(""),
        )
    }
}
/// Documentation carried from the Operation Object's own fields, never the Path Item's.
#[derive(Default)]
pub(crate) struct Metadata {
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
}
impl Metadata {
    /// A non-empty `summary` and `description` join with a blank line; either alone
    /// is used as is. String `tags` keep their order without duplicates.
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
            tags: (!tags.is_empty()).then_some(tags),
        }
    }
    fn retained_bytes(&self) -> usize {
        kept(&self.description, 0) + kept(self.tags.iter().flatten(), 32)
    }
}
/// What kept texts count against `Options::result_bytes`, with `each` more bytes apiece.
pub(crate) fn kept<'a>(texts: impl IntoIterator<Item = &'a String>, each: usize) -> usize {
    texts.into_iter().fold(0, |n, text| {
        n.saturating_add(text.len()).saturating_add(each)
    })
}
/// Take what is kept from what remains of `Options::result_bytes`.
pub(crate) fn charge(budget: &mut usize, bytes: usize) -> Result<(), Error> {
    *budget = budget
        .checked_sub(bytes)
        .ok_or_else(|| Error::over_results("result-limit"))?;
    Ok(())
}
/// How a `content` parameter's value is written, and by whom.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ParameterContent {
    pub representation: Representation,
    /// Whether the client writes this media type itself. It takes any other content as octets.
    pub written: bool,
}
/// How a `content` parameter's media type represents its value (OA31-063): as compact JSON
/// text, as text, a string's characters or a number's or boolean's text, or as the octets
/// that a string holds in Base64 (OA31-073).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Representation {
    Json,
    /// The RFC 9264 model serialized as a single field value (OA32-032).
    Linkset,
    /// Text, with the `charset` its type names. Without `charset=utf-8` a non-ASCII string
    /// cannot be sent in a header or cookie. In a path or query, text with no `charset` is
    /// sent as UTF-8 (ruling R3-7).
    Text {
        charset: Option<&'static str>,
    },
    /// The items of an array, framed as a 3.2 sequential type says (OA32-041).
    Sequence {
        framing: crate::sequence::Framing,
        charset: Option<&'static str>,
    },
    Base64,
}
/// A path parameter's style (OAS's `simple`, `label` or `matrix`), its `explode`, and whether
/// it fills a segment alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PathStyle {
    pub style: Style,
    pub explode: bool,
    pub segment: bool,
}
/// The styles a path parameter can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Style {
    Simple,
    Label,
    Matrix,
}
/// A query parameter's style, its `explode`, and whether `allowReserved` lets reserved
/// characters and valid percent-encoded triples in its values pass unencoded (OA31-066).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QueryStyle {
    pub style: QueryKind,
    pub explode: bool,
    pub reserved: bool,
}
/// The styles a query parameter can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueryKind {
    Form,
    SpaceDelimited,
    PipeDelimited,
    DeepObject,
}
impl QueryStyle {
    fn read(style: Option<&str>, explode: Option<bool>, reserved: bool) -> Self {
        let style = match style {
            Some("spaceDelimited") => QueryKind::SpaceDelimited,
            Some("pipeDelimited") => QueryKind::PipeDelimited,
            Some("deepObject") => QueryKind::DeepObject,
            _ => QueryKind::Form,
        };
        Self {
            style,
            explode: explode.unwrap_or(style == QueryKind::Form),
            reserved,
        }
    }

    pub(crate) fn keeps_nulls(self) -> bool {
        self.style == QueryKind::DeepObject || self.style != QueryKind::Form && self.explode
    }
}
/// How a Swagger 2.0 non-body array parameter writes its items: its `collectionFormat`,
/// `csv` when absent, and the character between items. Under `multi` there is none, since
/// each item is its own query pair. `items` is the array its items are declared to be, which
/// has a format of its own (OA20-023).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SwaggerArray {
    pub format: &'static str,
    pub delimiter: Option<char>,
    pub items: Option<Box<Self>>,
}
impl SwaggerArray {
    /// `None` for a `collectionFormat` Swagger 2.0 does not define.
    fn read(declaration: &Value) -> Option<Self> {
        let declared = declaration.get("collectionFormat");
        let (format, delimiter) = match declared.as_ref().map_or(Some("csv"), |v| v.as_str())? {
            "csv" => ("csv", Some(',')),
            "ssv" => ("ssv", Some(' ')),
            "tsv" => ("tsv", Some('\t')),
            "pipes" => ("pipes", Some('|')),
            "multi" => ("multi", None),
            _ => return None,
        };
        let items = match array_items(declaration) {
            Some(items) => Some(Box::new(Self::read(&items)?)),
            None => None,
        };
        Some(Self {
            format,
            delimiter,
            items,
        })
    }

    /// Whether `text` holds the character this array writes between its items.
    pub fn holds_separator(&self, text: &str) -> bool {
        self.delimiter
            .is_some_and(|delimiter| text.contains(delimiter))
    }

    fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + self
                .items
                .as_ref()
                .map_or(0, |items| items.retained_bytes())
    }
}
/// The Items Object of an array's declaration, when its items are arrays themselves.
fn array_items(declaration: &Value) -> Option<Value> {
    (declaration.get("items"))
        .filter(|items| (items.get("type")).is_some_and(|ty| ty.as_str() == Some("array")))
}
fn object(value: Option<&Value>) -> bool {
    value.is_some_and(|value| value.kind() == ValueKind::Object)
}
/// Why the Items Objects of an array of arrays make its declaration malformed (OA20-018). The
/// format of items that are no arrays is never read.
fn items_defect(declaration: &Value) -> Option<&'static str> {
    let mut at = array_items(declaration);
    while let Some(items) = at {
        if !object(items.get("items").as_ref()) {
            return Some("has items that are arrays without items of their own (OA20-018)");
        }
        match items.get("collectionFormat").as_ref().map(Value::as_str) {
            None | Some(Some("csv" | "ssv" | "tsv" | "pipes")) => {}
            Some(Some("multi")) => {
                return Some(
                    "has items with collectionFormat \"multi\", which only a parameter can have (OA20-018)",
                );
            }
            Some(_) => {
                return Some(
                    "has items with a collectionFormat that Swagger 2.0 does not define (OA20-018)",
                );
            }
        }
        at = array_items(&items);
    }
    None
}
pub(crate) const QUOTED_JSON_COOKIE: &str =
    "its JSON representation requires a quotation mark, which a cookie cannot carry (OA31-072)";
pub(crate) const QUERY_BODY_EXCLUDED: &str = "query-request-body-excluded";
pub(crate) const TRACE_UNSENDABLE: &str = "trace-unsendable";
/// The reason a target is unusable when the Path Item's or the Operation's `parameters`
/// hold one parameter twice, which makes that list unusable (OA31-029).
pub(crate) const PARAMETER_REPEATED: &str = "parameter-list-unusable";
/// The reason a target is unusable when a template expression of its path corresponds to
/// no path parameter, or a path parameter to no template expression (OA31-031).
pub(crate) const TEMPLATE_UNMATCHED: &str = "path-template-unmatched";
/// The reason a target is unusable when an effective parameter's declaration is malformed,
/// lacks a field, or holds a reference that does not resolve in the supplied documents
/// (OA31-023).
pub(crate) const DECLARATION_UNUSABLE: &str = "parameter-declaration-unusable";

/// Why an optional parameter declared on a target cannot be sent, so a value for it refuses
/// and a pull leaves it out of the operation's input: the rule, and what a report says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Unsent {
    pub class: crate::RefusalClass,
    pub rule: &'static str,
    /// Why, as a clause naming the rule, such as "its name is not a token (OA31-071)".
    pub why: &'static str,
}
pub(crate) const UNSENT_MISSING_DESCRIPTION: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA31-023",
    why: "it declares neither schema nor content (OA31-023)",
};
const UNSENT_TYPE: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA20-018",
    why: "it declares no type that Swagger 2.0 defines (OA20-018)",
};
const UNSENT_HEADER_FIELD: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA31-108",
    why: "it names a field a header parameter cannot be sent as (OA31-108)",
};
pub(crate) const UNSENT_OWN_HEADER: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA31-104",
    why: "only the request itself sets that field (OA31-104)",
};
pub(crate) const UNSENT_HEADER_TOKEN: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA31-071",
    why: "its name is not a token, which a field name must be (OA31-071)",
};
const UNSENT_COOKIE_TOKEN: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA31-072",
    why: "its name is not a token, which a cookie pair's name must be (OA31-072)",
};
const UNSENT_TRACE: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA31-109",
    why: "a TRACE request carries no header parameter or cookie (OA31-109)",
};
const UNSENT_FORM_CONTENT: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA31-063",
    why: "its content media type is a form, whose representation holds its own encoding (OA31-063)",
};
const UNSENT_MULTIPART_QUERY: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA32-014",
    why: "its content media type is multipart, and a query has no field to name the boundary (OA32-014)",
};
const UNSENT_LINKSET: Unsent = Unsent {
    class: crate::RefusalClass::Excluded,
    rule: "OA32-032",
    why: "its content media type is application/linkset, which this kind sends only in a request body or header parameter (OA32-032)",
};
const UNSENT_CHARSET: Unsent = Unsent {
    class: crate::RefusalClass::Excluded,
    rule: "OA31-074",
    why: "its content media type is text in a charset other than UTF-8 or US-ASCII (OA31-074)",
};
pub(crate) const UNSENT_DEEP_OBJECT: Unsent = Unsent {
    class: crate::RefusalClass::Excluded,
    rule: "OA31-059",
    why: "its deepObject serialization is undefined unless the author sets `explode: true` (OA31-059)",
};
const UNSENT_BRACKET: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA31-067",
    why: "it is a deepObject parameter whose name holds a bracket, its delimiter's written form (OA31-067)",
};

/// The template expressions of a Paths key, in order: the text between each `{` and the
/// next `}`.
pub(crate) fn template_names(path: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        names.push(&rest[open + 1..open + close]);
        rest = &rest[open + close + 1..];
    }
    names
}

/// What a kind rule makes unusable in a target's parameter lists, when the client cannot
/// describe the target, in the order analysis reads them (the Path Item's list, then the
/// Operation's). First a parameter one list holds twice, by `in` and `name`, a header's name
/// compared ignoring ASCII case (OA31-029, OA31-030). Then the first effective declaration
/// that is unusable: a reference into a supplied document with no target or of another kind,
/// a reference cycle, a declaration that is not an object, a `name` or `in` that is not a
/// string, an `in` naming no location, a path parameter whose `required` is not `true`, or
/// content declared beside schema, with no key, multiple keys, or a media range other than
/// the two read as text (OA31-023, OA31-063), or a path parameter no template expression of
/// the path names (OA31-031). A reference into a document that was not supplied is no defect
/// of the declaration but a resource this implementation was not given, and a Path Item
/// parameter the Operation overrides is not effective. `None` when no such defect is found.
fn parameter_defect(
    document: &Document,
    operation: &Operation,
    control: &dyn WorkControl,
) -> Result<Option<ProfileFailure>, Error> {
    let field =
        |value: &Value, name: &str| value.get(name).and_then(|v| v.as_str().map(str::to_owned));
    let lists = operation.inspect();
    let mut entries = Vec::new();
    // The identities each list declares, with the name as the first declaration spells it.
    // The Operation's replace the Path Item's.
    let mut seen = [BTreeMap::new(), BTreeMap::new()];
    for (list, values) in [lists.path_parameters, lists.parameters].iter().enumerate() {
        for entry in values
            .iter()
            .flat_map(|l| l.elements().into_iter().flatten())
        {
            check(control)?;
            let parameter = resolved(document, &entry, ReferenceKind::Parameter);
            let mut identity = None;
            if let Ok(parameter) = &parameter
                && let (Some(location), Some(name)) =
                    (field(parameter, "in"), field(parameter, "name"))
            {
                let compared = if location == "header" {
                    name.to_ascii_lowercase()
                } else {
                    name.clone()
                };
                if let Some(first) = seen[list].insert((location.clone(), compared.clone()), name) {
                    let said = message!(
                        "{} parameters list declares the {} parameter {:?} twice (OA31-029).",
                        Message::from(if list == 1 {
                            "The Operation Object's"
                        } else {
                            "The Path Item's"
                        }),
                        Message::word(&location),
                        first
                    );
                    return Ok(Some(ProfileFailure::with(PARAMETER_REPEATED, said)));
                }
                identity = Some((location, compared));
            }
            entries.push((list, entry, parameter, identity));
        }
    }
    let (path, query) = dynamic_openapi_client::inspect::path_components(operation.path());
    let mut templates = template_names(path);
    templates.extend(template_names(query));
    let defect = |code, sentence| Ok(Some(ProfileFailure::said(code, sentence)));
    let unusable = |sentence| defect(DECLARATION_UNUSABLE, sentence);
    let (mut query, mut whole_queries) = (false, 0);
    let mut unwritten = None;
    let swagger = document.edition() == Ok(dynamic_openapi_client::inspect::Edition::Swagger20);
    let (mut bodies, mut forms) = (0, 0);
    for (list, entry, parameter, identity) in entries {
        check(control)?;
        let reference = |before: &'static str| {
            entry
                .get("$ref")
                .and_then(|v| {
                    v.as_str().map(|s| {
                        message!(
                            "{}{:?}",
                            Message::from(before),
                            crate::needs::display_uri(s)
                        )
                    })
                })
                .unwrap_or_default()
        };
        let parameter = match parameter {
            Ok(parameter) => parameter,
            Err(diagnostic) => match diagnostic.code() {
                Code::MissingReference
                | Code::InvalidReference
                | Code::InvalidPointer
                | Code::WrongReferenceKind
                | Code::ReferenceCycle => {
                    return unusable(message!(
                        "The parameter at {:?} holds a reference{} that does not resolve to a Parameter Object (OA31-023).",
                        entry.location().pointer,
                        reference(" ")
                    ));
                }
                _ => continue,
            },
        };
        let via = || reference(" referenced by ");
        let at = || message!("{:?}{}", parameter.location().pointer, via());
        if parameter.kind() != ValueKind::Object {
            return unusable(message!(
                "The parameter at {} is not an object (OA31-023).",
                at()
            ));
        }
        let (Some(identity), Some(name)) = (identity, field(&parameter, "name")) else {
            return unusable(message!(
                "The parameter at {} lacks a string name or in (OA31-023).",
                at()
            ));
        };
        let location = identity.0.as_str();
        let edition32 =
            document.edition() == Ok(dynamic_openapi_client::inspect::Edition::OpenApi32);
        let whole_query = location == "querystring" && edition32;
        let known = match location {
            "path" | "query" | "header" => true,
            "cookie" => !swagger,
            "body" | "formData" => swagger,
            _ => whole_query,
        };
        if !known {
            return unusable(message!(
                "The parameter at {} has in {:?}, which names no parameter location (OA31-023).",
                at(),
                location
            ));
        }
        if list == 0 && seen[1].contains_key(&identity) {
            continue;
        }
        bodies += usize::from(location == "body");
        forms += usize::from(location == "formData");
        if bodies > 1 || bodies > 0 && forms > 0 {
            return unusable(message!(
                "The operation declares {}, and Swagger 2.0 allows one body parameter or formData parameters, not both (OA20-018).",
                Message::from(if bodies > 1 {
                    "two body parameters"
                } else {
                    "a body parameter beside formData parameters"
                })
            ));
        }
        if location == "cookie"
            && edition32
            && parameter.get("explode").and_then(|v| v.as_bool()) == Some(false)
        {
            return unusable(message!(
                "The cookie parameter {:?} declares explode: false, which OpenAPI 3.2 forbids (OA32-015).",
                name
            ));
        }
        query |= location == "query";
        whole_queries += usize::from(whole_query);
        if whole_queries > 1 || whole_queries > 0 && query {
            return unusable("A whole-query parameter cannot share the query with another query or querystring parameter (OA32-014).".into());
        }
        let required = parameter.get("required");
        if swagger && let Some(cause) = swagger_parameter_defect(&parameter, location) {
            return unusable(message!(
                "The {} parameter {:?}{} {}.",
                Message::word(location),
                name,
                via(),
                cause
            ));
        }
        if !swagger && parameter.get("schema").is_none() && parameter.get("content").is_none() {
            if location != "path" && required.as_ref().is_none_or(|v| v.as_bool() == Some(false)) {
                // The target does not depend on this optional declaration (OA31-023).
                continue;
            }
            return unusable(message!(
                "The {} parameter {:?}{} declares neither schema nor content (OA31-023).",
                Message::word(location),
                name,
                via()
            ));
        }
        if let Some(content) = parameter.get("content").filter(|_| !swagger)
            && let Some(cause) = content_parameter_defect(&parameter, &content)
        {
            return unusable(message!(
                "The {} parameter {:?} at {} {} (OA31-023).",
                Message::word(location),
                name,
                at(),
                cause
            ));
        }
        if let Some(content) = parameter.get("content").filter(|_| !swagger)
            && unwritten.is_none()
            && (content.members().into_iter().flatten())
                .any(|(key, _)| crate::media::Media::parse(key).is_some_and(|m| !m.client_reads()))
        {
            unwritten = Some(content_unwritten(location, &name, &content));
        }
        if location != "path" {
            continue;
        }
        let path_parameter = message!("The path parameter {:?} at {}", name, at());
        if required.as_ref().and_then(Value::as_bool) != Some(true) {
            let cause = match required.filter(|v| v.as_bool().is_none()) {
                Some(value) => message!("declares required as {}, not true", non_boolean(&value)),
                None => "does not declare required: true".into(),
            };
            return unusable(message!("{} {} (OA31-023).", path_parameter, cause));
        }
        if !templates.contains(&name.as_str()) {
            return defect(
                TEMPLATE_UNMATCHED,
                message!(
                    "{} appears in no template expression of the path {:?} (OA31-031).",
                    path_parameter,
                    operation.path()
                ),
            );
        }
    }
    Ok(unwritten)
}

/// A parameter's content under a key that the client does not read as a media type.
fn content_unwritten(location: &str, name: &str, content: &Value) -> ProfileFailure {
    let keys = content.members().into_iter().flatten().map(|(key, _)| key);
    let shown = message!(
        "The {} parameter {:?} declares content under {}, which this implementation cannot write as a parameter.",
        Message::word(location),
        name,
        Message::list(keys)
    );
    ProfileFailure {
        remedy: Some(Box::new(Remedy::implementation(
            "the declared parameter media",
        ))),
        ..ProfileFailure::with("parameter-representation-unimplemented", shown)
    }
}

/// What makes a Swagger 2.0 parameter's declaration malformed (OA20-018). An optional one that
/// only lacks a known `type` is not: its target is usable without it.
fn swagger_parameter_defect(parameter: &Value, location: &str) -> Option<Message> {
    let text = |key: &str| {
        parameter
            .get(key)
            .and_then(|v| v.as_str().map(str::to_owned))
    };
    let required = parameter.get("required");
    if let Some(value) = required.as_ref().filter(|v| v.as_bool().is_none()) {
        return Some(message!(
            "declares required as {}, not a boolean (OA31-023)",
            non_boolean(value)
        ));
    }
    if location == "body" {
        return (parameter.get("schema").is_none()).then(|| "declares no schema (OA20-018)".into());
    }
    let form = location == "formData";
    match text("type").as_deref() {
        Some("string" | "number" | "integer" | "boolean") => None,
        Some("file") => (!form).then(|| {
            "has the type file, which only a formData parameter can have (OA20-018)".into()
        }),
        Some("array") if parameter.get("items").is_none() => {
            Some("is an array without items (OA20-018)".into())
        }
        Some("array") if !object(parameter.get("items").as_ref()) => {
            Some("has items that are not an object (OA20-018)".into())
        }
        Some("array") => match text("collectionFormat").as_deref() {
            None | Some("csv" | "ssv" | "tsv" | "pipes") => items_defect(parameter).map(Into::into),
            Some("multi") if form || location == "query" => items_defect(parameter).map(Into::into),
            Some(format) => Some(message!(
                "declares collectionFormat {:?}, which Swagger 2.0 does not define for it (OA20-018)",
                format
            )),
        },
        _ => (required.and_then(|v| v.as_bool()) == Some(true))
            .then(|| "is required and declares no type that Swagger 2.0 defines (OA20-018)".into()),
    }
}

/// Describe a malformed boolean field, keeping the document's value maskable.
pub(crate) fn non_boolean(value: &Value) -> Message {
    if let Some(text) = value.as_str() {
        message!("the string {:?}", text)
    } else {
        Message::default().value(value.raw())
    }
}

/// The effective Swagger 2.0 `consumes`: the Operation Object's when present, else the entry
/// document's (OA20-027).
pub(crate) fn consumes(document: &Document, operation: &Operation) -> Option<Value> {
    (operation.value().get("consumes")).or_else(|| document.root().get("consumes"))
}

/// A parameter's content must name exactly one media type and takes the place of schema.
fn content_parameter_defect(parameter: &Value, content: &Value) -> Option<Message> {
    if parameter.get("schema").is_some() {
        return Some("declares both schema and content".into());
    }
    let keys = content.members().map(|members| members.map(|(key, _)| key));
    let Some(mut keys) = keys.filter(|keys| keys.len() > 0) else {
        return Some("declares no media type in content".into());
    };
    if keys.len() > 1 {
        return Some(message!(
            "declares more than one media type in content: {}",
            Message::list(keys)
        ));
    }
    let key = keys.next()?;
    let media = crate::media::Media::parse(key)?;
    (media.range() && !media.text_range()).then(|| {
        message!(
            "declares the media range {:?} where content requires a media type",
            key
        )
    })
}

/// The first template expression of a described target's path that names no path
/// parameter (OA31-031), with what a report says of it.
fn unmatched_template(
    path: &str,
    parameters: &[dynamic_openapi_client::inspect::Parameter],
) -> Option<Message> {
    let (key, query) = dynamic_openapi_client::inspect::path_components(path);
    template_names(key)
        .into_iter()
        .map(|name| (name,false))
        .chain(template_names(query).into_iter().map(|name| (name,true)))
        .find(|(name,in_query)| {
            !parameters.iter().any(|p| {
                (p.location() == ParameterLocation::Path
                    || *in_query && p.location() == ParameterLocation::Query)
                    && p.name() == *name
            })
        })
        .map(|(name,_)|name)
        .map(|name| {
            message!("The template expression {:?} of the path {:?} corresponds to no declared path parameter (OA31-031).", format!("{{{name}}}"), path)
        })
}

/// Identify a malformed dependency at the client's diagnostic location, including
/// a Response Object reached through a reference.
fn response_defect(
    document: &Document,
    operation: &Operation,
    diagnostic: &Diagnostic,
) -> Option<&'static str> {
    let at = diagnostic.location()?;
    let source = diagnostic.source_context()?.id;
    let invalid = |v: &Value| {
        v.kind() != ValueKind::Object
            && v.source_context().id == source
            && v.location().pointer == at.pointer
    };
    let responses = operation.value().get("responses")?;
    if diagnostic.code() == Code::InvalidDeclaration && invalid(&responses) {
        return Some("The operation's responses must be a Responses Object (OA31-023).");
    }
    // The client locates a Responses Object with no defined response at the
    // object itself. A bad declaration under a defined key has its own location.
    if diagnostic.code() == Code::InvalidDeclaration
        && responses.source_context().id == source
        && responses.location().pointer == at.pointer
        && responses.members().is_some_and(|mut members| {
            members.all(|(key, _)| {
                !matches!(
                    key.as_bytes(),
                    b"default"
                        | [b'1'..=b'5', b'0'..=b'9', b'0'..=b'9']
                        | [b'1'..=b'5', b'X', b'X']
                )
            })
        })
    {
        return Some("The Responses Object has no defined response key (OA31-023).");
    }
    for (_, declaration) in responses.members()? {
        let Ok(response) = resolved(document, &declaration, ReferenceKind::Response) else {
            continue;
        };
        if invalid(&response) {
            return Some(
                "The response declaration must be a Response Object or a Reference Object (OA31-023).",
            );
        }
        let Some(content) = response.get("content") else {
            continue;
        };
        if invalid(&content) {
            return Some(
                "The response content field must be an object holding its media declarations (OA31-023).",
            );
        }
        if content
            .members()
            .is_some_and(|mut entries| entries.any(|(_, media)| invalid(&media)))
        {
            return Some("A response content entry must be a Media Type Object (OA31-023).");
        }
    }
    None
}

/// The declaration `value` stands for at a protocol position of `kind`: the value itself,
/// or the target its Reference Object resolves to through the client.
pub(crate) fn resolved(
    document: &Document,
    value: &Value,
    kind: ReferenceKind,
) -> Result<Value, Diagnostic> {
    if value.get("$ref").is_none() {
        return Ok(value.clone());
    }
    let id = value.source_context().id;
    let resource = document
        .resources()
        .find(|r| r.root().source_context().id == id)
        .ok_or_else(|| Diagnostic::new(Code::ResourceUnavailable))?;
    let site = resource.protocol_at(&value.location().pointer, kind)?;
    document.resolve_protocol(&site).map(|r| r.target)
}

pub(crate) struct Profile {
    pub kind: Kind,
    /// OA31-109 permits only anonymous TRACE without content, cookies or header parameters.
    pub trace: bool,
    /// Parameters excluded from both the member map and native input.
    pub unavailable: BTreeMap<(&'static str, String), &'static str>,
    pub shared_keys: BTreeMap<(&'static str, String), Vec<String>>,
    pub fixed_keys: BTreeSet<String>,
    pub raw_cookies: BTreeSet<String>,
    pub query_formats: crate::formats::Choices,
    pub whole_query: Option<crate::form::WholeQuery>,
    pub whole_query_formats: crate::formats::Choices,
    /// The effective servers, one per distinct URL, shared
    /// with every operation whose effective list they are and charged once with it.
    pub servers: Arc<[crate::server::Server]>,
    /// A valid Swagger declaration needs a retrieval origin or explicit base.
    pub missing_swagger_base: bool,
    /// The fixed server defect a caller's explicit base URL can bypass.
    pub server_failure: Option<ProfileFailure>,
    /// Each location's declared parameters by name, with whether each is required. Header
    /// names are kept in lowercase, as they compare ignoring ASCII case.
    pub parameters: BTreeMap<&'static str, BTreeMap<String, bool>>,
    /// Header names as declared when their case differs from their comparison key.
    header_names: BTreeMap<String, String>,
    /// Description members that can repair an unsendable header name or required JSON cookie.
    pub parameter_repairs: BTreeMap<(&'static str, String), String>,
    /// The optional parameters, by location and compared name, a value for which cannot be
    /// sent, with why.
    pub unsendable: BTreeMap<(&'static str, String), Unsent>,
    /// The parameters with `content`, by location and compared name, with how their one
    /// media type represents a value.
    pub content: BTreeMap<(&'static str, String), Option<ParameterContent>>,
    /// Each parameter with a style that stands in the path, by name. A `simple` expansion can
    /// be empty.
    pub path_styles: BTreeMap<String, PathStyle>,
    /// Each query parameter with a style, by name: its style, whether it explodes, and
    /// whether it allows reserved characters.
    pub query_styles: BTreeMap<String, QueryStyle>,
    /// Swagger 2.0 array parameters outside the body, by location and compared name.
    pub swagger_arrays: BTreeMap<(&'static str, String), SwaggerArray>,
    /// Swagger 2.0 query and form parameters, by location, whose effective declaration does not set
    /// `allowEmptyValue: true`, so a value writing a pair with an empty value refuses
    /// (Swagger 2.0 §6.4.9).
    pub empty_refused: BTreeSet<(&'static str, String)>,
    /// A Swagger 2.0 target's effective `Content-Type` header parameter, which a field
    /// generated for a body satisfies and must respect (OA20-031). `None` under 3.x, which
    /// ignores such a parameter (OA31-032).
    pub content_type: Option<crate::content_type::Declared>,
    /// Whether a Swagger 2.0 target requires an `Accept` header parameter. The kind's own field
    /// is its value when the request gives none (OA20-032), so no call lacks it.
    pub fills_accept: bool,
    /// A Swagger 2.0 target's form, when it declares `formData` parameters. They are also in
    /// `parameters`, under that location. Such a target has no `body`.
    pub form: Option<crate::form::swagger::FormData>,
    /// The declared request body's media, when the operation has a request body.
    pub body: Option<crate::media::RequestMedia>,
    /// Whether the declared request body is required.
    pub body_required: bool,
    /// Canonical response media by status, used for binding usability and `Accept`.
    pub responses: crate::media::ResponseMedia,
    /// Pull cannot assume which alternative a future invocation will use.
    pub security_failure: Option<ProfileFailure>,
    pub security: Vec<crate::security::Alternative>,
    /// Each distinct scheme set's first alternative in `security`, in document order, found once here so that a call reads each alternative once.
    pub distinct: Vec<usize>,
}
impl Profile {
    /// Whether the call gives the whole query's content as text or Base64, which the kind does
    /// not write itself (OA32-014).
    pub fn whole_query_given_as_text(&self) -> bool {
        let mut contents = self.content.iter();
        contents.any(|((location, _), content)| {
            *location == "querystring"
                && content.is_some_and(|c| {
                    matches!(
                        c.representation,
                        Representation::Text { .. } | Representation::Base64
                    )
                })
        })
    }

    /// Whether a `partMedia` choice fits the body's form, or names a file of a Swagger 2.0
    /// form sent as `multipart/form-data` (OA20-029). It makes no whole query's
    /// (OA32-014).
    pub(crate) fn matches_part_media(
        &self,
        media: Option<&str>,
        name: &str,
        choice: &MediaChoice<'_>,
    ) -> bool {
        match &self.form {
            Some(form) => {
                form.file(name) && form.elect(media, true).is_ok_and(|sent| sent.multipart)
            }
            None => (self.body.as_ref())
                .is_some_and(|body| body.matches_part_media(media, name, choice)),
        }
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
    pub fn unavailable(&self, location: &'static str, name: &str) -> Option<&'static str> {
        let name = if location == "header" {
            name.to_ascii_lowercase()
        } else {
            name.to_owned()
        };
        self.unavailable.get(&(location, name)).copied()
    }
    pub fn declared_name<'a>(&'a self, location: &str, compared: &'a str) -> &'a str {
        if location == "header" {
            self.header_names
                .get(compared)
                .map_or(compared, String::as_str)
        } else {
            compared
        }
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
        let body = self.body.as_ref();
        let security = self.security.iter().map(|a| {
            let oauth2 = a.oauth2.values();
            let oauth2 = oauth2.map(crate::security::OAuth2::retained_bytes);
            72 + kept(a.schemes.keys(), 64)
                + kept(a.descriptions.keys(), 64)
                + kept(a.descriptions.values(), 0)
                + kept(a.unreadable.keys(), 64)
                + (a.unreadable.values().flat_map(|broken| &broken.flows))
                    .map(|flow| 72 + flow.place.len() + flow.fault.len() + flow.pointer.len())
                    .sum::<usize>()
                + oauth2.sum::<usize>()
        });
        body.map_or(0, crate::media::RequestMedia::retained_bytes)
            + (self.form.as_ref()).map_or(0, crate::form::swagger::FormData::retained_bytes)
            + self.responses.retained_bytes()
            + security.sum::<usize>()
            + self.security_failure.as_ref().map_or(0, |failure| {
                failure.message.as_ref().map_or(0, |m| m.len())
                    + failure.remedy.as_ref().map_or(0, |r| r.target().len())
            })
            + kept(self.header_names.keys(), 64)
            + kept(self.header_names.values(), 0)
            + kept(self.parameter_repairs.keys().map(|(_, name)| name), 64)
            + kept(self.parameter_repairs.values(), 0)
            + kept(self.parameters.values().flat_map(BTreeMap::keys), 128)
            + kept(self.empty_refused.iter().map(|(_, name)| name), 64)
            + kept(self.swagger_arrays.keys().map(|(_, name)| name), 64)
            + (self.swagger_arrays.values())
                .map(SwaggerArray::retained_bytes)
                .sum::<usize>()
            + self
                .content_type
                .as_ref()
                .map_or(0, crate::content_type::Declared::retained_bytes)
    }
}
impl Prepared {
    /// The target a binding names by its exact Paths key and lowercase method. A method
    /// with an uppercase letter names none.
    #[cfg(test)]
    pub fn unit(&self, path: &str, method: &str) -> Option<(usize, &Unit)> {
        self.selected_unit(path, method, false)
    }
    pub fn selected_unit(
        &self,
        path: &str,
        method: &str,
        additional: bool,
    ) -> Option<(usize, &Unit)> {
        let at = self
            .index
            .binary_search_by(|&i| {
                #[cfg(test)]
                self.targets_examined
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (self.units[i].target(), self.units[i].additional())
                    .cmp(&((path, method), additional))
            })
            .ok()?;
        let i = self.index[at];
        Some((i, &self.units[i]))
    }

    /// Diagnose a 3.2 additional method against the resolved Path Item.
    pub(crate) fn additional_method(&self, path: &str, token: &str) -> crate::stop::Stop {
        use crate::{Remedy, stop::refused_because};
        let pointer = format!("/paths/{}", crate::request::pointer_token(path));
        let binding = Remedy::binding_data("/additionalMethod");
        let resolved = self
            .document
            .protocol_at(&pointer, ReferenceKind::PathItem)
            .and_then(|site| self.document.resolve_protocol(&site));
        let Ok(item) = resolved else {
            let (message, remedy) = match self.missing_method(path, token) {
                Some((why, remedy)) if remedy.kind() == "description" => (why, remedy),
                Some(_) => (
                    message!("The Path Item at {:?} could not be read.", path),
                    Remedy::description(pointer),
                ),
                None => (
                    message!(
                        "The source has no operation at path {:?} and additional method {:?}.",
                        path,
                        token
                    ),
                    Remedy::binding_data("/path"),
                ),
            };
            return refused_because("target-absent", message, remedy);
        };
        if let Some(conflict) = item
            .path_item_conflicts
            .iter()
            .find(|c| matches!(c.method, Method::Extension(_)) && c.method.as_str() != "CONNECT")
        {
            let method = conflict.method.as_str();
            let locations = item
                .chain
                .iter()
                .filter_map(|v| v.get("additionalOperations")?.get(method))
                .map(|v| crate::needs::quoted_pointer(&v.location().pointer))
                .collect::<Vec<_>>();
            return refused_because(
                "ambiguous-path-item-merge",
                message!(
                    "Referenced Path Items both declare the additional method {:?} at {} (OA32-013).",
                    method,
                    locations.join(" and ")
                ),
                Remedy::description(
                    conflict
                        .diagnostic
                        .location()
                        .expect("located conflict")
                        .pointer
                        .clone(),
                ),
            );
        }
        if token == "CONNECT" {
            return refused_because(
                "additional-method-excluded",
                "The kind excludes the CONNECT method (OA32-013).".into(),
                binding,
            );
        }
        if let Ok(method) = Method::from_token(token)
            && !matches!(method, Method::Extension(_))
        {
            return refused_because(
                "additional-method-reserved",
                message!(
                    "The method {:?} belongs to the Path Item field {:?}, not to additionalOperations (OA32-013).",
                    token,
                    token.to_ascii_lowercase()
                ),
                binding,
            );
        }
        let mut message = message!(
            "The Path Item at {:?} declares no additional method named {:?}.",
            path,
            token
        );
        for layer in item.chain {
            if let Some(entries) = layer.get("additionalOperations")
                && let Some(methods) = entries.members()
            {
                for (name, declaration) in methods {
                    if name == token {
                        return refused_because(
                            "additional-operation-unusable",
                            message!(
                                "The additional method {:?} must declare an Operation Object (OA32-013).",
                                token
                            ),
                            Remedy::description(declaration.location().pointer),
                        );
                    }
                    if name.eq_ignore_ascii_case(token) {
                        message.push(&message!(" It declares {:?} (OA32-013).", name));
                    }
                }
            }
        }
        refused_because("target-absent", message, binding)
    }

    /// The explanation for an absent method at a declared Paths key.
    pub fn missing_method(
        &self,
        path: &str,
        method: &str,
    ) -> Option<(crate::Message, crate::Remedy)> {
        let local = self.document.root().get("paths")?.get(path)?;
        let pointer = format!("/paths/{}", crate::request::pointer_token(path));
        let resolved = self
            .document
            .protocol_at(&pointer, ReferenceKind::PathItem)
            .and_then(|site| self.document.resolve_protocol(&site));
        if let Err(cause) = &resolved
            && let Some(reference) = local.get("$ref")
        {
            let why = match cause.code() {
                Code::ReferenceCycle => "leads into a reference cycle",
                // The words of the pull's report (`needs`).
                Code::IdentityCollision => "names two documents (OA32-010)",
                _ => "does not resolve to a supplied Path Item",
            };
            let message = match reference.as_str() {
                Some(uri) => message!(
                    "The Path Item reference for {:?} names {:?}, which {}.",
                    path,
                    crate::needs::display_uri(uri),
                    Message::from(why)
                ),
                None => message!(
                    "The Path Item reference for {:?} must be a string (OA31-023).",
                    path
                ),
            };
            return Some((
                message,
                crate::Remedy::description(format!("{pointer}/$ref")),
            ));
        }
        let chain = resolved
            .as_ref()
            .map_or(std::slice::from_ref(&local), |item| item.chain.as_slice());
        let mut methods = crate::binding::METHODS
            .into_iter()
            .filter(|method| chain.iter().any(|item| item.get(method).is_some()))
            .peekable();
        let mut message = message!(
            "The path {:?} has no operation for method {}.",
            path,
            method
        );
        if methods.peek().is_some() {
            message.push(&message!(" It declares {}.", Message::list(methods)));
        }
        Some((message, crate::Remedy::binding_data("/method")))
    }
    /// Each target's pointer, key and declared parameters, for comparing two analyses.
    #[cfg(test)]
    pub fn summary(&self) -> Vec<(String, Option<String>, Result<String, &'static str>)> {
        self.units
            .iter()
            .map(|u| {
                let profile = u.profile.as_ref().map(|p| format!("{:?}", p.parameters));
                (
                    u.source_ref.clone(),
                    u.key.clone(),
                    profile.map_err(|e| e.code),
                )
            })
            .collect()
    }
}
/// Check source data's members: `document` and `location`, each once, and members whose
/// names begin `x-`, which carry no meaning. Any other member makes the data not valid
/// under the kind.
fn source_members(value: JsonRef<'_>) -> Result<(), Error> {
    let members = value.members().ok_or_else(|| {
        Error::new(
            ErrorKind::InvalidInput,
            "expected-object",
            crate::Remedy::source_data(""),
        )
    })?;
    let mut names = BTreeSet::new();
    for (index, member) in members.enumerate() {
        let name = member.name.as_str().ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "invalid-member-name",
                Remedy::source_data(""),
            )
            .with_message(message!(
                "Source data member {} has an unpaired surrogate in its name (OA31-010).",
                index + 1
            ))
        })?;
        if !names.insert(name.clone()) {
            let pointer = format!("/{}", crate::request::pointer_token(&name));
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "duplicate-member",
                Remedy::source_data(pointer.clone()).stated(),
            )
            .with_message(message!(
                "Source data repeats {:?} (OA31-010). Keep one occurrence.",
                pointer
            )));
        }
        if !matches!(&*name, "document" | "location") && !name.starts_with("x-") {
            let pointer = format!("/{}", crate::request::pointer_token(&name));
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "undefined-member",
                Remedy::source_data(pointer.clone()).stated(),
            )
            .with_message(message!(
                "Source data member {:?} is undefined (OA31-010). Remove it.",
                pointer
            )));
        }
    }
    Ok(())
}
/// The entry document's text: a string's decoded text, or an embedded object's own
/// exact JSON text. The object is never re-serialized, so its numbers stay exact.
fn document_text(document: JsonRef<'_>) -> Result<Cow<'_, str>, Error> {
    let invalid = || {
        Error::new(
            ErrorKind::InvalidInput,
            "document-invalid",
            crate::Remedy::source_data("/document"),
        )
    };
    match document.kind() {
        JsonKind::String => document.as_str().ok_or_else(invalid),
        JsonKind::Object => Ok(document.text()),
        _ => Err(invalid()),
    }
}

/// Give the objects that local references name outside the usual places the kind those
/// references give them (OA31-020). Each pass types one resource's and can reach further
/// references; it reindexes the whole graph, which is charged against `result_bytes`. The
/// first pass that would give one place two kinds is tried again without what encloses it,
/// and the next one ends the search.
fn referenced_objects(
    mut document: Document,
    options: &Options,
    control: &dyn WorkControl,
    cancellation: &Cancellation,
) -> Result<Document, Error> {
    let bytes = document.resources().fold(0usize, |bytes, resource| {
        bytes.saturating_add(resource.root().raw().len())
    });
    // Without the budget for another pass, what it would type is not worth listing.
    let list = |document: &Document, remaining: usize| {
        if remaining < bytes {
            Vec::new()
        } else {
            document.untyped_targets()
        }
    };
    let mut remaining = options.result_bytes;
    let mut listed = list(&document, remaining);
    let mut visited = Vec::new();
    let mut refused = Vec::new();
    while let Some(id) =
        (listed.iter().map(|target| target.resource)).find(|resource| !visited.contains(resource))
    {
        visited.push(id);
        for _ in 0..options.limits.reference_steps {
            check(control)?;
            let targets = (listed.iter())
                .filter(|target| target.resource == id && !refused.contains(*target));
            let targets: Vec<_> = (targets.take(document.layout_roots_left()))
                .cloned()
                .collect();
            if targets.is_empty() {
                break;
            }
            let Some(left) = remaining.checked_sub(bytes) else {
                return Ok(document);
            };
            remaining = left;
            let layout = targets
                .iter()
                .fold(ResourceLayout::new(), |layout, target| {
                    layout.protocol(&*target.pointer, target.kind, target.edition)
                });
            let mut builder = DocumentBuilder::from_document(&document);
            let issue = match builder
                .enrich_layout_with_cancellation(id, layout, cancellation)
                .and_then(|()| {
                    builder.build_with_cancellation(document.entry_resource().id(), cancellation)
                }) {
                Ok(enriched) => {
                    document = enriched;
                    listed = list(&document, remaining);
                    continue;
                }
                Err(issue) => issue,
            };
            if let Some(error) = stopped(&issue, "document-limit") {
                return Err(error);
            }
            // A layout also types its descendants, so leave out what encloses the place.
            let root = document.resource(id).expect("admitted resource").root();
            let Some(at) = issue.location().filter(|_| {
                refused.is_empty()
                    && issue.code() == Code::ConflictingObjectContext
                    && issue.source_context() == Some(root.source_context())
            }) else {
                break;
            };
            let at = format!("{}/", at.pointer);
            refused = targets;
            refused.retain(|target| at.starts_with(&format!("{}/", target.pointer)));
            if refused.is_empty() {
                break;
            }
        }
    }
    Ok(document)
}

/// Analyze one source. `control` is checked between the adapter's own steps;
/// `cancellation` follows it into the client's parsing, graph building and description.
#[cfg(test)]
pub(crate) fn prepare(
    kind: Kind,
    data: &JsonValue,
    options: &Options,
    control: &dyn WorkControl,
    cancellation: &Cancellation,
) -> Result<Prepared, Error> {
    let graph = admit(kind, data, options, control, cancellation)?;
    prepare_operations(graph, None, options, control, cancellation)
}

pub(crate) fn admit(
    kind: Kind,
    data: &JsonValue,
    options: &Options,
    control: &dyn WorkControl,
    cancellation: &Cancellation,
) -> Result<Arc<SourceGraph>, Error> {
    source_members(data.view())?;
    // The kinds say `location` is an absolute URI: a scheme, no fragment (RFC 3986 section
    // 4.3) and no userinfo (section 3.2.1). Anything else is invalid source data, not merely
    // unsupported (OA31-010).
    let location = data
        .get("location")
        .map(|v| {
            v.as_str()
                .filter(|uri| {
                    fluent_uri::UriRef::parse(&**uri).is_ok_and(|u| {
                        u.scheme().is_some()
                            && u.fragment().is_none()
                            && u.authority().is_none_or(|a| a.userinfo().is_none())
                    })
                })
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::InvalidInput,
                        "location-invalid",
                        crate::Remedy::source_data("/location"),
                    )
                })
        })
        .transpose()?;
    let location = location.as_deref();
    let embedded = data.get("document");
    let text = embedded.map(document_text).transpose()?;
    let bytes = if let Some(text) = &text {
        text.as_bytes()
    } else if let Some(uri) = location {
        options
            .location_documents
            .get(uri)
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Unsupported,
                    "document-retrieval-unimplemented",
                    Remedy::resource(uri),
                )
                .with_message(message!(
                    "No entry document was supplied for the source location {:?}.",
                    crate::needs::display_uri(uri)
                ))
            })?
            .as_ref()
    } else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "document-required",
            crate::Remedy::source_data("/document"),
        ));
    };
    // The kinds follow at most 20 redirects; a lower host setting still applies. Every
    // request prepared from this document, and every hop it leads to, keeps this limit.
    let mut limits = options.description_limits();
    limits.redirects = limits.redirects.min(crate::redirect::MAX);
    // A retrieved description that fails a load gate makes a use of the source unusable.
    let entry_error = |mut error: Error| {
        if embedded.is_none() && error.kind() == ErrorKind::InvalidInput {
            error.code = "location-document-unusable";
            error.refusal_class = Some(crate::RefusalClass::Unusable);
            if let Some(uri) = location {
                let cause = error.message.take().unwrap_or_default();
                error.message = Some(message!(
                    "The entry document supplied for {:?} has a load defect. {}",
                    crate::needs::display_uri(uri),
                    cause
                ));
                let remedy = Remedy::resource(uri);
                let remedy = if error.remedy().is_some_and(Remedy::is_stated) {
                    remedy.stated()
                } else {
                    remedy
                };
                error.remedy = Some(Box::new(remedy));
            }
        }
        error
    };
    crate::yaml::check_keys(bytes, &limits, control).map_err(entry_error)?;
    // `location` is the entry document's identity and the base of its relative references
    // and relative server URLs. An absolute URI the client cannot use is unsupported.
    let input = match location {
        Some(uri) => ResourceInput::at(uri, bytes).map_err(|_| {
            Error::new(
                ErrorKind::Unsupported,
                "location-unsupported",
                crate::Remedy::source_data("/location").stated(),
            )
        })?,
        None => ResourceInput::anonymous(bytes),
    };
    // The client reads every YAML scalar key as its text (OA31-012, OA30-008).
    let mut builder = DocumentBuilder::new(limits, options.graph_limits.clone());
    builder.defer_duplicate_schema_anchors();
    let entry = builder
        .add_with_cancellation(input, cancellation)
        .map_err(|diagnostic| {
            stopped(&diagnostic, "document-limit").unwrap_or_else(|| {
                let (cause, target) = admission_cause(&diagnostic, "The entry document", "");
                entry_error(
                    Error::new(
                        ErrorKind::InvalidInput,
                        "document-admission",
                        Remedy::description(target),
                    )
                    .with_message(cause.fixed(" (OA31-012, OA30-008).")),
                )
            })
        })?;
    for (index, resource) in options.resources.iter().enumerate() {
        check(control)?;
        builder
            .add_with_cancellation(resource.clone(), cancellation)
            .map_err(|diagnostic| resource_admission(&diagnostic, index, ErrorKind::Unreadable))?;
    }
    let document = builder
        .build_with_cancellation(entry, cancellation)
        .map_err(|diagnostic| admission_failure(&diagnostic, "graph-admission"))?;
    // A document that is not OpenAPI of the kind's minor version is outside the kind.
    let edition = document.edition();
    if edition.as_ref().ok() != Some(&kind.edition()) {
        use dynamic_openapi_client::diagnostics::VersionReason;
        let declared_kind = Kind::ALL
            .into_iter()
            .find(|known| edition.as_ref().ok() == Some(&known.edition()));
        let malformed = edition
            .as_ref()
            .err()
            .and_then(Diagnostic::reason)
            .is_some_and(|r| matches!(r, DiagnosticReason::Version(VersionReason::Malformed)));
        // OAS 2.0 names its version `swagger`, and data whose `swagger` is not that of any
        // edition is no source data of this kind (OA20-007, OA20-009).
        let root = document.root();
        let swagger = root
            .get("swagger")
            .filter(|_| root.get("openapi").is_none());
        let misversioned = kind == Kind::Swagger20 && swagger.is_some();
        let cause = match edition.err().as_ref().and_then(Diagnostic::reason) {
            Some(DiagnosticReason::Version(VersionReason::Missing)) => {
                Message::from("The entry document lacks ").fixed(match kind {
                    Kind::Swagger20 => "/swagger",
                    _ => "/openapi",
                })
            }
            Some(DiagnosticReason::Version(_)) if misversioned => {
                Message::from("The entry document's /swagger is not the string \"2.0\"")
            }
            Some(DiagnosticReason::Version(VersionReason::Conflicting)) => {
                Message::from("The entry document declares both /openapi and /swagger")
            }
            Some(DiagnosticReason::Version(VersionReason::Malformed)) => {
                Message::from("The entry document has a malformed version at /openapi")
            }
            _ => match document.root().get("openapi") {
                Some(value) => message!(
                    "The entry document declares {:?} at /openapi",
                    value.as_str().unwrap_or_default()
                ),
                None => Message::from("The entry document declares a Swagger version at /swagger"),
            },
        };
        let cause = cause
            .fixed(", so the source kind ")
            .fixed(kind.label())
            .fixed(" cannot read it.");
        let remedy = Remedy::description("");
        let (cause, remedy) = match declared_kind {
            Some(other) => (
                cause
                    .fixed(" Use the source kind ")
                    .fixed(other.label())
                    .fixed("."),
                remedy.stated(),
            ),
            None => (cause, remedy),
        };
        let mut error = Error::new(ErrorKind::InvalidInput, "unqualified-description", remedy)
            .with_message(cause);
        if malformed && kind == Kind::OpenApi32 || misversioned {
            error.refusal_class = Some(crate::RefusalClass::NotValid);
        }
        return Err(entry_error(error));
    }
    let document = referenced_objects(document, options, control, cancellation)?;
    let mut unread = BTreeMap::<_, Vec<_>>::new();
    for target in document.untyped_targets() {
        if let Some(resource) = document.resource(target.resource) {
            let place = (resource.root().source_context().id, target.pointer);
            unread.entry(place).or_default().push(target.kind);
        }
    }
    Ok(Arc::new(SourceGraph {
        kind,
        source_text: data.text().into(),
        location_origin: location
            .and_then(|uri| url::Url::parse(uri).ok())
            .map(|url| url.origin().ascii_serialization()),
        retrieved: embedded.is_none(),
        document,
        unread,
    }))
}

pub(crate) fn prepare_operations(
    graph: Arc<SourceGraph>,
    target: Option<(&str, &str, bool)>,
    options: &Options,
    control: &dyn WorkControl,
    cancellation: &Cancellation,
) -> Result<Prepared, Error> {
    let kind = graph.kind;
    let document = &graph.document;
    let root = document.root();
    let mut exhaustive = document.discovery_complete()
        && root
            .get("paths")
            .is_none_or(|p| p.kind() == ValueKind::Object);
    let webhooks = target
        .is_none()
        .then(|| root.get("webhooks"))
        .flatten()
        .and_then(|v| {
            v.members()
                .map(|m| m.map(|(name, _)| name.to_owned()).collect())
        })
        .unwrap_or_default();
    let mut remaining = options.result_bytes;
    let mut servers = crate::server::Lists::new(
        options.limits.target_bytes,
        kind == Kind::OpenApi30,
        options.caller_base_url,
    );
    let mut seen = BTreeSet::new();
    let mut units = Vec::new();
    // Naming inputs per unit: lowercase method and the raw `operationId` value.
    let mut names = Vec::new();
    let operations: Box<dyn Iterator<Item = Operation> + '_> = match target {
        None => Box::new(document.operations()),
        Some((path, method, additional)) => Box::new(
            (if additional {
                Method::from_token(method)
                    .ok()
                    .filter(|m| matches!(m, Method::Extension(_)))
            } else {
                Method::parse(method)
            })
            .and_then(|m| document.operation(path, m).ok())
            .into_iter(),
        ),
    };
    for operation in operations {
        check(control)?;
        let additional = matches!(operation.method(), Method::Extension(_));
        let method = if additional {
            operation.method().as_str().to_owned()
        } else {
            operation.method().as_str().to_ascii_lowercase()
        };
        if kind == Kind::OpenApi32
            && !additional
            && operation
                .value()
                .location()
                .pointer
                .rsplit_once('/')
                .is_some_and(|(parent, _)| parent.ends_with("/additionalOperations"))
        {
            // Its own omission is reported at the additionalOperations entry.
            continue;
        }
        if !operation.path().starts_with('/') {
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
                (if additional {
                    v.get("additionalOperations")
                        .and_then(|ops| ops.get(&method))
                } else {
                    v.get(&method)
                })
                .is_some_and(|v| v.kind() == ValueKind::Object)
            })
        {
            exhaustive = false;
            continue;
        }
        // A field that changes a request present in two Path Items of the chain makes the
        // whole Path Item unusable (OA31-028), every method it mounts included, not only the
        // method that repeats.
        let ambiguous = established.as_ref().is_ok_and(|item| {
            !item.path_item_conflicts.is_empty()
                || REQUEST_FIELDS
                    .iter()
                    .any(|key| item.chain.iter().filter(|v| v.get(key).is_some()).count() > 1)
        });
        if !seen.insert((operation.path().to_owned(), method.clone(), additional)) {
            exhaustive = false;
            continue;
        }
        let selector = if additional {
            "additionalMethod"
        } else {
            "method"
        };
        let suffix = if additional {
            "additionalOperations/"
        } else {
            ""
        };
        let source_ref = format!(
            "{item_pointer}/{suffix}{}",
            crate::request::pointer_token(&method)
        );
        let binding =
            json(&serde_json_compat::json!({"path":operation.path(), (selector):method}))?;
        let profile = if ambiguous {
            Err("ambiguous-path-item-merge".into())
        } else {
            match profile(
                &graph,
                &operation,
                established.as_ref().ok().map(|item| item.chain.as_slice()),
                &mut servers,
                &mut remaining,
                Stop {
                    control,
                    cancellation,
                    limits: &options.limits,
                },
            ) {
                Ok(profile) => Ok(profile),
                Err(NoProfile::Unsupported(reason)) => Err(reason),
                Err(NoProfile::Stopped(error)) => return Err(error),
            }
        };
        let value = operation.value();
        let metadata = if target.is_none() && profile.is_ok() {
            Metadata::read(&value)
        } else {
            Metadata::default()
        };
        let cost = source_ref
            .len()
            .saturating_add(binding.bytes().len())
            .saturating_add(match &profile {
                Ok(profile) => profile.retained_bytes(),
                // A message operations share is charged with the declaration it describes.
                Err(failure) => {
                    failure
                        .remedy
                        .as_ref()
                        .filter(|r| r.kind() == "resource")
                        .map_or(0, |r| r.target().len())
                        + failure
                            .message
                            .as_ref()
                            .filter(|said| Arc::strong_count(said) == 1)
                            .map_or(0, |said| said.len())
                }
            })
            .saturating_add(metadata.retained_bytes())
            .saturating_add(512);
        charge(&mut remaining, cost)?;
        if target.is_none() {
            names.push((method, value.get("operationId")));
        }
        units.push(Unit {
            operation,
            source_ref,
            binding,
            profile,
            conflicting_paths: None,
            key: None,
            key_note: None,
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
    for ((unit, (key, unused)), (_, id)) in units.iter_mut().zip(keys).zip(&names) {
        let note = unused
            .zip(id.as_ref().and_then(Value::as_str))
            .map(|(unused, id)| unused.sentence(id, key.as_deref()));
        charge(&mut remaining, kept(key.iter().chain(&note), 0))?;
        unit.key = key;
        unit.key_note = note;
    }
    // An exact binding selects one of these keys. Pull names the other keys in its notice.
    let mut hierarchies = BTreeMap::<String, Vec<&str>>::new();
    let selected = target.map(|(path, _, _)| hierarchy(path));
    let paths = root.get("paths");
    if target.is_none_or(|(path, _, _)| path.contains('{')) {
        for (key, _) in paths.iter().flat_map(|p| p.members().into_iter().flatten()) {
            if key.contains('{') {
                let template = hierarchy(key);
                if selected.as_ref().is_none_or(|s| *s == template) {
                    hierarchies.entry(template).or_default().push(key);
                }
            }
        }
    }
    let mut conflicts = BTreeMap::<String, Arc<Message>>::new();
    let mut path_templates = BTreeMap::new();
    for (template, keys) in hierarchies {
        if target.is_none() {
            let keys = keys.iter().map(|key| (*key).to_owned()).collect();
            path_templates.insert(template.clone(), keys);
        }
        if keys.len() == 1 {
            continue;
        }
        check(control)?;
        let keys = keys.into_iter();
        let names = Message::list(keys.map(crate::needs::display_uri));
        charge(&mut remaining, names.len())?;
        conflicts.insert(template, names.into());
    }
    for unit in &mut units {
        let path = unit.operation.path();
        if path.contains('{')
            && let Some(paths) = conflicts.get(&hierarchy(path))
        {
            unit.conflicting_paths = Some(paths.clone());
        }
    }
    // Each target is enumerated once, so every path and method is in the index once.
    let mut index: Vec<usize> = (0..units.len()).collect();
    index.sort_unstable_by(|&a, &b| {
        (units[a].target(), units[a].additional()).cmp(&(units[b].target(), units[b].additional()))
    });
    Ok(Prepared {
        graph,
        target_only: target.is_some(),
        caller_base_url: options.caller_base_url,
        units,
        index,
        path_templates,
        exhaustive,
        webhooks,
        #[cfg(test)]
        servers_examined: servers.examined,
        #[cfg(test)]
        targets_examined: Default::default(),
    })
}
/// The Path Item fields that change a request: its methods, `parameters` and `servers`.
/// Present in two Path Items of one `$ref` chain, any of them makes the Path Item unusable.
const REQUEST_FIELDS: [&str; 10] = [
    "get",
    "put",
    "post",
    "delete",
    "options",
    "head",
    "patch",
    "trace",
    "parameters",
    "servers",
];
/// A Paths key's template hierarchy: the key with each template expression's name left
/// out, so `/pets/{petId}` and `/pets/{name}` have the same one.
pub(crate) fn hierarchy(key: &str) -> String {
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
/// A client limit or reference failure can be classified even when reported under a
/// shared admission code. Other client diagnoses can describe several kind conditions.
fn admission_failure(diagnostic: &Diagnostic, code: &'static str) -> Error {
    stopped(diagnostic, code).unwrap_or_else(|| {
        let (cause, pointer) = admission_cause(diagnostic, "The description graph", "");
        let remedy = diagnostic
            .resource_need()
            .and_then(|need| need.requested_uri())
            .map_or_else(
                || Remedy::description(pointer),
                |uri| Remedy::resource(crate::needs::without_userinfo(uri)),
            );
        Error {
            refusal_class: declaration_class(diagnostic),
            ..Error::new(ErrorKind::Unreadable, code, remedy).with_message(cause.fixed("."))
        }
    })
}

pub(crate) fn resource_admission(diagnostic: &Diagnostic, index: usize, kind: ErrorKind) -> Error {
    stopped(diagnostic, "resource-admission").unwrap_or_else(|| {
        let target = format!("/resources/{index}");
        let (cause, pointer) = admission_cause(diagnostic, "The supplied resource", &target);
        Error {
            refusal_class: declaration_class(diagnostic),
            ..Error::new(kind, "resource-admission", Remedy::description(pointer))
                .with_message(cause.fixed("."))
        }
    })
}

fn admission_cause(
    diagnostic: &Diagnostic,
    subject: &'static str,
    fallback: &str,
) -> (Message, String) {
    let failure = match diagnostic.code() {
        Code::InvalidUtf8 => "contains invalid UTF-8",
        Code::InvalidJson => "has malformed JSON",
        Code::InvalidYaml => "has malformed YAML",
        Code::UnsupportedYaml => "uses an excluded YAML construct",
        Code::UnsupportedString => "contains a string with an unpaired surrogate",
        Code::DuplicateMember => "repeats a member name",
        Code::IdentityCollision => "uses a resource identity already assigned to different bytes",
        Code::IncompleteDiscovery => "has unresolved resource references",
        Code::AmbiguousReference => "has a reference with more than one target",
        Code::MissingReference => "has a reference whose target is absent",
        Code::WrongReferenceKind => "has a reference to the wrong OpenAPI object kind",
        Code::InvalidReference => "has a malformed reference",
        Code::ReferenceCycle => "has a cycle of OpenAPI references",
        Code::MissingResourceBase => "has a relative reference with no base URI",
        Code::ResourceLayoutRequired => {
            "needs a resource layout for the expected OpenAPI object kind"
        }
        Code::ResourceUnavailable => "requires resource bytes that have not been supplied",
        Code::ConflictingObjectContext => {
            "assigns incompatible OpenAPI object kinds to one declaration"
        }
        Code::ReferencedEditionMismatch => {
            "references a declaration from an incompatible OpenAPI edition"
        }
        Code::InvalidResourceUri => "has a resource URI that does not meet admission rules",
        Code::UnsupportedVersion => "declares an OpenAPI version the adapter does not implement",
        Code::InvalidDeclaration => "has a declaration with invalid structure or missing fields",
        Code::UnsupportedSchema => "uses schema semantics outside the implemented dialect",
        _ => {
            return (
                message!("{}: {}", Message::from(subject), diagnostic),
                fallback.to_owned(),
            );
        }
    };
    let mut cause = message!("{} {}", Message::from(subject), Message::from(failure));
    if let Some(DiagnosticReason::YamlSyntax { message }) = diagnostic.reason() {
        cause = cause.fixed(": ").value(message);
    }
    let mut pointer = fallback.to_owned();
    if let Some(at) = diagnostic.location() {
        pointer.push_str(&at.pointer);
        if !pointer.is_empty() {
            cause = cause
                .fixed(" at ")
                .value(crate::needs::quoted_pointer(&pointer));
        }
        if diagnostic.reason()
            == Some(&DiagnosticReason::Yaml(
                dynamic_openapi_client::diagnostics::YamlReason::TabIndentation,
            ))
            && let Some(before) = diagnostic.source_bytes().get(..at.start)
            && let Ok(before) = std::str::from_utf8(before)
        {
            let line = before.bytes().filter(|&byte| byte == b'\n').count() + 1;
            let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
            cause = cause
                .fixed(" at line ")
                .value(line)
                .fixed(", column ")
                .value(column);
        }
        cause = cause
            .fixed(" (bytes ")
            .value(at.start)
            .fixed(" through ")
            .value(at.end)
            .fixed(")");
    } else if !pointer.is_empty() {
        cause = cause
            .fixed(" at ")
            .value(crate::needs::quoted_pointer(&pointer));
    }
    (cause, pointer)
}

pub(crate) fn declaration_class(diagnostic: &Diagnostic) -> Option<crate::RefusalClass> {
    use crate::RefusalClass::*;
    match diagnostic.code() {
        Code::Limit | Code::UnsupportedSchema | Code::ResourceLayoutRequired => Some(NotSupported),
        Code::MissingReference
        | Code::IdentityCollision
        | Code::WrongReferenceKind
        | Code::InvalidReference
        | Code::ReferenceCycle
        | Code::MissingResourceBase => Some(Unusable),
        _ => None,
    }
}

/// The schema a `$ref` at `reference` reaches in the client's graph, `None` when it does not
/// resolve here.
pub(crate) fn schema_target(
    document: &Document,
    reference: &Value,
    cancellation: &dynamic_openapi_client::Cancellation,
) -> Result<Option<Value>, Error> {
    let id = reference.source_context().id;
    let Some(handle) = document
        .resources()
        .find(|r| r.root().source_context().id == id)
        .and_then(|r| r.schema_at(&reference.location().pointer).ok())
    else {
        return Ok(None);
    };
    let Some(edge) = handle.references().ok().and_then(|mut edges| {
        edges.find(|e| e.kind() == dynamic_openapi_client::schema::SchemaReferenceKind::Ref)
    }) else {
        return Ok(None);
    };
    match edge.resolve_static_with_cancellation(cancellation) {
        Ok(resolved) => Ok(Some(resolved.target().authored())),
        Err(diagnostic) => stopped(&diagnostic, "description-limit").map_or(Ok(None), Err),
    }
}

/// A client diagnostic that stops the analysis rather than judging the source: an
/// exhausted budget, as this adapter's operational failure with the fixed `code`, or the
/// caller's cancellation. `None` for any other.
pub(crate) fn stopped(diagnostic: &Diagnostic, code: &'static str) -> Option<Error> {
    if diagnostic.code() != Code::Limit {
        return cancelled(diagnostic);
    }
    let setting = crate::diagnostic::client_limit(diagnostic);
    if let (
        Some(setting),
        Some(DiagnosticReason::Limit {
            maximum, actual, ..
        }),
    ) = (setting, diagnostic.reason())
    {
        return Some(Error {
            refusal_class: Some(crate::RefusalClass::NotSupported),
            ..Error::limited(code, setting, "description analysis", *maximum, *actual)
        });
    }
    let (cause, remedy) = if diagnostic.setting() == Some("source_identities") {
        (
            "The client has no source identifier left to give the description.",
            Remedy::implementation("additional source identities"),
        )
    } else {
        (
            "The description analysis passed a client limit that the client does not name.",
            Remedy::implementation("description analysis with named resource bounds"),
        )
    };
    Some(Error {
        refusal_class: Some(crate::RefusalClass::NotSupported),
        ..Error::new(ErrorKind::Limit, code, remedy).with_message(cause.into())
    })
}
/// A client diagnostic of the caller's cancellation, as this adapter's.
fn cancelled(diagnostic: &Diagnostic) -> Option<Error> {
    (diagnostic.code() == Code::Cancelled).then(Error::cancelled)
}
/// The caller's cancellation in the two forms an analysis observes: checked between the
/// adapter's own steps, and the client token that follows it into the client's stages.
#[derive(Clone, Copy)]
struct Stop<'a> {
    limits: &'a dynamic_openapi_client::Limits,
    control: &'a dyn WorkControl,
    cancellation: &'a Cancellation,
}
/// A shared cause when several operations depend on the same unusable declaration.
#[derive(Clone, Debug)]
pub(crate) struct ProfileFailure {
    pub class: Option<crate::RefusalClass>,
    pub code: &'static str,
    /// What a report and a refusal say, where the declarations show more than the code does.
    pub message: Option<Arc<Message>>,
    /// Whether `message` says it all, whatever else the target's declarations need.
    pub complete: bool,
    pub rule: Option<&'static str>,
    pub remedy: Option<Box<Remedy>>,
}
impl From<&'static str> for ProfileFailure {
    fn from(code: &'static str) -> Self {
        Self {
            code,
            class: crate::reason::of(code).class,
            message: None,
            complete: false,
            rule: None,
            remedy: None,
        }
    }
}

impl ProfileFailure {
    fn explained(code: &'static str, cause: Message, remedy: Remedy) -> NoProfile {
        NoProfile::Unsupported(Self {
            remedy: Some(Box::new(remedy)),
            ..Self::with(code, cause)
        })
    }
    /// The code with everything there is to say of it.
    fn said(code: &'static str, cause: Message) -> Self {
        Self {
            complete: true,
            ..Self::with(code, cause)
        }
    }
    /// The code with what the declarations show in place of its own sentence.
    fn with(code: &'static str, shown: Message) -> Self {
        Self {
            message: Some(Arc::new(shown)),
            ..code.into()
        }
    }
    /// A required parameter the kinds cannot send, under the rule that says so.
    fn unsent(
        code: &'static str,
        why: Unsent,
        class: crate::RefusalClass,
        cause: Message,
        pointer: String,
    ) -> NoProfile {
        NoProfile::Unsupported(Self {
            class: Some(class),
            rule: Some(why.rule),
            remedy: Some(Box::new(Remedy::description(pointer))),
            ..Self::said(code, cause.fixed(why.why).fixed("."))
        })
    }
}

/// A Paths key holding what the URL parser changes: a backslash or a dot segment.
fn changed_path(path: &str) -> ProfileFailure {
    let cause = if path.contains('\\') {
        "a backslash".into()
    } else {
        let segment = path
            .split('/')
            .find(|s| {
                matches!(
                    s.to_ascii_lowercase().replace("%2e", ".").as_str(),
                    "." | ".."
                )
            })
            .unwrap_or_default();
        message!("the dot segment {:?}", segment)
    };
    ProfileFailure::said(
        "path-dot-segment-unusable",
        message!(
            "The Paths key {:?} contains {}, which the URL parser changes. No binding can call this path (OA31-027).",
            path,
            cause
        ),
    )
}

/// Why [`profile`] has no profile for an operation.
enum NoProfile {
    /// The operation is unsupported, for this reason.
    Unsupported(ProfileFailure),
    /// The whole source's analysis stops: its budget is spent or it was cancelled.
    Stopped(Error),
}
impl<T: Into<ProfileFailure>> From<T> for NoProfile {
    fn from(reason: T) -> Self {
        Self::Unsupported(reason.into())
    }
}
/// What a `$ref` in an Operation Object is, by the reference it holds.
pub(crate) fn operation_reference(reference: &Value) -> Message {
    match reference.as_str() {
        Some(spelling) => message!(
            "The Operation Object holds \"$ref\": {:?}, which OpenAPI does not define there.",
            crate::needs::display_uri(spelling)
        ),
        None => {
            "The Operation Object holds a \"$ref\", which OpenAPI does not define there.".into()
        }
    }
}

fn profile(
    graph: &SourceGraph,
    operation: &Operation,
    path_item: Option<&[Value]>,
    servers: &mut crate::server::Lists,
    budget: &mut usize,
    stop: Stop<'_>,
) -> Result<Profile, NoProfile> {
    let (kind, document) = (graph.kind, &graph.document);
    let (key_path, key_query) = dynamic_openapi_client::inspect::path_components(operation.path());
    // Fragments are discarded before expansion. Only the path and query need balanced
    // expressions (OA31-031, OA31-091).
    let mut expression = false;
    for byte in operation.path().bytes() {
        match byte {
            b'#' if !expression => break,
            b'{' if !expression => expression = true,
            b'}' if expression => expression = false,
            b'{' | b'}' => return Err("path-key-unusable".into()),
            _ => {}
        }
    }
    if expression {
        return Err("path-key-unusable".into());
    }
    if kind == Kind::OpenApi32 {
        let cause = if key_path.contains("//") {
            Some("an empty path segment".into())
        } else {
            let mut seen = BTreeSet::new();
            template_names(key_path)
                .into_iter()
                .chain(template_names(key_query))
                .find(|name| !seen.insert(*name))
                .map(|name| message!("the repeated expression {:?}", name))
        };
        if let Some(cause) = cause {
            return Err(ProfileFailure {
                rule: Some("OA32-024"),
                remedy: Some(Box::new(Remedy::description(format!(
                    "/paths/{}",
                    crate::request::pointer_token(operation.path())
                )))),
                ..ProfileFailure::said(
                    "path-key-unusable",
                    message!(
                        "The Paths key {:?} contains {} (OA32-024).",
                        operation.path(),
                        cause
                    ),
                )
            }
            .into());
        }
    }
    if operation.path().contains('\\')
        || key_path.split('/').any(|segment| {
            matches!(
                segment.to_ascii_lowercase().replace("%2e", ".").as_str(),
                "." | ".."
            )
        })
    {
        return Err(changed_path(operation.path()).into());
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
            | Method::Trace
            | Method::Query
            | Method::Extension(_)
    ) {
        return Err("unqualified-method".into());
    }
    if operation.method().as_str() == "CONNECT" {
        return Err("additional-method-excluded".into());
    }
    if matches!(operation.method(), Method::Extension(_)) && kind != Kind::OpenApi32 {
        return Err("unqualified-method".into());
    }
    let (d, missing_scheme) = match operation.describe_for_security_selection(stop.cancellation) {
        Ok(d) => d,
        Err(diagnostic) => {
            if let Some(error) = stopped(&diagnostic, "description-limit") {
                return Err(NoProfile::Stopped(error));
            }
            if let Some(security) = operation
                .value()
                .get("security")
                .or_else(|| document.root().get("security"))
                && security.kind() != ValueKind::Array
            {
                let received = match security.kind() {
                    ValueKind::Null => "null",
                    ValueKind::Boolean => "a boolean",
                    ValueKind::Number => "a number",
                    ValueKind::String => "a string",
                    ValueKind::Object => "an object",
                    ValueKind::Array => unreachable!("checked above"),
                };
                let pointer = security.location().pointer;
                return Err(ProfileFailure::explained(
                    "security-declaration-unusable",
                    message!(
                        "The effective security declaration at {:?} is {}, not an array of Security Requirement Objects (OA31-096, OA31-023).",
                        &pointer,
                        Message::from(received)
                    ),
                    Remedy::description(pointer),
                ));
            }
            if let Some((entry, what)) = graph.unread_declaration(operation) {
                return Err(ProfileFailure {
                    class: Some(crate::RefusalClass::NotSupported),
                    remedy: Some(Box::new(Remedy::implementation("the referenced declaration"))),
                    ..ProfileFailure::said(
                        "operation-description-unavailable",
                        message!(
                            "The {} at {:?} is a reference to an object that this implementation did not read as a {}.",
                            Message::from(what),
                            entry.location().pointer,
                            Message::from(what)
                        ),
                    )
                }
                .into());
            }
            // Lists and declarations a kind rule makes unusable are refused by the client
            // (OA31-023, OA31-029, OA31-031); any other description it refuses is this
            // implementation's to report.
            if let Some(defect) =
                parameter_defect(document, operation, stop.control).map_err(NoProfile::Stopped)?
            {
                return Err(defect.into());
            }
            return Err(match response_defect(document, operation, &diagnostic) {
                Some(said) => {
                    ProfileFailure::said("response-declaration-unusable", said.into()).into()
                }
                None => ProfileFailure {
                    class: declaration_class(&diagnostic),
                    .."operation-description-unavailable".into()
                }
                .into(),
            });
        }
    };
    if kind == Kind::OpenApi32
        && let Some(failure) = undetermined_scheme(document, &d)
    {
        return Err(failure);
    }
    // The kinds ignore the field (OA31-023). Where nothing else describes the call, its author
    // meant what the reference points to, and a request without that is not the one described.
    // A refusal before sending is always allowed (OA31-006).
    if let Some(reference) = operation.value().get("$ref")
        && (["parameters", "requestBody", "responses"].iter())
            .all(|field| operation.value().get(field).is_none())
    {
        return Err(ProfileFailure {
            class: Some(crate::RefusalClass::NotSupported),
            remedy: Some(Box::new(Remedy::description(reference.location().pointer))),
            ..ProfileFailure::said(
                "operation-description-unavailable",
                message!(
                    "{} It declares no parameters, request body or responses beside it, so this implementation does not call it (OA31-006).",
                    operation_reference(&reference)
                ),
            )
        }
        .into());
    }
    // A template expression no path parameter corresponds to makes the target unusable
    // (OA31-031); the client describes such a target, and refuses every request built for it.
    if let Some(said) = unmatched_template(operation.path(), &d.parameters) {
        return Err(ProfileFailure::said(TEMPLATE_UNMATCHED, said).into());
    }
    let security_failure = missing_scheme.map(|diagnostic| ProfileFailure {
        remedy: diagnostic.resource_need().and_then(|n| n.requested_uri())
            .map(|uri| Box::new(Remedy::resource(crate::needs::without_userinfo(uri)))),
        class: Some(crate::RefusalClass::Unusable),
        ..ProfileFailure::said("operation-description-unavailable",
            "A security scheme needs an unavailable resource. Supply the missing security declaration.".into())
    });
    let form = (kind == Kind::Swagger20)
        .then(|| crate::form::swagger::FormData::read(document, operation))
        .flatten();
    if kind == Kind::Swagger20 {
        // The client refuses a collectionFormat Swagger 2.0 does not define, and multi outside
        // a query.
        let fields = form.iter().flat_map(|form| &form.fields);
        let raw = (d.parameters.iter().map(|param| param.resolved().target))
            .chain(fields.map(|field| field.declaration.clone()));
        for raw in raw {
            let text = |key: &str| {
                let text = raw.get(key).and_then(|v| v.as_str().map(str::to_owned));
                text.unwrap_or_default()
            };
            let location = text("in");
            if let Some(cause) = swagger_parameter_defect(&raw, &location) {
                return Err(ProfileFailure::explained(
                    DECLARATION_UNUSABLE,
                    message!(
                        "The {} parameter {:?} {}.",
                        Message::word(&location),
                        text("name"),
                        cause
                    ),
                    Remedy::description(raw.location().pointer),
                ));
            }
        }
    }
    let security = alternatives(&d, graph);
    let analyzed_servers = if kind == Kind::Swagger20 {
        servers.swagger(document, operation, budget, stop.control, stop.cancellation)
    } else {
        servers.effective(document, operation, path_item, budget, stop.control)
    }
    .map_err(NoProfile::Stopped)?;
    let (servers, server_failure, missing_swagger_base) = match analyzed_servers {
        Ok(None) => (Arc::from([]), None, true),
        Ok(Some(servers)) => (servers, None, false),
        Err(failure) if failure.code == crate::server::URL_UNUSABLE => {
            (Arc::from([]), Some(failure), false)
        }
        Err(failure) => return Err(NoProfile::Unsupported(failure)),
    };
    let mut parameters: BTreeMap<&'static str, BTreeMap<String, bool>> = BTreeMap::new();
    let mut header_names = BTreeMap::new();
    let mut parameter_repairs = BTreeMap::new();
    let trace = operation.method() == Method::Trace;
    let mut unsendable = BTreeMap::new();
    let mut unsent = |at: (&'static str, String), why: Unsent| {
        unsendable.entry(at).or_insert(why);
    };
    let mut content = BTreeMap::new();
    let mut path_styles = BTreeMap::new();
    let mut query_styles = BTreeMap::new();
    let mut swagger_arrays = BTreeMap::new();
    let mut empty_refused = BTreeSet::new();
    let mut raw_cookies = BTreeSet::new();
    let mut query_formats = crate::formats::Choices::new();
    let mut whole_query = None;
    let mut whole_query_formats = crate::formats::Choices::new();
    let mut unavailable = BTreeMap::new();
    let mut shared_keys = BTreeMap::new();
    let mut fixed_keys = BTreeSet::new();
    let mut content_type = None;
    let mut fills_accept = false;
    let mut empty_literal = None;
    for param in d.parameters.iter() {
        let location = crate::projection::place(param.location());
        let compared = if location == "header" {
            param.name().to_ascii_lowercase()
        } else {
            param.name().to_owned()
        };
        if param.supplied_by_key()
            || matches!(
                param.unsupported_reason(),
                Some(DiagnosticReason::IgnoredHeaderParameter)
            )
        {
            let why = if param.supplied_by_key() {
                if kind == Kind::Swagger20
                    && literal_pairs(key_query)
                        .any(|(name, value)| name == param.name() && value.is_empty())
                    && !allows_empty(&param.resolved().target)
                {
                    empty_literal = Some(param.name().to_owned());
                }
                fixed_keys.extend(param.api_keys.iter().cloned());
                "the Paths key already supplies it (OA31-091)"
            } else {
                "OpenAPI ignores that header parameter (OA31-032)"
            };
            unavailable.insert((location, compared), why);
            continue;
        }
        if !param.api_keys.is_empty() {
            shared_keys.insert((location, compared.clone()), param.api_keys.clone());
        }
        let raw = param.resolved().target;
        // The client's effective list already applies the Operation's header over the Path
        // Item's whatever its case.
        let typed = kind == Kind::Swagger20
            && location == "header"
            && compared == crate::content_type::FIELD;
        if typed {
            let consumes = consumes(document, operation).map(|list| list.location().pointer);
            content_type = Some(crate::content_type::Declared::read(
                param.name(),
                raw.clone(),
                consumes,
                param.required(),
            ));
        }
        // A Swagger 2.0 array is written under its `collectionFormat` alone. Swagger 2.0
        // defines no `style`, `explode`, `allowReserved` or `content`, and the client reads
        // none of them for it, so the profile reads them only for other parameters.
        let array =
            kind == Kind::Swagger20 && raw.get("type").is_some_and(|v| v.as_str() == Some("array"));
        if array {
            let format = SwaggerArray::read(&raw).ok_or(DECLARATION_UNUSABLE)?;
            swagger_arrays.insert((location, compared.clone()), format);
        }
        let styling = |key: &str| raw.get(key).filter(|_| !array);
        if kind == Kind::Swagger20 && location == "query" && !allows_empty(&raw) {
            empty_refused.insert((location, param.name().to_owned()));
        }
        // The styles OAS defines for the location; `simple` and `form` are the defaults.
        let style = styling("style")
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
        let raw_cookie =
            kind == Kind::OpenApi32 && location == "cookie" && style.as_deref() == Some("cookie");
        if raw_cookie {
            raw_cookies.insert(param.name().to_owned());
        }
        let styled = style.as_deref().is_some_and(|style| match location {
            "path" => matches!(style, "simple" | "label" | "matrix"),
            "query" => matches!(
                style,
                "form" | "spaceDelimited" | "pipeDelimited" | "deepObject"
            ),
            "cookie" => style == "form" || raw_cookie,
            _ => style == "simple",
        });
        // The request itself supplies a required one of these headers (OA31-104).
        let supplied = location == "header"
            && matches!(compared.as_str(), "accept-encoding" | "content-length");
        // The type of the content fills a `Content-Type` parameter, so a call lacks a required
        // one only where it sends none (OA20-031).
        // The kind's own `Accept` fills a required Swagger 2.0 parameter of that name that has
        // no value (OA20-032), unless it is an API key, whose credential does.
        let accepts = kind == Kind::Swagger20
            && location == "header"
            && compared == "accept"
            && param.required()
            && param.api_keys.is_empty();
        fills_accept |= accepts;
        let required =
            param.required() && !supplied && !accepts && !(typed && d.request_body.is_some());
        // Header names compare ignoring ASCII case. An optional header may be omitted.
        let name = if location == "header" {
            let lower = param.name().to_ascii_lowercase();
            if let Some(why) = header_rule(&lower, required) {
                let pointer = raw.location().pointer;
                return Err(ProfileFailure::unsent(
                    "header-parameter-unusable",
                    why,
                    why.class,
                    message!(
                        "The required header parameter {:?} cannot be sent: ",
                        param.name()
                    ),
                    if why == UNSENT_HEADER_TOKEN {
                        format!("{pointer}/name")
                    } else {
                        pointer
                    },
                ));
            }
            if lower != param.name() {
                header_names.insert(lower.clone(), param.name().to_owned());
            }
            if supplied {
                unsent(("header", lower.clone()), UNSENT_OWN_HEADER);
            } else if unsendable_header(&lower) {
                unsent(("header", lower.clone()), UNSENT_HEADER_FIELD);
            } else if !token(&lower) {
                unsent(("header", lower.clone()), UNSENT_HEADER_TOKEN);
                parameter_repairs.insert(
                    ("header", lower.clone()),
                    format!("{}/name", raw.location().pointer),
                );
            }
            lower
        } else {
            // A cookie pair carries its declared name unchanged, which must be a token.
            if location == "cookie" && !token(param.name()) {
                if kind == Kind::OpenApi32 {
                    return Err(ProfileFailure::explained(
                        DECLARATION_UNUSABLE,
                        message!(
                            "The declared cookie name {:?} is not a token (OA32-015).",
                            param.name()
                        ),
                        Remedy::description(format!("{}/name", raw.location().pointer)),
                    ));
                }
                if param.required() {
                    return Err("cookie-parameter-unusable".into());
                }
                unsent(("cookie", param.name().to_owned()), UNSENT_COOKIE_TOKEN);
            }
            param.name().to_owned()
        };
        if matches!(
            param.unsupported_reason(),
            Some(DiagnosticReason::MissingParameterValueDescription)
        ) {
            let why = match kind {
                Kind::Swagger20 => UNSENT_TYPE,
                _ => UNSENT_MISSING_DESCRIPTION,
            };
            unsent((location, name.clone()), why);
        }
        if trace && (matches!(location, "header" | "cookie") || !param.api_keys.is_empty()) {
            if required {
                return Err(ProfileFailure::explained(
                    TRACE_UNSENDABLE,
                    message!(
                        "TRACE cannot send the required {} parameter {:?} (OA31-109).",
                        Message::word(location),
                        param.name()
                    ),
                    Remedy::description(raw.location().pointer),
                ));
            }
            unsent((location, name.clone()), UNSENT_TRACE);
        }
        if location == "query"
            && let Some(choice) = crate::formats::Choice::read(param.array_formats)
        {
            query_formats.insert(name.clone(), choice);
        }
        let form_query = location == "querystring"
            && raw
                .get("content")
                .and_then(|c| {
                    c.members()?
                        .next()
                        .and_then(|(key, _)| crate::media::Media::parse(key))
                })
                .is_some_and(|m| m.is("application", "x-www-form-urlencoded"));
        if form_query {
            let media = raw
                .get("content")
                .and_then(|c| c.members()?.next().map(|(_, v)| v))
                .ok_or(DECLARATION_UNUSABLE)?;
            let media = resolved(document, &media, ReferenceKind::MediaType)
                .map_err(|_| DECLARATION_UNUSABLE)?;
            let form = crate::form::WholeQuery {
                schema: media.get("schema"),
                encoding: media.get("encoding"),
            };
            if form.encoding.is_some()
                && (media.get("prefixEncoding").is_some() || media.get("itemEncoding").is_some())
            {
                return Err(ProfileFailure::explained(DECLARATION_UNUSABLE,
                    "The whole query declares both named and positional Encoding Objects (OA32-026).".into(),
                    Remedy::description(media.location().pointer)));
            }
            if let Some((message, remedy)) = crate::form::malformed_content_type(form.view(), false)
            {
                return Err(ProfileFailure::explained(
                    DECLARATION_UNUSABLE,
                    message,
                    remedy,
                ));
            }
            let properties = form.schema.as_ref().and_then(|s| s.get("properties"));
            let encodings = &form.encoding;
            for (name, schemes) in &param.form_keys {
                shared_keys.insert(("querystring", name.clone()), schemes.clone());
                if let Some(e) = encodings.as_ref().and_then(|map| map.get(name)) {
                    let style = e.get("style");
                    let explode = e.get("explode");
                    if style.is_some() || explode.is_some() || e.get("allowReserved").is_some() {
                        let settings = QueryStyle::read(
                            style.as_ref().and_then(Value::as_str),
                            explode.and_then(|v| v.as_bool()),
                            false,
                        );
                        query_styles.insert(name.clone(), settings);
                    }
                }
            }
            for (field, _) in properties
                .iter()
                .chain(encodings)
                .filter_map(|m| m.members())
                .flatten()
            {
                if !whole_query_formats.contains_key(field)
                    && let Ok(formats) = operation.querystring_array_formats(param.name(), field)
                    && let Some(choice) = crate::formats::Choice::read(formats)
                {
                    whole_query_formats.insert(field.to_owned(), choice);
                }
            }
            whole_query = Some(form);
        } else if let Some(declared) = styling("content") {
            if kind == Kind::OpenApi32
                && location == "header"
                && param.name().eq_ignore_ascii_case("link")
                && declared.members().into_iter().flatten().any(|(k, _)| {
                    crate::media::Media::parse(k)
                        .is_some_and(|m| m.is("application", "linkset+json"))
                })
            {
                return Err(ProfileFailure::explained(
                    DECLARATION_UNUSABLE,
                    "The Link header parameter cannot use application/linkset+json (OA32-032)."
                        .into(),
                    Remedy::description(raw.location().pointer),
                ));
            }
            let representation = representation(&declared, kind, location)
                .ok_or_else(|| content_unwritten(location, param.name(), &declared))?;
            match representation {
                Ok(representation) => {
                    content.insert((location, name.clone()), Some(representation));
                }
                // A form media type, or text in a charset other than UTF-8 or US-ASCII,
                // cannot be sent. An optional parameter can be omitted.
                Err(why) if param.required() => {
                    let is_structured_form = location != "querystring"
                        && declared.members().into_iter().flatten().any(|(k, _)| {
                            crate::media::Media::parse(k).is_some_and(|m| {
                                m.is("application", "x-www-form-urlencoded")
                                    || m.is("multipart", "form-data")
                            })
                        });
                    let class = if kind == Kind::OpenApi32 && is_structured_form {
                        crate::RefusalClass::Excluded
                    } else {
                        why.class
                    };
                    return Err(ProfileFailure::unsent(
                        "content-parameter-unusable",
                        why,
                        class,
                        message!(
                            "The required {} parameter {:?} cannot be sent because ",
                            Message::word(location),
                            param.name()
                        ),
                        raw.location().pointer,
                    ));
                }
                Err(why) => {
                    content.insert((location, name.clone()), None);
                    unsent((location, name.clone()), why);
                }
            }
        } else if !styled {
            let mut message = message!(
                "The {} parameter {:?} declares ",
                Message::word(location),
                param.name()
            );
            message = match style.as_deref() {
                Some(style) => message
                    .fixed("style ")
                    .value(crate::stop::quoted(style))
                    .fixed(", which is undefined for that parameter location (OA31-023)."),
                None => message.fixed("a style that is not a string (OA31-023)."),
            };
            return Err(ProfileFailure::explained(
                DECLARATION_UNUSABLE,
                message,
                Remedy::description(format!("{}/style", raw.location().pointer)),
            ));
        }
        let explode = styling("explode").and_then(|v| v.as_bool());
        // `allowReserved` applies to query parameters only (OA31-065); elsewhere it changes
        // nothing.
        if location == "query" && styling("content").is_none() {
            let reserved = styling("allowReserved").is_some_and(|v| v.as_bool() == Some(true));
            let query = QueryStyle::read(style.as_deref(), explode, reserved);
            if query.style == QueryKind::DeepObject && name.contains(['[', ']']) {
                if param.required() {
                    return Err("parameter-name-unusable".into());
                }
                unsent(("query", name.clone()), UNSENT_BRACKET);
            }
            query_styles.insert(name.clone(), query);
        }
        if location == "path"
            && styling("content").is_none()
            && template_names(key_path).contains(&name.as_str())
        {
            let segment = key_path.split('/').any(|segment| {
                segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) == Some(name.as_str())
            });
            let style = match style.as_deref() {
                Some("label") => Style::Label,
                Some("matrix") => Style::Matrix,
                _ => Style::Simple,
            };
            let explode = explode.unwrap_or(false);
            let style = PathStyle {
                style,
                explode,
                segment,
            };
            path_styles.insert(name.clone(), style);
        }
        if location == "cookie"
            && param.required()
            && content
                .get(&(location, name.clone()))
                .is_some_and(ParameterContent::json)
        {
            parameter_repairs.insert(
                (location, name.clone()),
                format!("{}/content", raw.location().pointer),
            );
        }
        let declared = parameters.entry(location).or_default();
        declared.insert(name, required);
    }
    for field in form.iter().flat_map(|form| &form.fields) {
        let slot = (FORM_DATA, field.name.clone());
        let declared = field.declaration.get("type");
        match declared.as_ref().and_then(Value::as_str) {
            Some("array") => {
                let format = SwaggerArray::read(&field.declaration).ok_or(DECLARATION_UNUSABLE)?;
                swagger_arrays.insert(slot.clone(), format);
            }
            Some("string" | "number" | "integer" | "boolean" | "file") => {}
            _ => {
                unsendable.insert(slot.clone(), UNSENT_TYPE);
            }
        }
        if !allows_empty(&field.declaration) {
            empty_refused.insert(slot);
        }
        (parameters.entry(FORM_DATA).or_default()).insert(field.name.clone(), field.required);
    }
    if let Some(code) = unusable(&security) {
        if let Some(failure) = security_failure {
            return Err(failure.into());
        }
        // No alternative is usable at this destination, including when all need a
        // certificate this host lacks (OA31-100, Q121 and Q176). A `type` this implementation
        // does not know, or an object it did not read, is its own limit.
        let (said, remedy) = unusable_security(&d, &security);
        let unknown = security.iter().any(|(alternative, defects)| {
            !alternative.defective
                && defects
                    .iter()
                    .any(|d| matches!(d, Defect::UnknownType(..) | Defect::Unread(..)))
        });
        return Err(ProfileFailure {
            class: Some(if unknown {
                crate::RefusalClass::NotSupported
            } else {
                crate::RefusalClass::Unusable
            }),
            remedy: (code != "security-unimplemented").then(|| Box::new(remedy)),
            ..ProfileFailure::with(code, said)
        }
        .into());
    }
    let security: Vec<_> = security
        .into_iter()
        .map(|(mut alternative, defects)| {
            alternative.defective |= alternative.unimplemented;
            alternative.defects = defects;
            alternative
        })
        .collect();
    // OAS 3.0.4 makes consumers ignore the request body where HTTP leaves request content
    // vague, and RFC 9110 gives OPTIONS and TRACE content no use (OA30-013): such a target
    // has no Request Body Object, whatever its Operation Object declares.
    let request_body = d
        .request_body
        .as_ref()
        .filter(|_| form.is_none())
        .filter(|_| {
            kind != Kind::OpenApi30
                || !matches!(
                    operation.method(),
                    Method::Get | Method::Head | Method::Delete | Method::Options | Method::Trace
                )
        });
    if trace {
        if let Some(body) = request_body.filter(|body| body.required) {
            return Err(ProfileFailure::explained(
                TRACE_UNSENDABLE,
                "TRACE cannot send the required request body (OA31-109).".into(),
                Remedy::description(body.declaration.target.location().pointer),
            ));
        }
        if !security.is_empty()
            && security
                .iter()
                .all(|alternative| !alternative.schemes.is_empty())
        {
            return Err(ProfileFailure::explained(
                TRACE_UNSENDABLE,
                "TRACE cannot send the credentials every security alternative requires (OA31-109)."
                    .into(),
                Remedy::description(format!("{}/security", operation.value().location().pointer)),
            ));
        }
    }
    let query = operation.method() == Method::Query;
    if query && request_body.is_none() {
        return Err(QUERY_BODY_EXCLUDED.into());
    }
    // Report a malformed binding as unusable before reporting a request
    // that cannot be sent.
    let empty_literal = empty_literal.map(|name| ProfileFailure {
        class: Some(crate::RefusalClass::CannotBeSent),
        rule: Some("OA20-024"),
        remedy: Some(Box::new(Remedy::description(format!(
            "/paths/{}",
            crate::request::pointer_token(operation.path())
        )))),
        ..ProfileFailure::said(
            "parameter-value-unsendable",
            message!(
                "The Paths key {:?} gives the query parameter {:?} an empty value, which its declaration admits only with allowEmptyValue: true (Swagger 2.0 §6.4.9, OA20-024).",
                operation.path(),
                name
            ),
        )
    });
    let reader = crate::form_schema::Reader {
        document,
        limits: stop.limits,
        control: stop.control,
        cancellation: stop.cancellation,
        openapi32: kind == Kind::OpenApi32,
        openapi30: kind == Kind::OpenApi30,
    };
    let body = request_body
        .map(|body| crate::media::RequestMedia::declared(operation, body, query, &reader, budget))
        .transpose()
        .map_err(NoProfile::Stopped)?
        .transpose()?;
    let responses = crate::media::ResponseMedia::read(&d, document, kind, operation)
        .map_err(|said| ProfileFailure::said("response-media-key-unusable", said))?;
    if let Some(failure) = empty_literal {
        return Err(failure.into());
    }
    let distinct = crate::security::distinct(&security);
    Ok(Profile {
        kind,
        trace,
        distinct,
        security_failure,
        security,
        body_required: query || request_body.is_some_and(|b| b.required),
        body,
        responses,
        servers,
        missing_swagger_base,
        server_failure,
        parameters,
        header_names,
        parameter_repairs,
        unsendable,
        content,
        path_styles,
        query_styles,
        swagger_arrays,
        empty_refused,
        form,
        content_type,
        fills_accept,
        unavailable,
        shared_keys,
        fixed_keys,
        raw_cookies,
        query_formats,
        whole_query,
        whole_query_formats,
    })
}
/// How a `content` parameter's one media type represents its value, or why the kinds say it
/// cannot be sent: a form media type, whose representation holds its own encoding
/// (OA31-063), or text in a charset other than UTF-8 or US-ASCII (OA31-074). The ranges
/// `*/*` and `text/*` are read as `text/plain` (OA31-063), and a whole query's
/// `application/jsonpath` as text (OA32-014). In a query the client form-serializes the
/// name with the value, one pair in one spelling, as the kinds do (R3-6). `None` for a key
/// that this implementation does not read as a media type.
pub(crate) fn representation(
    declared: &dynamic_openapi_client::exact::Value,
    kind: Kind,
    location: &str,
) -> Option<Result<ParameterContent, Unsent>> {
    use crate::media::Row;
    let mut keys = declared.members()?;
    let (Some((key, _)), None) = (keys.next(), keys.next()) else {
        return None;
    };
    let media = crate::media::Media::parse(key)?;
    let content = |representation, written| {
        Some(Ok(ParameterContent {
            representation,
            written,
        }))
    };
    if media.text_range() {
        return content(Representation::Text { charset: None }, true);
    }
    if !media.concrete() {
        return None;
    }
    let (whole, edition32) = (location == "querystring", kind == Kind::OpenApi32);
    let charset = media.parameter("charset");
    // The client writes JSON, plain text and a linkset only where the type names no other charset.
    let plain = charset.is_none_or(|c| c == "utf-8");
    let named = match charset {
        None => Ok(None),
        Some("utf-8") => Ok(Some("utf-8")),
        Some("us-ascii") => Ok(Some("us-ascii")),
        Some(_) => Err(UNSENT_CHARSET),
    };
    let text = |written| match named {
        Ok(charset) => content(Representation::Text { charset }, written),
        Err(why) => Some(Err(why)),
    };
    if edition32 && let Some(framing) = crate::sequence::Framing::of(&media) {
        return match named {
            Ok(charset) => content(Representation::Sequence { framing, charset }, false),
            Err(why) => Some(Err(why)),
        };
    }
    match media.row() {
        Row::Json => content(Representation::Json, plain),
        Row::Multipart if whole => Some(Err(UNSENT_MULTIPART_QUERY)),
        Row::Form | Row::Multipart => Some(Err(UNSENT_FORM_CONTENT)),
        _ if edition32 && media.is("application", "linkset") => match location {
            "header" if plain => content(Representation::Linkset, true),
            "header" => text(false),
            _ => Some(Err(UNSENT_LINKSET)),
        },
        Row::Text => text(plain && media.is("text", "plain")),
        Row::Other if whole && media.is("application", "jsonpath") => text(false),
        Row::Other => content(Representation::Base64, false),
    }
}
impl ParameterContent {
    /// Whether a parameter's content is JSON.
    pub fn json(content: &Option<Self>) -> bool {
        content.is_some_and(|c| c.representation == Representation::Json)
    }
}
/// The rule that makes a header parameter of this name, in lowercase, make its target
/// unusable when required: a field a header parameter cannot be sent as (OA31-108), or a
/// name that is not a token (OA31-071).
fn header_rule(lower: &str, required: bool) -> Option<Unsent> {
    if !required {
        None
    } else if unsendable_header(lower) {
        Some(Unsent {
            class: crate::RefusalClass::Unusable,
            ..UNSENT_HEADER_FIELD
        })
    } else if !token(lower) {
        Some(UNSENT_HEADER_TOKEN)
    } else {
        None
    }
}

/// What makes a security alternative unusable (OA31-098), as a report names it: the scheme,
/// or the field a credential goes in, each as the document declares it.
pub(crate) enum Defect {
    /// An `http` scheme other than `basic` and `bearer`, which the kinds exclude
    /// (OA31-132).
    Excluded(String, String),
    /// A `mutualTLS` scheme, for which this implementation holds no client certificate.
    Certificate(String),
    /// A `mutualTLS` scheme under OpenAPI 3.0, which OAS 3.0.4 does not define, so it is
    /// malformed (OA30-024, OA31-023).
    Undefined30(String),
    /// A name no security scheme of the entry document answers to.
    Undefined(String),
    /// A scheme whose reference leads to a document that was not supplied (OA31-014).
    Unavailable(String),
    /// An API key in a place Swagger 2.0 does not define for one: the scheme and the place.
    KeyPlace(String, String),
    /// A scheme that lacks what a request needs of it.
    Malformed(Malformed),
    /// An OpenAPI 3.2 scheme of a `type` this implementation does not know, and where it is named.
    UnknownType(String, String),
    /// A reference to an object that nothing gave a kind, and where it is named. The host gave no
    /// layout for the file that holds it, or `result_bytes` ran out.
    Unread(String, String),
    /// An API key whose name is not a token.
    KeyName(String),
    /// A query name need not be an HTTP token in OpenAPI. OA31-098 requires one.
    QueryKeyName(String),
    /// A header API key with a name that is not a token: the scheme and its name.
    KeyHeaderName(String, String),
    /// A header API key at a field an API key cannot use: the scheme and the field.
    KeyHeader(String, String),
    /// Two credentials at one name of a location: the location and the name.
    Shared(&'static str, String),
    QueryOccupied(String, String),
}
#[derive(Clone, Debug)]
enum SchemeFault {
    /// It has no valid member of one of these names.
    Lacks(Vec<&'static str>),
    /// It is a reference that cannot be resolved.
    Reference,
    /// In OpenAPI 3.2, its name in the requirement names no scheme and is itself the reference.
    Name,
}
/// A security scheme without a member the kinds read, or with one of no meaning to them. What
/// the member holds instead is never said, since it can be a misplaced secret.
#[derive(Clone, Debug)]
pub(crate) struct Malformed {
    scheme: String,
    fault: SchemeFault,
    /// Where the entry document names the scheme.
    pub pointer: String,
}
impl Malformed {
    fn read(
        requirement: &dynamic_openapi_client::inspect::SecurityRequirement,
        swagger: bool,
    ) -> Self {
        use dynamic_openapi_client::inspect::SecurityScheme;
        let declared = &requirement.declaration.target;
        let text = |key: &str| Some(declared.get(key)?.as_str()?.to_owned());
        // The client keeps such a reference as its own target. In OpenAPI 3.2 it can also be the
        // name in the requirement, which is no object.
        let reference = requirement.declaration.authored.get("$ref").is_some();
        let unresolved = declared.get("$ref").is_some()
            || reference && declared.kind() != ValueKind::Object
            || matches!(&requirement.scheme, SecurityScheme::Malformed { error }
                if error.code() != Code::InvalidDeclaration);
        let fault = match text("type").as_deref() {
            _ if unresolved && reference => SchemeFault::Reference,
            _ if unresolved => SchemeFault::Name,
            Some("apiKey") => {
                let place = text("in");
                let known = match place.as_deref() {
                    Some("query" | "header") => true,
                    Some("cookie") => !swagger,
                    _ => false,
                };
                let lacking = [("name", text("name").is_none()), ("in", !known)]
                    .into_iter()
                    .filter_map(|(key, lacks)| lacks.then_some(key));
                SchemeFault::Lacks(lacking.collect())
            }
            Some("http") if !swagger => SchemeFault::Lacks(vec!["scheme"]),
            _ => SchemeFault::Lacks(vec!["type"]),
        };
        Self {
            scheme: requirement.name.clone(),
            fault,
            pointer: requirement.declaration.authored.location().pointer,
        }
    }
}
impl Defect {
    /// What a report says of it.
    pub(crate) fn phrase(&self) -> Message {
        use crate::needs::display_uri;
        match self {
            Self::Excluded(scheme, value) => message!(
                "{:?} declares the http scheme {:?}, which the kind excludes (OA31-132)",
                display_uri(scheme),
                value
            ),
            Self::Certificate(scheme) => message!(
                "{:?} is a mutualTLS scheme, which needs a client certificate this implementation does not hold (OA31-098)",
                display_uri(scheme)
            ),
            Self::Undefined30(scheme) => message!(
                "{:?} is a mutualTLS scheme, which OpenAPI 3.0 does not define (OA30-024, OA31-023)",
                display_uri(scheme)
            ),
            Self::Undefined(name) => message!(
                "{:?} names no security scheme the document declares (OA31-022)",
                display_uri(name)
            ),
            Self::Unavailable(name) => message!(
                "{:?} names a security scheme in a document that is not supplied (OA31-014)",
                display_uri(name)
            ),
            Self::KeyPlace(scheme, place) => message!(
                "the API key {:?} is in {:?}, and Swagger 2.0 defines only query and header (OA20-037)",
                display_uri(scheme),
                place
            ),
            Self::Malformed(Malformed { scheme, fault, .. }) => match fault {
                SchemeFault::Lacks(lacking) => message!(
                    "the security scheme {:?} has no valid {} (OA31-023)",
                    display_uri(scheme),
                    Message::join(lacking.iter().map(|key| message!("{:?}", *key)), " or ")
                ),
                SchemeFault::Reference => message!(
                    "the security scheme {:?} is a reference that cannot be resolved to a security scheme (OA31-023)",
                    display_uri(scheme)
                ),
                SchemeFault::Name => message!(
                    "{:?} names no security scheme the document declares, and cannot be resolved as a reference (OA32-022, OA31-023)",
                    display_uri(scheme)
                ),
            },
            Self::UnknownType(scheme, _) => message!(
                "the security scheme {:?} has a type this implementation does not know",
                display_uri(scheme)
            ),
            Self::Unread(scheme, _) => message!(
                "the security scheme {:?} is a reference to an object that this implementation did not read as a security scheme",
                display_uri(scheme)
            ),
            Self::QueryKeyName(scheme) => message!(
                "the query API key {:?} declares a parameter name outside the HTTP token syntax required by OpenBindings rule OA31-098",
                display_uri(scheme)
            ),
            Self::KeyName(scheme) => {
                message!(
                    "the API key {:?} declares a name that is not a token",
                    display_uri(scheme)
                )
            }
            Self::KeyHeaderName(scheme, field) => message!(
                "the API key {:?} declares the header name {:?}, which is not a token (OA31-098)",
                display_uri(scheme),
                field
            ),
            Self::KeyHeader(scheme, field) => message!(
                "the API key {:?} goes in the header {:?}, which an API key cannot use (OA31-104, OA31-108, OA31-114)",
                display_uri(scheme),
                field
            ),
            Self::QueryOccupied(scheme, name) => message!(
                "the query API key {:?} cannot add {:?} to the query the Paths key supplies (OA31-098)",
                display_uri(scheme),
                name
            ),
            Self::Shared(location, name) => {
                message!(
                    "two of its credentials go in the {} {:?} (OA31-098)",
                    Message::word(location),
                    name
                )
            }
        }
    }
}

/// The refusal of a whole OpenAPI 3.2 target for one scheme of its security declaration whose
/// reference needs a base it lacks or is ambiguous (OA32-033). A login that may be the one meant
/// is then unknown, so no other alternative is used, not even one context names.
fn undetermined_scheme(
    document: &Document,
    d: &dynamic_openapi_client::inspect::NegotiationDescription,
) -> Option<NoProfile> {
    use dynamic_openapi_client::inspect::SecurityScheme;
    let requirements = d.security.iter().flat_map(|a| &a.requirements);
    requirements.into_iter().find_map(|requirement| {
        let SecurityScheme::Malformed { error } = &requirement.scheme else {
            return None;
        };
        let why = match error.code() {
            Code::IdentityCollision => "has more than one target (OA32-010)",
            Code::MissingResourceBase => "needs a base URI, and its document has none (OA32-009)",
            Code::MissingReference if leaves_private_base(document, requirement, error) => {
                "needs a base URI, and its document has none (OA32-009)"
            }
            _ => return None,
        };
        let authored = &requirement.declaration.authored;
        let what = if authored.get("$ref").is_some() {
            message!(
                "The reference of the security scheme {:?}",
                crate::needs::display_uri(&requirement.name)
            )
        } else {
            message!(
                "{:?} names no security scheme the document declares, and as a reference it",
                crate::needs::display_uri(&requirement.name)
            )
        };
        Some(NoProfile::Unsupported(ProfileFailure {
            rule: Some("OA32-033"),
            remedy: Some(Box::new(Remedy::description(authored.location().pointer))),
            ..ProfileFailure::said(
                "security-declaration-unusable",
                message!(
                    "{} {}. The call then uses no other login either (OA32-033).",
                    what,
                    Message::from(why)
                ),
            )
        }))
    })
}

/// Whether the relative reference that `error` finds no target for leads out of a document
/// without a base of its own. Its private base serves only references into itself (OA32-009), so
/// a place it lacks is an ordinary defect, and any other target needs the base it lacks.
fn leaves_private_base(
    document: &Document,
    requirement: &dynamic_openapi_client::inspect::SecurityRequirement,
    error: &Diagnostic,
) -> bool {
    use dynamic_openapi_client::uri::resolve;
    const PRIVATE: &str = "x:/";
    let leaves = || {
        let id = error.source_context()?.id;
        let resource = document
            .resources()
            .find(|resource| resource.root().source_context().id == id)?;
        if resource.description_base().is_some() {
            return None;
        }
        let root = resource.root();
        let at = root.pointer(&error.location()?.pointer).ok()?;
        // Either the text of a `$ref`, or the requirement whose name is the reference.
        let reference = at
            .as_str()
            .map_or_else(|| requirement.name.clone(), str::to_owned);
        let itself = root
            .get("$self")
            .and_then(|own| resolve(own.as_str()?, PRIVATE).ok())
            .unwrap_or_else(|| PRIVATE.to_owned());
        let target = resolve(&reference, &itself).ok()?;
        let file = |uri: &str| uri.split('#').next().map(str::to_owned);
        Some(target.starts_with(PRIVATE) && file(&target) != file(&itself))
    };
    leaves().unwrap_or(false)
}

/// The decoded pairs of a Paths key's query that hold no template expression.
fn literal_pairs(query: &str) -> impl Iterator<Item = (Cow<'_, str>, Cow<'_, str>)> {
    query
        .split('&')
        .filter(|pair| !pair.contains(['{', '}']))
        .flat_map(|pair| url::form_urlencoded::parse(pair.as_bytes()))
}

/// Whether a Swagger 2.0 declaration lets its parameter send an empty value: only the boolean
/// `allowEmptyValue: true` does (OA20-024).
fn allows_empty(declaration: &Value) -> bool {
    (declaration.get("allowEmptyValue")).is_some_and(|v| v.as_bool() == Some(true))
}

/// Each effective security alternative of the described operation `d`, with what makes it
/// unusable, empty when nothing does. A requirement's scope or role names never change the
/// request; an OAuth or OpenID Connect scheme's facts go to the challenge's `oauth2`
/// annotation, unless the scheme was declared outside the entry document, `entry`: its URLs
/// would choose where an application sends the user to sign in, and such a resource is
/// live input. Several such schemes one credential satisfies share facts ([`acquisition`]),
/// which carry none of an external scheme's URLs. A defect disables only the alternative that
/// has it.
fn alternatives(
    d: &dynamic_openapi_client::inspect::NegotiationDescription,
    graph: &SourceGraph,
) -> Vec<(crate::security::Alternative, Vec<Defect>)> {
    use crate::security::{Alternative, Family};
    use dynamic_openapi_client::inspect::SecurityScheme;
    let document = &graph.document;
    let (_, query) = dynamic_openapi_client::inspect::path_components(&d.path);
    let fixed: BTreeSet<_> = literal_pairs(query).map(|(n, _)| n.into_owned()).collect();
    let source_id = document.root().source_context().id;
    let v32 = document
        .version()
        .as_deref()
        .is_some_and(|v| v.starts_with("3.2."));
    let swagger = document.edition() == Ok(dynamic_openapi_client::inspect::Edition::Swagger20);
    // The description lists the names of schemes in unsupplied documents with the names no
    // scheme answers to. OpenAPI 3.2 reads an undeclared name as a reference, so there each
    // listed name leads to such a document. Elsewhere only a declared name does.
    let schemes = document
        .root()
        .get("components")
        .and_then(|components| components.get("securitySchemes"));
    let declared = |name: &str| v32 || schemes.as_ref().is_some_and(|s| s.get(name).is_some());
    let mut security = Vec::with_capacity(d.security.len());
    for a in &d.security {
        let mut alternative = Alternative {
            groups: a
                .credential_groups()
                .into_iter()
                .map(|g| g.into_iter().map(str::to_owned).collect())
                .collect(),
            ..Default::default()
        };
        let group_for: BTreeMap<_, _> = alternative
            .groups
            .iter()
            .enumerate()
            .flat_map(|(i, group)| group.iter().map(move |s| (s.clone(), i)))
            .collect();
        // Each credential's OAuth and OpenID Connect schemes, by group. Only they list scopes;
        // another scheme's are roles, never requested.
        let mut grants: Vec<Vec<Grant<'_>>> =
            alternative.groups.iter().map(|_| Vec::new()).collect();
        let mut occupied = BTreeMap::new();
        let mut defects = Vec::new();
        // A name no declared scheme answers to makes only its alternative unusable
        // (OA31-023, OA31-098). It stays among the alternative's names, so the alternative
        // is never the anonymous one, nor the same set as another.
        for name in &a.undefined_schemes {
            alternative.schemes.insert(name.clone(), Family::Undefined);
            defects.push(if declared(name) {
                Defect::Unavailable(name.clone())
            } else {
                Defect::Undefined(name.clone())
            });
        }
        for r in &a.requirements {
            alternative.deprecated |= v32
                && r.declaration
                    .target
                    .get("deprecated")
                    .and_then(|v| v.as_bool())
                    == Some(true);
            let declared_here = r.declaration.target.source_context().id == source_id;
            let grant = match &r.scheme {
                SecurityScheme::OAuth2 { flows, unreadable } => Some(Grant {
                    name: &r.name,
                    flows: declared_here.then_some(&flows[..]),
                    readable: unreadable.is_empty(),
                    metadata: None,
                    scopes: &r.scopes,
                }),
                SecurityScheme::OpenIdConnect { url } => Some(Grant {
                    name: &r.name,
                    flows: declared_here.then_some(&[][..]),
                    readable: url.is_ok(),
                    metadata: url.as_deref().ok(),
                    scopes: &r.scopes,
                }),
                _ => None,
            };
            if let Some(grant) = grant {
                match group_for.get(&r.name) {
                    Some(&group) => grants[group].push(grant),
                    None => grants.push(vec![grant]),
                }
            }
            let (family, location, name) = match &r.scheme {
                SecurityScheme::Bearer { .. }
                | SecurityScheme::OAuth2 { .. }
                | SecurityScheme::OpenIdConnect { .. } => {
                    (Family::Bearer, "header", "authorization")
                }
                SecurityScheme::Basic => (Family::Basic, "header", "authorization"),
                SecurityScheme::ApiKey { name, location } => {
                    let location = crate::projection::place(*location);
                    (Family::Key(location), location, name.as_str())
                }
                // An `http` scheme other than `basic` and `bearer` makes its alternative
                // unusable (OA31-098), a scheme the kinds exclude (OA31-132). The scheme's
                // own `type` decides: the client labels such a scheme `http:<scheme>` but
                // passes any other `type` it does not know through as written, which may
                // read the same.
                SecurityScheme::Unsupported { .. }
                    if !swagger
                        && r.declaration
                            .target
                            .get("type")
                            .is_some_and(|t| t.as_str() == Some("http")) =>
                {
                    alternative.defective = true;
                    alternative.excluded = true;
                    alternative.schemes.insert(r.name.clone(), Family::Excluded);
                    defects.push(Defect::Excluded(
                        r.name.clone(),
                        r.declaration
                            .target
                            .get("scheme")
                            .and_then(|v| v.as_str().map(str::to_owned))
                            .unwrap_or_default(),
                    ));
                    continue;
                }
                SecurityScheme::Unsupported { .. }
                    if r.declaration
                        .target
                        .get("type")
                        .is_some_and(|v| v.as_str() == Some("apiKey")) =>
                {
                    alternative.defective = true;
                    alternative
                        .schemes
                        .insert(r.name.clone(), Family::Undefined);
                    let target = &r.declaration.target;
                    let name = target
                        .get("name")
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default();
                    let place = target.get("in");
                    let place = place.as_ref().and_then(Value::as_str).unwrap_or_default();
                    let header = place == "header";
                    // The place another edition defines is said; any other text is not.
                    defects.push(if swagger && place == "cookie" {
                        Defect::KeyPlace(r.name.clone(), place.to_owned())
                    } else if swagger && !header && place != "query" {
                        Defect::Malformed(Malformed::read(r, swagger))
                    } else if header && token(&name) {
                        Defect::KeyHeader(r.name.clone(), name)
                    } else if header {
                        Defect::KeyHeaderName(r.name.clone(), name)
                    } else {
                        Defect::KeyName(r.name.clone())
                    });
                    continue;
                }
                // OAS 3.0.4 defines no `mutualTLS` scheme, so under the 3.0 kind one is
                // malformed, which makes only the alternatives naming it unusable (OA30-024,
                // OA31-023, OA31-098). The client passes it through as a type it does not
                // know; under 3.1 it describes such a scheme as `MutualTls`.
                SecurityScheme::Unsupported { .. }
                    if !swagger
                        && r.declaration
                            .target
                            .get("type")
                            .is_some_and(|t| t.as_str() == Some("mutualTLS")) =>
                {
                    alternative.defective = true;
                    alternative
                        .schemes
                        .insert(r.name.clone(), Family::Undefined);
                    defects.push(Defect::Undefined30(r.name.clone()));
                    continue;
                }
                // A `mutualTLS` scheme needs a client certificate the host presents, and
                // this implementation holds none, which makes its alternative unusable
                // (OA31-098).
                SecurityScheme::MutualTls => {
                    alternative.unimplemented = true;
                    alternative
                        .schemes
                        .insert(r.name.clone(), Family::Certificate);
                    defects.push(Defect::Certificate(r.name.clone()));
                    continue;
                }
                // Neither has a credential of a known form and place. A `type` that the edition
                // does not define is malformed (OA20-037, OA30-024, OA31-023), except that a
                // later 3.2 may define more.
                scheme => {
                    let unread = matches!(scheme, SecurityScheme::Malformed { error }
                        if error.code() == Code::ResourceLayoutRequired
                            || graph.left_unread(error, ReferenceKind::SecurityScheme));
                    let unknown = v32 && matches!(scheme, SecurityScheme::Unsupported { .. });
                    let known = !unread && !unknown;
                    alternative.defective |= known;
                    alternative.unimplemented |= !known;
                    alternative
                        .schemes
                        .insert(r.name.clone(), Family::Undefined);
                    let malformed = Malformed::read(r, swagger);
                    defects.push(if known {
                        Defect::Malformed(malformed)
                    } else if unread {
                        Defect::Unread(malformed.scheme, malformed.pointer)
                    } else {
                        Defect::UnknownType(malformed.scheme, malformed.pointer)
                    });
                    continue;
                }
            };
            // An API key whose name is not a token, a header API key at a field that cannot
            // be sent or that the kinds own, and two credentials at one name of a location,
            // make the alternative unusable. Header names compare ignoring case; query and
            // cookie names exactly.
            let compared = if location == "header" {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
            if matches!(family, Family::Key(_)) {
                if location == "query"
                    && fixed.contains(name)
                    && !d.parameters.iter().any(|p| {
                        p.location() == ParameterLocation::Query
                            && p.name() == name
                            && p.supplied_by_key()
                    })
                {
                    defects.push(Defect::QueryOccupied(r.name.clone(), name.into()));
                }
                if !token(name) {
                    defects.push(match location {
                        "header" => Defect::KeyHeaderName(r.name.clone(), name.to_owned()),
                        "query" => Defect::QueryKeyName(r.name.clone()),
                        _ => Defect::KeyName(r.name.clone()),
                    });
                } else if location == "header" && (unsendable_header(name) || owned_header(name)) {
                    defects.push(Defect::KeyHeader(r.name.clone(), name.to_owned()));
                }
            }
            let field = (location, compared);
            if let Some(previous) = occupied.insert(field, group_for.get(&r.name))
                && previous != group_for.get(&r.name)
            {
                defects.push(Defect::Shared(location, name.to_owned()));
            }
            let described = r.declaration.target.get("description");
            let extra = described
                .as_ref()
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty());
            let unreadable = match &r.scheme {
                SecurityScheme::OAuth2 { flows, unreadable } => {
                    Some((&unreadable[..], flows.is_empty()))
                }
                SecurityScheme::OpenIdConnect { url: Err(error) } => {
                    Some((std::slice::from_ref(error), true))
                }
                _ => None,
            };
            let broken = match unreadable {
                Some((unreadable, alone)) if !unreadable.is_empty() => {
                    let scheme = &r.declaration.target;
                    let edition = if swagger {
                        Kind::Swagger20
                    } else if v32 {
                        Kind::OpenApi32
                    } else {
                        Kind::OpenApi31
                    };
                    Some(UnreadableFlows::read(
                        scheme, unreadable, alone, edition, document,
                    ))
                }
                _ => None,
            };
            if matches!(family, Family::Key(_)) || extra.is_some() || broken.is_some() {
                let mut text = if let Family::Key(location) = family {
                    let label = if location == "query" {
                        "query parameter"
                    } else {
                        location
                    };
                    format!(
                        "An API key, sent in the {label} {}.",
                        crate::stop::quoted(name)
                    )
                } else {
                    family.description().to_owned()
                };
                if let Some(extra) = extra {
                    text.push_str("\n\n");
                    text.push_str(extra);
                }
                if let Some(broken) = &broken {
                    text.push_str("\n\n");
                    text.push_str(&broken.said());
                    if broken.alone {
                        text.push_str(" Supply a token obtained another way.");
                    }
                }
                alternative.descriptions.insert(r.name.clone(), text);
            }
            if let Some(broken) = broken {
                alternative.unreadable.insert(r.name.clone(), broken);
            }
            alternative.schemes.insert(r.name.clone(), family);
        }
        // A credential one OAuth or OpenID Connect scheme describes takes its facts; several
        // such schemes share them ([`acquisition`]).
        for grants in &grants {
            match &grants[..] {
                [] => {}
                [grant] => {
                    if let Some(flows) = grant.flows {
                        alternative.oauth2.insert(
                            grant.name.to_owned(),
                            oauth2(flows, grant.metadata, grant.scopes),
                        );
                    }
                }
                grants => acquisition(&mut alternative.oauth2, grants),
            }
        }
        // A scheme that only this implementation cannot use leaves `unimplemented` to say so.
        alternative.defective |= defects.iter().any(|defect| {
            !matches!(
                defect,
                Defect::Certificate(_) | Defect::UnknownType(..) | Defect::Unread(..)
            )
        });
        alternative.unavailable = !defects.is_empty()
            && defects
                .iter()
                .all(|defect| matches!(defect, Defect::Unavailable(_)));
        security.push((alternative, defects));
    }
    security
}

/// Why no alternative of `security` is usable, `None` when one is or none is declared: every
/// one names a scheme the kinds exclude (`security-scheme-excluded`); one is unusable only
/// for the client certificate this implementation does not hold or a scheme `type` it does not
/// know, so another implementation could call the target (`security-unimplemented`); or a kind
/// rule makes each one unusable (`security-alternative-unusable`).
fn unusable(security: &[(crate::security::Alternative, Vec<Defect>)]) -> Option<&'static str> {
    if security.is_empty() || security.iter().any(|(_, defects)| defects.is_empty()) {
        return None;
    }
    Some(if security.iter().all(|(a, _)| a.excluded) {
        "security-scheme-excluded"
    } else if security.iter().any(|(a, _)| !a.defective) {
        "security-unimplemented"
    } else {
        "security-alternative-unusable"
    })
}

/// What a report says of a target no security alternative of which can be used: each
/// distinct alternative by its scheme names, and what makes it unusable, with the
/// declaration to repair or the rule that applies to all of them.
fn unusable_security(
    d: &dynamic_openapi_client::inspect::NegotiationDescription,
    security: &[(crate::security::Alternative, Vec<Defect>)],
) -> (Message, Remedy) {
    // OA31-098 rules out a query key whose name is outside token syntax
    // or whose field a literal pair occupies without supplying a parameter.
    // Each alternative must meet one of those limits to give that remedy
    // for the whole call. Preserve the specific reason for each alternative.
    let limited = security.iter().all(|(_, defects)| {
        defects
            .iter()
            .any(|defect| matches!(defect, Defect::QueryKeyName(_) | Defect::QueryOccupied(..)))
    });
    let mut seen = BTreeSet::new();
    let mut said = Vec::new();
    let mut pointer = undefined_scheme_pointer(d).or_else(|| {
        security
            .iter()
            .zip(&d.security)
            .find_map(|((_, defects), alternative)| {
                defects
                    .iter()
                    .any(|defect| matches!(defect, Defect::Shared(_, _)))
                    .then(|| alternative.authored.location().pointer)
            })
    });
    for ((alternative, defects), declared_alternative) in security.iter().zip(&d.security) {
        if !seen.insert(alternative.schemes.keys().collect::<Vec<_>>()) {
            continue;
        }
        if pointer.is_none() {
            pointer = defects.iter().find_map(|defect| {
                let scheme = match defect {
                    Defect::Excluded(name, _)
                    | Defect::Certificate(name)
                    | Defect::Undefined30(name)
                    | Defect::KeyPlace(name, _)
                    | Defect::KeyName(name)
                    | Defect::KeyHeader(name, _) => name,
                    Defect::KeyHeaderName(scheme, _) => {
                        let requirement = declared_alternative
                            .requirements
                            .iter()
                            .find(|r| r.name == *scheme)?;
                        return Some(format!(
                            "{}/name",
                            requirement.declaration.target.location().pointer
                        ));
                    }
                    Defect::Malformed(Malformed { pointer, .. })
                    | Defect::UnknownType(_, pointer)
                    | Defect::Unread(_, pointer) => return Some(pointer.clone()),
                    Defect::QueryKeyName(_)
                    | Defect::Undefined(_)
                    | Defect::Unavailable(_)
                    | Defect::Shared(_, _)
                    | Defect::QueryOccupied(_, _) => {
                        return None;
                    }
                };
                // Follow the actual scheme declaration, including a Swagger
                // securityDefinitions entry and a requirement inherited from the root.
                declared_alternative
                    .requirements
                    .iter()
                    .find(|r| r.name == *scheme)
                    .map(|r| r.declaration.authored.location().pointer)
            });
        }
        let names = (alternative.schemes.keys())
            .map(|name| message!("{:?}", crate::needs::display_uri(name)));
        let phrases = Message::join(defects.iter().map(Defect::phrase), ", and ");
        said.push(if alternative.schemes.len() > 1 {
            message!("{}: {}", Message::join(names, " and "), phrases)
        } else {
            phrases
        });
    }
    (
        message!(
            "No security alternative can be used: {}.",
            Message::join(said, "; ")
        ),
        if limited {
            Remedy::ruled_limit("OA31-098").stated()
        } else {
            Remedy::description(
                pointer.unwrap_or_else(|| d.security[0].authored.location().pointer),
            )
        },
    )
}

fn undefined_scheme_pointer(
    description: &dynamic_openapi_client::inspect::NegotiationDescription,
) -> Option<String> {
    description.security.iter().find_map(|alternative| {
        let name = alternative.undefined_schemes.first()?;
        Some(format!(
            "{}/{}",
            alternative.authored.location().pointer,
            crate::request::pointer_token(name)
        ))
    })
}

/// Header names an API key cannot be sent at: connection-specific fields, framing and
/// protocol negotiation, `Host`, and every `Proxy-` field.
fn unsendable_header(name: &str) -> bool {
    const NAMES: [&str; 10] = [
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
/// Read the entry document's OAuth facts once. Endpoint references retain their
/// spelling until a credential challenge knows which API server was elected. They are one
/// flow's own: the first authorization code, implicit, client credentials or password flow
/// giving an authorization or token URL, under the keys its kind declares. One flow's
/// authorization URL beside another's token URL is never one sign-in.
fn oauth2(
    flows: &[dynamic_openapi_client::inspect::OAuthFlowDescription],
    metadata: Option<&str>,
    scopes: &[String],
) -> crate::security::OAuth2 {
    let own = [
        "authorizationCode",
        "implicit",
        "clientCredentials",
        "password",
    ]
    .into_iter()
    .filter_map(|name| flows.iter().find(|f| f.flow == name))
    .map(|f| {
        let signs_in = f.flow == "authorizationCode" || f.flow == "implicit";
        let issues = f.flow != "implicit";
        [
            (
                "authorizationUrl",
                f.authorization_url.as_deref().filter(|_| signs_in),
            ),
            ("tokenUrl", f.token_url.as_deref().filter(|_| issues)),
            ("refreshUrl", f.refresh_url.as_deref()),
        ]
    })
    .find(|[authorization, token, _]| authorization.1.is_some() || token.1.is_some());
    let endpoints = (own.into_iter().flatten())
        .chain([("metadataUrl", metadata)])
        .filter_map(|(key, url)| Some((key, url?.to_owned())))
        .collect();
    let mut unique = BTreeSet::new();
    let requested: Vec<&String> = scopes.iter().filter(|s| unique.insert(*s)).collect();
    let scopes = described(&requested, flows.iter());
    crate::security::OAuth2 { endpoints, scopes }
}
#[cfg(test)]
thread_local! {
    static FLOWS_EXAMINED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The flows of one OAuth scheme, or the one of an OpenID Connect scheme, that nobody can sign
/// in through as written. A supplied token needs none of them (OA31-023, OA20-039).
pub(crate) struct UnreadableFlows {
    /// The first of them, more than any edition defines.
    pub flows: Vec<UnreadableFlow>,
    /// How many `flows` leaves out.
    pub more: usize,
    /// Whether the scheme has no other flow.
    pub alone: bool,
    /// The document the scheme is in. Two can hold a scheme at the same pointer.
    pub source: usize,
    /// That document's name when it is not the entry document. It can be a private address, so
    /// only a pull, whose reader supplied the document, says it.
    pub file: Option<String>,
}
pub(crate) struct UnreadableFlow {
    /// Where the flow is, and what is wrong with it.
    place: String,
    fault: String,
    /// Whether it is an OpenID Connect scheme without its discovery URL.
    pub openid: bool,
    /// Where the reader stopped.
    pub pointer: String,
}
impl UnreadableFlows {
    const NAMED: usize = 8;
    const ELSEWHERE: &str = "another supplied document";

    fn read(
        scheme: &Value,
        errors: &[dynamic_openapi_client::Diagnostic],
        alone: bool,
        edition: Kind,
        document: &Document,
    ) -> Self {
        let source = scheme.source_context().id;
        let file = (source != document.root().source_context().id).then(|| {
            document
                .resources()
                .find(|resource| resource.root().source_context().id == source)
                .and_then(|resource| {
                    let uri = resource.retrieval_uri()?;
                    Some(crate::stop::quoted(&crate::needs::display_uri(uri)))
                })
                .unwrap_or_else(|| Self::ELSEWHERE.to_owned())
        });
        let flows = errors.iter().take(Self::NAMED);
        Self {
            flows: flows
                .map(|error| UnreadableFlow::read(scheme, error, edition))
                .collect(),
            more: errors.len().saturating_sub(Self::NAMED),
            alone,
            source,
            file,
        }
    }

    /// What is wrong with each, for the question for a token, which can reach a remote caller.
    pub fn said(&self) -> String {
        let file = self.file.as_ref().map(|_| Self::ELSEWHERE);
        let causes: Vec<_> = self.flows.iter().map(|flow| flow.cause(file)).collect();
        let mut said = causes.join("\n\n");
        if self.more > 0 {
            said.push_str(&format!(" {} more of its flows cannot be read.", self.more));
        }
        said
    }
}
impl UnreadableFlow {
    /// Only OpenAPI 3.2 of the 3.x `edition`s defines a flow of its own.
    fn read(scheme: &Value, error: &dynamic_openapi_client::Diagnostic, edition: Kind) -> Self {
        #[cfg(test)]
        FLOWS_EXAMINED.with(|n| n.set(n.get() + 1));
        let place = scheme.location().pointer;
        if scheme
            .get("type")
            .is_some_and(|t| t.as_str() == Some("openIdConnect"))
        {
            return Self {
                pointer: place.clone(),
                place,
                fault: "it has no valid \"openIdConnectUrl\"".to_owned(),
                openid: true,
            };
        }
        let pointer = (error.location()).map_or_else(|| place.clone(), |at| at.pointer.clone());
        let swagger = edition == Kind::Swagger20;
        // The error is at the scheme, at its `flows`, or at one flow or inside it.
        let within = pointer.strip_prefix(place.as_str());
        let (flow, name) = if swagger {
            let name = scheme.get("flow");
            let name = name.and_then(|name| name.as_str().map(str::to_owned));
            (Some(scheme.clone()), name)
        } else {
            let token = (within.and_then(|rest| rest.strip_prefix("/flows/")))
                .and_then(|rest| rest.split('/').next());
            let name = token.map(|token| token.replace("~1", "/").replace("~0", "~"));
            let flow = (name.as_deref()).and_then(|name| scheme.get("flows")?.get(name));
            (flow, name)
        };
        let required = match name.as_deref() {
            Some("implicit") => Some(&["authorizationUrl"][..]),
            Some("password") => Some(&["tokenUrl"][..]),
            Some("application") if swagger => Some(&["tokenUrl"][..]),
            Some("accessCode") if swagger => Some(&["authorizationUrl", "tokenUrl"][..]),
            Some("clientCredentials") if !swagger => Some(&["tokenUrl"][..]),
            Some("authorizationCode") if !swagger => Some(&["authorizationUrl", "tokenUrl"][..]),
            Some("deviceAuthorization") if edition == Kind::OpenApi32 => {
                Some(&["deviceAuthorizationUrl", "tokenUrl"][..])
            }
            _ => None,
        };
        let mut faults = Vec::new();
        let mut lacking = Vec::new();
        match (&name, required) {
            (Some(name), None) => faults.push(format!(
                "{} is no flow that the version of this description defines",
                crate::stop::quoted(name)
            )),
            (None, _) if swagger => lacking.push("flow"),
            (None, _) if within.is_some() => lacking.push("flows"),
            _ => {}
        }
        if let Some(flow) = &flow {
            let text = |key: &&str| flow.get(key).is_none_or(|v| v.as_str().is_none());
            lacking.extend(required.unwrap_or_default().iter().copied().filter(text));
            if flow.get("scopes").is_none_or(|v| v.members().is_none()) {
                lacking.push("scopes");
            }
        }
        if !lacking.is_empty() {
            let lacking: Vec<_> = lacking.into_iter().map(crate::stop::quoted).collect();
            faults.push(format!("it has no valid {}", lacking.join(" or ")));
        }
        // Sound members leave the value the reader stopped at.
        if faults.is_empty() {
            faults.push(format!(
                "the value at {} is not valid",
                crate::needs::quoted_pointer(&pointer)
            ));
        }
        Self {
            place: flow.map_or(place, |flow| flow.location().pointer),
            fault: faults.join(", and "),
            openid: false,
            pointer,
        }
    }

    /// What is wrong, and where: at a place in `file`, or in the entry document.
    pub fn cause(&self, file: Option<&str>) -> String {
        format!(
            "Nobody can sign in through the {} at {}{}: {}.",
            if self.openid {
                "OpenID Connect login"
            } else {
                "OAuth flow"
            },
            crate::needs::quoted_pointer(&self.place),
            file.map_or_else(String::new, |file| format!(" in {file}")),
            self.fault
        )
    }
}
/// One OAuth or OpenID Connect scheme a credential satisfies.
struct Grant<'a> {
    name: &'a str,
    /// Its flows, none for OpenID Connect, and `None` for a scheme declared outside the
    /// entry document, whose URLs are never taken.
    flows: Option<&'a [dynamic_openapi_client::inspect::OAuthFlowDescription]>,
    /// Whether `flows` holds every flow it declares.
    readable: bool,
    /// An OpenID Connect scheme's discovery URL.
    metadata: Option<&'a str>,
    scopes: &'a [String],
}
/// The facts of several OAuth or OpenID Connect schemes one credential satisfies. One
/// token must carry every scope they require, so new sign-in is offered only from one
/// scheme's authorization code flow listing them all, with both endpoints, and only when
/// every scheme gives authorization or token URLs. Every such reference of every flow, the
/// elected flow's sibling flows included, follows the flow's own under the same key, for
/// the challenge to resolve against the elected server ([`crate::challenge::established`]).
/// An OpenID Connect or external scheme's authority is unknown, so it establishes none,
/// and an implicit flow and another flow's token URL are never one. Every other scheme
/// keeps no endpoint, and all share the combined scopes.
fn acquisition(oauth2: &mut BTreeMap<String, crate::security::OAuth2>, grants: &[Grant<'_>]) {
    let mut unique = BTreeSet::new();
    let required: Vec<&String> = (grants.iter().flat_map(|g| g.scopes))
        .filter(|s| unique.insert(*s))
        .collect();
    let covers = |f: &&dynamic_openapi_client::inspect::OAuthFlowDescription| {
        f.flow == "authorizationCode"
            && f.authorization_url.is_some()
            && f.token_url.is_some()
            && f.scopes.len() >= required.len()
            && required.iter().all(|s| f.scopes.contains_key(*s))
    };
    let candidate = grants
        .iter()
        .enumerate()
        .find_map(|(i, g)| Some((i, g.flows?.iter().find(covers)?)));
    let settled = candidate.and_then(|(_, flow)| {
        let sign_in = flow.authorization_url.as_deref()?;
        let token = flow.token_url.as_deref()?;
        let mut endpoints = vec![
            ("authorizationUrl", sign_in.to_owned()),
            ("tokenUrl", token.to_owned()),
        ];
        endpoints.extend(
            flow.refresh_url
                .as_deref()
                .map(|url| ("refreshUrl", url.to_owned())),
        );
        let mut seen = BTreeSet::new();
        for grant in grants {
            // A flow that cannot be read may name another server.
            if !grant.readable {
                return None;
            }
            let mut evidence = false;
            for f in grant.flows? {
                for (key, url, own) in [
                    ("authorizationUrl", &f.authorization_url, sign_in),
                    ("tokenUrl", &f.token_url, token),
                ] {
                    let Some(url) = url.as_deref() else {
                        continue;
                    };
                    evidence = true;
                    if url != own && seen.insert((key, url)) {
                        endpoints.push((key, url.to_owned()));
                    }
                }
            }
            if !evidence {
                return None;
            }
        }
        Some(endpoints)
    });
    // Each scope is described by the candidate's flows first, then by any other entry flow.
    let first = candidate.map(|(i, _)| i);
    let flows = (first.map(|i| grants[i].flows).into_iter())
        .chain(
            (grants.iter().enumerate())
                .filter(|&(i, _)| Some(i) != first)
                .map(|(_, g)| g.flows),
        )
        .flatten()
        .flatten();
    let scopes = described(&required, flows);
    let elected = candidate.filter(|_| settled.is_some()).map(|(i, _)| i);
    let mut endpoints = settled.unwrap_or_default();
    for (i, grant) in grants.iter().enumerate() {
        let endpoints = if Some(i) == elected {
            std::mem::take(&mut endpoints)
        } else {
            Vec::new()
        };
        oauth2.insert(
            grant.name.to_owned(),
            crate::security::OAuth2 {
                endpoints,
                scopes: scopes.clone(),
            },
        );
    }
}
/// Requested scopes, each named once, and their descriptions as a JSON object, `None` when
/// none is requested. A scope takes the description of the first of `flows` declaring it,
/// found in one pass over the scopes they declare, and is otherwise described as empty.
fn described<'a>(
    scopes: &[&'a String],
    flows: impl Iterator<Item = &'a dynamic_openapi_client::inspect::OAuthFlowDescription>,
) -> Option<Arc<str>> {
    // Each distinct name in request order, and where it is among them.
    let mut slots = BTreeMap::new();
    let mut entries: Vec<(&String, Option<&String>)> = Vec::with_capacity(scopes.len());
    for &scope in scopes {
        slots.entry(scope.as_str()).or_insert_with(|| {
            entries.push((scope, None));
            entries.len() - 1
        });
    }
    let mut pending = entries.len();
    for f in flows {
        if pending == 0 {
            break;
        }
        for (scope, description) in &f.scopes {
            let Some(&i) = slots.get(scope.as_str()) else {
                continue;
            };
            if entries[i].1.is_none() {
                entries[i].1 = Some(description);
                pending -= 1;
            }
        }
    }
    let described: serde_json_compat::Map<_, _> = (entries.into_iter())
        .map(|(scope, description)| {
            let description = description.cloned().unwrap_or_default();
            (scope.clone(), description.into())
        })
        .collect();
    (!described.is_empty()).then(|| {
        serde_json_compat::Value::Object(described)
            .to_string()
            .into()
    })
}
/// Whether `value` is cookie-octets (RFC 6265 section 4.1.1): US-ASCII characters other
/// than controls, whitespace, `"`, `,`, `;` and `\`, which a cookie pair carries unchanged.
pub(crate) fn cookie_octets(value: impl AsRef<[u8]>) -> bool {
    value
        .as_ref()
        .iter()
        .all(|b| matches!(b, 0x21 | 0x23..=0x2B | 0x2D..=0x3A | 0x3C..=0x5B | 0x5D..=0x7E))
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

    /// A description can hold as many unknown flow names as fit its size. An operation looks at
    /// a fixed number of them, once each, and says how many are left.
    #[test]
    fn unknown_flow_names_cost_each_operation_a_fixed_number_of_lookups() {
        for unknown in [3, 5_000] {
            let flows: serde_json_compat::Map<_, _> = (0..unknown)
                .map(|n| (format!("x{n}"), serde_json_compat::json!({"scopes": {}})))
                .collect();
            let document = serde_json_compat::json!({
                "openapi": "3.1.2",
                "info": {"title": "T", "version": "1"},
                "servers": [{"url": "https://a.test"}],
                "components": {"securitySchemes": {"Login": {"type": "oauth2", "flows": flows}}},
                "paths": {"/a": {"get": {"security": [{"Login": []}],
                    "responses": {"204": {"description": "empty"}}}}}
            });
            let source =
                JsonValue::parse(serde_json_compat::json!({"document": document}).to_string())
                    .unwrap();
            FLOWS_EXAMINED.with(|n| n.set(0));
            let prepared = prepare(
                Kind::OpenApi31,
                &source,
                &Options::default(),
                &openbindings_invocation::CancellationToken::new(),
                &Cancellation::default(),
            )
            .unwrap();
            let (_, unit) = prepared.unit("/a", "get").unwrap();
            let broken = &unit.profile.as_ref().unwrap().security[0].unreadable["Login"];
            let named = unknown.min(UnreadableFlows::NAMED);
            assert_eq!(FLOWS_EXAMINED.with(std::cell::Cell::get), named);
            assert_eq!(broken.flows.len(), named);
            assert_eq!(broken.more, unknown - named);
            assert!(
                broken
                    .flows
                    .iter()
                    .all(|flow| flow.fault.contains("is no flow"))
            );
            assert_eq!(broken.said().contains("4992 more"), unknown == 5_000);
        }
    }

    #[test]
    fn resource_and_graph_admission_preserve_the_client_cause() {
        use crate::RefusalClass::{NotSupported, Unusable};
        for code in ["resource-admission", "graph-admission"] {
            for (diagnosis, class) in [
                (Code::Limit, Some(NotSupported)),
                (Code::MissingReference, Some(Unusable)),
                (Code::ResourceUnavailable, None),
            ] {
                let error = admission_failure(&Diagnostic::new(diagnosis), code);
                assert_eq!((error.code(), error.refusal_class), (code, class));
                assert_eq!(
                    error.remedy().unwrap().kind(),
                    if diagnosis == Code::Limit {
                        "implementation"
                    } else {
                        "description"
                    }
                );
                assert!(error.to_string().contains(match diagnosis {
                    Code::Limit => "a client limit that the client does not name",
                    Code::MissingReference => "whose target is absent",
                    _ => "requires resource bytes that have not been supplied",
                }));
            }
        }
        // A member name in the pointer can be a URI, which no text shows with its userinfo.
        let name = "https://user:hunter2@docs.example.test/a";
        let document = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Part", "version": "1"},
            "components": {"parameters": {(name): {"$ref": "#/nowhere"}}}
        });
        let mut builder = DocumentBuilder::new(Default::default(), Default::default());
        let entry = builder.add(crate::ResourceInput::anonymous(
            document.to_string().into_bytes(),
        ));
        let document = builder.build(entry.unwrap()).unwrap();
        let pointer = "/components/parameters/https:~1~1user:hunter2@docs.example.test~1a";
        let site = document.protocol_at(pointer, ReferenceKind::Parameter);
        let failed = document.resolve_protocol(&site.unwrap()).err().unwrap();
        assert!(failed.location().unwrap().pointer.contains("hunter2"));
        for error in [
            admission_failure(&failed, "graph-admission"),
            resource_admission(&failed, 1, ErrorKind::Unreadable),
        ] {
            let said = error.to_string();
            let shown = "/components/parameters/https:~1~1docs.example.test~1a";
            assert!(said.contains(shown) && !said.contains("hunter2"), "{said}");
        }
        // Two supplied resources at one identity: the cause's own class is passed on.
        let mut builder = DocumentBuilder::new(Default::default(), Default::default());
        for bytes in [&b"{\"a\":1}"[..], &b"{\"b\":2}"[..]] {
            let resource = crate::ResourceInput::at("urn:example:part", bytes).unwrap();
            let Err(diagnostic) = builder.add(resource) else {
                continue;
            };
            assert_eq!(diagnostic.code(), Code::IdentityCollision);
            let error = resource_admission(&diagnostic, 1, ErrorKind::Unreadable);
            assert_eq!(error.refusal_class, Some(Unusable));
            return;
        }
        panic!("two resources at one identity are admitted");
    }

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

    #[test]
    fn a_scope_takes_the_first_description_declaring_it() {
        use dynamic_openapi_client::inspect::OAuthFlowDescription;
        let flow = |scopes: &[(&str, &str)]| OAuthFlowDescription {
            flow: "clientCredentials".to_owned(),
            authorization_url: None,
            device_authorization_url: None,
            token_url: None,
            refresh_url: None,
            scopes: (scopes.iter())
                .map(|&(name, description)| (name.to_owned(), description.to_owned()))
                .collect(),
        };
        let flows = [
            flow(&[("read", ""), ("other", "Unrequested")]),
            flow(&[("read", "Later"), ("write", "Write")]),
            flow(&[("write", "Later"), ("admin", "Admin")]),
        ];
        let names = ["write", "read", "missing", "write", "admin"].map(String::from);
        let requested: Vec<&String> = names.iter().collect();
        let scopes = described(&requested, flows.iter()).unwrap();
        assert_eq!(
            serde_json_compat::from_str::<serde_json_compat::Value>(&scopes).unwrap(),
            serde_json_compat::json!({
                "write": "Write", "read": "", "missing": "", "admin": "Admin"
            })
        );
        assert!(described(&[], flows.iter()).is_none());
    }
}
