use crate::Message;
use crate::{Error, ErrorKind, Kind, Options, Remedy, check, json};
use dynamic_openapi_client::{
    Cancellation, Diagnostic, Document, Operation, ParameterLocation,
    diagnostics::{Code, DiagnosticReason, LimitKind},
    exact::{Value, ValueKind},
    graph::{
        DocumentBuilder, ReferenceKind, ResourceHandle, ResourceId, ResourceInput, ResourceLayout,
    },
    inspect::Method,
};
use openbindings::{JsonKind, JsonRef, JsonValue, WorkControl};
use std::{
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
}
pub(crate) struct Prepared {
    pub graph: Arc<SourceGraph>,
    pub target_only: bool,
    pub caller_base_url: bool,
    pub units: Vec<Unit>,
    /// Each unit's position, ordered by its binding data's path and method, so a target
    /// is found by binary search however many operations the source has.
    index: Vec<usize>,
    /// Unambiguous template keys with a Path Item reference, even without local methods.
    pub(crate) referenced_path_templates: BTreeMap<String, String>,
    pub exhaustive: bool,
    /// The names of the entry document's webhooks, which are never targets.
    pub webhooks: Vec<String>,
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
impl std::ops::Deref for Prepared {
    type Target = SourceGraph;
    fn deref(&self) -> &SourceGraph {
        &self.graph
    }
}
impl SourceGraph {
    pub(crate) fn unread_path_item(&self, path: &str) -> Option<crate::needs::Needs> {
        let item = self.document.root().get("paths")?.get(path)?;
        crate::needs::path_item(&self.document, &item)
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
        match &profile.server_failure {
            Some(failure) => Err(failure),
            None => Ok(profile),
        }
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
        let member = |name| self.binding.get(name).and_then(|v| v.as_str());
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
        self.tags.iter().flatten().fold(
            self.description.as_ref().map_or(0, String::len),
            |n, tag| n.saturating_add(tag.len()).saturating_add(32),
        )
    }
}
/// How a `content` parameter's media type represents its value (OA31-063): as compact JSON
/// text, or as text, a string's characters or a number's or boolean's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Representation {
    Json,
    /// `text/plain`; `utf8` when it carries `charset=utf-8`, without which a non-ASCII
    /// string cannot be sent in a header or cookie. In a path or query, text with no
    /// `charset` is sent as UTF-8 (ruling R3-7).
    Text {
        utf8: bool,
    },
}
/// A path parameter's style (OAS's `simple`, `label` or `matrix`) and its `explode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PathStyle {
    pub style: Style,
    pub explode: bool,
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
pub(crate) const QUOTED_JSON_COOKIE: &str =
    "its JSON representation requires a quotation mark, which a cookie cannot carry (OA31-072)";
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
const UNSENT_HEADER_FIELD: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA31-108",
    why: "it names a field a header parameter cannot be sent as (OA31-108)",
};
pub(crate) const UNSENT_CODING_HEADER: Unsent = Unsent {
    class: crate::RefusalClass::CannotBeSent,
    rule: "OA31-104",
    why: "the kind owns that field and sends uncoded content (OA31-104)",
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
const UNSENT_CHARSET: Unsent = Unsent {
    class: crate::RefusalClass::Excluded,
    rule: "OA31-074",
    why: "its content media type is text in a charset other than UTF-8 or US-ASCII (OA31-074)",
};
const UNSENT_COMBINATION: Unsent = Unsent {
    class: crate::RefusalClass::Excluded,
    rule: "OA31-059",
    why: "its style and explode form a combination OAS marks n/a, which serializes no value (OA31-059)",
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

/// What makes one effective parameter's declaration unusable, a target with it unusable: a
/// reference that does not resolve in the supplied documents, a missing or malformed field
/// (OA31-023), or a path parameter in no template expression of the path (OA31-031).
pub(crate) struct DeclarationDefect {
    pub code: &'static str,
    /// What a report says, naming the declaration by its JSON Pointer and the field.
    pub sentence: Message,
}

/// The first effective parameter declaration of a target that a kind rule makes unusable, in
/// the order analysis reads them (the Path Item's list, then the Operation's), when the
/// client cannot describe the target: a reference into a supplied document with no target
/// or of another kind, a reference cycle, a declaration that is not an object, a `name` or
/// `in` that is not a string, an `in` naming no location, a path parameter whose `required`
/// is not `true`, or content declared beside schema, with no key, multiple keys, or a media range
/// (OA31-023), or a path parameter no template expression of the path names
/// (OA31-031). A reference into a document that was not supplied is no defect of the
/// declaration but a resource this implementation was not given, and a Path Item parameter
/// the Operation overrides is not effective. `None` when no such defect is found.
pub(crate) fn declaration_defect(
    document: &Document,
    operation: &Operation,
    control: &dyn WorkControl,
) -> Result<Option<DeclarationDefect>, Error> {
    use crate::stop::quoted;
    let lists = operation.inspect();
    let templates = template_names(operation.path());
    let field =
        |value: &Value, name: &str| value.get(name).and_then(|v| v.as_str().map(str::to_owned));
    // The identities the Operation's list declares, which replace the Path Item's.
    let mut overridden = BTreeSet::new();
    for entry in lists
        .parameters
        .iter()
        .flat_map(|l| l.elements().into_iter().flatten())
    {
        check(control)?;
        if let Ok(parameter) = resolved(document, &entry, ReferenceKind::Parameter)
            && let (Some(location), Some(name)) =
                (field(&parameter, "in"), field(&parameter, "name"))
        {
            let name = if location == "header" {
                name.to_ascii_lowercase()
            } else {
                name
            };
            overridden.insert((location, name));
        }
    }
    let defect = |code, sentence| Ok(Some(DeclarationDefect { code, sentence }));
    let (mut query, mut whole_queries) = (false, 0);
    for (list, of_operation) in [(lists.path_parameters, false), (lists.parameters, true)] {
        for entry in list.iter().flat_map(|l| l.elements().into_iter().flatten()) {
            check(control)?;
            let at = quoted(&entry.location().pointer);
            let parameter = match resolved(document, &entry, ReferenceKind::Parameter) {
                Ok(parameter) => parameter,
                Err(diagnostic) => match diagnostic.code() {
                    Code::MissingReference
                    | Code::InvalidReference
                    | Code::InvalidPointer
                    | Code::WrongReferenceKind
                    | Code::ReferenceCycle => {
                        let reference = entry
                            .get("$ref")
                            .and_then(|v| {
                                v.as_str().map(|s| {
                                    Message::from(" ").value(quoted(&crate::needs::display_uri(s)))
                                })
                            })
                            .unwrap_or_default();
                        return defect(
                            DECLARATION_UNUSABLE,
                            Message::from("The parameter at ")
                                .value(at)
                                .fixed(" holds a reference")
                                .part(&reference)
                                .fixed(concat!(
                                    " that does not resolve to a Parameter Object in the ",
                                    "supplied documents, so the declaration is unusable and the ",
                                    "target with it (OA31-023).",
                                )),
                        );
                    }
                    _ => continue,
                },
            };
            let via = || {
                entry
                    .get("$ref")
                    .and_then(|v| {
                        v.as_str().map(|s| {
                            Message::from(" referenced by ")
                                .value(quoted(&crate::needs::display_uri(s)))
                        })
                    })
                    .unwrap_or_default()
            };
            let at = || {
                Message::default()
                    .value(quoted(&parameter.location().pointer))
                    .part(&via())
            };
            if parameter.kind() != ValueKind::Object {
                return defect(
                    DECLARATION_UNUSABLE,
                    Message::from("The parameter at ")
                        .part(&at())
                        .fixed(concat!(
                            " is not an object, so the declaration is unusable and the ",
                            "target with it (OA31-023).",
                        )),
                );
            }
            let (Some(location), Some(name)) = (field(&parameter, "in"), field(&parameter, "name"))
            else {
                return defect(
                    DECLARATION_UNUSABLE,
                    Message::from("The parameter at ")
                        .part(&at())
                        .fixed(concat!(
                            " lacks a string name or in, so the declaration is unusable ",
                            "and the target with it (OA31-023).",
                        )),
                );
            };
            let whole_query = location == "querystring"
                && document.edition() == Ok(dynamic_openapi_client::inspect::Edition::OpenApi32);
            if whole_query
                && let Some(content) = parameter.get("content")
                && let Some(mut entries) = content.members()
                && let (Some((key, _)), None) = (entries.next(), entries.next())
                && crate::media::Media::parse(key)
                    .is_some_and(|m| m.concrete() && !m.is("application", "x-www-form-urlencoded"))
            {
                return defect("querystring-media-excluded", Message::from("The whole-query parameter ").value(quoted(&name))
                    .fixed(" declares ").value(quoted(key)).fixed(". A whole query takes an application/x-www-form-urlencoded form (OA32-014)."));
            }
            if !whole_query && !matches!(location.as_str(), "path" | "query" | "header" | "cookie")
            {
                return defect(
                    DECLARATION_UNUSABLE,
                    Message::from("The parameter at ")
                        .part(&at())
                        .fixed(" has in ")
                        .value(quoted(&location))
                        .fixed(concat!(
                            ", which names no parameter location, so the declaration is ",
                            "unusable and the target with it (OA31-023).",
                        )),
                );
            }
            let compared = if location == "header" {
                name.to_ascii_lowercase()
            } else {
                name.clone()
            };
            if !of_operation && overridden.contains(&(location.clone(), compared)) {
                continue;
            }
            if location == "cookie"
                && document.edition() == Ok(dynamic_openapi_client::inspect::Edition::OpenApi32)
                && parameter.get("explode").and_then(|v| v.as_bool()) == Some(false)
            {
                return defect(DECLARATION_UNUSABLE,Message::from("The cookie parameter ")
                    .value(quoted(&name)).fixed(" declares explode: false, which is forbidden in OpenAPI 3.2 (OA32-015)."));
            }
            query |= location == "query";
            whole_queries += usize::from(whole_query);
            if whole_queries > 1 || whole_queries > 0 && query {
                return defect(DECLARATION_UNUSABLE, "A whole-query parameter cannot share the query with another query or querystring parameter (OA32-014).".into());
            }
            if parameter.get("schema").is_none() && parameter.get("content").is_none() {
                let required = parameter.get("required");
                if location != "path"
                    && required.as_ref().is_none_or(|v| v.as_bool() == Some(false))
                {
                    // The target does not depend on this optional declaration (OA31-023).
                    continue;
                }
                return defect(
                    DECLARATION_UNUSABLE,
                    Message::from("The ")
                        .value(location)
                        .fixed(" parameter ")
                        .value(quoted(&name))
                        .part(&via())
                        .fixed(concat!(
                            " declares neither schema nor content, so the target is ",
                            "unusable (OA31-023).",
                        )),
                );
            }
            if let Some(content) = parameter.get("content")
                && let Some(cause) = content_parameter_defect(&parameter, &content)
            {
                return defect(
                    DECLARATION_UNUSABLE,
                    Message::from("The ")
                        .value(location)
                        .fixed(" parameter ")
                        .value(quoted(&name))
                        .fixed(" at ")
                        .part(&at())
                        .fixed(" ")
                        .part(&cause)
                        .fixed(", so the target is unusable (OA31-023)."),
                );
            }
            if location != "path" {
                continue;
            }
            let required = parameter.get("required");
            if required.as_ref().and_then(Value::as_bool) != Some(true) {
                let cause = match required.filter(|v| v.as_bool().is_none()) {
                    Some(value) => Message::from(" declares required as ")
                        .part(&non_boolean(&value))
                        .fixed(", not true, and OAS requires required: true of "),
                    None => " does not declare required: true, which OAS requires of ".into(),
                };
                return defect(
                    DECLARATION_UNUSABLE,
                    Message::from("The path parameter ")
                        .value(quoted(&name))
                        .fixed(" at ")
                        .part(&at())
                        .part(&cause)
                        .fixed(concat!(
                            "every path parameter, so the declaration is malformed and ",
                            "the target unusable (OA31-023).",
                        )),
                );
            }
            if !templates.contains(&name.as_str()) {
                return defect(
                    TEMPLATE_UNMATCHED,
                    Message::from("The path parameter ")
                        .value(quoted(&name))
                        .fixed(" at ")
                        .part(&at())
                        .fixed(" appears in no template expression of the path ")
                        .value(quoted(operation.path()))
                        .fixed(", so the target is unusable (OA31-031)."),
                );
            }
        }
    }
    Ok(None)
}

/// Describe a malformed boolean field, keeping the document's value maskable.
pub(crate) fn non_boolean(value: &Value) -> Message {
    if let Some(text) = value.as_str() {
        Message::from("the string ").value(crate::stop::quoted(text))
    } else {
        Message::default().value(value.raw())
    }
}

/// A parameter's content must name exactly one media type and takes the place of schema.
fn content_parameter_defect(parameter: &Value, content: &Value) -> Option<Message> {
    use crate::stop::quoted;
    let keys = content.members().map(|members| members.map(|(key, _)| key));
    if parameter.get("schema").is_some() {
        let mut message = Message::from("declares both schema and content");
        if let Some(keys) = keys.filter(|keys| keys.len() > 0) {
            message = message
                .fixed(" with keys ")
                .part(&Message::list(keys.map(quoted), ", "));
        }
        return Some(message);
    }
    let Some(mut keys) = keys.filter(|keys| keys.len() > 0) else {
        return Some("declares no media type in content".into());
    };
    if keys.len() > 1 {
        return Some(
            Message::from("must declare exactly one media type in content, but its keys are ")
                .part(&Message::list(keys.map(quoted), ", ")),
        );
    }
    let key = keys.next()?;
    let media = crate::media::Media::parse(key)?;
    media.range().then(|| {
        Message::from("declares the media range ")
            .value(quoted(key))
            .fixed(" where content requires a media type")
    })
}

/// A schema-style cookie whose only non-null declared type is array. Follow
/// static references in the supplied graph, respecting 3.0 Reference Objects.
pub(crate) fn array_cookie(
    document: &Document,
    kind: Kind,
    param: &dynamic_openapi_client::inspect::Parameter,
) -> bool {
    param.location() == ParameterLocation::Cookie && array_parameter(document, kind, param)
}

fn array_parameter(
    document: &Document,
    kind: Kind,
    param: &dynamic_openapi_client::inspect::Parameter,
) -> bool {
    let Some(schema) = param.schema_description() else {
        return false;
    };
    let Some(mut handle) = document
        .resources()
        .find(|r| r.root().source_context().id == schema.value.source_context().id)
        .and_then(|r| r.schema_at(&schema.value.location().pointer).ok())
    else {
        return false;
    };
    let mut seen = BTreeSet::new();
    loop {
        if !handle.keywords_supported() {
            return false;
        }
        let value = handle.authored();
        let reference = value.get("$ref").is_some();
        if !(kind == Kind::OpenApi30 && reference)
            && value.get("type").is_some_and(|t| {
                t.as_str() == Some("array")
                    || (kind != Kind::OpenApi30
                        && t.elements().is_some_and(|mut names| {
                            let mut array = false;
                            names.all(|name| match name.as_str() {
                                Some("array") => {
                                    array = true;
                                    true
                                }
                                Some("null") => true,
                                _ => false,
                            }) && array
                        }))
            })
        {
            return true;
        }
        if !reference || !seen.insert((value.source_context().id, value.location().start)) {
            return false;
        }
        let Some(target) = handle
            .references()
            .ok()
            .and_then(|mut edges| {
                edges.find(|e| e.kind() == dynamic_openapi_client::schema::SchemaReferenceKind::Ref)
            })
            .and_then(|e| e.resolve_static().ok())
        else {
            return false;
        };
        handle = target.target().clone();
    }
}

/// The first template expression of a described target's path that names no path
/// parameter (OA31-031), with what a report says of it.
pub(crate) fn unmatched_template(
    path: &str,
    parameters: &[dynamic_openapi_client::inspect::Parameter],
) -> Option<Message> {
    use crate::stop::quoted;
    template_names(path.split('#').next().unwrap_or_default())
        .into_iter()
        .find(|name| {
            !parameters.iter().any(|p| {
                (p.location() == ParameterLocation::Path
                    || p.location() == ParameterLocation::Query
                        && path
                            .split_once('?')
                            .is_some_and(|(_, query)| template_names(query).contains(name)))
                    && p.name() == *name
            })
        })
        .map(|name| {
            Message::from("The template expression ")
                .value(quoted(&format!("{{{name}}}")))
                .fixed(" of the path ")
                .value(quoted(path))
                .fixed(concat!(
                    " corresponds to no path parameter the target declares, so ",
                    "the target is unusable (OA31-031).",
                ))
        })
}

/// Identify a malformed dependency at the client's diagnostic location, including
/// a Response Object reached through a reference.
pub(crate) fn response_defect(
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

/// A parameter one list of a target holds twice (OA31-029).
pub(crate) struct Repeated {
    /// Whether the Operation Object's list holds it, else the Path Item's.
    pub operation: bool,
    /// Its `in` and its `name`, as the first of the two declares them.
    pub location: String,
    pub name: String,
}
impl Repeated {
    /// What a report says of it: the list, and the parameter by `name` and `in`, quoted as
    /// JSON strings since the document chooses them.
    pub fn sentence(&self) -> Message {
        let quoted = |text: &str| serde_json_compat::to_string(text).unwrap_or_default();
        Message::from("The ")
            .fixed(if self.operation {
                "Operation Object's"
            } else {
                "Path Item's"
            })
            .fixed(" parameters list holds the parameter with name ")
            .value(quoted(&self.name))
            .fixed(" and in ")
            .value(quoted(&self.location))
            .fixed(" twice.")
    }
}

/// The first parameter the Path Item's or the Operation's `parameters` hold twice, in that
/// order, identified by `in` and `name`, a header's name compared ignoring ASCII case
/// (OA31-029, OA31-030). An entry whose reference does not resolve, or that lacks a string
/// `in` or `name`, identifies nothing and is passed over.
pub(crate) fn repeated(
    document: &Document,
    operation: &Operation,
    control: &dyn WorkControl,
) -> Result<Option<Repeated>, Error> {
    let lists = operation.inspect();
    for (list, of_operation) in [(lists.path_parameters, false), (lists.parameters, true)] {
        // Each identity seen, with the name as its first declaration spells it.
        let mut seen = BTreeMap::new();
        for entry in list.iter().flat_map(|l| l.elements().into_iter().flatten()) {
            check(control)?;
            let Ok(parameter) = resolved(document, &entry, ReferenceKind::Parameter) else {
                continue;
            };
            let field = |name| {
                parameter
                    .get(name)
                    .and_then(|v| v.as_str().map(str::to_owned))
            };
            let (Some(location), Some(name)) = (field("in"), field("name")) else {
                continue;
            };
            let compared = if location == "header" {
                name.to_ascii_lowercase()
            } else {
                name.clone()
            };
            if let Some(first) = seen.insert((location.clone(), compared), name) {
                return Ok(Some(Repeated {
                    operation: of_operation,
                    location,
                    name: first,
                }));
            }
        }
    }
    Ok(None)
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
    pub whole_query_formats: crate::formats::Choices,
    /// The effective servers, one per distinct URL, shared
    /// with every operation whose effective list they are and charged once with it.
    pub servers: Arc<[crate::server::Server]>,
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
    pub content: BTreeMap<(&'static str, String), Option<Representation>>,
    /// Each path parameter with a style, by name: its style and whether it explodes. A
    /// `simple` expansion can be empty.
    pub path_styles: BTreeMap<String, PathStyle>,
    /// Each query parameter with a style, by name: its style, whether it explodes, and
    /// whether it allows reserved characters.
    pub query_styles: BTreeMap<String, QueryStyle>,
    /// The declared request body's media, when the operation has a request body.
    pub body: Option<crate::media::RequestMedia>,
    /// Whether the declared request body is required.
    pub body_required: bool,
    /// Canonical response media by status, used for binding usability and `Accept`.
    pub responses: crate::media::ResponseMedia,
    pub security: Vec<crate::security::Alternative>,
    /// Each distinct scheme set's first alternative in `security`, in document order, found once here so that a call reads each alternative once.
    pub distinct: Vec<usize>,
}
impl Profile {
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
        let media = self
            .body
            .as_ref()
            .map_or(0, crate::media::RequestMedia::retained_bytes)
            .saturating_add(self.responses.retained_bytes());
        let security = self.security.iter().fold(media, |n, a| {
            let annotations = a
                .oauth2
                .values()
                .map(crate::security::OAuth2::retained_bytes)
                .chain(
                    a.descriptions
                        .iter()
                        .map(|(name, text)| name.len() + text.len() + 64),
                )
                .sum::<usize>();
            a.schemes
                .keys()
                .fold(n.saturating_add(72 + annotations), |n, k| {
                    n.saturating_add(k.len()).saturating_add(64)
                })
        });
        let retained = self.header_names.iter().fold(security, |n, (key, name)| {
            n.saturating_add(key.len() + name.len() + 64)
        });
        let retained = self
            .parameter_repairs
            .iter()
            .fold(retained, |n, ((_, name), pointer)| {
                n.saturating_add(name.len() + pointer.len() + 64)
            });
        self.parameters
            .values()
            .flat_map(|p| p.keys())
            .fold(retained, |n, name| {
                n.saturating_add(name.len()).saturating_add(128)
            })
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
        use crate::{
            Message, Remedy,
            stop::{quoted, refused_because},
        };
        let pointer = format!("/paths/{}", crate::request::pointer_token(path));
        let binding = Remedy::binding_data("/additionalMethod");
        let resolved = self
            .document
            .protocol_at(&pointer, ReferenceKind::PathItem)
            .and_then(|site| self.document.resolve_protocol(&site));
        let Ok(item) = resolved else {
            return refused_because(
                "target-absent",
                Message::from("No resolved Path Item at ")
                    .value(quoted(path))
                    .fixed(" declares the requested additional method."),
                Remedy::description(pointer),
            );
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
                .map(|v| quoted(&v.location().pointer))
                .collect::<Vec<_>>();
            return refused_because(
                "ambiguous-path-item-merge",
                Message::from("Referenced Path Items both declare the additional method ")
                    .value(quoted(method))
                    .fixed(" at ")
                    .value(locations.join(" and "))
                    .fixed(" (OA32-013)."),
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
                "The CONNECT method establishes a tunnel, which OA32-013 excludes.".into(),
                binding,
            );
        }
        if let Ok(method) = Method::from_token(token)
            && !matches!(method, Method::Extension(_))
        {
            return refused_because(
                "additional-method-reserved",
                Message::from("The method ")
                    .value(quoted(token))
                    .fixed(" belongs to the fixed Path Item field ")
                    .value(quoted(&token.to_ascii_lowercase()))
                    .fixed(" and cannot be selected from additionalOperations (OA32-013)."),
                binding,
            );
        }
        let mut message = Message::from("The Path Item at ")
            .value(quoted(path))
            .fixed(" declares no additional method named ")
            .value(quoted(token))
            .fixed(".");
        for layer in item.chain {
            if let Some(entries) = layer.get("additionalOperations")
                && let Some(methods) = entries.members()
            {
                for (name, declaration) in methods {
                    if name == token {
                        return refused_because(
                            "additional-operation-unusable",
                            Message::from("The additional method ")
                                .value(quoted(token))
                                .fixed(" must declare an Operation Object (OA32-013)."),
                            Remedy::description(declaration.location().pointer),
                        );
                    }
                    if name.eq_ignore_ascii_case(token) {
                        message = message
                            .fixed(" It declares ")
                            .value(quoted(name))
                            .fixed(". Method names are case-sensitive (OA32-013).");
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
            .and_then(|site| self.document.resolve_protocol(&site))
            .ok();
        if resolved.is_none()
            && let Some(reference) = local.get("$ref")
        {
            return Some((
                crate::Message::from("The Path Item reference for ")
                    .value(crate::stop::quoted(path))
                    .fixed(" names ")
                    .value(crate::stop::quoted(&crate::needs::display_uri(
                        reference.as_str().unwrap_or_default(),
                    )))
                    .fixed(", which does not resolve to a supplied Path Item."),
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
        let mut message = crate::Message::from("The source declares path ")
            .value(crate::stop::quoted(path))
            .fixed(", which has no operation for method ")
            .value(method)
            .fixed(".");
        if methods.peek().is_some() {
            message.push_str(" The path declares ");
            message.push(&crate::Message::join(
                methods.map(|m| crate::Message::default().value(m)),
                ", ",
            ));
            message.push_str(".");
        } else {
            message.push_str(" The path declares no methods.");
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
            Error::new(ErrorKind::InvalidInput, "invalid-member-name", Remedy::source_data("").stated())
                .with_message(Message::from("Source data member ")
                    .value(index + 1)
                    .fixed(" has an unpaired surrogate in its name (OA31-010). Replace it with a Unicode scalar value."))
        })?;
        if !names.insert(name) {
            let pointer = format!("/{}", crate::request::pointer_token(name));
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "duplicate-member",
                Remedy::source_data(pointer.clone()).stated(),
            )
            .with_message(
                Message::from("Source data repeats ")
                    .value(crate::stop::quoted(&pointer))
                    .fixed(" (OA31-010). Keep one occurrence."),
            ));
        }
        if !matches!(name, "document" | "location") && !name.starts_with("x-") {
            let pointer = format!("/{}", crate::request::pointer_token(name));
            return Err(Error::new(ErrorKind::InvalidInput, "undefined-member", Remedy::source_data(pointer.clone()).stated())
                .with_message(Message::from("Source data member ")
                    .value(crate::stop::quoted(&pointer))
                    .fixed(" is undefined (OA31-010). Remove it or use an x- member for extension data.")));
        }
    }
    Ok(())
}
/// The entry document's text: a string's decoded text, or an embedded object's own
/// exact JSON text. The object is never re-serialized, so its numbers stay exact.
fn document_text(document: JsonRef<'_>) -> Result<&str, Error> {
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

// Protocol references give an otherwise untyped object their use site's interpretation
// (OA31-020). A Schema Object has its own dialect and reference rules (OA31-019).
const PROTOCOL_KINDS: [ReferenceKind; 9] = [
    ReferenceKind::PathItem,
    ReferenceKind::Parameter,
    ReferenceKind::Response,
    ReferenceKind::RequestBody,
    ReferenceKind::Header,
    ReferenceKind::SecurityScheme,
    ReferenceKind::Example,
    ReferenceKind::Link,
    ReferenceKind::Callback,
];

fn protocol_kind(resource: &ResourceHandle, pointer: &str) -> Option<ReferenceKind> {
    PROTOCOL_KINDS
        .into_iter()
        .find(|&kind| resource.protocol_at(pointer, kind).is_ok())
}

/// The client already assigns the interpretation at these component roots. A
/// reference of the wrong kind there must continue to fail.
fn indexed_component(fragment: &str, kind: Kind) -> bool {
    let Some((section, name)) = fragment
        .strip_prefix("#/components/")
        .and_then(|path| path.split_once('/'))
    else {
        return false;
    };
    !name.contains(['/', '%'])
        && (matches!(
            section,
            "schemas"
                | "parameters"
                | "responses"
                | "requestBodies"
                | "headers"
                | "securitySchemes"
                | "examples"
                | "links"
                | "callbacks"
        ) || kind != Kind::OpenApi30 && section == "pathItems")
}

/// Most descriptions refer only to indexed components. In the client's exact JSON text
/// (also available for YAML), a fragment-only pointer starts with a literal or escaped
/// number sign in a string. Escaped spellings go through the semantic walk below.
fn may_need_layout(root: &Value, indexed: bool, kind: Kind) -> bool {
    let json = root.raw();
    json.contains(r#""\u0023"#)
        || json.match_indices('#').any(|(at, _)| {
            if !json[..at].ends_with('"') {
                return false;
            }
            let fragment = &json[at..];
            match fragment.as_bytes().get(1) {
                Some(b'/') => {
                    let fragment = fragment.split('"').next().unwrap_or_default();
                    !indexed || fragment.contains('\\') || !indexed_component(fragment, kind)
                }
                Some(b'%' | b'\\') => true,
                _ => false,
            }
        })
}

/// Operation Objects have a client context, but cannot be protocol reference targets.
fn operation_site(resource: &ResourceHandle, pointer: &str) -> bool {
    pointer.rsplit_once('/').is_some_and(|(parent, method)| {
        method.bytes().all(|b| b.is_ascii_lowercase())
            && Method::parse(method).is_some()
            && resource
                .protocol_at(parent, ReferenceKind::PathItem)
                .is_ok()
    })
}

/// Each speculative build reindexes the whole graph. Charge its normalized bytes
/// across resources and reference steps. A failed build gets one retry per source.
struct LayoutWork {
    graph_bytes: usize,
    remaining: usize,
    retry: bool,
    roots_left: usize,
}

fn referenced_objects(
    mut document: Document,
    kind: Kind,
    options: &Options,
    control: &dyn WorkControl,
    cancellation: &Cancellation,
) -> Result<Document, Error> {
    let ids: Vec<_> = document.resources().map(|resource| resource.id()).collect();
    let mut work = LayoutWork {
        graph_bytes: document.resources().fold(0usize, |bytes, resource| {
            bytes.saturating_add(resource.root().raw().len())
        }),
        remaining: options.result_bytes,
        retry: true,
        roots_left: options.graph_limits.layout_roots,
    };
    for id in ids {
        document = referenced_in_resource(
            document,
            id,
            kind,
            options,
            control,
            cancellation,
            &mut work,
        )?;
    }
    Ok(document)
}

fn referenced_in_resource(
    mut document: Document,
    id: ResourceId,
    kind: Kind,
    options: &Options,
    control: &dyn WorkControl,
    cancellation: &Cancellation,
    work: &mut LayoutWork,
) -> Result<Document, Error> {
    let root = document.resource(id).expect("admitted resource").root();
    let indexed = root.get("openapi").is_some();
    check(control)?;
    if !may_need_layout(&root, indexed, kind) {
        return Ok(document);
    }
    let mut edges = Vec::new();
    let mut pending = vec![root.clone()];
    while let Some(node) = pending.pop() {
        check(control)?;
        if let Some(reference) = node.get("$ref")
            && let Some(text) = reference
                .as_str()
                .filter(|s| s.starts_with('#') && !(indexed && indexed_component(s, kind)))
            && let Ok(uri) = fluent_uri::UriRef::parse(text)
            && let Some(pointer) = uri.fragment().and_then(|f| f.decode().to_string().ok())
            && pointer.starts_with('/')
            && root
                .pointer(&pointer)
                .is_ok_and(|v| v.kind() == ValueKind::Object)
        {
            edges.push((node.location().pointer, pointer.into_owned()));
        }
        if let Some(members) = node.members() {
            pending.extend(
                members
                    .map(|(_, v)| v)
                    .filter(|v| matches!(v.kind(), ValueKind::Array | ValueKind::Object)),
            );
        } else if let Some(items) = node.elements() {
            pending
                .extend(items.filter(|v| matches!(v.kind(), ValueKind::Array | ValueKind::Object)));
        }
    }
    let mut rejected = BTreeSet::new();
    for _ in 0..options.limits.reference_steps {
        check(control)?;
        if work.roots_left == 0 || work.remaining < work.graph_bytes {
            break;
        }
        let resource = document.resource(id).expect("admitted resource");
        let mut targets = BTreeMap::new();
        for (source, target) in &edges {
            check(control)?;
            if rejected.contains(target.as_str())
                || operation_site(&resource, target)
                || resource.schema_at(target).is_ok()
                || protocol_kind(&resource, target).is_some()
            {
                continue;
            }
            if let Some(expected) = protocol_kind(&resource, source) {
                let interpretation = targets.entry(target.as_str()).or_insert(Some(expected));
                if *interpretation != Some(expected) {
                    *interpretation = None;
                }
            }
        }
        targets.retain(|_, kind| kind.is_some());
        if targets.is_empty() {
            break;
        }
        // At most one adjustment for caller-supplied roots and one conflict retry.
        for _ in 0..3 {
            check(control)?;
            let count = targets.len().min(work.roots_left);
            let Some(remaining) = work.remaining.checked_sub(work.graph_bytes) else {
                return Ok(document);
            };
            if count == 0 {
                return Ok(document);
            }
            let mut layout = ResourceLayout::new();
            for (&pointer, &expected) in targets.iter().take(count) {
                check(control)?;
                layout = layout.protocol(pointer, expected.unwrap(), kind.edition());
            }
            let mut builder = DocumentBuilder::from_document(&document);
            if let Err(issue) = builder.enrich_layout_with_cancellation(id, layout, cancellation) {
                // Caller-supplied layouts and earlier passes share the client's root cap.
                if let Some(DiagnosticReason::Limit {
                    kind: LimitKind::GraphLayouts,
                    actual,
                    maximum,
                }) = issue.reason()
                {
                    work.roots_left = count.saturating_sub(actual.saturating_sub(*maximum));
                    if work.roots_left < count {
                        continue;
                    }
                }
                return stopped(&issue, "document-limit").map_or(Ok(document), Err);
            }
            work.remaining = remaining;
            match builder.build_with_cancellation(document.entry_resource().id(), cancellation) {
                Ok(enriched) => {
                    document = enriched;
                    work.roots_left -= count;
                    break;
                }
                Err(issue) if issue.code() == Code::ConflictingObjectContext && work.retry => {
                    let Some(at) = issue
                        .location()
                        .filter(|_| issue.source_context() == Some(root.source_context()))
                    else {
                        return Ok(document);
                    };
                    // A layout also types its descendants. Remove proposed roots enclosing
                    // the reported node, retaining independent roots for the retry.
                    let mut pointer = at.pointer.as_str();
                    let mut found = false;
                    while let Some((parent, _)) = pointer.rsplit_once('/') {
                        if let Some((target, _)) = targets.remove_entry(pointer) {
                            rejected.insert(target);
                            found = true;
                        }
                        pointer = parent;
                    }
                    if !found || targets.is_empty() {
                        return Ok(document);
                    }
                    work.retry = false;
                }
                Err(issue) => return stopped(&issue, "document-limit").map_or(Ok(document), Err),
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
                    fluent_uri::UriRef::parse(*uri).is_ok_and(|u| {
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
    let embedded = data.get("document");
    let bytes = if let Some(document) = embedded {
        document_text(document)?.as_bytes()
    } else if let Some(uri) = location {
        options
            .location_documents
            .get(uri)
            .ok_or_else(|| {
                Error::new(ErrorKind::Unsupported, "document-retrieval-unimplemented", Remedy::resource(uri).stated())
                    .with_message(Message::from("Source location ")
                        .value(crate::stop::quoted(&crate::needs::display_uri(uri)))
                        .fixed(" has no supplied entry document. Supply the original bytes for that URI or embed the entry document as document."))
            })?
            .as_ref()
    } else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "document-required",
            crate::Remedy::source_data("/document").stated(),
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
                error.message = Some(
                    Message::from("The entry document supplied for ")
                        .value(crate::stop::quoted(&crate::needs::display_uri(uri)))
                        .fixed(" has a load defect. ")
                        .part(&cause),
                );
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
        let mut cause = match edition.err().as_ref().and_then(Diagnostic::reason) {
            Some(DiagnosticReason::Version(VersionReason::Missing)) => {
                Message::from("The entry document lacks /openapi")
            }
            Some(DiagnosticReason::Version(VersionReason::Conflicting)) => {
                Message::from("The entry document declares both /openapi and /swagger")
            }
            Some(DiagnosticReason::Version(VersionReason::Malformed)) => {
                Message::from("The entry document has a malformed version at /openapi")
            }
            _ => match document.root().get("openapi") {
                Some(value) => Message::from("The entry document declares ")
                    .value(crate::stop::quoted(value.as_str().unwrap_or_default()))
                    .fixed(" at /openapi"),
                None => Message::from("The entry document declares a Swagger version at /swagger"),
            },
        };
        if let Some(declared_kind) = declared_kind {
            cause = cause
                .fixed(". Use source kind ")
                .fixed(declared_kind.label())
                .fixed(" or supply a description of kind ");
        } else {
            cause = cause.fixed(". A 3.0 description takes local.openapi-3.0.r3, 3.1 takes local.openapi-3.1.r3 and 3.2 takes local.openapi-3.2.r3. Supply a description of kind ");
        }
        cause = cause.fixed(kind.label()).fixed(if embedded.is_none() {
            " for that URI."
        } else {
            "."
        });
        let mut error = Error::new(
            ErrorKind::InvalidInput,
            "unqualified-description",
            Remedy::description("").stated(),
        )
        .with_message(cause);
        if malformed && kind == Kind::OpenApi32 {
            error.refusal_class = Some(crate::RefusalClass::NotValid);
        }
        return Err(entry_error(error));
    }
    let document = referenced_objects(document, kind, options, control, cancellation)?;
    Ok(Arc::new(SourceGraph {
        kind,
        source_text: data.text().into(),
        location_origin: location
            .and_then(|uri| url::Url::parse(uri).ok())
            .map(|url| url.origin().ascii_serialization()),
        retrieved: embedded.is_none(),
        document,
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
                kind,
                document,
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
            .saturating_add(profile.as_ref().map_or(0, Profile::retained_bytes))
            .saturating_add(metadata.retained_bytes())
            .saturating_add(512);
        remaining = remaining.checked_sub(cost).ok_or_else(|| {
            Error::new(
                ErrorKind::Limit,
                "result-limit",
                crate::Remedy::implementation_limit("result_bytes"),
            )
        })?;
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
        remaining = remaining
            .checked_sub(key.as_ref().map_or(0, String::len))
            .and_then(|n| n.checked_sub(note.as_ref().map_or(0, String::len)))
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Limit,
                    "result-limit",
                    crate::Remedy::implementation_limit("result_bytes"),
                )
            })?;
        unit.key = key;
        unit.key_note = note;
    }
    // An exact binding selects one of these keys. Pull names the other keys in its notice.
    let mut hierarchies = BTreeMap::<String, Vec<(&str, bool)>>::new();
    let selected = target.map(|(path, _, _)| hierarchy(path));
    let paths = root.get("paths");
    if target.is_none_or(|(path, _, _)| path.contains('{')) {
        for (key, item) in paths.iter().flat_map(|p| p.members().into_iter().flatten()) {
            if key.contains('{') {
                let template = hierarchy(key);
                if selected.as_ref().is_none_or(|s| *s == template) {
                    let referenced = target.is_none() && item.get("$ref").is_some();
                    hierarchies
                        .entry(template)
                        .or_default()
                        .push((key, referenced));
                }
            }
        }
    }
    let mut conflicts = BTreeMap::<String, Arc<Message>>::new();
    let mut referenced_path_templates = BTreeMap::new();
    for (template, keys) in hierarchies {
        if let [(key, referenced)] = keys.as_slice() {
            if *referenced {
                referenced_path_templates.insert(template, (*key).to_owned());
            }
            continue;
        }
        check(control)?;
        let names = Message::list(
            keys.into_iter()
                .map(|(key, _)| crate::stop::quoted(&crate::needs::display_uri(key))),
            ", ",
        );
        remaining = remaining.checked_sub(names.len()).ok_or_else(|| {
            Error::new(
                ErrorKind::Limit,
                "result-limit",
                crate::Remedy::implementation_limit("result_bytes"),
            )
        })?;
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
        referenced_path_templates,
        exhaustive,
        webhooks,
        #[cfg(test)]
        servers_examined: servers.examined,
        #[cfg(test)]
        servers_described: servers.described,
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
            .map_or_else(|| Remedy::description(pointer), Remedy::resource);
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
        Error::new(kind, "resource-admission", Remedy::description(pointer))
            .with_message(cause.fixed("."))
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
                Message::from(subject).fixed(": ").value(diagnostic),
                fallback.to_owned(),
            );
        }
    };
    let mut cause = Message::from(subject).fixed(" ").fixed(failure);
    if let Some(DiagnosticReason::YamlSyntax { message }) = diagnostic.reason() {
        cause = cause.fixed(": ").value(message);
    }
    let mut pointer = fallback.to_owned();
    if let Some(at) = diagnostic.location() {
        pointer.push_str(&at.pointer);
        if !pointer.is_empty() {
            cause = cause.fixed(" at ").value(crate::stop::quoted(&pointer));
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
        cause = cause.fixed(" at ").value(crate::stop::quoted(&pointer));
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
            "The client exhausted its source identifier counter (the maximum platform-sized unsigned integer) while assigning the description an identity.",
            Remedy::implementation("additional source identities"),
        )
    } else {
        (
            "A client resource bound stopped description analysis. The client did not identify which resource was exhausted.",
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
    pub message: Option<Arc<Message>>,
    pub rule: Option<&'static str>,
    pub remedy: Option<Box<Remedy>>,
}
impl From<&'static str> for ProfileFailure {
    fn from(code: &'static str) -> Self {
        Self {
            code,
            class: crate::stop::default_class(code),
            message: None,
            rule: None,
            remedy: None,
        }
    }
}

impl ProfileFailure {
    fn explained(code: &'static str, cause: Message, remedy: Remedy) -> NoProfile {
        NoProfile::Unsupported(Self {
            message: Some(Arc::new(cause)),
            remedy: Some(Box::new(remedy)),
            ..code.into()
        })
    }
}

/// Why [`profile`] has no profile for an operation.
enum NoProfile {
    /// The operation is unsupported, for this reason.
    Unsupported(ProfileFailure),
    /// The whole source's analysis stops: its budget is spent or it was cancelled.
    Stopped(Error),
}
impl From<&'static str> for NoProfile {
    fn from(reason: &'static str) -> Self {
        Self::Unsupported(reason.into())
    }
}
fn profile(
    kind: Kind,
    document: &Document,
    operation: &Operation,
    path_item: Option<&[Value]>,
    servers: &mut crate::server::Lists,
    budget: &mut usize,
    stop: Stop<'_>,
) -> Result<Profile, NoProfile> {
    let key_path = operation
        .path()
        .split(['?', '#'])
        .next()
        .unwrap_or_default();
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
        let names = template_names(operation.path());
        let mut seen = BTreeSet::new();
        if key_path.contains("//")
            || names
                .iter()
                .any(|name| name.contains(['?', '#']) || !seen.insert(*name))
        {
            return Err(ProfileFailure::explained("path-dot-segment-unusable",
                "The Paths key has an empty interior segment, a repeated expression or a query or fragment delimiter in an expression name (OA32-024).".into(),
                Remedy::description(operation.value().location().pointer)));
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
    // OAS 3.0.4 requires an Operation Object's `responses` (OA30-009): without it the
    // operation lacks a required field, so its target is unusable.
    if kind == Kind::OpenApi30 && operation.value().get("responses").is_none() {
        return Err("operation-responses-absent".into());
    }
    let d = match operation.describe_with_cancellation(stop.cancellation) {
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
                    Message::from("The effective security declaration at ")
                        .value(&pointer)
                        .fixed(" is ")
                        .fixed(received)
                        .fixed(". It must be an array of Security Requirement Objects (OA31-096, OA31-023)."),
                    Remedy::description(pointer),
                ));
            }
            // A list holding one parameter twice is unusable (OA31-029), and so is a
            // parameter declaration a kind rule makes unusable (OA31-023, OA31-031), which
            // the client refuses to describe; any other description it refuses is this
            // implementation's to report.
            if repeated(document, operation, stop.control)
                .map_err(NoProfile::Stopped)?
                .is_some()
            {
                return Err(PARAMETER_REPEATED.into());
            }
            return Err(
                match declaration_defect(document, operation, stop.control)
                    .map_err(NoProfile::Stopped)?
                {
                    Some(defect) => defect.code.into(),
                    None if response_defect(document, operation, &diagnostic).is_some() => {
                        "response-declaration-unusable".into()
                    }
                    None => NoProfile::Unsupported(ProfileFailure {
                        class: declaration_class(&diagnostic),
                        .."operation-description-unavailable".into()
                    }),
                },
            );
        }
    };
    // A template expression no path parameter corresponds to makes the target unusable
    // (OA31-031); the client describes such a target, and refuses every request built for it.
    if unmatched_template(operation.path(), &d.parameters).is_some() {
        return Err(TEMPLATE_UNMATCHED.into());
    }
    let security = alternatives(&d, document)?;
    let analyzed_servers = servers
        .effective(
            document,
            operation,
            path_item,
            budget,
            stop.control,
            stop.cancellation,
        )
        .map_err(NoProfile::Stopped)?;
    let (servers, server_failure) = match analyzed_servers {
        Ok(servers) => (servers, None),
        Err(failure) if failure.code == crate::server::URL_UNUSABLE => {
            (Arc::from([]), Some(failure))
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
    let mut raw_cookies = BTreeSet::new();
    let mut query_formats = crate::formats::Choices::new();
    let mut whole_query_formats = crate::formats::Choices::new();
    let mut unavailable = BTreeMap::new();
    let mut shared_keys = BTreeMap::new();
    let mut fixed_keys = BTreeSet::new();
    for param in d.parameters.iter() {
        let location = match param.location() {
            ParameterLocation::QueryString => "querystring",
            ParameterLocation::Path => "path",
            ParameterLocation::Query => "query",
            ParameterLocation::Header => "header",
            ParameterLocation::Cookie => "cookie",
        };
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
                fixed_keys.extend(param.api_keys.iter().cloned());
                "the Paths key already supplies it (OA31-091)"
            } else {
                "OpenAPI ignores that header parameter (OA31-032)"
            };
            unavailable.insert((location, compared), why);
            continue;
        }
        if !param.api_keys.is_empty() {
            shared_keys.insert((location, compared), param.api_keys.clone());
        }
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
        // Header names compare ignoring ASCII case. An optional header may be omitted.
        let name = if location == "header" {
            let lower = param.name().to_ascii_lowercase();
            if let Some(why) = header_rule(&lower, param.required()) {
                return Err(NoProfile::Unsupported(ProfileFailure {
                    class: Some(why.class),
                    .."header-parameter-unusable".into()
                }));
            }
            if lower != param.name() {
                header_names.insert(lower.clone(), param.name().to_owned());
            }
            if coding_header(&lower) {
                unsent(("header", lower.clone()), UNSENT_CODING_HEADER);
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
                        Message::from("The declared cookie name ")
                            .value(crate::stop::quoted(param.name()))
                            .fixed(" is not a token (OA32-015)."),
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
            unsent((location, name.clone()), UNSENT_MISSING_DESCRIPTION);
        }
        if trace && (matches!(location, "header" | "cookie") || !param.api_keys.is_empty()) {
            if param.required() {
                return Err(ProfileFailure::explained(
                    TRACE_UNSENDABLE,
                    Message::from("TRACE cannot send the required ")
                        .value(location)
                        .fixed(" parameter ")
                        .value(crate::stop::quoted(param.name()))
                        .fixed(" (OA31-109)."),
                    Remedy::description(raw.location().pointer),
                ));
            }
            unsent((location, name.clone()), UNSENT_TRACE);
        }
        if location == "query"
            && let Some(choice) = crate::formats::Choice::read(
                param.array_formats,
                param.schema_description().as_ref().map(|s| &s.value),
            )
        {
            query_formats.insert(name.clone(), choice);
        }
        if location == "querystring" {
            let media = raw
                .get("content")
                .and_then(|c| c.members()?.next().map(|(_, v)| v));
            if let Some(properties) = media.and_then(|m| m.get("schema")?.get("properties")) {
                for (field, schema) in properties.members().into_iter().flatten() {
                    if let Ok(formats) = operation.querystring_array_formats(param.name(), field)
                        && let Some(choice) = crate::formats::Choice::read(formats, Some(&schema))
                    {
                        whole_query_formats.insert(field.to_owned(), choice);
                    }
                }
            }
        } else if let Some(declared) = raw.get("content") {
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
            match representation(&declared).map_err(|failure| {
                if let NoProfile::Unsupported(_) = failure {
                    let keys = declared
                        .members()
                        .into_iter()
                        .flatten()
                        .map(|(key, _)| crate::stop::quoted(key));
                    ProfileFailure::explained(
                        "parameter-representation-unimplemented",
                        Message::from("The ")
                            .value(location)
                            .fixed(" parameter ")
                            .value(crate::stop::quoted(param.name()))
                            .fixed(" declares content under ")
                            .part(&Message::list(keys, ", "))
                            .fixed(", which this implementation cannot serialize for a parameter."),
                        Remedy::implementation("the declared parameter media"),
                    )
                } else {
                    failure
                }
            })? {
                Ok(representation) => {
                    content.insert((location, name.clone()), Some(representation));
                }
                // A form media type, or text in a charset other than UTF-8 or US-ASCII,
                // cannot be sent. An optional parameter can be omitted.
                Err(why) if param.required() => {
                    let is_structured_form =
                        declared.members().into_iter().flatten().any(|(k, _)| {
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
                    return Err(NoProfile::Unsupported(ProfileFailure {
                        class: Some(class),
                        .."content-parameter-unusable".into()
                    }));
                }
                Err(why) => {
                    content.insert((location, name.clone()), None);
                    unsent((location, name.clone()), why);
                }
            }
        } else if !styled {
            let mut message = Message::from("The ")
                .value(location)
                .fixed(" parameter ")
                .value(crate::stop::quoted(param.name()))
                .fixed(" declares ");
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
        let explode = raw.get("explode").and_then(|v| v.as_bool());
        // `allowReserved` applies to query parameters only (OA31-065); elsewhere it changes
        // nothing.
        if location == "query" && raw.get("content").is_none() {
            let reserved = raw
                .get("allowReserved")
                .is_some_and(|v| v.as_bool() == Some(true));
            let explode = explode.unwrap_or(style.as_deref() == Some("form"));
            let style = match style.as_deref() {
                Some("spaceDelimited") => QueryKind::SpaceDelimited,
                Some("pipeDelimited") => QueryKind::PipeDelimited,
                Some("deepObject") => QueryKind::DeepObject,
                _ => QueryKind::Form,
            };
            // A combination OAS marks `n/a`, `deepObject` without `explode` and a delimited
            // style exploded, serializes no value (OA31-059), an exclusion of the kinds
            // (OA31-132); and `deepObject` under a name holding a bracket, its delimiter's
            // written form, cannot be sent (OA31-067). A required such parameter makes the
            // target unusable, and a value for an optional one cannot be sent.
            let combination = match style {
                QueryKind::DeepObject => false,
                QueryKind::SpaceDelimited | QueryKind::PipeDelimited => explode,
                QueryKind::Form => false,
            };
            let bracketed = style == QueryKind::DeepObject && name.contains(['[', ']']);
            if combination || bracketed {
                if param.required() {
                    return Err(if combination {
                        "parameter-style-unusable".into()
                    } else {
                        "parameter-name-unusable".into()
                    });
                }
                unsent(
                    ("query", name.clone()),
                    if combination && style == QueryKind::DeepObject {
                        UNSENT_DEEP_OBJECT
                    } else if combination {
                        UNSENT_COMBINATION
                    } else {
                        UNSENT_BRACKET
                    },
                );
            }
            query_styles.insert(
                name.clone(),
                QueryStyle {
                    style,
                    explode,
                    reserved,
                },
            );
        }
        if location == "path"
            && raw.get("content").is_none()
            && key_path.split('/').any(|segment| {
                segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) == Some(name.as_str())
            })
        {
            let style = match style.as_deref() {
                Some("label") => Style::Label,
                Some("matrix") => Style::Matrix,
                _ => Style::Simple,
            };
            let explode = explode.unwrap_or(false);
            path_styles.insert(name.clone(), PathStyle { style, explode });
        }
        if location == "cookie"
            && param.required()
            && content.get(&(location, name.clone())) == Some(&Some(Representation::Json))
        {
            parameter_repairs.insert(
                (location, name.clone()),
                format!("{}/content", raw.location().pointer),
            );
        }
        parameters
            .entry(location)
            .or_default()
            .insert(name, param.required());
    }
    if let Some(code) = unusable(&security) {
        // No alternative is usable at this destination, including when all need a
        // certificate this host lacks (OA31-100, Q121 and Q176).
        return Err(NoProfile::Unsupported(ProfileFailure {
            class: Some(crate::RefusalClass::Unusable),
            ..code.into()
        }));
    }
    let security: Vec<_> = security
        .into_iter()
        .map(|(mut alternative, defects)| {
            alternative.defective |= alternative.certificate;
            alternative.defects = defects;
            alternative
        })
        .collect();
    // OAS 3.0.4 makes consumers ignore the request body where HTTP leaves request content
    // vague, and RFC 9110 gives OPTIONS and TRACE content no use (OA30-013): such a target
    // has no Request Body Object, whatever its Operation Object declares.
    let request_body = d.request_body.as_ref().filter(|_| {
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
                "TRACE declares a required request body. TRACE cannot send content (OA31-109)."
                    .into(),
                Remedy::description(body.declaration.target.location().pointer),
            ));
        }
        if !security.is_empty()
            && security
                .iter()
                .all(|alternative| !alternative.schemes.is_empty())
        {
            return Err(ProfileFailure::explained(TRACE_UNSENDABLE,
                "Every security alternative for TRACE requires credentials. TRACE cannot send credentials (OA31-109).".into(),
                Remedy::description(format!("{}/security", operation.value().location().pointer)),
            ));
        }
    }
    let body = request_body
        .map(|body| {
            crate::media::RequestMedia::declared(
                body,
                &crate::form_schema::Reader {
                    document,
                    limits: stop.limits,
                    control: stop.control,
                    cancellation: stop.cancellation,
                    openapi30: kind == Kind::OpenApi30,
                },
                budget,
            )
        })
        .transpose()
        .map_err(NoProfile::Stopped)?
        .transpose()?;
    let responses =
        crate::media::ResponseMedia::read(&d).map_err(|()| "response-media-key-unusable")?;
    Ok(Profile {
        kind,
        trace,
        distinct: crate::security::distinct(&security),
        security,
        body_required: operation.method() == Method::Query
            || request_body.is_some_and(|b| b.required),
        body,
        responses,
        servers,
        server_failure,
        parameters,
        header_names,
        parameter_repairs,
        unsendable,
        content,
        path_styles,
        query_styles,
        unavailable,
        shared_keys,
        fixed_keys,
        raw_cookies,
        query_formats,
        whole_query_formats,
    })
}
/// How a `content` parameter's one media type represents its value, `Ok(Err(rule))` when
/// the kinds say it cannot be sent, with the rule that says so: a form media type, whose
/// representation holds its own encoding (OA31-063), or text in a charset other than UTF-8
/// or US-ASCII (OA31-074). The client represents JSON other than `text/json`,
/// and `text/plain` without a charset or in UTF-8; another media type, `text/json`
/// included, is this implementation's to refuse. In a query the client form-serializes the name with the
/// value, one pair in one spelling, as the kinds do (R3-6).
fn representation(
    declared: &dynamic_openapi_client::exact::Value,
) -> Result<Result<Representation, Unsent>, NoProfile> {
    const UNIMPLEMENTED: &str = "parameter-representation-unimplemented";
    let mut keys = declared.members().ok_or(UNIMPLEMENTED)?;
    let (Some((key, _)), None) = (keys.next(), keys.next()) else {
        return Err(UNIMPLEMENTED.into());
    };
    let media = crate::media::Media::parse(key)
        .filter(crate::media::Media::concrete)
        .ok_or(UNIMPLEMENTED)?;
    let charset = media.parameter("charset");
    Ok(match media.row() {
        crate::media::Row::Json if media.client_json() && charset.is_none_or(|c| c == "utf-8") => {
            Ok(Representation::Json)
        }
        crate::media::Row::Form | crate::media::Row::Multipart => Err(UNSENT_FORM_CONTENT),
        crate::media::Row::Text if charset.is_some_and(|c| !matches!(c, "utf-8" | "us-ascii")) => {
            Err(UNSENT_CHARSET)
        }
        crate::media::Row::Text if media.is("text", "plain") && charset != Some("us-ascii") => {
            Ok(Representation::Text {
                utf8: charset == Some("utf-8"),
            })
        }
        _ => return Err(UNIMPLEMENTED.into()),
    })
}
/// The rule that makes a header parameter of this name, in lowercase, make its target
/// unusable when required: a kind-owned field (OA31-104), a field a header parameter
/// cannot be sent as (OA31-108), or a name that is not a token (OA31-071).
fn header_rule(lower: &str, required: bool) -> Option<Unsent> {
    if !required {
        None
    } else if coding_header(lower) {
        Some(Unsent {
            class: crate::RefusalClass::Unusable,
            ..UNSENT_CODING_HEADER
        })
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

fn coding_header(lower: &str) -> bool {
    matches!(
        lower,
        "accept-encoding" | "content-encoding" | "content-length"
    )
}

/// The rule that makes a target unusable for a parameter `reason`, and what a report says
/// of it: the first effective
/// parameter, in the order analysis reads them, that makes the target unusable for that
/// reason, named by `in` and name. `None` for another reason, or when the operation cannot
/// be described again.
pub(crate) fn unusable_parameter(
    operation: &Operation,
    reason: &str,
    control: &dyn WorkControl,
) -> Result<Option<(&'static str, Message, String)>, Error> {
    use crate::stop::quoted;
    if !matches!(
        reason,
        "header-parameter-unusable" | "content-parameter-unusable" | "parameter-style-unusable"
    ) {
        return Ok(None);
    }
    let Ok(d) = operation.describe() else {
        return Ok(None);
    };
    for param in &d.parameters {
        check(control)?;
        let location = match param.location() {
            ParameterLocation::QueryString => "querystring",
            ParameterLocation::Path => "path",
            ParameterLocation::Query => "query",
            ParameterLocation::Header => "header",
            ParameterLocation::Cookie => "cookie",
        };
        if reason == "parameter-style-unusable" {
            let raw = &param.resolved().target;
            if location != "query" || !param.required() || raw.get("content").is_some() {
                continue;
            }
            let explode = raw.get("explode").and_then(|v| v.as_bool()) == Some(true);
            let style = raw.get("style");
            match style.as_ref().and_then(Value::as_str) {
                Some("deepObject") if !explode => {
                    let said = Message::from("The required query parameter ")
                        .value(quoted(param.name()))
                        .fixed(" cannot be sent because ")
                        .fixed(UNSENT_DEEP_OBJECT.why)
                        .fixed(".");
                    return Ok(Some((
                        UNSENT_DEEP_OBJECT.rule,
                        said,
                        raw.location().pointer,
                    )));
                }
                Some("spaceDelimited" | "pipeDelimited") if explode => return Ok(None),
                _ => continue,
            }
        }
        if reason == "header-parameter-unusable" {
            if location != "header" {
                continue;
            }
            if let Some(why) = header_rule(&param.name().to_ascii_lowercase(), param.required()) {
                let said = Message::from(
                    "No binding can call this target because the required header parameter ",
                )
                .value(quoted(param.name()))
                .fixed(" cannot be sent: ")
                .fixed(why.why)
                .fixed(".");
                return Ok(Some((
                    why.rule,
                    said,
                    if why == UNSENT_HEADER_TOKEN {
                        format!("{}/name", param.resolved().target.location().pointer)
                    } else {
                        param.resolved().target.location().pointer
                    },
                )));
            }
        } else if param.required()
            && let Some(declared) = param.resolved().target.get("content")
            && let Ok(Err(why)) = representation(&declared)
        {
            let said = Message::from("The required ")
                .value(location)
                .fixed(" parameter ")
                .value(quoted(param.name()))
                .fixed(" cannot be sent because ")
                .fixed(why.why)
                .fixed(".");
            return Ok(Some((
                why.rule,
                said,
                param.resolved().target.location().pointer,
            )));
        }
    }
    Ok(None)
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
    /// An API key whose name is not a token.
    KeyName(String),
    /// A header API key with a name that is not a token: the scheme and its name.
    KeyHeaderName(String, String),
    /// A header API key at a field an API key cannot use: the scheme and the field.
    KeyHeader(String, String),
    /// Two credentials at one name of a location: the location and the name.
    Shared(&'static str, String),
    QueryOccupied(String, String),
}
impl Defect {
    /// What a report says of it.
    pub(crate) fn phrase(&self) -> Message {
        use crate::stop::quoted;
        match self {
            Self::Excluded(scheme, value) => Message::default()
                .value(quoted(scheme))
                .fixed(" declares the http scheme ")
                .value(quoted(value))
                .fixed(", which the kind excludes (OA31-132)"),
            Self::Certificate(scheme) => Message::default().value(quoted(scheme)).fixed(concat!(
                " is a mutualTLS scheme, which needs HTTPS and a client ",
                "certificate (OA31-098), and this implementation holds no ",
                "client certificate",
            )),
            Self::Undefined30(scheme) => Message::default().value(quoted(scheme)).fixed(concat!(
                " is a mutualTLS scheme, which OpenAPI 3.0 does not define, ",
                "so it is malformed (OA30-024, OA31-023)",
            )),
            Self::Undefined(name) => Message::default()
                .value(quoted(name))
                .fixed(" names no security scheme the document declares (OA31-022)"),
            Self::KeyName(scheme) => Message::from("the API key ")
                .value(quoted(scheme))
                .fixed(" is named by no token"),
            Self::KeyHeaderName(scheme, field) => Message::from("the API key ")
                .value(quoted(scheme))
                .fixed(" declares the header name ")
                .value(quoted(field))
                .fixed(", which is not a token (OA31-098)"),
            Self::KeyHeader(scheme, field) => Message::from("the API key ")
                .value(quoted(scheme))
                .fixed(" goes in the header ")
                .value(quoted(field))
                .fixed(", which an API key cannot use (OA31-104, OA31-108, OA31-114)"),
            Self::QueryOccupied(scheme, name) => Message::from("the query API key ").value(quoted(scheme)).fixed(" has no place for ").value(quoted(name)).fixed(" beside the query supplied by the Paths key or querystring parameter (OA31-098, OA32-031)"),
            Self::Shared(location, name) => Message::from("two of its credentials go in the ")
                .value(location)
                .fixed(" ")
                .value(quoted(name)),

        }
    }
}

/// Each effective security alternative of the described operation `d`, with what makes it
/// unusable, empty when nothing does. A requirement's scope or role names never change the
/// request; an OAuth or OpenID Connect scheme's facts go to the challenge's `oauth2`
/// annotation, unless the scheme was declared outside the entry document, `entry`: its URLs
/// would choose where an application sends the user to sign in, and such a resource is
/// live input. `Err` for a scheme this implementation does not implement. A defect
/// disables only the alternative that has it.
fn alternatives(
    d: &dynamic_openapi_client::inspect::EffectiveOperationDescription,
    document: &Document,
) -> Result<Vec<(crate::security::Alternative, Vec<Defect>)>, &'static str> {
    use crate::security::{Alternative, Family};
    use dynamic_openapi_client::inspect::SecurityScheme;
    let key = d.path.split('#').next().unwrap_or(&d.path);
    let fixed: BTreeSet<_> = key
        .split_once('?')
        .into_iter()
        .flat_map(|(_, query)| query.split('&'))
        .filter(|p| !p.contains(['{', '}']))
        .flat_map(|pair| url::form_urlencoded::parse(pair.as_bytes()).map(|(n, _)| n.into_owned()))
        .collect();
    let whole_query = d
        .parameters
        .iter()
        .any(|p| p.location() == ParameterLocation::QueryString);
    let source_id = document.root().source_context().id;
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
        let mut occupied = BTreeMap::new();
        let mut defects = Vec::new();
        // A name no declared scheme answers to makes only its alternative unusable
        // (OA31-023, OA31-098). It stays among the alternative's names, so the alternative
        // is never the anonymous one, nor the same set as another.
        for name in &a.undefined_schemes {
            alternative.schemes.insert(name.clone(), Family::Undefined);
            defects.push(Defect::Undefined(name.clone()));
        }
        for r in &a.requirements {
            alternative.deprecated |= document
                .version()
                .as_deref()
                .is_some_and(|v| v.starts_with("3.2."))
                && r.declaration
                    .target
                    .get("deprecated")
                    .and_then(|v| v.as_bool())
                    == Some(true);
            let declared_here = r.declaration.target.source_context().id == source_id;
            let (family, location, name) = match &r.scheme {
                SecurityScheme::Bearer { .. } => (Family::Bearer, "header", "authorization"),
                SecurityScheme::OAuth2 { flows } => {
                    if declared_here {
                        alternative.oauth2.insert(
                            r.name.clone(),
                            oauth2(
                                flows,
                                None,
                                &a.requirements
                                    .iter()
                                    .filter(|other| {
                                        group_for.get(&other.name) == group_for.get(&r.name)
                                    })
                                    .flat_map(|other| other.scopes.iter().cloned())
                                    .collect::<Vec<_>>(),
                            ),
                        );
                    }
                    (Family::Bearer, "header", "authorization")
                }
                SecurityScheme::OpenIdConnect { url } => {
                    if declared_here {
                        alternative
                            .oauth2
                            .insert(r.name.clone(), oauth2(&[], Some(url), &r.scopes));
                    }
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
                // An `http` scheme other than `basic` and `bearer` makes its alternative
                // unusable (OA31-098), a scheme the kinds exclude (OA31-132). The scheme's
                // own `type` decides: the client labels such a scheme `http:<scheme>` but
                // passes any other `type` it does not know through as written, which may
                // read the same.
                SecurityScheme::Unsupported { .. }
                    if r.declaration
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
                    let header = target
                        .get("in")
                        .is_some_and(|v| v.as_str() == Some("header"));
                    defects.push(if header && token(&name) {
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
                    if r.declaration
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
                    alternative.certificate = true;
                    alternative
                        .schemes
                        .insert(r.name.clone(), Family::Certificate);
                    defects.push(Defect::Certificate(r.name.clone()));
                    continue;
                }
                _ => return Err("security-unimplemented"),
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
                    && (whole_query
                        || fixed.contains(name)
                            && !d.parameters.iter().any(|p| {
                                p.location() == ParameterLocation::Query
                                    && p.name() == name
                                    && p.supplied_by_key()
                            }))
                {
                    defects.push(Defect::QueryOccupied(r.name.clone(), name.into()));
                }
                if !token(name) {
                    defects.push(if location == "header" {
                        Defect::KeyHeaderName(r.name.clone(), name.to_owned())
                    } else {
                        Defect::KeyName(r.name.clone())
                    });
                } else if location == "header" && (unsendable_header(name) || owned_header(name)) {
                    defects.push(Defect::KeyHeader(r.name.clone(), name.to_owned()));
                }
            }
            let field = (location, compared);
            alternative.fields.insert(field.clone());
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
            if matches!(family, Family::Key(_)) || extra.is_some() {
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
                alternative.descriptions.insert(r.name.clone(), text);
            }
            alternative.schemes.insert(r.name.clone(), family);
        }
        // A `mutualTLS` scheme alone leaves `certificate` to say so.
        alternative.defective |= defects
            .iter()
            .any(|defect| !matches!(defect, Defect::Certificate(_)));
        security.push((alternative, defects));
    }
    Ok(security)
}

/// Why no alternative of `security` is usable, `None` when one is or none is declared: every
/// one names a scheme the kinds exclude (`security-scheme-excluded`); one is unusable only
/// for the client certificate this implementation does not hold, so an implementation
/// holding one could call the target (`security-unimplemented`); or a kind rule makes each
/// one unusable (`security-alternative-unusable`).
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

/// What a report says of a target no security alternative of which can be used, for
/// `reason` ([`unusable`]): each distinct alternative by its scheme names, and what makes it
/// unusable. `None` when the operation cannot be described again or has no such reason.
pub(crate) fn unusable_security(
    document: &Document,
    operation: &Operation,
    reason: &str,
    control: &dyn WorkControl,
) -> Result<Option<(Message, String)>, Error> {
    use crate::stop::quoted;
    check(control)?;
    let Ok(d) = operation.describe() else {
        return Ok(None);
    };
    let Ok(security) = alternatives(&d, document) else {
        return Ok(None);
    };
    if unusable(&security) != Some(reason) {
        return Ok(None);
    }
    let mut seen = BTreeSet::new();
    let mut said = Vec::new();
    let undefined = undefined_scheme_pointer(&d);
    let mut pointer = undefined.clone().or_else(|| {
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
        check(control)?;
        if !seen.insert(alternative.schemes.keys().collect::<Vec<_>>()) {
            continue;
        }
        if pointer.is_none() {
            pointer = defects.iter().find_map(|defect| {
                let scheme = match defect {
                    Defect::Excluded(name, _)
                    | Defect::Certificate(name)
                    | Defect::Undefined30(name)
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
                    Defect::Undefined(_) | Defect::Shared(_, _) | Defect::QueryOccupied(_, _) => {
                        return None;
                    }
                };
                Some(format!(
                    "/components/securitySchemes/{}",
                    crate::request::pointer_token(scheme)
                ))
            });
        }
        let names = Message::list(alternative.schemes.keys().map(|n| quoted(n)), " and ");
        let phrases: Vec<Message> = defects.iter().map(Defect::phrase).collect();
        said.push(
            Message::default()
                .part(&names)
                .fixed(": ")
                .part(&Message::join(phrases, ", and ")),
        );
    }
    let mut message = Message::join(said, "; ").fixed(".");
    if undefined.is_some() {
        message.push_str(" Define the named scheme to keep this requirement.");
    }
    Ok(Some((
        message,
        pointer.unwrap_or_else(|| "/components/securitySchemes".into()),
    )))
}

pub(crate) fn undefined_scheme_pointer(
    description: &dynamic_openapi_client::inspect::EffectiveOperationDescription,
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
/// Read the entry document's OAuth facts once. Endpoint references retain their
/// spelling until a credential challenge knows which API server was elected.
fn oauth2(
    flows: &[dynamic_openapi_client::inspect::OAuthFlowDescription],
    metadata: Option<&str>,
    scopes: &[String],
) -> crate::security::OAuth2 {
    let flow = |name: &str| flows.iter().find(|f| f.flow == name);
    let authorization = ["authorizationCode", "implicit"]
        .into_iter()
        .find_map(|name| flow(name)?.authorization_url.as_deref());
    let token = ["authorizationCode", "clientCredentials", "password"]
        .into_iter()
        .find_map(|name| flow(name)?.token_url.as_deref());
    let refresh = [
        "authorizationCode",
        "clientCredentials",
        "password",
        "implicit",
    ]
    .into_iter()
    .find_map(|name| flow(name)?.refresh_url.as_deref());
    let endpoints = [
        ("authorizationUrl", authorization),
        ("tokenUrl", token),
        ("refreshUrl", refresh),
        ("metadataUrl", metadata),
    ]
    .into_iter()
    .filter_map(|(key, url)| Some((key, url?.to_owned())))
    .collect();
    let scopes = (!scopes.is_empty()).then(|| {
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
        serde_json_compat::Value::Object(described).to_string()
    });
    crate::security::OAuth2 { endpoints, scopes }
}
/// Whether `value` is cookie-octets (RFC 6265 section 4.1.1): US-ASCII characters other
/// than controls, whitespace, `"`, `,`, `;` and `\`, which a cookie pair carries unchanged.
pub(crate) fn cookie_octets(value: &str) -> bool {
    value
        .bytes()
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
                    Code::Limit => "did not identify which resource was exhausted",
                    Code::MissingReference => "whose target is absent",
                    _ => "requires resource bytes that have not been supplied",
                }));
            }
        }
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
}
