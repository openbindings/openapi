//! Pull projection: how one target is offered as a natural operation, the binding data that
//! runs it with no evaluator, and the schemas both refer to.
//!
//! The projection is this implementation's, not the kinds': the kinds leave everything about
//! pull but the target inventory to the implementation. Its rules are in the package README.
//!
//! - **Input.** A closed object: one member per effective parameter under its declared
//!   name, then `payload` for a declared request body. A required parameter whose schema admits
//!   one value is no member; its slot is a constant. A name two locations share is qualified
//!   by location (`query_id`) for the later location only, in the order path, query, header,
//!   cookie, and the payload keeps `payload`.
//! - **Binding data.** `{path, method}`, `media` only when the kinds' media rules would not
//!   choose, and a member map naming each slot's member.
//! - **Output.** What the kinds' response reading yields for the documented 2xx responses,
//!   by exact code, then `2XX`, then `default` when no 2xx is declared: one schema, or an
//!   `anyOf` of the distinct ones. A media range, whose content may be read in more than
//!   one way, gives any value unless pull selects a concrete representation. Under the 3.2
//!   kind a JSON sequence gives one value per record, and an event stream one per dispatched
//!   event, each what `itemSchema` says; what its `schema` says of the whole content is
//!   disclosed.
//! - **Schemas.** Every schema a reference reaches is relocated under the OBI's `schemas`,
//!   each reference rewritten to `#/schemas/<key>`. Requests keep `readOnly` properties
//!   as optional under 3.1 and omit them under 3.0. Responses omit `writeOnly` properties. A schema
//!   whose request or response side differs from it is relocated a second time under
//!   `<key>-Input` or `<key>-Output`. OpenAPI 3.0 schemas are written as JSON Schema
//!   2020-12. No `$id`, anchor or network reference is ever written: what cannot be carried
//!   is left out and disclosed.
use crate::{
    Error, Kind,
    analysis::{self, Profile, Unit},
    check,
    media::{Media, Row},
    needs::Needs,
};
use dynamic_openapi_client::{
    Cancellation, Document, ParameterLocation,
    exact::{Value, ValueKind},
    graph::{ReferenceKind, ResourceHandle, ResourceNeedKind},
    inspect::{EffectiveOperationDescription, ResponseDescription},
    schema::{SchemaDescription, SchemaHandle, SchemaReferenceKind},
};
use openbindings::{JsonRef, JsonValue, WorkControl};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

/// The input member pull writes for request content.
pub(crate) const PAYLOAD_MEMBER: &str = "payload";

const NO_DEEP_OBJECT: &str = "deepObject requires an object and the schema admits none";

#[derive(Default)]
struct StyleShape {
    reason: Option<String>,
    nested: Vec<String>,
}

/// The values a schema is asked whether it rules out.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Values {
    Null,
    Boolean,
    Number,
    Integer,
    /// A number under text parameter content, including an integer (OA31-063).
    TextNumber,
    String,
    Array,
    Object,
    EmptyObject,
    /// The null of a member sent as octets, which a simple `not` can rule out too.
    OctetNull,
    /// An array with such a null. A schema admitting no array rules it out.
    OctetNullItem,
}
impl Values {
    /// The name `type` gives them and the kind of JSON value they are.
    fn typed(self) -> (&'static str, ValueKind) {
        match self {
            Self::Null | Self::OctetNull => ("null", ValueKind::Null),
            Self::Boolean => ("boolean", ValueKind::Boolean),
            Self::Number | Self::TextNumber => ("number", ValueKind::Number),
            Self::Integer => ("integer", ValueKind::Number),
            Self::String => ("string", ValueKind::String),
            Self::Array | Self::OctetNullItem => ("array", ValueKind::Array),
            Self::Object | Self::EmptyObject => ("object", ValueKind::Object),
        }
    }
}
/// A text parameter can carry 7 even when one conjunct requires a number and
/// another requires an integer. Test those overlapping types together.
const TEXT_PARAMETER: [Values; 3] = [Values::String, Values::Boolean, Values::TextNumber];
/// The values a style can write as one text.
const SCALARS: [Values; 4] = [
    Values::String,
    Values::Boolean,
    Values::Number,
    Values::Integer,
];
/// The values whose JSON can hold no quotation mark, which a cookie cannot carry. Strings
/// and objects with a member always hold one.
const UNQUOTED: [Values; 6] = [
    Values::Null,
    Values::Boolean,
    Values::Number,
    Values::Integer,
    Values::Array,
    Values::EmptyObject,
];

/// A simple negated assertion rules out null only when null satisfies the whole
/// subschema. An unexamined assertion could make the negation admit null.
fn accepts_null(schema: &Value) -> bool {
    schema.as_bool() == Some(true)
        || schema.members().is_some_and(|mut members| {
            members.all(|(key, value)| match key {
                "type" => {
                    value.as_str() == Some("null")
                        || value
                            .elements()
                            .is_some_and(|mut types| types.any(|ty| ty.as_str() == Some("null")))
                }
                "const" => value.kind() == ValueKind::Null,
                "enum" => value
                    .elements()
                    .is_some_and(|mut items| items.any(|v| v.kind() == ValueKind::Null)),
                // Other assertions in the supported 3.1 dialects apply to strings,
                // numbers, arrays or objects. These applicators need further evaluation.
                "$schema" | "$ref" | "$dynamicRef" | "not" | "allOf" | "anyOf" | "oneOf" | "if" => {
                    false
                }
                _ => true,
            })
        })
}

/// A JSON value being written. Copied numbers keep their exact tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum J {
    /// A number or `null`, as its exact token.
    Raw(String),
    /// JSON text shared by every value that carries it, such as a constant several
    /// bindings write: cloning it copies no text.
    Shared(Rc<str>),
    Str(String),
    Bool(bool),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}
impl<K: Into<String>> From<BTreeMap<K, J>> for J {
    fn from(members: BTreeMap<K, J>) -> Self {
        Self::Obj(members.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }
}
impl From<crate::binding::MediaChoice<'_>> for J {
    fn from(choice: crate::binding::MediaChoice<'_>) -> Self {
        match choice.media().filter(|_| !choice.nested()) {
            Some(media) => Self::str(&media),
            None => Self::Shared(choice.text().into()),
        }
    }
}
impl J {
    fn obj(members: Vec<(&str, J)>) -> Self {
        Self::Obj(
            members
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )
    }
    pub fn str(text: &str) -> Self {
        Self::Str(text.to_owned())
    }
    /// The empty schema, which every value satisfies.
    fn any() -> Self {
        Self::Obj(Vec::new())
    }
    /// The schema of a string, or one in Base64.
    fn string(base64: bool) -> Self {
        let mut members = vec![("type", Self::str("string"))];
        if base64 {
            members.push(("contentEncoding", Self::str("base64")));
        }
        Self::obj(members)
    }
    pub fn write(&self, out: &mut String) {
        match self {
            Self::Raw(token) => out.push_str(token),
            Self::Shared(text) => out.push_str(text),
            Self::Str(text) => string(text, out),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::Arr(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Self::Obj(members) => {
                out.push('{');
                for (index, (name, value)) in members.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    string(name, out);
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
        }
    }
    pub fn text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }
    /// An exact copy of a description's value.
    fn copy(value: &Value) -> Self {
        match value.kind() {
            ValueKind::Null | ValueKind::Number => Self::Raw(value.raw().to_owned()),
            ValueKind::Boolean => Self::Bool(value.as_bool() == Some(true)),
            ValueKind::String => Self::str(value.as_str().unwrap_or_default()),
            ValueKind::Array => Self::Arr(
                value
                    .elements()
                    .into_iter()
                    .flatten()
                    .map(|v| Self::copy(&v))
                    .collect(),
            ),
            ValueKind::Object => Self::Obj(
                value
                    .members()
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| (k.to_owned(), Self::copy(&v)))
                    .collect(),
            ),
        }
    }
}
fn string(text: &str, out: &mut String) {
    out.push_str(&serde_json_compat::to_string(text).unwrap_or_else(|_| "\"\"".into()));
}

/// Which side of an exchange a schema describes: what is sent, or what is received.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Side {
    Request,
    Response,
    RequestPredicate,
    ResponsePredicate,
    RequestGuard,
    ResponseGuard,
}
impl Side {
    /// Forgetting a property's type can make a second alternative match,
    /// invert a negation, or change which conditional arm applies. Keep its
    /// constraint in predicates, including references reached from them.
    fn predicate(self) -> Self {
        match self {
            Self::Request | Self::RequestPredicate => Self::RequestPredicate,
            Self::Response | Self::ResponsePredicate => Self::ResponsePredicate,
            Self::RequestGuard | Self::ResponseGuard => self,
        }
    }
    /// Only guard a declaration that the ordinary side would have omitted.
    /// Its constraints affect matches. Its samples must not be introduced by
    /// checking the match, even through a reference or a nested schema.
    fn guarded_field(self, kind: Kind) -> Option<Self> {
        match self {
            Self::RequestPredicate if kind.draft4_subset() => Some(Self::RequestGuard),
            Self::ResponsePredicate => Some(Self::ResponseGuard),
            _ => None,
        }
    }
    fn guards_samples(self) -> bool {
        matches!(self, Self::RequestGuard | Self::ResponseGuard)
    }
    /// The property flag that changes a schema on this side.
    fn flag(self) -> &'static str {
        match self {
            Self::Request | Self::RequestPredicate | Self::RequestGuard => "readOnly",
            Self::Response | Self::ResponsePredicate | Self::ResponseGuard => "writeOnly",
        }
    }
    fn keeps_flagged(self, kind: Kind) -> bool {
        self.guards_samples()
            || matches!(self, Self::RequestPredicate | Self::ResponsePredicate)
            || (self == Self::Request && !kind.draft4_subset())
    }
    fn index(self) -> usize {
        // The ordinary side already accounts for every potentially
        // affected location, including properties of referenced schemas.
        match self {
            Self::Request | Self::RequestPredicate => 0,
            Self::Response | Self::ResponsePredicate => 1,
            Self::RequestGuard => 2,
            Self::ResponseGuard => 3,
        }
    }
    fn suffix(self) -> &'static str {
        match self {
            Self::Request => "-Input",
            Self::Response => "-Output",
            Self::RequestPredicate => "-InputCheck",
            Self::ResponsePredicate => "-OutputCheck",
            Self::RequestGuard => "-InputGuard",
            Self::ResponseGuard => "-OutputGuard",
        }
    }
}

/// A loss of fidelity a pull discloses, by reason code.
pub(crate) const SCHEMA_LOSS: &str = "schema-not-projected";
pub(crate) const HEADERS_LOSS: &str = "response-headers-not-projected";
pub(crate) const DEFAULT_RESPONSE: &str = "default-success-response";
pub(crate) const DEFAULT_ONLY: &str = "default-only-success-response";
pub(crate) const MEDIA_LOSS: &str = "response-schema-not-projected";
/// A sequential response's schema of the whole sequence, which no one-record value carries.
pub(crate) const SEQUENCE_LOSS: &str = "sequence-constraints-not-projected";
pub(crate) const CALLBACKS_LOSS: &str = "callbacks-not-represented";
pub(crate) const PARAMETER_LOSS: &str = "parameter-not-sendable";
/// A required parameter whose schema admits one value that a call could not send: the
/// input keeps it as a member, and a call giving it that value is refused.
pub(crate) const CONSTANT_LOSS: &str = "parameter-constant-unsendable";
pub(crate) const BODY_LOSS: &str = "request-body-not-sendable";
/// A form member or array item projected as canonical Base64, disclosed once per member.
pub(crate) const OCTETS_LOSS: &str = "form-member-octets";
/// A target offered only because a caller's base URL can reach it: every effective server
/// names a scheme the kinds exclude, and without a base URL a call refuses.
pub(crate) const SERVER_LOSS: &str = "server-base-url-required";
/// Why a target whose required form body nothing can be sent under is not offered.
pub(crate) const FORM_UNIMPLEMENTED: &str = "form-body-unimplemented";
/// The response view's cookie rule in the success header disclosure.
pub(crate) const COOKIE_API_KEY: &str = "A declared cookie API key takes the cookie as context.";
pub(crate) const COOKIE_NOT_PROJECTED: &str =
    "The operation's output never carries the cookie that Set-Cookie sets (OA31-123).";
pub(crate) const HEADERS_NOT_PROJECTED: &str = "The operation's output leaves out the declared headers and the cookie that Set-Cookie sets (OA31-123).";
pub(crate) const HEADERS_STEP: &str = "The binding's output map can add headers at /output/header.";
/// The message of each disclosure.
pub(crate) fn loss_message(code: &str) -> &'static str {
    match code {
        SCHEMA_LOSS => "Part of the source schema could not be projected.",
        DEFAULT_RESPONSE => {
            "The output includes the default response, which can describe an undeclared 2xx status."
        }
        DEFAULT_ONLY => {
            "The output comes only from the default response, which can describe an undeclared 2xx status."
        }
        HEADERS_LOSS => {
            "The success responses declare headers, which the operation's output does not carry."
        }
        MEDIA_LOSS => {
            "The response is read as a string or its media allows several interpretations. The output can omit constraints if a schema is declared."
        }
        SEQUENCE_LOSS => {
            "Each output value is one record of the sequential success response, so the output leaves out what the response schema says of the whole sequence."
        }
        CALLBACKS_LOSS => "The operation declares callbacks, which no operation here represents.",
        BODY_LOSS => {
            "This implementation cannot send the optional request body, so the operation's input leaves it out."
        }
        SERVER_LOSS => {
            "No effective server is http or https (OA31-093), so a call needs server.baseUrl in context."
        }
        CONSTANT_LOSS => {
            "A call would refuse the only value a required parameter admits, so the operation's input keeps the parameter."
        }
        _ => "An optional parameter cannot be sent, so the operation's input leaves it out.",
    }
}

/// A parameter a projection leaves out of the operation's input, or keeps as a member in
/// place of the constant its schema admits: its location, its declared name, and why.
#[derive(Clone, Debug)]
pub(crate) struct Dropped {
    pub location: &'static str,
    pub name: String,
    /// The rule that makes it unsendable, when one does.
    pub rule: Option<&'static str>,
    /// Why: for a parameter left out, a clause such as "its name is not a token
    /// (OA31-071)"; for a constant, the sentence a call refusing it says.
    pub why: String,
}
impl Dropped {
    /// What a report says of it: the parameter, then why.
    pub fn sentence(&self, constant: bool) -> String {
        let quoted = crate::stop::quoted(&self.name);
        if constant {
            format!(
                "A call would refuse the only value of the required {} parameter {quoted}, so the operation's input keeps it. {}",
                self.location, self.why
            )
        } else {
            format!(
                "The operation's input leaves out the optional {} parameter {quoted}: {}.",
                self.location, self.why
            )
        }
    }
}

/// The native request's parameter locations, in its order.
pub(crate) const LOCATIONS: [&str; 6] = [
    "path",
    "query",
    "header",
    "cookie",
    "querystring",
    crate::binding::FORM_DATA,
];
/// A parameter's `in`, as the description and the native request write it.
pub(crate) fn place(location: ParameterLocation) -> &'static str {
    match location {
        ParameterLocation::Path => "path",
        ParameterLocation::Query => "query",
        ParameterLocation::Header => "header",
        ParameterLocation::Cookie => "cookie",
        ParameterLocation::QueryString => "querystring",
    }
}

/// A schema relocated under the OBI's `schemas`.
pub(crate) struct Relocated {
    /// Its JSON text; empty while it is being written.
    pub schema: String,
    /// The keys its references name.
    pub refs: BTreeSet<String>,
    /// Whether a source schema or keyword in it could not be read, so `{}` stands for that
    /// schema, or the keyword is missing.
    pub unread: bool,
    /// What it leaves out, and what the references that do not resolve here need.
    pub needs: Needs,
}

#[derive(Debug)]
pub(crate) struct Omission {
    pub code: &'static str,
    pub message: Option<String>,
    pub remedy: crate::Remedy,
}

impl Omission {
    fn new(code: &'static str, remedy: crate::Remedy) -> Self {
        Self {
            code,
            message: None,
            remedy,
        }
    }

    fn required_style(label: &str, reason: &str, pointer: String) -> Self {
        Self {
            code: "required-style-value-unsendable",
            message: Some(format!(
                "The required {label} cannot be sent because {reason} (OA31-059)."
            )),
            remedy: crate::Remedy::description(pointer),
        }
    }
}

/// A notice about an input slot or one of its members.
#[derive(Clone)]
pub(crate) struct InputNote {
    pub code: &'static str,
    pub message: String,
    pub location: &'static str,
    pub name: String,
    pub nested: Option<String>,
}

impl InputNote {
    /// `left` says that some security alternative supplies no value for a required parameter.
    fn credential(
        location: &'static str,
        parameter: &str,
        member: Option<&str>,
        left: bool,
    ) -> Self {
        let subject = member.map_or_else(
            || format!("{location} parameter"),
            |_| "query form member".into(),
        );
        Self {
            code: "parameter-credential",
            message: format!(
                "The {subject} {} is optional in the operation's input, because a credential of the chosen login can supply it (OA31-098).{}",
                crate::stop::quoted(member.unwrap_or(parameter)),
                if left {
                    " The description requires it, so a call under any other security alternative needs it in the input."
                } else {
                    ""
                }
            ),
            location,
            name: parameter.into(),
            nested: member.map(str::to_owned),
        }
    }
}

pub(crate) fn simple_scalar(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "string" => Some(("string", r#"{"type":"string"}"#)),
        "integer" => Some(("integer", r#"{"type":"integer"}"#)),
        "number" => Some(("number", r#"{"type":"number"}"#)),
        "boolean" => Some(("boolean", r#"{"type":"boolean"}"#)),
        _ => None,
    }
}
/// Exact subset used for the failure-output proof. Keep the member-count
/// bound tied to this list. In particular, neither format nor a dialect
/// declaration is evidence for dropping a possible assertion.
pub(crate) const SCALAR_FIELDS: &[&str] = &[
    "type",
    "title",
    "description",
    "examples",
    "default",
    "deprecated",
    "$comment",
];

/// Supplementary facts for a selected non-success response, independent of
/// which success representation the binding asks for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FailureBody {
    Empty,
    Scalar {
        name: &'static str,
        schema: &'static str,
    },
    Unknown(&'static str),
}

/// What a pull offers for one target.
pub(crate) struct Projection {
    /// Fresh pull omitted the selector because every success representation projects alike.
    pub shared_response: bool,
    /// This variant projects the binding's own request representation.
    pub authored_body: bool,
    pub input: String,
    pub output: Option<String>,
    /// The binding data, without `x-` members: `{path, method, media?, input}`, whose
    /// `input` is the member map. Its text is charged to the projection's budget once.
    pub data: JsonValue,
    /// The keys the input and the output refer to directly.
    pub input_refs: BTreeSet<String>,
    pub output_refs: BTreeSet<String>,
    /// Whether the output schema, or a schema it reaches, holds one that could not be read.
    pub output_unread: bool,
    /// Whether the output schema itself leaves a constraint out.
    pub output_omits: bool,
    /// Whether output values come one record at a time from a sequential response.
    pub records: bool,
    /// The absolute reference when the whole output is a missing external schema in
    /// the ordinary 200 JSON response.
    pub external_output_reference: Option<String>,
    /// The input members whose schema, or a schema it reaches, holds one that could not be
    /// read.
    pub unread_members: BTreeSet<String>,
    /// Each loss disclosed, once, by reason code. [`PARAMETER_LOSS`] and [`CONSTANT_LOSS`]
    /// are disclosed once for each parameter in `dropped` and `unsent_constants` instead.
    pub losses: Vec<&'static str>,
    /// The optional parameters the input leaves out, since a value for one cannot be sent.
    pub dropped: Vec<Dropped>,
    /// The required parameters whose one admitted value a call could not send.
    pub unsent_constants: Vec<Dropped>,
    /// Form members projected as canonical Base64.
    pub octets: Vec<String>,
    pub urlencoded: bool,
    pub legacy_binary: Vec<String>,
    /// Why the optional body is left out, and what to do unless the kind rules it out.
    pub body_reason: Option<(String, Option<crate::Remedy>)>,
    pub notes: Vec<(&'static str, String, Option<crate::Remedy>)>,
    pub request_media_note: Option<(String, crate::Remedy)>,
    pub input_notes: Vec<InputNote>,
    pub part_choices: Vec<crate::form::PartChoice>,
    /// The context guidance when a success response declares `Set-Cookie`.
    pub cookie_context: Option<&'static str>,
    /// When a success response declares another header, whether the response view exposes one.
    pub other_success_headers: Option<bool>,
    /// Whether every documented success response the output is read from declares content,
    /// so that an output member map's body member is always present.
    pub content: bool,
    /// The lowercase names of the header fields every documented success response declares
    /// required and the response view exposes, so that an output member map's member for
    /// one is always present.
    pub headers: BTreeSet<String>,
    /// What the unresolved references on each side need, including the schemas it reaches.
    pub input_needs: Needs,
    pub output_needs: Needs,
}

impl Projection {
    /// The schema of the member supplying the projected body slot. When pull omits
    /// that slot, a parameter can take the plain name `payload`.
    pub fn payload_schema<'v>(&self, input: JsonRef<'v>) -> Option<JsonRef<'v>> {
        let member = self.data.get("input")?.get("body")?.as_str()?;
        input.get("properties")?.get(&member)
    }
}

/// Why fresh pull writes a response selector or leaves it out.
enum ResponseChoice {
    Selected(Media),
    SharedOutput,
    Unselected,
}

/// Which response declarations contribute to the output.
#[derive(Clone, Copy)]
enum OutputMedia<'a> {
    All,
    Selected(&'a Media),
    /// Return one schema only if every representation gives it with the same reading.
    Common(&'a Media),
}

impl Kind {
    fn schema_base(self) -> &'static str {
        if self == Self::Swagger20 {
            "/definitions/"
        } else {
            "/components/schemas/"
        }
    }
}
// The profile already filtered Swagger media by method, status and schema presence.
fn entries<'a>(
    kind: Kind,
    response: &'a ResponseDescription,
    content: Option<&'a Value>,
) -> impl Iterator<Item = (&'a str, Value)> + 'a {
    let native = kind == Kind::Swagger20;
    content
        .filter(|_| !native)
        .and_then(Value::members)
        .into_iter()
        .flatten()
        .chain(
            response
                .media
                .iter()
                .take(if native { response.media.len() } else { 0 })
                .map(|m| (m.media_type.as_str(), response.declaration.target.clone())),
        )
}
struct ResponseFields {
    schema: Option<Value>,
    item_schema: Option<Value>,
}

// Full inspection already resolved response media references. Match its descriptors
// in authored key order, skipping keys the client did not describe (as for request
// media). Follow no second chain and never read a schema beside a 3.2 reference.
fn response_fields<'a>(
    kind: Kind,
    response: &'a ResponseDescription,
    entries: impl Iterator<Item = (&'a str, Value)> + 'a,
) -> impl Iterator<Item = (&'a str, ResponseFields)> + 'a {
    let mut described = response.media.iter().peekable();
    entries.map(move |(key, raw)| {
        let media = described.next_if(|m| m.media_type == key);
        let fields = if kind == Kind::OpenApi32 && raw.get("$ref").is_some() {
            ResponseFields {
                schema: media
                    .and_then(|m| m.schema.as_ref())
                    .map(|s| s.value.clone()),
                item_schema: media
                    .and_then(|m| m.item_schema.as_ref())
                    .map(|s| s.value.clone()),
            }
        } else {
            ResponseFields {
                schema: raw.get("schema"),
                item_schema: raw.get("itemSchema"),
            }
        };
        (key, fields)
    })
}

struct SuccessView {
    content: bool,
    required_headers: BTreeSet<String>,
    set_cookie: bool,
    other_headers: Option<bool>,
}

/// A schema's identity in the resource graph: its resource's position and its pointer.
type Identity = (usize, String);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reach {
    Assertions,
    Annotations,
}

/// A schema's resource, source identity, offset in that source, and the edges to follow.
type ReachNode = (usize, usize, usize, Reach);

/// What a pull needs to know about one relocated schema before writing it.
struct Facts {
    /// Directional changes and, separately, changes under a guarded property.
    changes: [bool; 4],
    /// The schemas its references reach.
    edges: Vec<Identity>,
}

/// What one schema being written collects.
#[derive(Default)]
struct Emit {
    refs: BTreeSet<String>,
    /// Whether a schema or a keyword could not be read.
    unread: bool,
    /// What is left out, and what the references that do not resolve here need.
    needs: Needs,
}
impl Emit {
    /// Leave out a keyword pull understands and cannot write.
    fn omit(&mut self, value: &Value) {
        self.needs.omitted(&value.location().pointer);
    }
    /// Leave out a schema or a keyword that could not be read.
    fn skip(&mut self, value: &Value) {
        self.unread = true;
        self.omit(value);
    }
    /// Fold what one input member's schema collected into its side's, keeping the member's
    /// own loss and the keys its schema refers to directly.
    fn fold(&mut self, member: Emit) -> (bool, BTreeSet<String>) {
        self.unread |= member.unread;
        self.refs.extend(member.refs.iter().cloned());
        self.needs.extend(&member.needs);
        (member.unread, member.refs)
    }
}

const SCHEMA_KEYWORDS: [&str; 11] = [
    "additionalProperties",
    "items",
    "contains",
    "not",
    "if",
    "then",
    "else",
    "propertyNames",
    "unevaluatedItems",
    "unevaluatedProperties",
    "contentSchema",
];
const SCHEMA_MAPS: [&str; 3] = ["properties", "patternProperties", "dependentSchemas"];
const SCHEMA_ARRAYS: [&str; 4] = ["allOf", "anyOf", "oneOf", "prefixItems"];
/// Keywords never written: identifiers, anchors and dialects the relocation replaces, the
/// definitions every reference into which is relocated, and OpenAPI's `discriminator`,
/// whose mapping holds OpenAPI references.
const DROPPED: [&str; 8] = [
    "$schema",
    "$id",
    "$anchor",
    "$dynamicAnchor",
    "$vocabulary",
    "$defs",
    "definitions",
    "discriminator",
];
/// The Schema Object fields of OpenAPI 3.0 (OAS 3.0.4 section 4.8.24); others carry no
/// meaning there and are not written, so none gains one under JSON Schema 2020-12.
const OAS30: [&str; 36] = [
    "title",
    "multipleOf",
    "maximum",
    "exclusiveMaximum",
    "minimum",
    "exclusiveMinimum",
    "maxLength",
    "minLength",
    "pattern",
    "maxItems",
    "minItems",
    "uniqueItems",
    "maxProperties",
    "minProperties",
    "required",
    "enum",
    "type",
    "allOf",
    "oneOf",
    "anyOf",
    "not",
    "items",
    "properties",
    "additionalProperties",
    "description",
    "format",
    "default",
    "nullable",
    "discriminator",
    "readOnly",
    "writeOnly",
    "xml",
    "externalDocs",
    "example",
    "deprecated",
    "$ref",
];
/// Keywords that constrain no value.
const ANNOTATIONS: [&str; 13] = [
    "title",
    "description",
    "$comment",
    "deprecated",
    "readOnly",
    "writeOnly",
    "example",
    "examples",
    "default",
    "format",
    "contentMediaType",
    "contentEncoding",
    "$schema",
];
/// Keywords that would admit fewer values without the keyword beside them, so each is left
/// out with it.
const COMPANIONS: [(&str, &str); 5] = [
    ("additionalProperties", "properties"),
    ("additionalProperties", "patternProperties"),
    ("items", "prefixItems"),
    ("contains", "minContains"),
    ("type", "nullable"),
];
const SIMPLE_TYPES: [&str; 7] = [
    "array", "boolean", "integer", "null", "number", "object", "string",
];

/// Projects the targets of one prepared source. Relocated schemas are shared by every
/// target it projects.
pub(crate) struct Projector<'a> {
    pub selection_left: usize,
    pub response_facts: Option<Box<[(String, FailureBody)]>>,
    kind: Kind,
    /// The prepared source's document, which resolves the references a response's headers
    /// hold.
    document: Document,
    resources: Vec<ResourceHandle>,
    control: &'a dyn WorkControl,
    cancellation: &'a Cancellation,
    /// What remains of the budget for the projection's output and reference analysis.
    budget: usize,
    /// The request prefix. Claims use the source's keys and emission applies the prefix.
    key_prefix: &'a str,
    /// The client's limits, which bound the deepest schema projected.
    limits: dynamic_openapi_client::Limits,
    /// Each claimed key, with the schema and side it was claimed for.
    names: BTreeMap<String, (Identity, Option<Side>)>,
    /// The suffix the next claim of each name tries first, once one of its suffixes is
    /// claimed.
    suffixes: BTreeMap<String, usize>,
    bases: BTreeMap<Identity, String>,
    variants: BTreeMap<(Identity, Side), String>,
    facts: BTreeMap<Identity, Facts>,
    /// Whether a schema is written wider than its source, along either kind of edge.
    losses: BTreeMap<ReachNode, bool>,
    /// Directional annotations reachable along a property's chain of references.
    flags: BTreeMap<(usize, usize, usize, &'static str), bool>,
    /// Whether each relocated schema's side differs from it, by side, once settled.
    differs: [BTreeMap<Identity, bool>; 4],
    /// Keys claimed and not yet written, with what they relocate.
    pending: Vec<(String, Identity, Side)>,
    pub relocated: BTreeMap<String, Relocated>,
    /// Each constant a member map's slot carries, by the identity of the value, written
    /// and charged once however many bindings carry it.
    constants: BTreeMap<Identity, Rc<str>>,
    cookie_api_key: Option<bool>,
    /// What the last output read of record sequences.
    read_records: bool,
    /// Steps taken by the loops whose work grows with the schemas: key claims and side
    /// propagation.
    #[cfg(test)]
    pub steps: usize,
}
impl<'a> Projector<'a> {
    pub fn new(
        prepared: &analysis::Prepared,
        control: &'a dyn WorkControl,
        cancellation: &'a Cancellation,
        budget: usize,
        limits: &dynamic_openapi_client::Limits,
    ) -> Self {
        let document: &Document = &prepared.document;
        let resources: Vec<_> = document.resources().collect();
        let entry_id = document.entry_resource().id();
        let entry = resources
            .iter()
            .position(|r| r.id() == entry_id)
            .unwrap_or_default();
        let mut projector = Self {
            selection_left: 0,
            response_facts: None,
            kind: prepared.kind,
            document: document.clone(),
            resources,
            control,
            cancellation,
            budget,
            key_prefix: "",
            limits: limits.clone(),
            names: BTreeMap::new(),
            suffixes: BTreeMap::new(),
            bases: BTreeMap::new(),
            variants: BTreeMap::new(),
            facts: BTreeMap::new(),
            losses: BTreeMap::new(),
            flags: BTreeMap::new(),
            differs: Default::default(),
            pending: Vec::new(),
            relocated: BTreeMap::new(),
            constants: BTreeMap::new(),
            cookie_api_key: None,
            read_records: false,
            #[cfg(test)]
            steps: 0,
        };
        // The entry document's components claim their own names first, so a key never
        // depends on which operations reach which schema first: each name that already fits
        // the key grammar is its own key, and then the others, made to fit, claim theirs in
        // the order of their pointers, so neither depends on document order.
        let root = document.entry_resource().root();
        let components = if prepared.kind == Kind::Swagger20 {
            root.get("definitions")
        } else {
            root.get("components").and_then(|c| c.get("schemas"))
        };
        let mut names: Vec<&str> = components
            .iter()
            .flat_map(|c| c.members().into_iter().flatten().map(|(name, _)| name))
            .collect();
        names.sort_by_key(|name| (base_name(name) != *name, escape(name)));
        for name in names {
            let identity = (
                entry,
                format!("{}{}", prepared.kind.schema_base(), escape(name)),
            );
            let key = projector.claim(&base_name(name), (identity.clone(), None));
            projector.bases.insert(identity, key);
        }
        projector
    }

    /// Names of entry components, including components no operation reaches.
    pub fn take_schema_names(
        &mut self,
        held: Option<JsonRef<'_>>,
    ) -> Result<BTreeSet<String>, Error> {
        let entry = self.document.entry_resource().id();
        // A move can remove the last use of a component's directional projection.
        // Check the held spelling against the same facts and name allocator that
        // produced it before treating the name as an author's alias.
        for member in held.and_then(JsonRef::members).into_iter().flatten() {
            let Some(spelled) = member.name.as_str() else {
                continue;
            };
            let Some(name) = spelled.strip_prefix(self.key_prefix) else {
                continue;
            };
            if self.names.contains_key(name) {
                continue;
            }
            let candidate = name
                .rsplit_once('_')
                .filter(|(_, n)| n.parse::<usize>().is_ok_and(|n| n >= 2))
                .map_or(name, |(base, _)| base);
            let Some((base, side)) = [
                Side::Request,
                Side::Response,
                Side::RequestPredicate,
                Side::ResponsePredicate,
                Side::RequestGuard,
                Side::ResponseGuard,
            ]
            .into_iter()
            .find_map(|s| candidate.strip_suffix(s.suffix()).map(|base| (base, s))) else {
                continue;
            };
            let Some((identity, None)) = self.names.get(base).cloned() else {
                continue;
            };
            if self.resources[identity.0].id() == entry
                && identity
                    .1
                    .strip_prefix(self.kind.schema_base())
                    .is_some_and(|key| !key.contains('/'))
                && let Ok(handle) = self.resources[identity.0].schema_at(&identity.1)
            {
                self.learn(&identity, &handle)?;
                if self.differs(&identity, side)? {
                    self.claim(candidate, (identity, Some(side)));
                }
            }
        }
        Ok(std::mem::take(&mut self.names)
            .into_iter()
            .filter_map(|(name, ((resource, pointer), _))| {
                (self.resources[resource].id() == entry
                    && pointer
                        .strip_prefix(self.kind.schema_base())
                        .is_some_and(|key| !key.contains('/')))
                .then_some(name)
            })
            .collect())
    }

    pub fn with_key_prefix(mut self, key_prefix: &'a str) -> Self {
        self.key_prefix = key_prefix;
        self
    }

    /// Charge output bytes or reference-analysis work to the projection's budget.
    fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        self.budget = self
            .budget
            .checked_sub(bytes)
            .ok_or_else(|| Error::over_results("pull-result-limit"))?;
        Ok(())
    }

    /// A form body's projected object schema with each member sent as octets made the
    /// Base64 string its value is (or an array of them), as other octet content is
    /// projected: the member's value is a canonical Base64 string, whatever its source
    /// schema says. Only the members the projected `properties` list are rewritten, so one
    /// the request side leaves out, such as a `readOnly` one, stays out. One pass over the
    /// properties, each looked up once among the members rewritten, each rewritten schema
    /// charged to the budget, and cancellation checked as it goes.
    fn as_base64(
        &mut self,
        root: &mut J,
        source: &Value,
        members: &[(String, crate::form::Projected)],
    ) -> Result<(), Error> {
        use crate::form::Projected;
        let rewritten: BTreeMap<&str, Projected> = members
            .iter()
            .filter(|(_, projected)| *projected != Projected::AsDeclared)
            .map(|(name, projected)| (name.as_str(), *projected))
            .collect();
        if rewritten.is_empty() {
            return Ok(());
        }
        let J::Obj(object) = root else {
            return Ok(());
        };
        let Some((_, J::Obj(properties))) = object.iter_mut().find(|(k, _)| k == "properties")
        else {
            return Ok(());
        };
        properties.retain(|(name, _)| rewritten.get(name.as_str()) != Some(&Projected::Omitted));
        let source_properties = source.get("properties");
        for (name, slot) in properties.iter_mut() {
            check(self.control)?;
            #[cfg(test)]
            BASE64_EXAMINED.with(|e| e.set(e.get() + 1));
            let mut schema = match rewritten.get(name.as_str()) {
                Some(Projected::Base64 { nullable }) => binary_schema(*nullable),
                Some(Projected::Base64Items {
                    nullable,
                    nullable_items,
                }) => J::obj(vec![
                    ("type", type_name("array", *nullable)),
                    ("items", binary_schema(*nullable_items)),
                ]),
                Some(Projected::AsDeclared | Projected::Omitted) | None => continue,
            };
            if Side::Request.keeps_flagged(self.kind)
                && let Some(property) = source_properties.as_ref().and_then(|p| p.get(name))
                && let Some(handle) = self.handle(&property)
                && self.flagged(&property, self.resource(&handle), Side::Request)?
                && let J::Obj(fields) = &mut schema
            {
                fields.push(("readOnly".into(), J::Bool(true)));
            }
            self.charge(schema.text().len())?;
            *slot = schema;
        }
        Ok(())
    }

    /// Claim `name`, or the first of `name_2`, `name_3`, ... that is free, for `claim`.
    /// Each schema and side is claimed once, and a claimed key is never released, so every
    /// suffix of `name` below the next one it would try is taken: the search resumes there,
    /// and claiming many schemas of one name takes steps linear in their number.
    fn claim(&mut self, name: &str, claim: (Identity, Option<Side>)) -> String {
        let mut candidate = name.to_owned();
        let mut suffix = None;
        loop {
            #[cfg(test)]
            {
                self.steps += 1;
            }
            match self.names.get(&candidate) {
                None => {
                    self.names.insert(candidate.clone(), claim);
                    if let Some(n) = suffix {
                        self.suffixes.insert(name.to_owned(), n + 1);
                    }
                    return candidate;
                }
                Some(owner) if *owner == claim => return candidate,
                Some(_) => {
                    let n = match suffix {
                        Some(n) => n + 1,
                        None => self.suffixes.get(name).copied().unwrap_or(2),
                    };
                    suffix = Some(n);
                    candidate = format!("{name}_{n}");
                }
            }
        }
    }

    fn resource(&self, handle: &SchemaHandle) -> usize {
        let id = handle.resource().id();
        self.resources
            .iter()
            .position(|r| r.id() == id)
            .unwrap_or_default()
    }
    /// The handle of a schema the description holds, if the client indexes it as one.
    fn handle(&self, value: &Value) -> Option<SchemaHandle> {
        let id = value.source_context().id;
        let resource = self
            .resources
            .iter()
            .find(|r| r.root().source_context().id == id)?;
        resource.schema_at(&value.location().pointer).ok()
    }
    fn handle_at(&self, resource: usize, value: &Value) -> Option<SchemaHandle> {
        self.resources
            .get(resource)?
            .schema_at(&value.location().pointer)
            .ok()
    }
    /// The schema a `$ref` (or a static `$dynamicRef`) of the schema at `handle` reaches.
    /// `Ok(None)` when it cannot be resolved here, which the caller discloses.
    fn target(&self, handle: &SchemaHandle) -> Result<Option<SchemaHandle>, Error> {
        self.resolve(handle, None)
    }
    /// [`Self::target`], noting in `needs` what a reference that does not resolve here
    /// needs.
    fn resolve(
        &self,
        handle: &SchemaHandle,
        mut needs: Option<&mut Needs>,
    ) -> Result<Option<SchemaHandle>, Error> {
        check(self.control)?;
        let Ok(edges) = handle.references() else {
            return Ok(None);
        };
        // At most one of each keyword; a `$ref` is preferred, as it is static.
        let mut found = None;
        for edge in edges {
            let preferred = edge.kind() == SchemaReferenceKind::Ref;
            if found.is_some() && !preferred {
                continue;
            }
            found = match edge.resolve_static_with_cancellation(self.cancellation) {
                Ok(resolved) if !resolved.requires_dynamic_scope() => {
                    Some(resolved.target().clone())
                }
                Ok(_) => {
                    if let Some(n) = needs.as_deref_mut() {
                        n.omitted(&edge.authored().location().pointer);
                    }
                    None
                }
                Err(diagnostic) => {
                    if let Some(error) = analysis::stopped(&diagnostic, "description-limit") {
                        return Err(error);
                    }
                    if let Some(needs) = needs.as_deref_mut() {
                        needs.schema_edge(&diagnostic, &edge, self.kind);
                    }
                    None
                }
            };
            if preferred {
                break;
            }
        }
        Ok(found)
    }
    fn identity(&self, handle: &SchemaHandle) -> Identity {
        (self.resource(handle), handle.authored().location().pointer)
    }

    /// A nested resource can use a different vocabulary from its parent.
    /// Check the resource before assigning meaning to any of its keywords.
    fn unreadable_dialect(&self, value: &Value, resource: usize) -> bool {
        !self.kind.draft4_subset()
            && value.get("$schema").is_some()
            && self
                .handle_at(resource, value)
                .is_none_or(|h| !h.keywords_supported())
    }

    /// Whether a property's schema carries this side's flag, itself or through the
    /// references it starts with.
    fn flagged(&mut self, value: &Value, resource: usize, side: Side) -> Result<bool, Error> {
        if self.unreadable_dialect(value, resource) {
            return Ok(false);
        }
        let (mut value, mut resource) = (value.clone(), resource);
        let mut path = BTreeSet::new();
        let flagged = loop {
            check(self.control)?;
            let reference = value.get("$ref").is_some();
            let siblings_count = !(self.kind.draft4_subset() && reference);
            if siblings_count && value.get(side.flag()).and_then(|v| v.as_bool()) == Some(true) {
                break true;
            }
            if !reference {
                break false;
            }
            // Follow the same authored reference on each visit. Once a position
            // recurs without a flag the remaining cycle cannot supply one.
            let offset = value.raw().as_ptr().addr() - value.source().as_ptr().addr();
            let position = (resource, value.source_context().id, offset, side.flag());
            if let Some(result) = self.flags.get(&position) {
                break *result;
            }
            if !path.insert(position) {
                break false;
            }
            self.charge(1)?;
            let Some(handle) = self.handle_at(resource, &value) else {
                break false;
            };
            let Some(target) = self.target(&handle)? else {
                break false;
            };
            if !target.keywords_supported() {
                break false;
            }
            resource = self.resource(&target);
            value = target.authored();
        };
        self.flags.extend(path.into_iter().map(|at| (at, flagged)));
        Ok(flagged)
    }
    /// Flagged properties whose declaration or requirement changes on this side.
    fn changed_properties(
        &mut self,
        value: &Value,
        resource: usize,
        side: Side,
    ) -> Result<BTreeSet<String>, Error> {
        let mut changed = BTreeSet::new();
        if self.kind.draft4_subset() && value.get("$ref").is_some() {
            return Ok(changed);
        }
        // A 3.1 request changes only required readOnly properties.
        let only_required =
            side.keeps_flagged(self.kind) && side.guarded_field(self.kind).is_none();
        let required = only_required.then(|| {
            value
                .get("required")
                .iter()
                .flat_map(|v| v.elements().into_iter().flatten())
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<BTreeSet<_>>()
        });
        if let Some(properties) = value.get("properties")
            && let Some(members) = properties.members()
        {
            for (name, property) in members {
                if required.as_ref().is_none_or(|r| r.contains(name))
                    && property.kind() == ValueKind::Object
                    && self.flagged(&property, resource, side)?
                {
                    changed.insert(name.to_owned());
                }
            }
        }
        Ok(changed)
    }

    /// The facts of a relocated schema, and of every schema it reaches.
    fn learn(&mut self, identity: &Identity, handle: &SchemaHandle) -> Result<(), Error> {
        let mut work = vec![(identity.clone(), handle.clone())];
        while let Some((identity, handle)) = work.pop() {
            if self.facts.contains_key(&identity) {
                continue;
            }
            let mut facts = Facts {
                changes: [false; 4],
                edges: Vec::new(),
            };
            let mut found = Vec::new();
            if handle.keywords_supported() {
                self.walk(&handle.authored(), identity.0, &mut facts, &mut found, 0)?;
            }
            for (target_identity, target) in found {
                facts.edges.push(target_identity.clone());
                work.push((target_identity, target));
            }
            self.facts.insert(identity, facts);
        }
        Ok(())
    }
    /// Collect one schema's own facts, not crossing references.
    fn walk(
        &mut self,
        value: &Value,
        resource: usize,
        facts: &mut Facts,
        found: &mut Vec<(Identity, SchemaHandle)>,
        depth: usize,
    ) -> Result<(), Error> {
        if value.kind() != ValueKind::Object
            || depth > self.limits.depth
            || self.unreadable_dialect(value, resource)
        {
            return Ok(());
        }
        check(self.control)?;
        let reference = value.get("$ref").is_some() || value.get("$dynamicRef").is_some();
        if reference
            && let Some(handle) = self.handle_at(resource, value)
            && let Some(target) = self.target(&handle)?
        {
            found.push((self.identity(&target), target));
        }
        if self.kind.draft4_subset() && value.get("$ref").is_some() {
            return Ok(());
        }
        for side in [Side::Request, Side::Response] {
            facts.changes[side.index()] |=
                !self.changed_properties(value, resource, side)?.is_empty();
        }
        let samples = ["default", "examples", "example"]
            .into_iter()
            .any(|name| value.get(name).is_some());
        let guard_request = samples || facts.changes[Side::Request.index()];
        let guard_response = samples || facts.changes[Side::Response.index()];
        facts.changes[Side::RequestGuard.index()] |= guard_request;
        facts.changes[Side::ResponseGuard.index()] |= guard_response;
        for (_, sub) in self.subschemas(value) {
            self.walk(&sub, resource, facts, found, depth + 1)?;
        }
        Ok(())
    }
    /// Each subschema of a schema object, under the keyword that holds it.
    fn subschemas(&self, value: &Value) -> Vec<(String, Value)> {
        subschemas(value, self.kind)
    }

    /// Whether a relocated schema's `side` differs from it: it, or a schema it reaches,
    /// changes a property or its requirement on that side. Every schema it reaches is settled at once: the
    /// flag spreads from each schema that changes a property or its requirement itself back along the
    /// references that reach it, and a schema settled before is not entered again, so each
    /// schema and reference is visited once however the schemas are named or ordered.
    fn differs(&mut self, identity: &Identity, side: Side) -> Result<bool, Error> {
        let settled = &self.differs[side.index()];
        if let Some(differs) = settled.get(identity) {
            return Ok(*differs);
        }
        let facts = &self.facts;
        // Every unsettled schema the identity reaches, who refers to each, and where the
        // flag starts: a schema leaving a property out itself, or one settled as differing.
        let mut reach: BTreeSet<&Identity> = BTreeSet::new();
        let mut referrers: BTreeMap<&Identity, Vec<&Identity>> = BTreeMap::new();
        let mut spread = Vec::new();
        let mut work = vec![identity];
        while let Some(at) = work.pop() {
            #[cfg(test)]
            {
                self.steps += 1;
            }
            if let Some(differs) = settled.get(at) {
                if *differs {
                    spread.push(at);
                }
                continue;
            }
            if !reach.insert(at) {
                continue;
            }
            check(self.control)?;
            let facts = facts.get(at);
            if facts.is_some_and(|f| f.changes[side.index()]) {
                spread.push(at);
            }
            for edge in facts.into_iter().flat_map(|f| &f.edges) {
                referrers.entry(edge).or_default().push(at);
                work.push(edge);
            }
        }
        let mut differing: BTreeSet<&Identity> = BTreeSet::new();
        while let Some(at) = spread.pop() {
            #[cfg(test)]
            {
                self.steps += 1;
            }
            if differing.insert(at) {
                spread.extend(referrers.get(at).into_iter().flatten().copied());
            }
        }
        let result = differing.contains(identity);
        let newly: Vec<_> = reach
            .into_iter()
            .map(|at| (at.clone(), differing.contains(at)))
            .collect();
        self.differs[side.index()].extend(newly);
        Ok(result)
    }

    /// The key the schema `target` is relocated under for `side`, claimed and queued for
    /// writing the first time.
    fn key(&mut self, target: &SchemaHandle, side: Side) -> Result<String, Error> {
        let identity = self.identity(target);
        self.learn(&identity, target)?;
        let base = match self.bases.get(&identity) {
            Some(base) => base.clone(),
            None => {
                let name = self.name_of(target);
                let key = self.claim(&name, (identity.clone(), None));
                self.bases.insert(identity.clone(), key.clone());
                key
            }
        };
        let key = if self.differs(&identity, side)? {
            match self.variants.get(&(identity.clone(), side)) {
                Some(key) => key.clone(),
                None => {
                    let key = self.claim(
                        &format!("{base}{}", side.suffix()),
                        (identity.clone(), Some(side)),
                    );
                    self.variants.insert((identity.clone(), side), key.clone());
                    key
                }
            }
        } else {
            base
        };
        let key = if self.key_prefix.is_empty() {
            key
        } else {
            if self.key_prefix.len().saturating_add(key.len()) > self.budget {
                return Err(Error::over_results("pull-result-limit"));
            }
            format!("{}{key}", self.key_prefix)
        };
        if !self.relocated.contains_key(&key) {
            self.relocated.insert(
                key.clone(),
                Relocated {
                    schema: String::new(),
                    refs: BTreeSet::new(),
                    unread: false,
                    needs: Needs::default(),
                },
            );
            self.pending.push((key.clone(), identity, side));
        }
        Ok(key)
    }
    /// The name a schema is relocated under before any suffix: a component's own name, a
    /// whole resource's file name, or the last name in its pointer.
    fn name_of(&self, target: &SchemaHandle) -> String {
        let pointer = target.authored().location().pointer;
        let resource = target.resource();
        let segments: Vec<_> = pointer.split('/').skip(1).map(unescape).collect();
        let name = match segments.as_slice() {
            [components, schemas, name]
                if components == "components"
                    && schemas == "schemas"
                    && resource.root().get("openapi").is_some() =>
            {
                Some(name.clone())
            }
            [] => resource
                .retrieval_uri()
                .and_then(|uri| uri.rsplit('/').next())
                .map(|file| file.split('.').next().unwrap_or(file).to_owned()),
            segments => segments
                .iter()
                .rev()
                .find(|s| !s.is_empty() && !s.bytes().all(|b| b.is_ascii_digit()))
                .cloned(),
        };
        base_name(name.as_deref().unwrap_or("Schema"))
    }

    /// Write every queued relocated schema.
    fn drain(&mut self) -> Result<(), Error> {
        while let Some((key, identity, side)) = self.pending.pop() {
            let mut emit = Emit::default();
            let schema = match self
                .resources
                .get(identity.0)
                .and_then(|r| r.schema_at(&identity.1).ok())
            {
                Some(handle) if handle.keywords_supported() => {
                    self.emit(&handle.authored(), identity.0, side, &mut emit, 0, true)?
                }
                _ => {
                    emit.unread = true;
                    emit.needs.omitted(&identity.1);
                    J::any()
                }
            };
            let text = schema.text();
            self.charge(text.len().saturating_add(key.len()))?;
            self.relocated.insert(
                key,
                Relocated {
                    schema: text,
                    refs: emit.refs,
                    unread: emit.unread,
                    needs: emit.needs,
                },
            );
        }
        Ok(())
    }

    /// A schema the description holds at an operation's own position, written for `side`.
    fn root(&mut self, value: &Value, side: Side, emit: &mut Emit) -> Result<J, Error> {
        let Some(handle) = self.handle(value).filter(SchemaHandle::keywords_supported) else {
            emit.skip(&value.get("$schema").unwrap_or_else(|| value.clone()));
            return Ok(J::any());
        };
        let schema = self.emit(
            &handle.authored(),
            self.resource(&handle),
            side,
            emit,
            0,
            true,
        )?;
        self.drain()?;
        Ok(schema)
    }

    /// A form's binary projections belong to this request media. Expand a referenced
    /// body root locally when such a rewrite is needed, retaining 3.1 sibling constraints
    /// as a conjunction and keeping shared components available to other media.
    fn form_root(
        &mut self,
        value: &Value,
        roots: Option<&[Value]>,
        members: &[(String, crate::form::Projected)],
        emit: &mut Emit,
    ) -> Result<J, Error> {
        let binary = members
            .iter()
            .any(|(_, p)| *p != crate::form::Projected::AsDeclared);
        if let Some(roots) = roots.filter(|_| binary && value.get("$ref").is_some()) {
            let mut schemas = Vec::new();
            for root in roots {
                let Some(handle) = self.handle(root) else {
                    emit.skip(root);
                    continue;
                };
                let mut schema =
                    self.emit(root, self.resource(&handle), Side::Request, emit, 0, false)?;
                self.as_base64(&mut schema, root, members)?;
                if schema != J::any() {
                    schemas.push(schema);
                }
            }
            self.drain()?;
            return Ok(match schemas.len() {
                0 => J::any(),
                1 => schemas.pop().unwrap(),
                _ => J::obj(vec![("allOf", J::Arr(schemas))]),
            });
        }
        let mut schema = self.root(value, Side::Request, emit)?;
        self.as_base64(&mut schema, value, members)?;
        Ok(schema)
    }

    /// Write one schema for `side`, relocating what its references reach.
    fn emit(
        &mut self,
        value: &Value,
        resource: usize,
        side: Side,
        emit: &mut Emit,
        depth: usize,
        write_reference: bool,
    ) -> Result<J, Error> {
        check(self.control)?;
        if depth > self.limits.depth || self.unreadable_dialect(value, resource) {
            emit.skip(&value.get("$schema").unwrap_or_else(|| value.clone()));
            return Ok(J::any());
        }
        match value.kind() {
            ValueKind::Boolean => return Ok(J::Bool(value.as_bool() == Some(true))),
            ValueKind::Object => {}
            _ => {
                emit.skip(value);
                return Ok(J::any());
            }
        }
        let reference = value.get("$ref").is_some() || value.get("$dynamicRef").is_some();
        // One reference is written; a schema with both keywords loses the dynamic one.
        if value.get("$ref").is_some()
            && let Some(dynamic) = value.get("$dynamicRef")
        {
            emit.skip(&dynamic);
        }
        let written = if reference && write_reference {
            let target = match self.handle_at(resource, value) {
                Some(handle) => self.resolve(&handle, Some(&mut emit.needs))?,
                None => None,
            };
            match target {
                Some(target) => {
                    let key = self.key(&target, side)?;
                    emit.refs.insert(key.clone());
                    Some(format!("#/schemas/{key}"))
                }
                None => {
                    emit.unread = true;
                    None
                }
            }
        } else {
            None
        };
        // An OpenAPI 3.0 Reference Object's siblings are ignored.
        if self.kind.draft4_subset() && value.get("$ref").is_some() {
            return Ok(match written {
                Some(reference) => J::obj(vec![("$ref", J::Str(reference))]),
                None => J::any(),
            });
        }
        let removed = self.changed_properties(value, resource, side)?;
        let thirty = self.kind.draft4_subset();
        let nullable = self.kind == Kind::OpenApi30
            && value.get("nullable").and_then(|v| v.as_bool()) == Some(true);
        let example = value.get("example");
        let mut members: Vec<(String, J)> = Vec::new();
        let conditional_lost = !thirty && self.keyword_loss(value, "if", resource)?;
        let contains_widened = !thirty
            && value.get("maxContains").is_some()
            && self.keyword_loss(value, "contains", resource)?;
        let annotations_lost = !thirty
            && (value.get("unevaluatedProperties").is_some()
                || value.get("unevaluatedItems").is_some())
            && self.loss(value, resource, Reach::Annotations)?;
        let mut conditional = [None, None, None];
        let mut conjuncts = Vec::new();
        for (name, member) in value.members().into_iter().flatten() {
            self.charge(name.len())?;
            if self.kind == Kind::Swagger20
                && (matches!(
                    name,
                    "oneOf" | "anyOf" | "not" | "writeOnly" | "nullable" | "deprecated"
                ) || name == "required"
                    && member.as_bool().is_some()
                    && value.get("in").is_some())
            {
                continue;
            }
            if thirty && !OAS30.contains(&name) && !name.starts_with("x-") {
                continue;
            }
            if side.guards_samples() && matches!(name, "default" | "example" | "examples") {
                continue;
            }
            if self.malformed(name, &member) {
                if ANNOTATIONS.contains(&name) {
                    emit.omit(&member);
                } else {
                    emit.skip(&member);
                }
                continue;
            }
            if COMPANIONS.iter().any(|(keyword, beside)| {
                *keyword == name
                    && value
                        .get(beside)
                        .is_some_and(|m| self.malformed(beside, &m))
            }) {
                continue;
            }
            match name {
                "$ref" | "$dynamicRef" => {
                    if let Some(reference) = &written
                        && !members.iter().any(|(k, _)| k == "$ref")
                    {
                        members.push(("$ref".into(), J::Str(reference.clone())));
                    }
                }
                _ if DROPPED.contains(&name) => {}
                "pattern" => {
                    if let Some(pattern) = member.as_str().and_then(|p| unicode_pattern(p, thirty))
                    {
                        self.charge(member.raw().len().max(pattern.len()))?;
                        members.push((name.into(), J::Str(pattern)));
                    } else {
                        emit.omit(&member);
                    }
                }
                "dependencies" => emit.omit(&member),
                "example" => {
                    self.charge(member.raw().len())?;
                    let mut samples = Vec::new();
                    let mut present = false;
                    if let Some(list) = value.get("examples") {
                        self.charge(list.raw().len())?;
                        let parse = |v: &Value| {
                            JsonValue::parse_with_limits(v.raw(), crate::admitted_json_limits())
                                .map_err(|_| Error::over_results("pull-result-limit"))
                        };
                        let sample = parse(&member)?;
                        for item in list.elements().into_iter().flatten() {
                            if !present {
                                present = sample.semantic_eq(&parse(&item)?) == Some(true);
                            }
                            samples.push(J::copy(&item));
                        }
                    }
                    if !present {
                        samples.push(J::copy(&member));
                    }
                    members.push(("examples".into(), J::Arr(samples)));
                }
                "examples" if example.is_some() => {}
                "nullable" if thirty => {}
                "type" => {
                    members.extend(type_value(&member, nullable).map(|t| (name.into(), t)));
                }
                "exclusiveMinimum" | "exclusiveMaximum" if thirty => {
                    let bound = if name == "exclusiveMinimum" {
                        "minimum"
                    } else {
                        "maximum"
                    };
                    if member.as_bool() == Some(true)
                        && let Some(limit) = value.get(bound)
                        && limit.kind() == ValueKind::Number
                    {
                        members.push((name.into(), J::copy(&limit)));
                    }
                }
                "minimum" | "maximum"
                    if thirty
                        && value
                            .get(if name == "minimum" {
                                "exclusiveMinimum"
                            } else {
                                "exclusiveMaximum"
                            })
                            .and_then(|v| v.as_bool())
                            == Some(true) => {}
                // In a modern match test, a marked property's presence can
                // select or exclude a branch or change the number of matches.
                // Keep its requirement even when suppressing its samples.
                "required" => match required(&member, |key| {
                    (thirty || matches!(side, Side::Request | Side::Response))
                        && removed.contains(key)
                }) {
                    // A list the side's removals empty is left out.
                    Some(J::Arr(names)) if names.is_empty() && !removed.is_empty() => {}
                    written => members.extend(written.map(|names| (name.into(), names))),
                },
                "maxContains" if contains_widened => {}
                _ if SCHEMA_KEYWORDS.contains(&name) => {
                    let nested = if matches!(name, "not" | "if" | "contains") {
                        side.predicate()
                    } else {
                        side
                    };
                    let mut written =
                        self.emit(&member, resource, nested, emit, depth + 1, true)?;
                    if annotations_lost
                        && matches!(name, "unevaluatedProperties" | "unevaluatedItems")
                    {
                        continue;
                    }
                    if conditional_lost {
                        let index = match name {
                            "if" => Some(0),
                            "then" => Some(1),
                            "else" => Some(2),
                            _ => None,
                        };
                        if let Some(index) = index {
                            conditional[index] = Some(written);
                            continue;
                        }
                    }
                    if name == "not" && self.loss(&member, resource, Reach::Assertions)? {
                        // In a plain disjunction, each known branch is still forbidden.
                        if let (Some(items), J::Obj(fields)) = (
                            member.get("anyOf").as_ref().and_then(Value::elements),
                            &mut written,
                        ) && member.members().is_some_and(|m| m.len() == 1)
                            && let [(_, J::Arr(branches))] = fields.as_mut_slice()
                        {
                            let mut known = Vec::new();
                            for (item, branch) in items.zip(std::mem::take(branches)) {
                                if !self.loss(&item, resource, Reach::Assertions)? {
                                    known.push(branch);
                                }
                            }
                            if !known.is_empty() {
                                members
                                    .push(("not".into(), J::obj(vec![("anyOf", J::Arr(known))])));
                            }
                        }
                        continue;
                    }
                    members.push((name.into(), written));
                }
                _ if SCHEMA_MAPS.contains(&name) => {
                    let mut written = Vec::new();
                    for (property, sub) in member.members().into_iter().flatten() {
                        let nested = if name == "properties" && removed.contains(property) {
                            if !side.keeps_flagged(self.kind) {
                                continue;
                            }
                            side.guarded_field(self.kind).unwrap_or(side)
                        } else {
                            side
                        };
                        self.charge(property.len())?;
                        let sub = self.emit(&sub, resource, nested, emit, depth + 1, true)?;
                        written.push((property.to_owned(), sub));
                    }
                    members.push((name.into(), J::Obj(written)));
                }
                _ if SCHEMA_ARRAYS.contains(&name) => {
                    let mut written = Vec::new();
                    let mut known = Vec::new();
                    for item in member.elements().into_iter().flatten() {
                        if name == "oneOf" && !self.loss(&item, resource, Reach::Assertions)? {
                            known.push(written.len());
                        }
                        let nested = if name == "oneOf" || (!thirty && name == "anyOf") {
                            side.predicate()
                        } else {
                            side
                        };
                        written.push(self.emit(&item, resource, nested, emit, depth + 1, true)?);
                    }
                    if name == "oneOf" && written.len() > 1 && known.len() != written.len() {
                        // Widening a branch can make a second branch match. Keep the
                        // requirement that some branch matches. If any known branch
                        // matches, exactly one known branch must match.
                        if known.len() > 1 {
                            let known: Vec<_> =
                                known.into_iter().map(|i| written[i].clone()).collect();
                            conjuncts.push(J::obj(vec![
                                ("if", J::obj(vec![("anyOf", J::Arr(known.clone()))])),
                                ("then", J::obj(vec![("oneOf", J::Arr(known))])),
                            ]));
                        }
                        conjuncts.push(J::obj(vec![("anyOf", J::Arr(written))]));
                    } else {
                        members.push((name.into(), J::Arr(written)));
                    }
                }
                _ => {
                    self.charge(member.raw().len())?;
                    members.push((name.into(), J::copy(&member)));
                }
            }
        }
        if let [Some(predicate), then, otherwise] = conditional {
            // The weakened predicate can still establish the positive case. A
            // match no longer rules out the else case.
            let positive = match then {
                Some(then) => J::obj(vec![("allOf", J::Arr(vec![predicate, then]))]),
                None => predicate,
            };
            conjuncts.push(J::obj(vec![(
                "anyOf",
                J::Arr(vec![positive, otherwise.unwrap_or_else(J::any)]),
            )]));
        }
        if !conjuncts.is_empty() {
            if let Some((_, J::Arr(items))) = members.iter_mut().find(|(key, _)| key == "allOf") {
                items.extend(conjuncts);
            } else {
                members.push(("allOf".into(), J::Arr(conjuncts)));
            }
        }
        Ok(J::Obj(members))
    }

    /// Whether a schema's `member` is a keyword with a value its dialect does not admit,
    /// which pull cannot read.
    fn malformed(&self, name: &str, member: &Value) -> bool {
        let thirty = self.kind.draft4_subset();
        !(thirty && !OAS30.contains(&name)) && !admitted(name, member, thirty)
    }

    /// Whether a schema leaves out a keyword of its own that bears on `reach`.
    fn leaves_out(&self, schema: &Value, reach: Reach) -> bool {
        let thirty = self.kind.draft4_subset();
        let uncarried = |name: &str, member: &Value| match name {
            "pattern" => member
                .as_str()
                .is_some_and(|p| unicode_pattern(p, thirty).is_none()),
            _ => name == "dependencies" && !thirty,
        };
        schema
            .members()
            .into_iter()
            .flatten()
            .any(|(name, member)| match reach {
                Reach::Assertions => {
                    !ANNOTATIONS.contains(&name)
                        && (uncarried(name, &member) || self.malformed(name, &member))
                }
                // What a keyword evaluates is lost with it.
                Reach::Annotations => {
                    (SCHEMA_MAPS.contains(&name)
                        || SCHEMA_ARRAYS.contains(&name)
                        || name == "minContains")
                        && self.malformed(name, &member)
                }
            })
    }

    fn keyword_loss(&mut self, schema: &Value, name: &str, resource: usize) -> Result<bool, Error> {
        match schema.get(name) {
            Some(child) => self.loss(&child, resource, Reach::Assertions),
            None => Ok(false),
        }
    }

    /// Whether a schema is written wider than its source, where that would let an enclosing
    /// keyword admit fewer values: it, or a schema it reaches, could not be read or leaves a
    /// keyword out. Settle every reachable position at once by spreading the loss back to
    /// its predecessors. Emission still visits the positions and records the notices.
    fn loss(&mut self, value: &Value, resource: usize, reach: Reach) -> Result<bool, Error> {
        fn node(value: &Value, resource: usize, reach: Reach) -> ReachNode {
            let offset = value.raw().as_ptr().addr() - value.source().as_ptr().addr();
            (resource, value.source_context().id, offset, reach)
        }
        if value.kind() == ValueKind::Boolean {
            return Ok(false);
        }
        let root = node(value, resource, reach);
        if let Some(loss) = self.losses.get(&root) {
            return Ok(*loss);
        }
        let mut work = vec![(root, value.clone())];
        let mut visited = BTreeSet::new();
        let mut predecessors = BTreeMap::<_, Vec<_>>::new();
        let mut spread = Vec::new();
        while let Some((at, value)) = work.pop() {
            check(self.control)?;
            self.charge(1)?;
            #[cfg(test)]
            {
                self.steps += 1;
            }
            if let Some(loss) = self.losses.get(&at) {
                if *loss {
                    spread.push(at);
                }
                continue;
            }
            if !visited.insert(at) {
                continue;
            }
            let (resource, _, _, reach) = at;
            if value.kind() != ValueKind::Object || self.unreadable_dialect(&value, resource) {
                spread.push(at);
                continue;
            }
            let mut edge = |child: Value, resource, reach| {
                if child.kind() != ValueKind::Boolean {
                    let next = node(&child, resource, reach);
                    predecessors.entry(next).or_default().push(at);
                    work.push((next, child));
                }
            };
            let reference = value.get("$ref").is_some();
            let dynamic = value.get("$dynamicRef").is_some();
            if reference || dynamic {
                let target = match self.handle_at(resource, &value) {
                    Some(handle) => self.target(&handle)?,
                    None => None,
                };
                match target.filter(SchemaHandle::keywords_supported) {
                    Some(target) if !(reference && dynamic) => {
                        edge(target.authored(), self.resource(&target), reach);
                    }
                    _ => spread.push(at),
                }
            }
            if !(reference && self.kind.draft4_subset()) {
                if self.leaves_out(&value, reach) {
                    spread.push(at);
                }
                let conditional = value.get("if").is_some();
                let children = self.subschemas(&value);
                self.charge(children.len())?;
                for (name, child) in children {
                    let next = match (reach, name.as_str()) {
                        (_, "contentSchema") => continue,
                        (Reach::Assertions, _) | (_, "if") => Reach::Assertions,
                        (_, "then" | "else") if !conditional => continue,
                        (_, "allOf" | "anyOf" | "oneOf" | "then" | "else" | "dependentSchemas") => {
                            Reach::Annotations
                        }
                        // Child-instance keywords mark the member or index itself.
                        // Negation and propertyNames contribute no evaluated locations.
                        _ => continue,
                    };
                    edge(child, resource, next);
                }
            }
        }
        let mut lost = BTreeSet::new();
        while let Some(at) = spread.pop() {
            check(self.control)?;
            self.charge(1)?;
            if lost.insert(at) {
                spread.extend(predecessors.get(&at).into_iter().flatten().copied());
            }
        }
        let loss = lost.contains(&root);
        self.losses
            .extend(visited.into_iter().map(|at| (at, lost.contains(&at))));
        Ok(loss)
    }

    /// Follow an initial reference chain within the projection budget. A repeated
    /// position cannot add information. Callers decide how to report an unresolved
    /// reference for the question they are asking.
    fn next_alias(
        &mut self,
        handle: &SchemaHandle,
        seen: &mut BTreeSet<(usize, usize, usize)>,
    ) -> Result<Option<SchemaHandle>, Error> {
        let value = handle.authored();
        let offset = value.raw().as_ptr().addr() - value.source().as_ptr().addr();
        if !seen.insert((self.resource(handle), value.source_context().id, offset)) {
            return Ok(None);
        }
        self.charge(1)?;
        self.target(handle)
    }

    /// Look for an unconditional `required` at the same instance. A conjunct
    /// applies to this object too. A property, alternative or conditional
    /// branch does not by itself prove the member is needed.
    fn requires_member(&mut self, schema: &Value, name: &str) -> Result<bool, Error> {
        let Some(root) = self.handle(schema) else {
            return Ok(false);
        };
        let mut todo = vec![root];
        let mut seen = BTreeSet::new();
        while let Some(handle) = todo.pop() {
            check(self.control)?;
            if !handle.keywords_supported() {
                continue;
            }
            let value = handle.authored();
            let resource = self.resource(&handle);
            let offset = value.raw().as_ptr().addr() - value.source().as_ptr().addr();
            if !seen.insert((resource, value.source_context().id, offset)) {
                continue;
            }
            let reference = value.get("$ref").is_some();
            if !(reference && self.kind.draft4_subset()) {
                if crate::form::requires_member(Some(&value), name) {
                    return Ok(true);
                }
                if let Some(all) = value.get("allOf") {
                    for part in all.elements().into_iter().flatten() {
                        check(self.control)?;
                        self.charge(1)?;
                        if let Some(child) = self.handle_at(resource, &part) {
                            todo.push(child);
                        }
                    }
                }
            }
            if reference {
                self.charge(1)?;
                if let Some(target) = self.target(&handle)? {
                    todo.push(target);
                }
            }
        }
        Ok(false)
    }

    /// The single value a parameter's schema admits, through the references it starts with:
    /// its `const` (3.1), or the one item of its `enum`.
    fn single_value(&mut self, description: &SchemaDescription) -> Result<Option<J>, Error> {
        let value = &description.value;
        if value.get("$ref").is_none()
            && value.get("enum").is_none()
            && value.get("const").is_none()
        {
            return Ok(None);
        }
        let Some(mut handle) = self.handle(&description.value) else {
            return Ok(None);
        };
        let mut seen = BTreeSet::new();
        loop {
            check(self.control)?;
            // A schema of a dialect this implementation does not read is written as `{}`,
            // and its keywords are not read for a constant either.
            if !handle.keywords_supported() {
                return Ok(None);
            }
            let value = handle.authored();
            if value.kind() != ValueKind::Object {
                return Ok(None);
            }
            let reference = value.get("$ref").is_some();
            if !(self.kind.draft4_subset() && reference) {
                if !self.kind.draft4_subset()
                    && let Some(constant) = value.get("const")
                {
                    return self.constant(&handle, &constant).map(Some);
                }
                let listed = value.get("enum");
                let mut items = listed.as_ref().and_then(Value::elements);
                if let Some(items) = &mut items
                    && let (Some(only), None) = (items.next(), items.next())
                {
                    return self.constant(&handle, &only).map(Some);
                }
            }
            if !reference {
                return Ok(None);
            }
            match self.next_alias(&handle, &mut seen)? {
                Some(target) => handle = target,
                None => return Ok(None),
            }
        }
    }
    /// What a call says when it refuses the constant `value` for the parameter `name` in
    /// `location`, checked as a call checks a member map's constants: `None` when a call
    /// would send it.
    fn refused_constant(
        &self,
        location: &'static str,
        name: &str,
        member: &str,
        value: &J,
        profile: &Profile,
    ) -> Option<String> {
        let value =
            JsonValue::parse_with_limits(value.text(), crate::admitted_json_limits()).ok()?;
        let native = crate::request::Native::one(location, name, member, value.view());
        // A pull writes no `querystringEncoded`: only an author knows that content is encoded.
        match crate::request::constants(&native, profile, false, &self.limits, self.control) {
            Err(crate::stop::Stop::Refused(refusal)) => Some(refusal.cause().to_owned()),
            _ => None,
        }
    }
    /// A constant of the schema at `schema`, written once: every slot carrying the same
    /// value shares its text, which is charged when it is first written.
    fn constant(&mut self, schema: &SchemaHandle, value: &Value) -> Result<J, Error> {
        let identity = (self.resource(schema), value.location().pointer);
        if let Some(text) = self.constants.get(&identity) {
            return Ok(J::Shared(text.clone()));
        }
        // The authored text bounds the compact text closely enough to charge first.
        self.charge(value.raw().len())?;
        let text: Rc<str> = Rc::from(J::copy(value).text());
        self.constants.insert(identity, text.clone());
        Ok(J::Shared(text))
    }

    fn promoted_body(&self, response: &ResponseDescription) -> FailureBody {
        use FailureBody::*;
        let Some(content) = response.declaration.target.get("content") else {
            return Empty;
        };
        if content.members().is_some_and(|items| items.len() == 0) {
            return Empty;
        }
        let Some((key, media)) = content
            .members()
            .filter(|items| items.len() == 1)
            .and_then(|mut items| items.next())
        else {
            return Unknown("no single representation");
        };
        if !key.eq_ignore_ascii_case("application/json") || media.get("$ref").is_some() {
            return Unknown("unsupported representation");
        }
        let Some(schema) = media.get("schema") else {
            return Unknown("missing schema");
        };
        if schema.get("$ref").is_some() || schema.get("$dynamicRef").is_some() {
            return Unknown("referenced schema");
        }
        if !schema.members().is_some_and(|mut fields| {
            fields.len() <= SCALAR_FIELDS.len() + 1
                && fields.all(|(name, _)| {
                    (SCALAR_FIELDS.contains(&name) || name == "example")
                        && (self.kind != Kind::OpenApi30 || OAS30.contains(&name))
                })
        }) {
            return Unknown("unsupported schema shape");
        }
        if !self.handle(&schema).is_some_and(|h| h.keywords_supported()) {
            return Unknown("schema dialect or location unavailable");
        }
        let Some(ty) = schema.get("type") else {
            return Unknown("missing type");
        };
        match ty.as_str().and_then(simple_scalar) {
            Some((name, schema)) => Scalar { name, schema },
            None => Unknown("unsupported type"),
        }
    }

    /// What a pull offers for `unit`, or why this implementation cannot offer it.
    pub fn project(
        &mut self,
        unit: &Unit,
        profile: &Profile,
        binding: Option<&crate::binding::BindingData<'_>>,
        response: Option<&Media>,
    ) -> Result<Result<Projection, Omission>, Error> {
        let mut d = match unit.operation.describe_with_cancellation(self.cancellation) {
            Ok(d) => d,
            Err(diagnostic) => {
                return match analysis::stopped(&diagnostic, "description-limit") {
                    Some(error) => Err(error),
                    None => Ok(Err(Omission::new(
                        "operation-description-unavailable",
                        crate::Remedy::description(
                            diagnostic
                                .location()
                                .map_or_else(|| unit.source_ref.clone(), |at| at.pointer.clone()),
                        ),
                    ))),
                };
            }
        };
        // Extract once during the ordinary descriptor walk. This separate allowance
        // never reduces the existing projection or rename budget.
        self.response_facts = if binding.is_none()
            && response.is_none()
            && self.kind != Kind::Swagger20
            && self.selection_left > 0
        {
            let mut facts = Vec::new();
            for r in &d.responses {
                check(self.control)?;
                if !matches!(r.status.as_bytes(), [b'3'..=b'5', _, _] | b"default") {
                    continue;
                }
                let Some(left) = self.selection_left.checked_sub(128) else {
                    self.selection_left = 0;
                    break;
                };
                self.selection_left = left;
                facts.push((r.status.clone(), self.promoted_body(r)));
            }
            facts.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            Some(facts.into_boxed_slice())
        } else {
            None
        };
        profile.responses.project_success_media(&mut d);
        let mut losses = BTreeSet::new();
        if unit
            .operation
            .value()
            .get("callbacks")
            .is_some_and(|v| v.members().is_none_or(|mut m| m.next().is_some()))
        {
            losses.insert(CALLBACKS_LOSS);
        }
        // Offered only because a caller's base URL can stand for every effective server.
        if !profile.servers.is_empty() && profile.servers.iter().all(|s| s.excluded()) {
            losses.insert(SERVER_LOSS);
        }
        let (path, method) = unit.target();
        let head = matches!(
            unit.operation.method(),
            dynamic_openapi_client::inspect::Method::Head
        );
        // The request body's media, and the schema of the body member.
        let mut input_emit = Emit::default();
        // Each input member's own loss and the keys its schema refers to directly.
        let mut member_emits: Vec<(String, (bool, BTreeSet<String>))> = Vec::new();
        let mut body = None;
        let mut media = None;
        let mut part_choices = Vec::new();
        let mut query_choices = Vec::new();
        let mut body_reason = None;
        let mut notes = Vec::new();
        let mut input_notes = Vec::new();
        let encoded = path
            .bytes()
            .any(|b| !b.is_ascii() || matches!(b, b'%' | b' ' | b'"' | b'<' | b'>' | b'`'));
        if unit.conflicting_paths.is_some() || path.contains(['?', '#']) || encoded {
            let shown = if profile.fixed_keys.is_empty() {
                path.to_owned()
            } else {
                crate::needs::display_uri(path)
            };
            if let Some(keys) = &unit.conflicting_paths {
                notes.push((
                    "path-template-shared",
                    format!(
                        "The Paths keys {keys} share a template, and this binding selects {}.",
                        crate::stop::quoted(&shown)
                    ),
                    None,
                ));
            }
            if path.contains(['?', '#']) || encoded {
                notes.push(("paths-key-components", format!(
                    "The Paths key {} is sent with its text encoded, its query first and its fragment left out.",
                    crate::stop::quoted(&shown)), None));
            }
        }
        for (place, keys) in d
            .request_body
            .iter()
            .map(|body| ("request", &body.ignored_media))
            .chain(d.responses.iter().map(|r| ("response", &r.ignored_media)))
        {
            for (key, _) in keys {
                notes.push((
                    "content-key-ignored",
                    format!(
                        "The {place} content key {} is not a media range (OA31-035, OA31-105).",
                        crate::stop::quoted(key)
                    ),
                    None,
                ));
            }
        }
        if d.ignored_reference
            && let Some(reference) = unit.operation.value().get("$ref")
        {
            let message = message!(
                "{} A call ignores it and what it points to (OA31-023).",
                analysis::operation_reference(&reference)
            )
            .to_string();
            self.charge(message.len())?;
            let remedy = crate::Remedy::description(reference.location().pointer);
            notes.push(("operation-reference-ignored", message, Some(remedy)));
        }
        for key in &d.ignored_response_keys {
            let message = format!(
                "Pull ignores the undefined Responses Object key {} (OA31-023).",
                crate::stop::quoted(key)
            );
            self.charge(message.len())?;
            notes.push(("response-key-ignored", message, None));
        }
        for &index in &profile.distinct {
            let alternative = &profile.security[index];
            if let Some(pointer) = alternative.defects.iter().find_map(|defect| match defect {
                analysis::Defect::Undefined30(scheme) => Some(format!(
                    "/components/securitySchemes/{}",
                    crate::request::pointer_token(scheme)
                )),
                analysis::Defect::Malformed(malformed) => Some(malformed.pointer.clone()),
                analysis::Defect::UnknownType(_, pointer)
                | analysis::Defect::Unread(_, pointer) => Some(pointer.clone()),
                _ => None,
            }) {
                let names = alternative
                    .schemes
                    .keys()
                    .map(|name| crate::stop::quoted(&crate::needs::display_uri(name)))
                    .collect::<Vec<_>>()
                    .join(" and ");
                let defects = alternative
                    .defects
                    .iter()
                    .map(|defect| defect.phrase().to_string())
                    .collect::<Vec<_>>()
                    .join(", and ");
                let message =
                    format!("The security alternative {names} is unavailable because {defects}.");
                self.charge(message.len())?;
                notes.push((
                    "security-alternative-unavailable",
                    message,
                    Some(crate::Remedy::description(pointer)),
                ));
            }
        }
        let mut told = BTreeSet::new();
        for broken in profile.security.iter().flat_map(|a| a.unreadable.values()) {
            for (index, flow) in broken.flows.iter().enumerate() {
                if !told.insert((broken.source, &flow.pointer)) {
                    continue;
                }
                let mut message = flow.cause(broken.file.as_deref());
                if broken.more > 0 && index + 1 == broken.flows.len() {
                    let more = format!(" {} more of its flows cannot be read.", broken.more);
                    message.push_str(&more);
                }
                if broken.alone {
                    message.push_str(" A call takes a token obtained another way.");
                }
                // The author chooses the names in the pointer, so it is said here in quotes.
                message.push_str(" Correct the description at ");
                message.push_str(&crate::needs::quoted_pointer(&flow.pointer));
                if let Some(file) = &broken.file {
                    message.push_str(" in ");
                    message.push_str(file);
                }
                message.push('.');
                let remedy = crate::Remedy::description(flow.pointer.clone()).stated();
                self.charge(message.len())?;
                let code = if flow.openid {
                    "openid-url-unreadable"
                } else {
                    "oauth-flow-unreadable"
                };
                notes.push((code, message, Some(remedy)));
            }
        }
        for server in profile.servers.iter().filter(|s| s.relative_host()) {
            let message = format!(
                "The server URL {} is relative (OA31-090). It starts with a host name, so it may be missing a scheme.",
                server.quoted_url()
            );
            self.charge(message.len())?;
            notes.push(("relative-server-url", message, None));
        }
        let mut request_media_note = None;
        let mut body_octets = Vec::new();
        let mut urlencoded = false;
        let mut legacy_binary = Vec::new();
        let mut files = Vec::new();
        let mut unnamed = Vec::new();
        if let (Some(declared), Some(requested)) = (&d.request_body, &profile.body) {
            // No media can be chosen for a body: a required one leaves the target nothing
            // this implementation can call, and an optional one is left out of the input and
            // the binding, as an optional form no body is offered under is.
            // When every key that could carry the body is one OA31-079 makes unusable, that
            // rule names the reason, as it does for a form chosen alone.
            let parts = binding.and_then(|b| b.part_media);
            if profile.body_required
                && let Some(choice) =
                    requested.excluded_choice(binding.and_then(|b| b.media.as_deref()))
            {
                return Ok(Err(Omission {
                    code: "request-representation-excluded",
                    message: Some(choice.cause.into()),
                    remedy: choice.remedy,
                }));
            }
            // An optional body elected by format, a PATCH's among them, or a Swagger 2.0 one is
            // left out under a sole malformed key, as for any other format left open.
            if requested.sole_malformed
                && (profile.body_required || !requested.omissible())
                && binding.and_then(|b| b.media.as_deref()).is_none()
            {
                return Ok(Err(Omission {
                    code: "request-media-unchosen",
                    message: Some(requested.unchosen(None).to_string()),
                    remedy: crate::Remedy::binding_data("/media").stated(),
                }));
            }
            let chosen = if profile.trace {
                None
            } else if let Some(binding) = binding {
                requested
                    .selection(binding.media.as_deref())
                    .filter(|&(index, _)| binding.media.is_some() || !requested.excluded(index))
                    .map(|(index, row)| (binding.media.as_deref().map(str::to_owned), index, row))
            } else {
                requested.choose(self.control, &BTreeSet::new())?
            };
            let no_value = (!requested.unusable())
                .then(|| requested.forms_without_value())
                .flatten();
            if let Some(code) = no_value.filter(|_| profile.body_required) {
                return Ok(Err(Omission::new(
                    code,
                    crate::Remedy::description(declared.declaration.target.location().pointer),
                )));
            }
            if chosen.is_none() && profile.body_required {
                let (code, remedy) = if requested.unusable() {
                    (
                        crate::pull::MEDIA_UNUSABLE,
                        crate::Remedy::description(requested.content_pointer()),
                    )
                } else if requested.charsets_unsendable() {
                    (
                        crate::pull::CHARSET_UNSENDABLE,
                        crate::Remedy::description(requested.content_pointer()),
                    )
                } else if requested.needs_election()
                    && !requested.all_media_unreadable()
                    && binding.and_then(|b| b.media.as_deref()).is_none()
                {
                    // Only the author can choose among ambiguous formats, whatever this
                    // implementation can send under each.
                    (
                        "request-media-unchosen",
                        crate::Remedy::binding_data("/media").stated(),
                    )
                } else if requested.unreadable() {
                    (
                        "request-media-unimplemented",
                        crate::Remedy::implementation("the declared request media"),
                    )
                } else if let Some(issue) =
                    requested.form_schema_issue(binding.and_then(|b| b.media.as_deref()))
                {
                    (issue.reason, issue.remedy.clone())
                } else if let Some(defect) = requested.range_only_part() {
                    (crate::pull::FORM_CONTENT_TYPE, defect.remedy)
                } else {
                    (
                        "request-media-unchosen",
                        crate::Remedy::binding_data("/media").stated(),
                    )
                };
                return Ok(Err(Omission::new(code, remedy)));
            }
            // No form body is offered under the chosen media: a required body leaves the
            // target nothing this implementation can call, and an optional one is left out
            // of the input and the binding. A form's members sent as octets are projected
            // as the Base64 strings their values are.
            let mut projected = chosen.as_ref().and_then(|(written, ..)| {
                requested.projected_with_parts(written.as_deref(), parts)
            });
            if projected.is_none() && profile.body_required {
                let written = chosen.as_ref().and_then(|(written, ..)| written.as_deref());
                let (code, remedy) = if let Some(issue) = requested.form_schema_issue(written) {
                    (issue.reason, issue.remedy.clone())
                } else if let Some(defect) = requested
                    .form_defect(written, parts)
                    .filter(|defect| defect.body_unusable)
                {
                    (crate::pull::form_reason(defect.rule), defect.remedy)
                } else {
                    let remedy = requested.form_unprojected(written, parts).and_then(|w| w.1);
                    (
                        FORM_UNIMPLEMENTED,
                        remedy.unwrap_or_else(|| unit.body_content()),
                    )
                };
                return Ok(Err(Omission::new(code, remedy)));
            }
            let (written, index, row) = chosen.unwrap_or((None, usize::MAX, Row::Other));
            if binding.is_none()
                && projected.is_some()
                && let Some(note) = requested.election_note(written.as_deref(), index)
            {
                self.charge(note.0.len() + note.1.target().len())?;
                request_media_note = Some((note.0.into(), note.1));
            }
            // The target stays offered, and an optional body stays omissible. Only a field
            // that no body can change is judged here.
            if projected.is_some()
                && let Some(declared) = &profile.content_type
                && let Some((sent, _)) = requested.elect(written.as_deref())
                && let Some((message, remedy)) =
                    declared.note(sent, written.as_deref(), requested.keys())
            {
                self.charge(message.len() + remedy.target().len())?;
                notes.push(("content-type-unsatisfiable", message, Some(remedy)));
            }
            urlencoded = row == Row::Form;
            if let Some(form) = &mut projected {
                legacy_binary = std::mem::take(&mut form.legacy_binary);
                files = std::mem::take(&mut form.files);
                unnamed = std::mem::take(&mut form.unnamed);
                for choice in &form.choices {
                    self.charge(choice.message().len())?;
                }
                part_choices = std::mem::take(&mut form.choices);
            }
            // The chosen key's schema, from the client's description of the keys it reads, or
            // the Swagger body parameter's own for a PATCH body without consumes.
            let schema = requested
                .described(index)
                .and_then(|at| declared.media.get(at))
                .and_then(|m| m.schema.as_ref())
                .map(|schema| &schema.value)
                .or_else(|| requested.own_schema(index));
            let mut own = Emit::default();
            // The caller supplies the RFC 9264 JSON model, even though the
            // request carries text. Resolve the actual medium for ranges too.
            let sent = (requested.elect(written.as_deref()))
                .and_then(|(sent, _)| Media::parse(sent))
                .filter(|_| self.kind == Kind::OpenApi32);
            let framing = sent.as_ref().and_then(crate::sequence::Framing::of);
            let input_row = if sent.is_some_and(|m| m.is("application", "linkset")) {
                Row::Json
            } else {
                row
            };
            let member = match (input_row, schema, projected) {
                (_, schema, Some(_)) if let Some(framing) = framing => {
                    let item = (requested.described(index))
                        .and_then(|at| declared.media.get(at)?.item_schema.as_ref());
                    let item = item.map(|schema| &schema.value);
                    Some(self.sequence(schema, item, framing, &mut own)?)
                }
                (Row::Multipart, schema, Some(form)) if form.list => {
                    for name in &form.missing_part_media {
                        let (message, remedy) = crate::form::part_media_required(name);
                        self.charge(message.len())?;
                        notes.push(("part-media-required", message.into(), Some(remedy)));
                    }
                    let item = (requested.described(index))
                        .and_then(|at| declared.media.get(at)?.item_schema.as_ref());
                    let item = item.map(|schema| &schema.value);
                    let mut parts = self.array(schema, item, None, &mut own)?;
                    if let J::Obj(keywords) = &mut parts {
                        // One item for each part, and at least one (OA32-042).
                        at_least_one(keywords, "minItems");
                    }
                    Some(parts)
                }
                (_, _, None) => {
                    body_reason = body_reason.or_else(|| {
                        if let Some(code) = no_value {
                            let said = crate::reason::of(code).said();
                            Some((said.to_owned(), None))
                        } else if requested.needs_election()
                            && !requested.all_media_unreadable()
                            && binding.and_then(|b| b.media.as_deref()).is_none()
                        {
                            // The body is left out for want of the author's election.
                            let remedy = crate::Remedy::binding_data("/media").stated();
                            Some((requested.unchosen(None).to_string(), Some(remedy)))
                        } else {
                            requested
                                .form_unprojected(written.as_deref(), parts)
                                .map(|(why, remedy)| (why.into(), remedy))
                                .or_else(|| {
                                    // Swagger 2.0 excludes the types of forms (OA20-030).
                                    let swagger = self.kind == Kind::Swagger20;
                                    let chosen = binding.and_then(|b| b.media.as_deref());
                                    let choice = swagger
                                        .then(|| requested.excluded_choice(chosen))
                                        .flatten()?;
                                    Some((choice.cause.to_string(), Some(choice.remedy)))
                                })
                        }
                    });
                    losses.insert(BODY_LOSS);
                    None
                }
                (Row::Json, Some(schema), _) => Some(self.root(schema, Side::Request, &mut own)?),
                (Row::Form | Row::Multipart, Some(schema), Some(mut form)) => {
                    let roots = requested
                        .roots(index)
                        .unwrap_or(std::slice::from_ref(schema));
                    for (name, member) in &mut form.members {
                        use crate::form::Projected;
                        let (nullable, mut nullable_items) = match member {
                            Projected::Base64 { nullable } => (nullable, None),
                            Projected::Base64Items {
                                nullable,
                                nullable_items,
                            } => (nullable, Some(nullable_items)),
                            _ => continue,
                        };
                        if !self.kind.draft4_subset() {
                            for property in roots
                                .iter()
                                .filter_map(|root| root.get("properties")?.get(name))
                            {
                                if *nullable {
                                    *nullable = !self.excludes(&property, Values::OctetNull)?;
                                }
                                if let Some(items) = nullable_items.as_deref_mut()
                                    && *items
                                {
                                    *items = !self.excludes(&property, Values::OctetNullItem)?;
                                }
                            }
                        }
                        body_octets.push(name.clone());
                    }
                    if !body_octets.is_empty() {
                        losses.insert(OCTETS_LOSS);
                    }
                    for (field, coding) in &form.transfer {
                        let message = format!(
                            "The multipart member {} is sent as encoded text with Content-Transfer-Encoding: {coding} (OA31-084, OA30-019).",
                            crate::stop::quoted(field)
                        );
                        notes.push(("part-transfer-encoding", message, None));
                    }
                    for (field, header, declaration) in &form.headers_left_out {
                        // One that does not resolve requires nothing.
                        let Ok(declaration) =
                            analysis::resolved(&self.document, declaration, ReferenceKind::Header)
                        else {
                            continue;
                        };
                        if declaration.get("required").and_then(|r| r.as_bool()) != Some(true) {
                            continue;
                        }
                        let why = if !header.eq_ignore_ascii_case("content-transfer-encoding") {
                            ". RFC 7578 allows a form part no such header"
                        } else if form.transfer.iter().any(|(coded, _)| coded == field)
                            || crate::form::may_settle_coding(&declaration)
                        {
                            continue;
                        } else {
                            " without saying which coding"
                        };
                        let message = format!(
                            "The part of the multipart member {} is sent without the header {}, which its Encoding Object requires{why} (OA31-083).",
                            crate::stop::quoted(field),
                            crate::stop::quoted(header)
                        );
                        self.charge(message.len())?;
                        notes.push(("part-header-left-out", message, None));
                    }
                    for name in &form.missing_part_media {
                        let (message, remedy) = crate::form::part_media_required(name);
                        self.charge(message.len())?;
                        notes.push(("part-media-required", message.into(), Some(remedy)));
                    }
                    for (name, issue, remedy) in form.unusable_members {
                        notes.push((
                            "form-member-not-sendable",
                            format!(
                                "The form member {} was omitted. {issue}",
                                crate::stop::quoted(&name)
                            ),
                            Some(remedy),
                        ));
                    }
                    let mut projected =
                        self.form_root(schema, requested.roots(index), &form.members, &mut own)?;
                    if requested.form_all_types(index) {
                        match &mut projected {
                            J::Bool(true) => projected = J::obj(vec![("type", J::str("object"))]),
                            J::Obj(keywords) => {
                                keywords.retain(|(name, _)| name != "type");
                                keywords.push(("type".into(), J::str("object")));
                            }
                            _ => {}
                        }
                    }
                    Some(projected)
                }
                (Row::Json, None, _) => Some(J::any()),
                (Row::Form | Row::Multipart, None, _) => {
                    Some(J::obj(vec![("type", J::str("object"))]))
                }
                // Text is sent as a string, whatever its schema says: a schema constraining
                // more than that is left out, and disclosed.
                (Row::Text, schema, _) => {
                    if let Some(schema) = schema {
                        if self.excludes(schema, Values::String)? {
                            let message = "The body is sent as a string, which the declared schema excludes (OA31-073).";
                            self.charge(message.len())?;
                            notes.push(("text-body-type", message.into(), None));
                        } else if let Some(keyword) = self.non_string_constraint(schema)? {
                            own.omit(&keyword);
                        }
                    }
                    Some(J::string(false))
                }
                _ => Some(J::string(true)),
            };
            let own = input_emit.fold(own);
            if let Some(member) = member {
                media = written;
                body = Some((member, profile.body_required));
                member_emits.push((PAYLOAD_MEMBER.to_owned(), own));
            }
        }
        let mut dropped = Vec::new();
        let mut unsent_constants = Vec::new();
        let parameters = self.parameters(
            &d,
            profile,
            body.is_some(),
            &mut input_emit,
            (&mut dropped, &mut unsent_constants),
            &mut input_notes,
        )?;
        let (members, slots) = match parameters {
            Ok(parts) => parts,
            Err(reason) => return Ok(Err(reason)),
        };
        if !dropped.is_empty() {
            losses.insert(PARAMETER_LOSS);
        }
        if !unsent_constants.is_empty() {
            losses.insert(CONSTANT_LOSS);
        }
        // The input schema: the parameters, then `payload`.
        let mut properties = Vec::new();
        let mut required = Vec::new();
        for (name, schema, needed, own) in members {
            member_emits.push((name.clone(), own));
            if needed {
                required.push(J::Str(name.clone()));
            }
            properties.push((name, schema));
        }
        if let Some((schema, needed)) = &body {
            if *needed {
                required.push(J::str(PAYLOAD_MEMBER));
            }
            properties.push((PAYLOAD_MEMBER.into(), schema.clone()));
        }
        if let Some(form) = &profile.form {
            // This puller leaves the choice of media to the author.
            media = binding
                .and_then(|b| b.media.clone())
                .map(std::borrow::Cow::into_owned);
            if let Some(((code, _, why, remedy), every)) = form.unsendable(media.as_deref()) {
                if every {
                    return Ok(Err(Omission {
                        code,
                        message: Some(why.into()),
                        remedy,
                    }));
                }
                let message = String::from(why);
                self.charge(message.len())?;
                notes.push((code, message, Some(remedy)));
            }
            files = form.sent_files(media.as_deref());
        }
        // A required body can still be left out above, but its members are then in no input.
        if body.is_some() || profile.form.is_some() {
            let mut taken = properties.iter().map(|(name, _)| name.clone()).collect();
            for file in &files {
                let member = qualified(crate::binding::FILE_NAMES, &file.name, &mut taken);
                let beside = profile.form.as_ref().map(|_| crate::binding::FORM_DATA);
                let message = file.message(&member, beside.unwrap_or("body"));
                self.charge(message.len())?;
                let slot = format!(
                    "/input/{}/{}",
                    crate::binding::FILE_NAMES,
                    crate::request::pointer_token(&file.name)
                );
                let remedy = crate::Remedy::binding_data(slot).stated();
                notes.push(("file-name-not-given", message, Some(remedy)));
            }
            for part in unnamed.iter().filter(|_| body.is_some()) {
                let (mut required, mut other) = (Vec::new(), Vec::new());
                for (header, declaration) in &part.headers {
                    // One that does not resolve requires nothing.
                    let resolved =
                        analysis::resolved(&self.document, declaration, ReferenceKind::Header);
                    let Ok(object) = resolved else { continue };
                    match object.get("required").and_then(|r| r.as_bool()) {
                        Some(true) => required.push(header.as_str()),
                        _ => other.push(header.as_str()),
                    }
                }
                if required.is_empty() && other.is_empty() {
                    continue;
                }
                let key = part.at.trim_start_matches('/').replace('/', "_");
                let member = qualified(crate::binding::PART_HEADERS, &key, &mut taken);
                for (code, headers) in [
                    ("part-header-required", required),
                    ("part-header-not-given", other),
                ] {
                    if headers.is_empty() {
                        continue;
                    }
                    let message = part.message(&headers, code == "part-header-required", &member);
                    self.charge(message.len())?;
                    let remedy = crate::Remedy::binding_data(part.slot()).stated();
                    notes.push((code, message, Some(remedy)));
                }
            }
        }
        let mut input = vec![
            ("type", J::str("object")),
            ("properties", J::Obj(properties)),
        ];
        if !required.is_empty() {
            input.push(("required", J::Arr(required)));
        }
        input.push(("additionalProperties", J::Bool(false)));
        let input = J::obj(input);
        // The member map, location by location in the native request's order. Each slot
        // moves into it once; a constant's text is shared, not copied.
        let mut locations: [Vec<(String, J)>; LOCATIONS.len()] = Default::default();
        for (location, name, value) in slots {
            if let J::Obj(fields) = &value
                && let Some((_, J::Shared(constant))) =
                    fields.iter().find(|(key, _)| key == "const")
            {
                let display = if constant.len() <= 256 {
                    format!("the constant {constant}")
                } else {
                    format!("a constant ({} bytes of JSON)", constant.len())
                };
                let message = format!(
                    "The binding supplies the required {} parameter {} as {display}.",
                    LOCATIONS[location],
                    crate::stop::quoted(&name)
                );
                self.charge(message.len())?;
                notes.push(("parameter-bound-as-constant", message, None));
            }
            locations[location].push((name, value));
        }
        let mut map = Vec::new();
        for (location, entries) in LOCATIONS.into_iter().zip(locations) {
            if !entries.is_empty() {
                map.push((location, J::Obj(entries)));
            }
        }
        if body.is_some() {
            map.push(("body", J::str(PAYLOAD_MEMBER)));
        }
        let mut data = vec![
            ("path", J::str(path)),
            (
                if unit.additional() {
                    "additionalMethod"
                } else {
                    "method"
                },
                J::str(method),
            ),
        ];
        let offered = |at: &str, name: &str| {
            !(dropped.iter()).any(|dropped| dropped.location == at && dropped.name == name)
        };
        if let Some(formats) =
            crate::formats::proposed(profile, media.as_deref(), binding, offered, &mut notes)
        {
            data.push(("arrayFormat", formats));
        }
        if let Some(media) = &media {
            data.push(("media", J::str(media)));
        }
        if let Some(query) = &profile.whole_query {
            let required = profile.required().any(|(at, _)| at == "querystring");
            let held = binding.and_then(|b| b.query_part_media);
            let mut parts: Vec<_> = crate::binding::part_entries(held)
                .filter(|(name, media)| {
                    crate::form::check_part_media(query.view(), false, name, media).is_ok()
                })
                .map(|(name, media)| (name.into_owned(), J::from(media)))
                .collect();
            let made = parts.len();
            for (name, choice) in query.open_members(None) {
                if parts[..made].iter().any(|(held, _)| held == name) {
                    continue;
                }
                if let Some(choice) = choice {
                    parts.push((name.to_owned(), J::str(&choice.media)));
                    query_choices.push(choice);
                    continue;
                }
                let (message, remedy) = crate::form::query_part_media_required(name);
                if required
                    && let Some(schema) = &query.schema
                    && self.requires_member(schema, name)?
                {
                    return Ok(Err(Omission {
                        code: FORM_UNIMPLEMENTED,
                        message: Some(message.into()),
                        remedy,
                    }));
                }
                self.charge(message.len())?;
                notes.push(("part-media-required", message.into(), Some(remedy)));
            }
            if !parts.is_empty() {
                data.push((crate::binding::QUERY_PART_MEDIA, J::Obj(parts)));
            }
        }
        if !part_choices.is_empty() || binding.and_then(|b| b.part_media).is_some() {
            let mut parts: Vec<_> = part_choices
                .iter()
                .map(|part| (part.name.clone(), J::str(&part.media)))
                .collect();
            let authored = binding.and_then(|b| b.part_media);
            parts.extend(
                crate::binding::part_entries(authored)
                    .map(|(name, choice)| (name.into_owned(), J::from(choice))),
            );
            data.push(("partMedia", J::Obj(parts)));
        }
        part_choices.extend(query_choices);
        let mut output_emit = Emit::default();
        self.read_records = false;
        let (response_choice, output) = if head {
            (ResponseChoice::Unselected, None)
        } else if let Some(choice) = response {
            let output = self.output(
                &d,
                OutputMedia::Selected(choice),
                &mut output_emit,
                &mut losses,
            )?;
            (ResponseChoice::Selected(choice.clone()), output)
        } else {
            self.project_response(&d, &mut output_emit, &mut losses, &mut notes)?
        };
        if losses.contains(DEFAULT_ONLY) {
            let mut empty = Vec::new();
            let mut declared_but_unread = false;
            for response in successes(&d).into_iter().filter(|r| r.status != "default") {
                let declares_content = response
                    .declaration
                    .target
                    .get("content")
                    .is_some_and(|v| v.members().is_some_and(|m| m.len() > 0));
                if declares_content && !matches!(response.status.as_str(), "204" | "205") {
                    continue;
                }
                declared_but_unread |= declares_content;
                empty.push(response.status.as_str());
            }
            let reason = match empty.as_slice() {
                [] => None,
                [one] if declared_but_unread => {
                    Some(format!("No content is read for status {one}"))
                }
                many if declared_but_unread => Some(format!(
                    "No content is read for statuses {}",
                    many.join(", ")
                )),
                [one] => Some(format!("Status {one} declares no content")),
                many => Some(format!("Statuses {} declare no content", many.join(", "))),
            };
            if let Some(reason) = reason {
                let message =
                    format!("{reason}, so the output comes only from the default response.");
                self.charge(message.len())?;
                losses.remove(DEFAULT_ONLY);
                notes.push((DEFAULT_ONLY, message, None));
            }
        }
        if let ResponseChoice::Selected(media) = &response_choice {
            data.push(("responseMedia", J::str(&media.canonical())));
        }
        data.push(("input", J::obj(map)));
        // The binding data is kept as its text, charged before it is kept.
        let data = J::obj(data).text();
        self.charge(data.len())?;
        let data =
            JsonValue::parse_owned_with_limits(data.into_bytes(), crate::admitted_json_limits())
                .map_err(|_| Error::over_results("pull-result-limit"))?;
        let SuccessView {
            content,
            required_headers: headers,
            set_cookie,
            other_headers: other_success_headers,
        } = self.success_view(&d, head)?;
        let cookie_context = if set_cookie {
            Some(if self.has_cookie_api_key()? {
                COOKIE_API_KEY
            } else {
                "No declared cookie API key can send the cookie back."
            })
        } else {
            None
        };
        if set_cookie || other_success_headers.is_some() {
            losses.insert(HEADERS_LOSS);
        }
        // What the relocated schemas each side reaches leave out counts for that side.
        let reach_unread = |refs: &BTreeSet<String>, relocated: &BTreeMap<String, Relocated>| {
            closure(refs.iter().cloned(), relocated)
                .iter()
                .any(|k| relocated.get(k).is_some_and(|r| r.unread))
        };
        let unread_members: BTreeSet<_> = member_emits
            .into_iter()
            .filter(|(_, (unread, refs))| *unread || reach_unread(refs, &self.relocated))
            .map(|(name, _)| name)
            .collect();
        let output_unread = output_emit.unread || reach_unread(&output_emit.refs, &self.relocated);
        let external_output_reference = if output_emit.unread && output == Some(J::any()) {
            self.external_output_reference(&d)?
        } else {
            None
        };
        // What each side leaves out, its own and that of the schemas it reaches.
        let needs = |emit: &Emit| {
            let mut needs = emit.needs.clone();
            for key in closure(emit.refs.iter().cloned(), &self.relocated) {
                if let Some(relocated) = self.relocated.get(&key) {
                    needs.extend(&relocated.needs);
                }
            }
            needs
        };
        let input_needs = needs(&input_emit);
        let output_needs = needs(&output_emit);
        if !unread_members.is_empty()
            || output_unread
            || input_needs.sentence().is_some()
            || output_needs.sentence().is_some()
        {
            losses.insert(SCHEMA_LOSS);
        }
        let records = output.is_some() && self.read_records;
        let input = input.text();
        let output = output.map(|o| o.text());
        self.charge(
            input
                .len()
                .saturating_add(output.as_ref().map_or(0, String::len))
                .saturating_add(external_output_reference.as_ref().map_or(0, String::len)),
        )?;
        Ok(Ok(Projection {
            shared_response: matches!(response_choice, ResponseChoice::SharedOutput),
            authored_body: binding.is_some(),
            input,
            output,
            data,
            input_refs: input_emit.refs,
            output_refs: output_emit.refs,
            output_unread,
            output_omits: output_emit.needs.omitted_constraint,
            records,
            external_output_reference,
            unread_members,
            losses: losses.into_iter().collect(),
            dropped,
            unsent_constants,
            octets: body_octets,
            urlencoded,
            legacy_binary,
            body_reason,
            notes,
            request_media_note,
            input_notes,
            part_choices,
            cookie_context,
            other_success_headers,
            input_needs,
            output_needs,
            content,
            headers,
        }))
    }

    /// Whether a schema says no more of a value than that it is a string: through the
    /// references it starts with, no keyword but `type` naming `string` alone and
    /// annotations. A schema of a dialect this implementation does not read says more, as
    /// far as it can tell.
    fn non_string_constraint(&mut self, value: &Value) -> Result<Option<Value>, Error> {
        let Some(mut handle) = self.handle(value) else {
            return Ok((value.as_bool() != Some(true)).then(|| value.clone()));
        };
        let mut seen = BTreeSet::new();
        loop {
            check(self.control)?;
            if !handle.keywords_supported() {
                return Ok(Some(handle.authored()));
            }
            let value = handle.authored();
            match value.kind() {
                ValueKind::Boolean => return Ok((value.as_bool() != Some(true)).then_some(value)),
                ValueKind::Object => {}
                _ => return Ok(Some(value)),
            }
            let reference = value.get("$ref").is_some();
            let thirty_reference = self.kind.draft4_subset() && reference;
            for (name, member) in value.members().into_iter().flatten() {
                let said = match name {
                    "$ref" => false,
                    _ if thirty_reference => false,
                    "type" => member.as_str() != Some("string"),
                    "nullable" if self.kind.draft4_subset() => member.as_bool() != Some(false),
                    _ => !ANNOTATIONS.contains(&name) && !name.starts_with("x-"),
                };
                if said {
                    return Ok(Some(member));
                }
            }
            if !reference {
                return Ok(None);
            }
            match self.next_alias(&handle, &mut seen)? {
                Some(target) => handle = target,
                None => return Ok(value.get("$ref")),
            }
        }
    }

    /// Narrow a styled value where only some of its members can be sent.
    fn style_restriction(
        &mut self,
        shape: &StyleShape,
        location: &'static str,
        slot: &str,
        notes: &mut Vec<InputNote>,
    ) -> Result<Option<J>, Error> {
        if shape.reason.is_none() && shape.nested.is_empty() {
            return Ok(None);
        }
        let name = crate::stop::quoted(slot);
        let label = if location == "body" {
            format!("the form member {name}")
        } else {
            format!("the {location} parameter {name}")
        };
        // A required form member can still supply an undefined value (OA31-061).
        if let Some(reason) = &shape.reason {
            let message =
                format!("No non-empty value of {label} can be sent, because {reason} (OA31-059).");
            self.charge(message.len())?;
            notes.push(InputNote {
                code: "style-member-not-sendable",
                message,
                location,
                name: slot.to_owned(),
                nested: None,
            });
            return Ok(None);
        }
        let mut properties = Vec::new();
        for name in &shape.nested {
            let message = format!(
                "The member {} of {label} admits only arrays, objects or null, which its style cannot write (OA31-059).",
                crate::stop::quoted(name)
            );
            self.charge(message.len())?;
            notes.push(InputNote {
                code: "style-member-not-sendable",
                message,
                location,
                name: slot.to_owned(),
                nested: Some(name.clone()),
            });
            properties.push((name.clone(), J::Bool(false)));
        }
        Ok((!properties.is_empty()).then(|| J::obj(vec![("properties", J::Obj(properties))])))
    }
    /// Facts that establish why a style cannot serialize a non-empty value.
    fn style_shape(&self, schema: &Value, deep: bool) -> Result<StyleShape, Error> {
        let mut shape = StyleShape::default();
        if deep && self.excludes(schema, Values::Object)? {
            shape.reason = Some(NO_DEEP_OBJECT.into());
            return Ok(shape);
        }
        let mut value = schema.clone();
        for _ in 0..self.limits.schema_fact_depth {
            let Some(handle) = self.handle(&value).filter(SchemaHandle::keywords_supported) else {
                break;
            };
            if value.get("$ref").is_some() {
                let Some(target) = self.target(&handle)? else {
                    break;
                };
                value = target.authored();
                continue;
            }
            let properties = value.get("properties");
            let extra = value.get("additionalProperties");
            if let Some(items) = value.get("items")
                && value.get("prefixItems").is_none()
                && (value
                    .get("type")
                    .is_some_and(|t| t.as_str() == Some("array"))
                    || !self.kind.draft4_subset()
                        && crate::form::property_type(Some(&value)).as_deref() == Some("array"))
                && self.excludes_all(&items, &SCALARS)?
            {
                shape.reason = Some("every array item is an array, object or null".into());
                break;
            }
            // A required member can rule out the whole parameter only if every
            // defined value must be an object. Otherwise narrow just its object branch.
            if (properties.is_none() && extra.is_none())
                || (!deep && self.excludes(&value, Values::Object)?)
            {
                break;
            }
            let object_only =
                deep || crate::form::property_type(Some(&value)).as_deref() == Some("object");
            let mut sendable = false;
            let required = value.get("required");
            let required: BTreeSet<_> = required
                .iter()
                .flat_map(|r| r.elements().into_iter().flatten())
                .filter_map(|r| r.as_str().map(str::to_owned))
                .collect();
            for (name, member) in properties
                .iter()
                .flat_map(|p| p.members().into_iter().flatten())
            {
                if self.excludes_all(&member, &SCALARS)? {
                    if object_only && required.contains(name) && shape.reason.is_none() {
                        shape.reason = Some(format!(
                            "the required member {} admits only arrays, objects or null",
                            crate::stop::quoted(name)
                        ));
                    }
                    shape.nested.push(name.to_owned());
                } else {
                    sendable = true;
                }
            }
            if object_only
                && shape.reason.is_none()
                && !sendable
                && value.get("patternProperties").is_none()
                && let Some(extra) = extra
                && (extra.as_bool() == Some(false) || self.excludes_all(&extra, &SCALARS)?)
            {
                shape.reason = Some("no member admits a scalar that a style can write".into());
            }
            break;
        }
        Ok(shape)
    }

    fn excludes_all(&self, schema: &Value, values: &[Values]) -> Result<bool, Error> {
        for values in values {
            if !self.excludes(schema, *values)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether `schema` admits none of `values`, as far as its keywords show.
    fn excludes(&self, schema: &Value, values: Values) -> Result<bool, Error> {
        let mut work = self.limits.schema_fact_work;
        self.excludes_within(schema, values, &mut BTreeSet::new(), &mut work)
    }

    fn excludes_within(
        &self,
        schema: &Value,
        values: Values,
        active: &mut BTreeSet<(usize, usize, Values)>,
        work: &mut usize,
    ) -> Result<bool, Error> {
        check(self.control)?;
        let Some(handle) = self.handle(schema).filter(SchemaHandle::keywords_supported) else {
            return Ok(false);
        };
        let id = (schema.source_context().id, schema.location().start, values);
        if !active.insert(id) {
            return Ok(false);
        }
        if active.len() > self.limits.schema_fact_depth {
            return Err(Error::limited(
                "description-limit",
                "limits.schema_fact_depth",
                "schema projection depth",
                self.limits.schema_fact_depth,
                active.len(),
            ));
        }
        if *work == 0 {
            let maximum = self.limits.schema_fact_work;
            return Err(Error::limited(
                "description-limit",
                "limits.schema_fact_work",
                "schema projection in steps",
                maximum,
                maximum.saturating_add(1),
            ));
        }
        *work -= 1;
        let reference = schema.get("$ref").is_some();
        let (name, kind) = values.typed();
        let admits = |ty: &Value| {
            ty.as_str() == Some(name)
                || (values == Values::TextNumber && ty.as_str() == Some("integer"))
        };
        let matches = |v: &Value| {
            v.kind() == kind
                && (values != Values::EmptyObject || v.members().is_some_and(|m| m.len() == 0))
        };
        let mut excludes = false;
        if !(self.kind.draft4_subset() && reference) {
            excludes = schema.as_bool() == Some(false)
                || schema.get("type").is_some_and(|ty| {
                    !(self.kind.draft4_subset()
                        && name == "null"
                        && schema.get("nullable").and_then(|n| n.as_bool()) == Some(true))
                        && !admits(&ty)
                        && !ty
                            .elements()
                            .is_some_and(|mut names| names.any(|n| admits(&n)))
                })
                || values == Values::EmptyObject
                    && (schema
                        .get("minProperties")
                        .and_then(|n| n.number()?.to_i64().ok())
                        .is_some_and(|n| n > 0)
                        || schema
                            .get("required")
                            .is_some_and(|r| r.elements().is_some_and(|a| a.len() > 0)))
                || schema.get("enum").is_some_and(|v| {
                    v.elements()
                        .is_some_and(|mut items| items.all(|i| !matches(&i)))
                })
                || !self.kind.draft4_subset() && schema.get("const").is_some_and(|v| !matches(&v))
                || !self.kind.draft4_subset()
                    && values == Values::OctetNull
                    && schema
                        .get("not")
                        .is_some_and(|negated| accepts_null(&negated));
            if !excludes
                && values == Values::OctetNullItem
                && let Some(items) = schema.get("items")
            {
                excludes = self.excludes_within(&items, Values::OctetNull, active, work)?;
            }
            for key in ["allOf", "anyOf", "oneOf"] {
                if excludes {
                    break;
                }
                let Some(group) = schema.get(key) else {
                    continue;
                };
                let Some(items) = group.elements() else {
                    continue;
                };
                // One conjunct can rule strings out. For alternatives every branch must.
                let conjunction = key == "allOf";
                excludes = !conjunction;
                for child in items {
                    excludes = self.excludes_within(&child, values, active, work)?;
                    if excludes == conjunction {
                        break;
                    }
                }
            }
        }
        if !excludes
            && (reference || !self.kind.draft4_subset() && schema.get("$dynamicRef").is_some())
            && let Some(target) = self.target(&handle)?
        {
            excludes = self.excludes_within(&target.authored(), values, active, work)?;
        }
        active.remove(&id);
        Ok(excludes)
    }

    /// The member schema of a Swagger 2.0 parameter other than a file, from the constraints its
    /// declaration holds inline.
    fn swagger_parameter(
        &mut self,
        declaration: &Value,
        (location, name): (&'static str, &str),
        profile: &Profile,
        own: &mut Emit,
    ) -> Result<J, Error> {
        let id = declaration.source_context().id;
        let resource = self
            .resources
            .iter()
            .position(|r| r.root().source_context().id == id)
            .ok_or_else(|| Error::over_results("pull-result-limit"))?;
        let mut schema = self.emit(declaration, resource, Side::Request, own, 0, false)?;
        if matches!(location, "query" | crate::binding::FORM_DATA) {
            let slot = (location, name.to_owned());
            let array = profile.swagger_arrays.get(&slot);
            if profile.empty_refused.contains(&slot) {
                nonempty(&mut schema, array);
            } else if array.is_some_and(|array| array.delimiter.is_none())
                && let J::Obj(members) = &mut schema
            {
                // An empty `multi` array is never sent (OA20-024).
                at_least_one(members, "minItems");
            }
        }
        Ok(schema)
    }

    /// The input members of a target's effective parameters, and the member map's slots in
    /// effective order: each slot's location, as its position in [`LOCATIONS`], its
    /// parameter's declared name, and the member that supplies it or its constant.
    #[allow(clippy::type_complexity)]
    fn parameters(
        &mut self,
        d: &EffectiveOperationDescription,
        profile: &Profile,
        body: bool,
        emit: &mut Emit,
        (dropped, unsent_constants): (&mut Vec<Dropped>, &mut Vec<Dropped>),
        notes: &mut Vec<InputNote>,
    ) -> Result<
        Result<
            (
                Vec<(String, J, bool, (bool, BTreeSet<String>))>,
                Vec<(usize, String, J)>,
            ),
            Omission,
        >,
        Error,
    > {
        struct Parameter {
            location: usize,
            name: String,
            required: bool,
            /// The member schema, or the constant that fills the slot.
            schema: Result<J, J>,
            refused: Option<(J, String)>,
            /// The member schema's own loss and the keys it refers to directly.
            own: (bool, BTreeSet<String>),
        }
        let mut parameters = Vec::new();
        for param in &d.parameters {
            let location = place(param.location());
            let index = LOCATIONS.iter().position(|at| *at == location);
            let index = index.expect("a parameter location");
            let compared = if location == "header" {
                param.name().to_ascii_lowercase()
            } else {
                param.name().to_owned()
            };
            let slot = (location, compared);
            let unsent = profile.unsendable.get(&slot);
            // The type of a body fills a Swagger 2.0 `Content-Type` parameter (OA20-031). Only a
            // required one beside a body that can be left out is the caller's to give.
            let typed = profile.content_type.is_some()
                && slot == ("header", crate::content_type::FIELD.into())
                && d.request_body.is_some();
            let always = profile.body_required
                || (profile.form.iter().flat_map(|form| &form.fields)).any(|field| field.required);
            if typed && !param.required() {
                dropped.push(Dropped {
                    location,
                    name: param.name().to_owned(),
                    rule: Some("OA20-031"),
                    why: "it goes with the media type of the body (OA20-031)".into(),
                });
                continue;
            }
            let supplied = if typed && always {
                Some("the media type of the body supplies it (OA20-031)")
            } else {
                (param.required() && unsent == Some(&analysis::UNSENT_OWN_HEADER))
                    .then_some("the request supplies it (OA31-104)")
            };
            if let Some(why) = profile.unavailable.get(&slot).copied().or(supplied) {
                let message = format!(
                    "Pull omits the {location} parameter {} because {why}.",
                    crate::stop::quoted(param.name())
                );
                notes.push(InputNote {
                    code: "parameter-supplied-or-ignored",
                    message,
                    location,
                    name: param.name().into(),
                    nested: None,
                });
                continue;
            }
            if let Some(unsent) = unsent {
                dropped.push(Dropped {
                    location,
                    name: param.name().to_owned(),
                    rule: Some(unsent.rule),
                    why: unsent.why.to_owned(),
                });
                continue;
            }
            let declaration = param.resolved().target;
            if location == "cookie"
                && profile
                    .content
                    .get(&slot)
                    .is_some_and(analysis::ParameterContent::json)
                && let Some(schema) = declaration
                    .get("content")
                    .and_then(|c| c.members()?.next()?.1.get("schema"))
                && self.excludes_all(&schema, &UNQUOTED)?
            {
                let why = analysis::QUOTED_JSON_COOKIE;
                if param.required() {
                    return Ok(Err(Omission {
                        code: "cookie-parameter-unusable",
                        message: Some(format!(
                            "The required cookie parameter {} cannot be sent because {why}.",
                            crate::stop::quoted(param.name())
                        )),
                        remedy: crate::Remedy::description(schema.location().pointer),
                    }));
                }
                dropped.push(Dropped {
                    location,
                    name: param.name().to_owned(),
                    rule: Some("OA31-072"),
                    why: why.into(),
                });
                continue;
            }
            if !param.api_keys.is_empty() {
                let left = param.required()
                    && (profile.security.iter()).any(|alternative| {
                        !alternative.defective
                            && !(param.api_keys.iter())
                                .any(|name| alternative.schemes.contains_key(name))
                    });
                notes.push(InputNote::credential(location, param.name(), None, left));
            }
            notes.extend(
                param
                    .form_keys
                    .keys()
                    .map(|name| InputNote::credential(location, param.name(), Some(name), false)),
            );
            let description = param.schema_description();
            let deep = declaration
                .get("style")
                .is_some_and(|s| s.as_str() == Some("deepObject"));
            if deep && location == "query" && param.array_formats.scalar {
                let explode = declaration.get("explode").and_then(|v| v.as_bool());
                let object_only = self.kind == Kind::OpenApi32;
                let mut message = format!(
                    "The query parameter {} uses deepObject, and {}.",
                    crate::stop::quoted(param.name()),
                    if object_only {
                        "a call can send only an object, not a primitive (OA32-031)"
                    } else {
                        "a primitive is sent under its name (OA31-059)"
                    }
                );
                if explode != Some(true) && !object_only {
                    message.push_str(" Its object members use the exploded reading.");
                }
                self.charge(message.len())?;
                notes.push(InputNote {
                    code: "deep-object-reading",
                    message,
                    location,
                    name: param.name().to_owned(),
                    nested: None,
                });
            }
            let shape = if location == "cookie" && profile.raw_cookies.contains(param.name()) {
                StyleShape::default()
            } else if location == "cookie"
                && let Some(schema) = &description
            {
                if !self.excludes(&schema.value, Values::Array)?
                    || !self.excludes(&schema.value, Values::Object)?
                {
                    let message = format!(
                        "The cookie parameter {} can be sent only when it makes one pair under its name (OA31-072, OA31-133).",
                        crate::stop::quoted(param.name())
                    );
                    self.charge(message.len())?;
                    notes.push(InputNote {
                        code: "cookie-collection-not-sendable",
                        message,
                        location,
                        name: param.name().to_owned(),
                        nested: None,
                    });
                }
                StyleShape::default()
            } else if location == "query" {
                let mut shape = StyleShape::default();
                if deep
                    && self.kind == Kind::OpenApi32
                    && let Some(schema) = &description
                    && self.excludes(&schema.value, Values::Object)?
                {
                    shape.reason = Some(NO_DEEP_OBJECT.into());
                }
                shape
            } else if let Some(schema) = &description {
                self.style_shape(&schema.value, deep)?
            } else {
                StyleShape::default()
            };
            if let Some(reason) = &shape.reason {
                if param.required() {
                    if reason == NO_DEEP_OBJECT {
                        return Ok(Err(Omission::new(
                            "deep-object-shape-unusable",
                            crate::Remedy::description(declaration.location().pointer),
                        )));
                    }
                    let label =
                        format!("{location} parameter {}", crate::stop::quoted(param.name()));
                    return Ok(Err(Omission::required_style(
                        &label,
                        reason,
                        declaration.location().pointer,
                    )));
                }
                let rule = if location == "query" {
                    "OA32-031"
                } else {
                    "OA31-059"
                };
                let why = if reason == NO_DEEP_OBJECT {
                    "deepObject takes an object and the parameter schema admits none"
                } else {
                    reason
                };
                dropped.push(Dropped {
                    location,
                    name: param.name().to_owned(),
                    rule: Some(rule),
                    why: format!("{why} ({rule})"),
                });
                continue;
            }
            let quoted = crate::stop::quoted(param.name());
            let mut said = Vec::new();
            // A parameter whose content the profile does not read has no representation.
            if profile.content.contains_key(&slot)
                && let Some(range) = declaration
                    .get("content")
                    .and_then(|content| Some(content.members()?.next()?.0.to_owned()))
                && crate::media::Media::parse(&range).is_some_and(|m| m.text_range())
            {
                said.push((
                    "parameter-range-reading",
                    format!(
                        "The {location} parameter {quoted} declares content under {range}, \
                         which is read as text/plain (OA31-063)."
                    ),
                ));
            }
            match (slot.0, slot.1.as_ref()) {
                ("header", "cookie") => said.push((
                    "cookie-header-placement",
                    format!(
                        "The value of the header parameter {quoted} goes first in the Cookie \
                         field, before any cookie pairs (OA31-072)."
                    ),
                )),
                ("header", "content-encoding") => said.push((
                    "content-coding-values",
                    format!(
                        "The header parameter {quoted} must be gzip or identity when the body \
                         is text, JSON or a form (OA31-104)."
                    ),
                )),
                _ => {}
            }
            for (code, message) in said {
                self.charge(message.len())?;
                notes.push(InputNote {
                    code,
                    message,
                    location,
                    name: param.name().to_owned(),
                    nested: None,
                });
            }
            let required = param.required() && param.api_keys.is_empty() && !typed;
            // The kind's own field stands in for a required `Accept` (OA20-032), but not for the
            // one value a declaration admits.
            let filled = profile.fills_accept && slot.0 == "header" && slot.1 == "accept";
            let constant = match (&description, required) {
                (Some(description), true) => self.single_value(description)?,
                _ => None,
            };
            // A constant is written only when a call could send it: tested as a call tests
            // a member map's constants, a constant it would refuse stays the caller's member.
            let (constant, refused) = match constant {
                Some(value) => match self.refused_constant(
                    location,
                    param.name(),
                    param.name(),
                    &value,
                    profile,
                ) {
                    Some(reason) => (None, Some((value, reason))),
                    None => (Some(value), None),
                },
                None => (None, None),
            };
            let mut own = Emit::default();
            let schema = match constant {
                Some(constant) => Err(constant),
                None => {
                    let mut schema = match &description {
                        // Swagger non-body parameters carry constraints inline.
                        // They are parameter positions, without schema handles.
                        Some(description) if self.kind == Kind::Swagger20 => {
                            let place = (location, param.name());
                            self.swagger_parameter(&description.value, place, profile, &mut own)?
                        }
                        Some(description) => {
                            self.root(&description.value, Side::Request, &mut own)?
                        }
                        None if location == "querystring" && profile.whole_query.is_some() => {
                            match profile.whole_query.as_ref().and_then(|q| q.schema.as_ref()) {
                                Some(schema) => self.root(schema, Side::Request, &mut own)?,
                                None => J::obj(vec![("type", J::str("object"))]),
                            }
                        }
                        None => {
                            let media = declaration
                                .get("content")
                                .and_then(|c| c.members()?.next().map(|(_, media)| media))
                                .and_then(|media| {
                                    if self.kind == Kind::OpenApi32 {
                                        analysis::resolved(
                                            &self.document,
                                            &media,
                                            ReferenceKind::MediaType,
                                        )
                                        .ok()
                                    } else {
                                        Some(media)
                                    }
                                });
                            let schema = media.as_ref().and_then(|media| media.get("schema"));
                            match (schema, profile.content.get(&slot)) {
                                (schema, Some(Some(content)))
                                    if let analysis::Representation::Sequence {
                                        framing, ..
                                    } = content.representation =>
                                {
                                    let item = media.and_then(|media| media.get("itemSchema"));
                                    let (schema, item) = (schema.as_ref(), item.as_ref());
                                    self.sequence(schema, item, framing, &mut own)?
                                }
                                // A caller gives octets in Base64, which no schema describes.
                                (_, Some(Some(content)))
                                    if content.representation
                                        == analysis::Representation::Base64 =>
                                {
                                    J::string(true)
                                }
                                (Some(schema), Some(Some(content))) => {
                                    if matches!(
                                        content.representation,
                                        analysis::Representation::Text { .. }
                                    ) && self.excludes_all(&schema, &TEXT_PARAMETER)?
                                    {
                                        own.unread = true;
                                        own.needs.text_parameter(&schema.location().pointer);
                                        J::any()
                                    } else {
                                        self.root(&schema, Side::Request, &mut own)?
                                    }
                                }
                                _ => J::any(),
                            }
                        }
                    };
                    if let Some(rule) =
                        self.style_restriction(&shape, location, param.name(), notes)?
                    {
                        schema = J::obj(vec![("allOf", J::Arr(vec![schema, rule]))]);
                    }
                    annotate(&mut schema, &declaration);
                    Ok(schema)
                }
            };
            parameters.push(Parameter {
                location: index,
                name: param.name().to_owned(),
                required: required && !filled,
                schema,
                refused,
                own: emit.fold(own),
            });
        }
        for field in profile.form.iter().flat_map(|form| &form.fields) {
            let location = crate::binding::FORM_DATA;
            let slot = (location, field.name.clone());
            if let Some(unsent) = profile.unsendable.get(&slot) {
                dropped.push(Dropped {
                    location,
                    name: field.name.clone(),
                    rule: Some(unsent.rule),
                    why: unsent.why.to_owned(),
                });
                continue;
            }
            let declaration = &field.declaration;
            let sole = declaration.get("enum").filter(|_| field.required);
            let sole = sole
                .as_ref()
                .and_then(Value::elements)
                .and_then(|mut items| {
                    let only = items.next()?;
                    items.next().is_none().then_some(only)
                });
            let constant = match sole {
                Some(only) => {
                    self.charge(only.raw().len())?;
                    Some(J::Shared(Rc::from(J::copy(&only).text())))
                }
                None => None,
            };
            let (name, mut refused) = (&field.name, None);
            let constant = constant.and_then(|value| {
                match self.refused_constant(location, name, name, &value, profile) {
                    Some(reason) => {
                        refused = Some((value, reason));
                        None
                    }
                    None => Some(value),
                }
            });
            let mut own = Emit::default();
            let schema = match constant {
                Some(constant) => Err(constant),
                None => {
                    let mut schema = if field.file {
                        J::string(true)
                    } else {
                        self.swagger_parameter(declaration, (location, name), profile, &mut own)?
                    };
                    annotate(&mut schema, declaration);
                    Ok(schema)
                }
            };
            let index = LOCATIONS.iter().position(|at| *at == location);
            parameters.push(Parameter {
                location: index.expect("a parameter location"),
                name: name.clone(),
                required: field.required,
                schema,
                refused,
                own: emit.fold(own),
            });
        }
        // Member names: every plain name first, in the native request's location order,
        // the payload keeping `payload`; a name already taken is qualified by location.
        let mut sorted: Vec<usize> = (0..parameters.len()).collect();
        sorted.sort_by_key(|&i| parameters[i].location);
        let mut taken = BTreeSet::new();
        if body {
            taken.insert(PAYLOAD_MEMBER.to_owned());
        }
        let mut names: BTreeMap<usize, String> = BTreeMap::new();
        let mut qualify = Vec::new();
        for &i in &sorted {
            let p = &parameters[i];
            if p.schema.is_err() {
                continue;
            }
            if taken.insert(p.name.clone()) {
                names.insert(i, p.name.clone());
            } else {
                qualify.push(i);
            }
        }
        for i in qualify {
            let p = &parameters[i];
            let name = qualified(LOCATIONS[p.location], &p.name, &mut taken);
            names.insert(i, name);
        }
        let mut members = Vec::new();
        let mut slots = Vec::new();
        for (i, p) in parameters.into_iter().enumerate() {
            let value = match p.schema {
                Ok(schema) => {
                    let member = names.remove(&i).unwrap_or_default();
                    if let Some((constant, mut why)) = p.refused {
                        let location = LOCATIONS[p.location];
                        if member != p.name {
                            // The caller's member was qualified to avoid a collision.
                            why = self
                                .refused_constant(location, &p.name, &member, &constant, profile)
                                .unwrap_or(why);
                        }
                        unsent_constants.push(Dropped {
                            location,
                            name: p.name.clone(),
                            rule: None,
                            why,
                        });
                    }
                    members.push((member.clone(), schema, p.required, p.own));
                    J::Str(member)
                }
                Err(constant) => J::obj(vec![("const", constant)]),
            };
            slots.push((p.location, p.name, value));
        }
        Ok(Ok((members, slots)))
    }

    /// What every documented success response guarantees an output member map: whether
    /// each declares content, never under HEAD, and the lowercase names of the header fields
    /// each declares required that the response view exposes. Also records whether any
    /// success declares `Set-Cookie` or another header, for the pull report.
    fn success_view(
        &self,
        d: &EffectiveOperationDescription,
        head: bool,
    ) -> Result<SuccessView, Error> {
        let chosen = successes(d);
        let mut content = !head && !chosen.is_empty();
        let mut headers: Option<BTreeSet<String>> = None;
        let mut set_cookie = false;
        let mut other_headers = None;
        for response in chosen {
            check(self.control)?;
            if matches!(response.status.as_str(), "204" | "205") || response.media.is_empty() {
                content = false;
            }
            let mut required = BTreeSet::new();
            let declared = response.declaration.target.get("headers");
            // Preserve the header disclosure if a malformed declaration has no members.
            if declared.as_ref().is_some_and(|h| h.members().is_none()) {
                other_headers.get_or_insert(false);
            }
            for (name, header) in declared
                .iter()
                .flat_map(|h| h.members().into_iter().flatten())
            {
                check(self.control)?;
                // The OpenAPI 3.x Response Object ignores this declaration. The
                // response view still exposes a Content-Type field received on the wire.
                if self.kind != Kind::Swagger20 && name.eq_ignore_ascii_case("Content-Type") {
                    continue;
                }
                if name.eq_ignore_ascii_case("Set-Cookie") {
                    set_cookie = true;
                    continue;
                }
                let name = name.to_ascii_lowercase();
                let exposed = !crate::response::ABSENT.contains(&name.as_str());
                other_headers = Some(exposed || other_headers == Some(true));
                if !exposed {
                    continue;
                }
                let header =
                    analysis::resolved(&self.document, &header, ReferenceKind::Header).ok();
                if header.is_some_and(|h| h.get("required").and_then(|r| r.as_bool()) == Some(true))
                {
                    required.insert(name);
                }
            }
            headers = Some(match headers {
                Some(earlier) => earlier.intersection(&required).cloned().collect(),
                None => required,
            });
        }
        Ok(SuccessView {
            content,
            required_headers: headers.unwrap_or_default(),
            set_cookie,
            other_headers,
        })
    }

    /// Whether the entry description declares a cookie API key, even if this target
    /// does not require one. Resolve scheme references as for a security requirement.
    fn has_cookie_api_key(&mut self) -> Result<bool, Error> {
        if let Some(found) = self.cookie_api_key {
            return Ok(found);
        }
        let schemes = self
            .document
            .root()
            .get("components")
            .and_then(|c| c.get("securitySchemes"));
        for (_, scheme) in schemes
            .iter()
            .flat_map(|s| s.members().into_iter().flatten())
        {
            check(self.control)?;
            if let Ok(scheme) =
                analysis::resolved(&self.document, &scheme, ReferenceKind::SecurityScheme)
                && scheme.get("type").as_ref().and_then(Value::as_str) == Some("apiKey")
                && scheme.get("in").as_ref().and_then(Value::as_str) == Some("cookie")
                && scheme
                    .get("name")
                    .is_some_and(|v| v.as_str().is_some_and(|name| !name.is_empty()))
            {
                self.cookie_api_key = Some(true);
                return Ok(true);
            }
        }
        self.cookie_api_key = Some(false);
        Ok(false)
    }

    /// Row 64w. The binding carries no response status or media baseline. Only a single
    /// 200 response with a single application/json representation can use the exception.
    fn external_output_reference(
        &self,
        description: &EffectiveOperationDescription,
    ) -> Result<Option<String>, Error> {
        let responses = successes(description);
        let [response] = responses.as_slice() else {
            return Ok(None);
        };
        let [media] = response.media.as_slice() else {
            return Ok(None);
        };
        if response.status != "200" || media.media_type != "application/json" {
            return Ok(None);
        }
        let Some(schema) = media.schema.as_ref().map(|schema| &schema.value) else {
            return Ok(None);
        };
        let Some(reference) = schema
            .get("$ref")
            .filter(|_| schema.members().is_some_and(|members| members.len() == 1))
        else {
            return Ok(None);
        };
        let Some(edge) = self
            .handle(schema)
            .and_then(|handle| handle.references().ok())
            .and_then(|mut edges| edges.next())
        else {
            return Ok(None);
        };
        let Err(diagnostic) = edge.resolve_static_with_cancellation(self.cancellation) else {
            return Ok(None);
        };
        if let Some(error) = analysis::stopped(&diagnostic, "description-limit") {
            return Err(error);
        }
        // The client reports the URI resolved against the schema's base, without its
        // fragment. Keep the authored fragment in full, including an empty one.
        let Some(uri) = diagnostic
            .resource_need()
            .filter(|need| need.kind() == ResourceNeedKind::Bytes)
            .and_then(|need| need.requested_uri())
        else {
            return Ok(None);
        };
        Ok(Some(
            match reference.as_str().and_then(|s| s.split_once('#')) {
                Some((_, fragment)) => format!("{uri}#{fragment}"),
                None => uri.to_owned(),
            },
        ))
    }

    /// The output schema from the documented success responses.
    fn output(
        &mut self,
        d: &EffectiveOperationDescription,
        media: OutputMedia<'_>,
        emit: &mut Emit,
        losses: &mut BTreeSet<&'static str>,
    ) -> Result<Option<J>, Error> {
        let selected = match media {
            OutputMedia::Selected(m) => Some(m),
            _ => None,
        };
        let mut common: Option<JsonValue> = None;
        let chosen = successes(d);
        let several = chosen.len() > 1;
        let mut declared_content = false;
        let mut default_content = false;
        // The distinct schemas, told apart by their text.
        let mut schemas: Vec<J> = Vec::new();
        let mut distinct = BTreeSet::new();
        self.read_records = false;
        for response in chosen {
            // A 204 or 205 carries no content that is read.
            if matches!(response.status.as_str(), "204" | "205") {
                continue;
            }
            let content = response.declaration.target.get("content");
            let kind = self.kind;
            let entries = || entries(kind, response, content.as_ref());
            // A key whose parameters the selector already requires always applies.
            // More specific compatible keys can apply when the service sends extra parameters.
            let guaranteed = selected.and_then(|choice| {
                entries()
                    .filter_map(|(key, _)| Media::parse(key)?.rank(choice))
                    .max()
            });
            for (key, fields) in response_fields(self.kind, response, entries()) {
                if let Some(choice) = selected
                    && !Media::parse(key)
                        .and_then(|m| m.response_rank(choice))
                        .is_some_and(|rank| guaranteed.is_none_or(|best| rank >= best))
                {
                    continue;
                }
                if let OutputMedia::Common(first) = media
                    && !Media::parse(key)
                        .is_some_and(|m| first.same_response_reading(&m, self.kind))
                {
                    return Ok(None);
                }
                if response.status == "default" {
                    default_content = true;
                } else {
                    declared_content = true;
                }
                if self.kind == Kind::OpenApi32
                    && selected
                        .or(Media::parse(key).as_ref().filter(|m| m.concrete()))
                        .is_some_and(|m| crate::media::item_sequence(m))
                {
                    self.read_records = true;
                }
                let schema = self.response_media(key, &fields, selected, emit, losses)?;
                if matches!(media, OutputMedia::Common(_)) {
                    let value =
                        JsonValue::parse_with_limits(schema.text(), crate::admitted_json_limits())
                            .map_err(|_| Error::over_results("pull-result-limit"))?;
                    if let Some(first) = &common {
                        if first.semantic_eq(&value) != Some(true) {
                            return Ok(None);
                        }
                    } else {
                        common = Some(value);
                        schemas.push(schema);
                    }
                } else if distinct.insert(schema.text()) {
                    schemas.push(schema);
                }
            }
        }
        if several && default_content {
            losses.insert(if declared_content {
                DEFAULT_RESPONSE
            } else {
                DEFAULT_ONLY
            });
        }
        Ok(match schemas.len() {
            0 => None,
            1 => schemas.pop(),
            _ if distinct.contains("{}") => Some(J::any()),
            _ => Some(J::obj(vec![("anyOf", J::Arr(schemas))])),
        })
    }
    /// What content under one declared response media key becomes, read as the kinds read
    /// a response (OA31-121): JSON media as its JSON value, text, or any type with a
    /// `charset`, as a string, and any other type as a string in Base64. A media range
    /// matches a `+json` subtype and a type with a `charset` alike, so content it admits
    /// may be read in more than one way, and its value is unconstrained.
    fn response_media(
        &mut self,
        key: &str,
        fields: &ResponseFields,
        selected: Option<&Media>,
        emit: &mut Emit,
        losses: &mut BTreeSet<&'static str>,
    ) -> Result<J, Error> {
        let schema = fields.schema.as_ref();
        // A declared file is its octets, whatever the media (OA20-042).
        if self.file(schema)? {
            return Ok(J::string(true));
        }
        let declared = Media::parse(key);
        let Some(parsed) = selected.or(declared.as_ref().filter(|m| m.concrete())) else {
            if schema.is_some()
                || declared
                    .is_some_and(|m| matches!(m.canonical().as_str(), "*/*" | "application/*"))
            {
                losses.insert(MEDIA_LOSS);
            }
            return Ok(J::any());
        };
        if self.kind == Kind::OpenApi32 && crate::media::sequence_array(parsed) {
            return self.record(fields, emit, losses);
        }
        if self.kind == Kind::OpenApi32 && crate::media::event_stream(parsed) {
            return self.event(fields, emit, losses);
        }
        if parsed.json() {
            return Ok(match schema {
                Some(schema) => self.root(schema, Side::Response, emit)?,
                None => J::any(),
            });
        }
        // The content reaches the caller as a string, so a schema saying more than that is
        // not carried.
        if let Some(schema) = schema
            && self.non_string_constraint(schema)?.is_some()
        {
            losses.insert(MEDIA_LOSS);
        }
        let text = parsed.kind() == "text"
            || parsed.parameter("charset").is_some()
            || declared
                .as_ref()
                .is_some_and(|m| m.parameter("charset").is_some());
        Ok(J::string(!text))
    }
    /// The array that request content in a sequence format is given as (OA32-041). An event
    /// without a schema is the object a caller gives for it.
    fn sequence(
        &mut self,
        schema: Option<&Value>,
        item: Option<&Value>,
        framing: crate::sequence::Framing,
        own: &mut Emit,
    ) -> Result<J, Error> {
        let event = (framing == crate::sequence::Framing::Events).then_some(event_object as _);
        self.array(schema, item, event, own)
    }
    /// The array that request content in a sequence format, or a list of parts, is given as
    /// (OA32-041, OA32-042). `schema` says what holds of the whole array and `item` of each item
    /// in it (OA32-036), which is `otherwise` without it. A `schema` that admits no array says
    /// nothing of it.
    fn array(
        &mut self,
        schema: Option<&Value>,
        item: Option<&Value>,
        otherwise: Option<fn() -> J>,
        own: &mut Emit,
    ) -> Result<J, Error> {
        let whole = match schema {
            Some(schema) if self.excludes(schema, Values::Array)? => {
                own.omit(schema);
                J::any()
            }
            Some(schema) => self.root(schema, Side::Request, own)?,
            None => J::any(),
        };
        let items = match item {
            Some(item) => Some(self.root(item, Side::Request, own)?),
            None => otherwise.map(|item| item()),
        };
        Ok(array_of(whole, items))
    }
    /// One value of a record sequence under [`crate::KIND_32`]: a record, which is what
    /// `itemSchema`, and a whole-sequence schema's plain `items`, say of every record.
    /// The rest of the whole-sequence schema, such as `minItems`, constrains no single value,
    /// so it is left out and disclosed, never written as a constraint of the output.
    fn record(
        &mut self,
        fields: &ResponseFields,
        emit: &mut Emit,
        losses: &mut BTreeSet<&'static str>,
    ) -> Result<J, Error> {
        let mut items = Vec::new();
        if let Some(item) = &fields.item_schema {
            items.push(self.root(item, Side::Response, emit)?);
        }
        if let Some(schema) = &fields.schema {
            let each = self.each_record(schema);
            if let Some(each) = &each {
                items.push(self.root(each, Side::Response, emit)?);
            }
            if whole_sequence_constraint(schema, each.is_some()) {
                losses.insert(SEQUENCE_LOSS);
            }
        }
        items.retain(|item| *item != J::any() && *item != J::Bool(true));
        Ok(match items.len() {
            0 => J::any(),
            1 => items.pop().unwrap(),
            _ => J::obj(vec![("allOf", J::Arr(items))]),
        })
    }
    /// One value of an event stream under [`crate::KIND_32`]: an event object, which is what
    /// `itemSchema` says of every dispatched event. A `schema` describes the stream's
    /// whole content, not an array of its events, so neither it nor any `items` of it is
    /// carried into an event; what it constrains is left out and disclosed.
    fn event(
        &mut self,
        fields: &ResponseFields,
        emit: &mut Emit,
        losses: &mut BTreeSet<&'static str>,
    ) -> Result<J, Error> {
        if let Some(schema) = &fields.schema
            && whole_sequence_constraint(schema, false)
        {
            losses.insert(SEQUENCE_LOSS);
        }
        match &fields.item_schema {
            Some(item) => self.root(item, Side::Response, emit),
            None => Ok(J::any()),
        }
    }
    /// The `items` a whole-sequence schema applies to every element alike, when it says so
    /// itself: no reference, dialect or `prefixItems` beside it, and a schema object the
    /// description indexes.
    fn each_record(&self, schema: &Value) -> Option<Value> {
        if schema.kind() != ValueKind::Object
            || ["$ref", "$dynamicRef", "$schema", "prefixItems"]
                .iter()
                .any(|name| schema.get(name).is_some())
        {
            return None;
        }
        let items = schema.get("items")?;
        (items.kind() == ValueKind::Object
            && self
                .handle(&items)
                .is_some_and(|handle| handle.keywords_supported()))
        .then_some(items)
    }
    /// Whether a Swagger 2.0 response schema's root type is `file`, its references followed.
    fn file(&self, schema: Option<&Value>) -> Result<bool, Error> {
        let handle = schema.and_then(|schema| self.handle(schema));
        let Some(mut handle) = handle.filter(|_| self.kind == Kind::Swagger20) else {
            return Ok(false);
        };
        let mut seen = BTreeSet::new();
        while handle.authored().get("$ref").is_some() {
            if !seen.insert(self.identity(&handle)) {
                return Ok(false);
            }
            let Some(target) = self.target(&handle)? else {
                return Ok(false);
            };
            handle = target;
        }
        let ty = handle.authored().get("type");
        Ok(ty.is_some_and(|ty| ty.as_str() == Some("file")))
    }
    /// Whether the declared type at this schema or its static reference target
    /// requires a JSON representation for a wildcard success. A nullable type
    /// can still qualify. An unknown type gives no basis for choosing JSON.
    fn json_wildcard_schema(&self, schema: &Value) -> Result<bool, Error> {
        let Some(mut handle) = self.handle(schema) else {
            return Ok(false);
        };
        let mut seen = BTreeSet::new();
        while handle.keywords_supported() {
            check(self.control)?;
            let value = handle.authored();
            let reference = value.get("$ref").is_some();
            if !(reference && self.kind.draft4_subset())
                && let Some(ty) = value.get("type")
            {
                let listed = ty.elements().filter(|_| !self.kind.draft4_subset());
                let listed: Option<Vec<_>> = listed.map(Iterator::collect);
                let names = listed.unwrap_or_else(|| vec![ty]);
                let mut typed = names
                    .iter()
                    .map(Value::as_str)
                    .filter(|name| *name != Some("null"))
                    .peekable();
                let json = |name: Option<&str>| {
                    matches!(
                        name,
                        Some("object" | "array" | "number" | "integer" | "boolean")
                    )
                };
                if typed.peek().is_some() && typed.all(json) {
                    return Ok(true);
                }
            }
            if !reference || !seen.insert(self.identity(&handle)) {
                break;
            }
            let Some(target) = self.target(&handle)? else {
                break;
            };
            handle = target;
        }
        Ok(false)
    }

    /// Prefer ordinary JSON, other JSON, text, then bytes for multiple media.
    /// A sole wildcard can elect JSON only if every schema under it calls for JSON.
    fn project_response(
        &mut self,
        d: &EffectiveOperationDescription,
        emit: &mut Emit,
        losses: &mut BTreeSet<&'static str>,
        notes: &mut Vec<(&'static str, String, Option<crate::Remedy>)>,
    ) -> Result<(ResponseChoice, Option<J>), Error> {
        // A schema without a media type in `produces` leaves the content's type open
        // (OA20-041), and with it which value the schema describes.
        let declared: BTreeSet<_> = d.responses.iter().map(|r| r.status.as_str()).collect();
        let carries = |status: &str| match status {
            "204" | "205" => false,
            "default" => (200..300)
                .any(|n| !matches!(n, 204 | 205) && !declared.contains(n.to_string().as_str())),
            _ => true,
        };
        let unlisted: Vec<_> = (successes(d).into_iter())
            .filter(|r| self.kind == Kind::Swagger20 && r.media.is_empty() && carries(&r.status))
            .filter_map(|r| r.declaration.target.get("schema"))
            .collect();
        if !unlisted.is_empty() {
            let mut files = true;
            for schema in &unlisted {
                files &= self.file(Some(schema))?;
            }
            if files {
                return Ok((ResponseChoice::Unselected, Some(J::string(true))));
            }
            let message = "The response has a schema, and produces lists no media type for it. Its content can be JSON, text or anything else, so pull leaves the output open. To have pull use the schema, list the type in produces.";
            self.charge(message.len())?;
            let remedy = crate::Remedy::description("/produces");
            notes.push(("response-media-unlisted", message.into(), Some(remedy)));
            return Ok((ResponseChoice::Unselected, Some(J::any())));
        }
        let mut keys = BTreeMap::new();
        let mut typed_wildcard = true;
        let mut excluded_success = false;
        let mut malformed_success = false;
        let mut has_alternatives = false;
        let mut only_files = true;
        for response in successes(d) {
            // successes visits default last. It elects a media only when no other
            // success declares content the binding can return.
            if response.status == "default" && keys.is_empty() && malformed_success {
                return Ok((ResponseChoice::Unselected, None));
            }
            if response.status == "default" && !keys.is_empty() {
                break;
            }
            if matches!(response.status.as_str(), "204" | "205") {
                continue;
            }
            let content = response.declaration.target.get("content");
            let entries = entries(self.kind, response, content.as_ref());
            has_alternatives |= if self.kind == Kind::Swagger20 {
                response.media.len() > 1
            } else {
                content
                    .as_ref()
                    .and_then(Value::members)
                    .is_some_and(|e| e.len() > 1)
            };
            for (key, fields) in response_fields(self.kind, response, entries) {
                let Some(media) = Media::parse(key) else {
                    malformed_success |= response.status != "default";
                    continue;
                };
                if self.kind == Kind::OpenApi32
                    && !crate::media::item_sequence(&media)
                    && media.sequential()
                {
                    excluded_success |= response.status != "default";
                    let message = format!(
                        "Accept leaves out the sequential response media {}, whose items the kind cannot read (OA32-021).",
                        crate::stop::quoted(key)
                    );
                    self.charge(message.len())?;
                    notes.push(("response-media-excluded", message, None));
                    continue;
                }
                let file = self.file(fields.schema.as_ref())?;
                only_files &= file;
                let key = media.canonical();
                // A declared file stays one value (OA20-042).
                if self.kind != Kind::OpenApi32
                    && !file
                    && crate::media::item_sequence(&media)
                    && !keys.contains_key(&key)
                {
                    let message = one_value_note(&media);
                    self.charge(message.len())?;
                    let remedy = crate::Remedy::binding_data("/responseRecords").stated();
                    notes.push(("response-given-whole", message, Some(remedy)));
                }
                if typed_wildcard {
                    typed_wildcard = matches!(key.as_str(), "*/*" | "application/*")
                        && match fields.schema {
                            Some(schema) => self.json_wildcard_schema(&schema)?,
                            None => false,
                        };
                }
                keys.insert(key, media);
            }
        }
        if (malformed_success || excluded_success) && keys.is_empty() {
            return Ok((ResponseChoice::Unselected, None));
        }
        // A file is the same value whatever its media, so the binding names none.
        if only_files && !keys.is_empty() {
            let output = self.output(d, OutputMedia::All, emit, losses)?;
            let choice = if has_alternatives {
                ResponseChoice::SharedOutput
            } else {
                ResponseChoice::Unselected
            };
            return Ok((choice, output));
        }
        if typed_wildcard && keys.len() == 1 {
            let range = keys.first_key_value().unwrap().0;
            let message = format!(
                "Pull reads the only success media, {}, as application/json and names that in Accept.",
                crate::stop::quoted(range)
            );
            self.charge(message.len())?;
            notes.push(("wildcard-response-json", message, None));
            let json = Media::parse("application/json").unwrap();
            let output = self.output(d, OutputMedia::Selected(&json), emit, losses)?;
            return Ok((ResponseChoice::Selected(json), output));
        }
        let chosen = keys
            .values()
            .filter(|m| m.concrete() && m.parameter("q").is_none() && !m.canonical().contains('*'))
            .min_by_key(|m| {
                if m.is("application", "json") {
                    0
                } else if m.json() {
                    1
                } else if self.kind == Kind::OpenApi32 && crate::media::item_sequence(m) {
                    2
                } else if m.kind() == "text" || m.parameter("charset").is_some() {
                    3
                } else {
                    4
                }
            });
        if let Some(chosen) = chosen
            && keys.len() > 1
        {
            let mut common_emit = Emit::default();
            let mut common_losses = BTreeSet::new();
            if has_alternatives
                && keys
                    .values()
                    .all(|key| chosen.same_response_reading(key, self.kind))
                && let Some(schema) = self.output(
                    d,
                    OutputMedia::Common(chosen),
                    &mut common_emit,
                    &mut common_losses,
                )?
            {
                *emit = common_emit;
                losses.extend(common_losses);
                return Ok((ResponseChoice::SharedOutput, Some(schema)));
            }
            let key = chosen.canonical();
            let note: String = message!(
                "Pull chose {:?} for successful response content. The other declared media are {}.",
                &key,
                crate::Message::list(keys.keys().filter(|k| **k != key))
            )
            .into();
            self.charge(note.len())?;
            notes.push(("response-media-chosen", note, None));
        }
        let media = chosen.map_or(OutputMedia::All, OutputMedia::Selected);
        Ok((
            chosen
                .cloned()
                .map_or(ResponseChoice::Unselected, ResponseChoice::Selected),
            self.output(d, media, emit, losses)?,
        ))
    }
}

/// The documented success responses the output is read from: by exact code, then `2XX`,
/// then `default` if it can cover a 2xx status.
fn successes(d: &EffectiveOperationDescription) -> Vec<&ResponseDescription> {
    let mut exact: Vec<_> = d
        .responses
        .iter()
        .filter(|r| {
            r.status.len() == 3
                && r.status.starts_with('2')
                && r.status.bytes().all(|b| b.is_ascii_digit())
        })
        .collect();
    exact.sort_by(|a, b| a.status.cmp(&b.status));
    if exact.len() == 100 {
        return exact;
    }
    if let Some(range) = d.responses.iter().find(|r| r.status == "2XX") {
        exact.push(range);
    } else if exact.len() < 100
        && let Some(default) = d.responses.iter().find(|r| r.status == "default")
    {
        exact.push(default);
    }
    exact
}

/// What a pull says of a success response in records or events, which a binding of any kind
/// but 3.2 gives as one value unless it asks for each (OA31-137, OA31-143).
fn one_value_note(media: &Media) -> String {
    let events = crate::media::event_stream(media);
    let (item, form, output) = if events {
        (
            "event",
            ",",
            "make the operation's output describe one event, an object with the string \"data\" and any \"event\", \"id\" and \"retry\" it has. If the data is JSON text, also set \"output\" to \"$json(data)\" and describe that JSON value instead. If the stream ends with [DONE], use \"data = '[DONE]' ? () : $json(data)\" (OA31-137, OA31-143)",
        )
    } else {
        (
            "record",
            ", in Base64,",
            "make the operation's output describe one record (OA31-137)",
        )
    };
    let media = crate::stop::quoted(&media.canonical());
    format!(
        "The response content {media} is given as one value{form} and only once it is complete. To get one value for each {item} as it arrives, set \"responseMedia\" to {media} and \"responseRecords\" to true in the binding's data, and {output}."
    )
}

/// Whether a sequential response's whole-sequence schema says anything a one-record value
/// does not carry: beyond annotations, that the sequence is an array, and an `items` that is
/// `carried` into every record.
fn whole_sequence_constraint(schema: &Value, carried: bool) -> bool {
    match schema.kind() {
        ValueKind::Boolean => schema.as_bool() != Some(true),
        ValueKind::Object => {
            schema
                .members()
                .into_iter()
                .flatten()
                .any(|(name, member)| match name {
                    "type" => {
                        member.as_str() != Some("array")
                            && !member
                                .elements()
                                .is_some_and(|mut types| types.any(|t| t.as_str() == Some("array")))
                    }
                    "items" => !carried,
                    _ => !ANNOTATIONS.contains(&name) && !name.starts_with("x-"),
                })
        }
        _ => true,
    }
}

/// Each subschema of a schema object, under the keyword that holds it. Under the 3.0 kind,
/// keywords OAS 3.0.4's Schema Object does not define hold none.
fn subschemas(value: &Value, kind: Kind) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for (name, member) in value.members().into_iter().flatten() {
        if kind.draft4_subset() && !OAS30.contains(&name) {
            continue;
        }
        if SCHEMA_KEYWORDS.contains(&name) {
            out.push((name.to_owned(), member));
        } else if SCHEMA_MAPS.contains(&name) {
            out.extend(
                member
                    .members()
                    .into_iter()
                    .flatten()
                    .map(|(_, v)| (name.to_owned(), v)),
            );
        } else if SCHEMA_ARRAYS.contains(&name) {
            out.extend(
                member
                    .elements()
                    .into_iter()
                    .flatten()
                    .map(|v| (name.to_owned(), v)),
            );
        }
    }
    out
}
/// The subschemas of a schema object ([`subschemas`]), without their keywords.
pub(crate) fn subschema_values(value: &Value, kind: Kind) -> Vec<Value> {
    subschemas(value, kind)
        .into_iter()
        .map(|(_, v)| v)
        .collect()
}

/// Every key a set of keys reaches through the relocated schemas, the keys included.
pub(crate) fn closure(
    keys: impl IntoIterator<Item = String>,
    relocated: &BTreeMap<String, Relocated>,
) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut work: Vec<String> = keys.into_iter().collect();
    while let Some(key) = work.pop() {
        if reached.insert(key.clone())
            && let Some(schema) = relocated.get(&key)
        {
            work.extend(schema.refs.iter().cloned());
        }
    }
    reached
}

/// Preserve syntax escapes, including the literal hyphen inside a class. A
/// legacy identity escape denotes its character. Check the repaired pattern as
/// a whole so malformed ranges, groups and backreferences become pull losses.
fn unicode_pattern(pattern: &str, thirty: bool) -> Option<String> {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    let mut class = false;
    // An ES5.1 dot consuming exactly one code unit
    // cannot match an astral character between both anchors. An unbounded
    // sequence of dots can consume the entire surrogate pair.
    if thirty {
        match pattern {
            "^.$" => return Some(r"^[^\u{10000}-\u{10ffff}\n\r\u2028\u2029]$".into()),
            ".*" | ".+" | "^.*" | "^.+" | ".*$" | ".+$" | "^.*$" | "^.+$" => {
                return Some(pattern.to_owned());
            }
            _ => {}
        }
    }
    while let Some(c) = chars.next() {
        if c != '\\' {
            if thirty && c == '(' && !class && chars.peek() == Some(&'?') {
                let mut group = chars.clone();
                group.next();
                if !matches!(group.next(), Some(':' | '=' | '!')) {
                    return None;
                }
            }
            if thirty
                && ((c.len_utf16() > 1
                    && (class || matches!(chars.peek(), Some('?' | '*' | '+' | '{'))))
                    || (!class && c == '.')
                    || (!class && c == '[' && chars.peek() == Some(&'^')))
            {
                // ES5.1 can consume just half a surrogate pair here.
                return None;
            }
            match c {
                '[' => class = true,
                ']' => class = false,
                _ => {}
            }
            out.push(c);
            continue;
        }
        let escaped = chars.next()?;
        if thirty
            && (matches!(escaped, 'D' | 'W' | 'S')
                || (matches!(escaped, 'u' | 'p' | 'P') && chars.peek() == Some(&'{'))
                || (escaped == 'k' && chars.peek() == Some(&'<')))
        {
            return None;
        }
        if matches!(
            escaped,
            '^' | '$'
                | '\\'
                | '.'
                | '*'
                | '+'
                | '?'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '|'
                | '/'
                | 'b'
                | 'd'
                | 'D'
                | 's'
                | 'S'
                | 'w'
                | 'W'
                | 'f'
                | 'n'
                | 'r'
                | 't'
                | 'v'
                | 'c'
                | 'u'
                | 'x'
                | '0'..='9'
        ) || (escaped == '-' && class)
            || (escaped == 'B' && !class)
            || (!thirty && matches!(escaped, 'p' | 'P' | 'k'))
        {
            out.push('\\');
        }
        out.push(escaped);
    }
    jsonschema_regex::is_valid_ecma_regex(&out).then_some(out)
}

fn type_name(name: &str, nullable: bool) -> J {
    if nullable {
        J::Arr(vec![J::str(name), J::str("null")])
    } else {
        J::str(name)
    }
}
fn binary_schema(nullable: bool) -> J {
    J::obj(vec![
        ("type", type_name("string", nullable)),
        ("contentEncoding", J::str("base64")),
    ])
}

/// A Swagger 2.0 query or form member's schema that rules out the empty string, as a call does
/// without `allowEmptyValue: true` (Swagger 2.0 §6.4.9). A schema admitting strings gains
/// `minLength: 1` unless a greater `minLength` is already there. An `array` gains
/// `minItems: 1` the same way, since an empty array sends no value, and so do its items
/// `minLength: 1` under `multi`, where each is its own pair. In a joined array an item can be
/// empty beside others, so its items keep their own constraints; a call still refuses the
/// sole item `""`. An item that is an array itself is held to the same, by its own format.
/// A schema admitting no string keeps its own constraints alone.
fn nonempty(schema: &mut J, array: Option<&analysis::SwaggerArray>) {
    let J::Obj(members) = schema else {
        return;
    };
    if let Some(array) = array {
        at_least_one(members, "minItems");
        if array.delimiter.is_none()
            && let Some((_, items)) = members.iter_mut().find(|(key, _)| key == "items")
        {
            nonempty(items, array.items.as_deref());
        }
        return;
    }
    let string = match members.iter().find(|(key, _)| key == "type") {
        None => true,
        Some((_, J::Str(declared))) => declared == "string",
        Some((_, J::Arr(types))) => types.contains(&J::str("string")),
        Some(_) => false,
    };
    if string {
        at_least_one(members, "minLength");
    }
}
/// Raise the lower bound `keyword` to 1, or keep a greater one. A bound written here is a
/// nonnegative integer its dialect admits.
fn at_least_one(members: &mut Vec<(String, J)>, keyword: &str) {
    match members.iter_mut().find(|(key, _)| key == keyword) {
        Some((_, J::Raw(token))) if token.parse::<f64>().is_ok_and(|n| n >= 1.0) => {}
        Some((_, bound)) => *bound = J::Raw("1".into()),
        None => members.push((keyword.into(), J::Raw("1".into()))),
    }
}

/// A parameter's description and deprecation, as annotations on its member's schema.
fn annotate(schema: &mut J, parameter: &Value) {
    let description = parameter
        .get("description")
        .and_then(|d| d.as_str().filter(|d| !d.is_empty()).map(str::to_owned));
    let deprecated = parameter.get("deprecated").and_then(|d| d.as_bool()) == Some(true);
    if description.is_none() && !deprecated {
        return;
    }
    if let J::Bool(value) = schema {
        *schema = if *value {
            J::any()
        } else {
            J::obj(vec![("not", J::any())])
        };
    }
    if let J::Obj(members) = schema {
        if let Some(description) = description {
            members.retain(|(k, _)| k != "description");
            members.push(("description".into(), J::Str(description)));
        }
        if deprecated {
            members.retain(|(k, _)| k != "deprecated");
            members.push(("deprecated".into(), J::Bool(true)));
        }
    }
}

/// A `type` keyword as JSON Schema 2020-12 admits it, `"null"` added for OpenAPI 3.0's
/// `nullable`. `None` when its value is not one.
fn type_value(member: &Value, nullable: bool) -> Option<J> {
    let mut types: Vec<String> = match member.kind() {
        ValueKind::String => vec![member.as_str()?.to_owned()],
        ValueKind::Array => {
            let mut types = Vec::new();
            for item in member.elements()? {
                let item = item.as_str()?.to_owned();
                if !types.contains(&item) {
                    types.push(item);
                }
            }
            types
        }
        _ => return None,
    };
    if types.is_empty() || types.iter().any(|t| !SIMPLE_TYPES.contains(&t.as_str())) {
        return None;
    }
    if nullable && !types.iter().any(|t| t == "null") {
        types.push("null".into());
    }
    Some(match types.as_slice() {
        [only] => J::Str(only.clone()),
        _ => J::Arr(types.into_iter().map(J::Str).collect()),
    })
}
/// A `required` list without the removed properties and repeats. `None` when it is not a
/// list of strings.
fn required(member: &Value, remove: impl Fn(&str) -> bool) -> Option<J> {
    let mut seen = BTreeSet::new();
    let mut names = Vec::new();
    for item in member.elements()? {
        let name = item.as_str()?;
        if !remove(name) && seen.insert(name.to_owned()) {
            names.push(J::Str(name.to_owned()));
        }
    }
    Some(J::Arr(names))
}
/// Whether a keyword has a value that OpenAPI 3.0 (`thirty`) or JSON Schema 2020-12's
/// meta-schemas admit. Keywords they do not define admit any value. A schema in the place
/// of a keyword's value, or inside it, is judged where it is written.
fn admitted(name: &str, value: &Value, thirty: bool) -> bool {
    let number = || value.kind() == ValueKind::Number;
    let string = || value.kind() == ValueKind::String;
    let boolean = || value.kind() == ValueKind::Boolean;
    match name {
        "type" => type_value(value, false).is_some(),
        "required" => required(value, |_| false).is_some(),
        "patternProperties" => value.members().is_some_and(|mut members| {
            members.all(|(pattern, _)| unicode_pattern(pattern, thirty).is_some())
        }),
        _ if SCHEMA_MAPS.contains(&name) => value.kind() == ValueKind::Object,
        _ if SCHEMA_ARRAYS.contains(&name) => value
            .elements()
            .is_some_and(|mut items| items.next().is_some()),
        "nullable" | "exclusiveMaximum" | "exclusiveMinimum" if thirty => boolean(),
        "enum" | "examples" => value.kind() == ValueKind::Array,
        "maximum" | "exclusiveMaximum" | "minimum" | "exclusiveMinimum" => number(),
        "multipleOf" | "maxLength" | "minLength" | "maxItems" | "minItems" | "maxContains"
        | "minContains" | "maxProperties" | "minProperties" => {
            // The client already admitted this JSON token. Compare its mathematical
            // value without rounding or expanding the exponent into a wire numeral.
            static ZERO: std::sync::LazyLock<JsonValue> =
                std::sync::LazyLock::new(|| JsonValue::parse("0").expect("zero"));
            let Some(token) = value.number() else {
                return false;
            };
            let exact = JsonValue::parse_with_limits(token.token(), crate::admitted_json_limits())
                .expect("client JSON number");
            let n = exact.view().as_number().expect("number");
            let zero = ZERO.view().as_number().expect("zero");
            if name == "multipleOf" {
                n > zero
            } else {
                n >= zero && n.is_integer()
            }
        }
        "pattern" | "format" | "contentEncoding" | "contentMediaType" | "title" | "description"
        | "$comment" => string(),
        "uniqueItems" | "deprecated" | "readOnly" | "writeOnly" => boolean(),
        "dependentRequired" => value.members().is_some_and(|mut m| {
            m.all(|(_, list)| {
                list.elements().is_some_and(|items| {
                    let mut seen = BTreeSet::new();
                    let mut ok = true;
                    for item in items {
                        ok &= item.as_str().is_some_and(|s| seen.insert(s.to_owned()));
                    }
                    ok
                })
            })
        }),
        _ => true,
    }
}
/// A relocated name made to fit the OpenBindings key grammar.
fn base_name(name: &str) -> String {
    if name.is_empty() {
        "Schema".into()
    } else {
        crate::naming::sanitized(name)
    }
}
/// A JSON Pointer reference token for `name`.
fn escape(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}
/// The first member name not in `taken` for the parameter `name`, qualified by its location.
/// It joins `taken`.
pub(crate) fn qualified(location: &str, name: &str, taken: &mut BTreeSet<String>) -> String {
    let base = format!("{location}_{name}");
    let mut candidate = base.clone();
    let mut n = 2usize;
    while !taken.insert(candidate.clone()) {
        candidate = format!("{base}_{n}");
        n += 1;
    }
    candidate
}

fn unescape(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

#[cfg(test)]
thread_local! {
    /// Properties examined while projecting form members as Base64.
    static BASE64_EXAMINED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// An array under `whole`, a schema of all of it, and `items`, one more schema for each item.
fn array_of(whole: J, items: Option<J>) -> J {
    let mut all = Vec::new();
    let mut array = match whole {
        J::Obj(keywords) => keywords,
        J::Bool(true) => Vec::new(),
        other => {
            all.push(other);
            Vec::new()
        }
    };
    array.retain(|(name, _)| name != "type");
    array.insert(0, ("type".into(), J::str("array")));
    if let Some(items) = items {
        // Beside `prefixItems`, `items` says nothing of the items that those cover.
        if (array.iter()).any(|(held, _)| held == "items" || held == "prefixItems") {
            all.push(J::obj(vec![("items", items)]));
        } else {
            array.push(("items".into(), items));
        }
    }
    if !all.is_empty() {
        match array.iter_mut().find(|(name, _)| name == "allOf") {
            Some((_, J::Arr(held))) => held.extend(all),
            _ => array.push(("allOf".into(), J::Arr(all))),
        }
    }
    J::Obj(array)
}
/// An event as a caller gives it (OA32-038).
fn event_object() -> J {
    let retry = vec![("type", J::str("integer")), ("minimum", J::Raw("0".into()))];
    let members = vec![
        ("event", J::string(false)),
        ("data", J::string(false)),
        ("id", J::string(false)),
        ("retry", J::obj(retry)),
    ];
    J::obj(vec![
        ("type", J::str("object")),
        ("properties", J::obj(members)),
        ("required", J::Arr(vec![J::str("data")])),
        ("additionalProperties", J::Bool(false)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, analysis};
    use serde_json_compat::{Value as Json, json};

    /// The prepared source of a 3.1 description.
    fn prepared(description: &Json) -> analysis::Prepared {
        let data = crate::json(&json!({"document": description.to_string()})).unwrap();
        analysis::prepare(
            Kind::OpenApi31,
            &data,
            &Options::default(),
            &std::sync::atomic::AtomicBool::new(false),
            &Cancellation::default(),
        )
        .unwrap()
    }
    /// A description of one POST whose JSON request body has `schema`.
    fn posting(schema: Json, schemas: serde_json_compat::Map<String, Json>) -> Json {
        json!({
            "openapi": "3.1.2",
            "info": {"title": "Projection work", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/items": {"post": {
                "requestBody": {"required": true, "content": {"application/json": {"schema": schema}}},
                "responses": {"204": {"description": "empty"}}
            }}},
            "components": {"schemas": schemas}
        })
    }
    /// Project the one target of `prepared`, returning the projector after its work.
    fn project(prepared: &analysis::Prepared) -> (Projector<'static>, Projection) {
        static NEVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let cancellation: &'static Cancellation = Box::leak(Box::default());
        let limits = dynamic_openapi_client::Limits {
            depth: 4096,
            ..Default::default()
        };
        let mut projector = Projector::new(prepared, &NEVER, cancellation, usize::MAX, &limits);
        let unit = &prepared.units[0];
        let profile = unit.profile.as_ref().unwrap();
        let projection = projector
            .project(unit, profile, None, None)
            .unwrap()
            .unwrap();
        (projector, projection)
    }

    #[test]
    fn a_text_body_type_notice_counts_against_the_projection_budget() {
        for (kind, version) in [(Kind::OpenApi30, "3.0.4"), (Kind::OpenApi31, "3.1.2")] {
            let cost = |ty| {
                let mut api = posting(json!({}), Default::default());
                api["openapi"] = json!(version);
                api["paths"]["/items"]["post"]["requestBody"]["content"] =
                    json!({"text/plain":{"schema":{"type":ty}}});
                let data = crate::json(&json!({"document":api})).unwrap();
                let prepared = analysis::prepare(
                    kind,
                    &data,
                    &Options::default(),
                    &std::sync::atomic::AtomicBool::new(false),
                    &Cancellation::default(),
                )
                .unwrap();
                let (projector, projection) = project(&prepared);
                (usize::MAX - projector.budget, projection.notes)
            };
            let (without, _) = cost("string");
            let (with, notes) = cost("object");
            let (_, message, _) = notes
                .iter()
                .find(|(code, _, _)| *code == "text-body-type")
                .unwrap();
            assert_eq!(with - without, message.len());
        }
    }

    #[test]
    fn an_output_is_what_reading_the_response_yields_and_a_range_is_unconstrained() {
        let base64 = json!({"type": "string", "contentEncoding": "base64"});
        for (content, output, lossy) in [
            // A range admits a `+json` subtype and any type with a `charset`, whose content
            // is read as JSON or as text, so it says nothing of the value.
            (
                json!({"application/*": {"schema":{"type":["integer","null"]}}}),
                json!({"type":["integer","null"]}),
                false,
            ),
            (
                json!({"application/*": {"schema":{"type":["integer","string"]}}}),
                json!({}),
                true,
            ),
            (json!({"*/*": {"schema":{}}}), json!({}), true),
            (json!({"*/*": {}}), json!({}), true),
            (json!({"image/*": {}}), json!({}), false),
            (json!({"text/*": {}}), json!({}), false),
            (
                json!({"image/*": {"schema": {"type": "object"}}}),
                json!({}),
                true,
            ),
            (
                json!({"text/plain": {}, "image/*": {}}),
                json!({"type":"string"}),
                false,
            ),
            // Any concrete type with a `charset` is read as text, a form or multipart too.
            (
                json!({"application/x-www-form-urlencoded; charset=utf-8": {}}),
                json!({"type": "string"}),
                false,
            ),
            (
                json!({"multipart/form-data; charset=utf-8": {}}),
                json!({"type": "string"}),
                false,
            ),
            (
                json!({"application/x-www-form-urlencoded": {}}),
                base64.clone(),
                false,
            ),
            (json!({"image/png": {}}), base64.clone(), false),
            (json!({"text/plain": {}}), json!({"type": "string"}), false),
            // A `+json` subtype is JSON under any type.
            (
                json!({"text/vnd.example+json": {"schema": {"type": "integer"}}}),
                json!({"type": "integer"}),
                false,
            ),
        ] {
            let description = json!({
                "openapi": "3.1.2",
                "info": {"title": "Outputs", "version": "1"},
                "servers": [{"url": "https://api.example.test"}],
                "paths": {"/items": {"get": {"responses": {"200": {"description": "ok", "content": content}}}}}
            });
            let (_, projection) = project(&prepared(&description));
            let written: Json =
                serde_json_compat::from_str(projection.output.as_deref().unwrap()).unwrap();
            assert_eq!(written, output, "{content}");
            assert_eq!(projection.losses.contains(&MEDIA_LOSS), lossy, "{content}");
        }
    }

    #[test]
    fn a_request_side_reaching_down_a_long_chain_is_settled_in_linear_steps() {
        // `A0000` refers to `A0001`, and so on; only the last makes a required property optional in
        // request-side schemas, so every schema of the chain differs on that side.
        const CHAIN: usize = 2000;
        let mut schemas = serde_json_compat::Map::new();
        for n in 0..CHAIN {
            let schema = if n + 1 < CHAIN {
                json!({"type": "object", "properties": {"next": {"$ref": format!("#/components/schemas/A{:04}", n + 1)}}})
            } else {
                json!({"type":"object","required":["id"],"properties":{"id":{"type":"string","readOnly":true}}})
            };
            schemas.insert(format!("A{n:04}"), schema);
        }
        let prepared = prepared(&posting(
            json!({"$ref": "#/components/schemas/A0000"}),
            schemas,
        ));
        let (projector, projection) = project(&prepared);
        assert!(projection.input.contains("#/schemas/A0000-Input"));
        assert!(projector.relocated.contains_key("A1999-Input"));
        assert!(
            projector.steps <= 8 * CHAIN,
            "{} steps for a chain of {CHAIN}",
            projector.steps
        );
    }

    #[test]
    fn a_missing_reference_at_the_end_of_a_long_chain_is_settled_in_linear_steps() {
        const CHAIN: usize = 2_000;
        let schemas = (0..CHAIN)
            .map(|i| {
                let next = if i + 1 == CHAIN {
                    "missing.json#/End".to_owned()
                } else {
                    format!("#/components/schemas/S{}", i + 1)
                };
                (
                    format!("S{i}"),
                    json!({"type":"object","properties":{"v":{
                        "oneOf":[{"$ref":next},{"type":"null"}]
                    }}}),
                )
            })
            .collect();
        let prepared = prepared(&posting(json!({"$ref":"#/components/schemas/S0"}), schemas));
        let (projector, projection) = project(&prepared);
        assert!(projection.losses.contains(&SCHEMA_LOSS));
        assert_eq!(projector.relocated.len(), CHAIN);
        assert!(projector.losses.len() >= CHAIN);
        assert!(
            projector.steps <= 16 * CHAIN,
            "{} steps for a chain of {CHAIN}",
            projector.steps,
        );

        let root = prepared.document.entry_resource().root();
        let first = root
            .get("components")
            .unwrap()
            .get("schemas")
            .unwrap()
            .get("S0")
            .unwrap();
        let cancellation = Cancellation::default();
        let never = std::sync::atomic::AtomicBool::new(false);
        let mut short =
            Projector::new(&prepared, &never, &cancellation, CHAIN, &Default::default());
        let err = short.loss(&first, 0, Reach::Assertions).unwrap_err();
        assert_eq!(err.code(), "pull-result-limit");
    }

    #[test]
    fn annotation_walk_charges_once_per_alias_and_direction_and_terminates_on_cycles() {
        const N: usize = 128;
        let mut schemas = serde_json_compat::Map::new();
        for index in 0..N {
            schemas.insert(
                format!("S{index}"),
                json!({"$ref":format!("#/components/schemas/S{}",index+1)}),
            );
        }
        schemas.insert(format!("S{N}"), json!({"type":"integer","readOnly":true}));
        schemas.insert("A".into(), json!({"$ref":"#/components/schemas/B"}));
        schemas.insert(
            "B".into(),
            json!({"$ref":"#/components/schemas/A","writeOnly":true}),
        );
        let prepared = prepared(&posting(json!({"type":"object"}), schemas));
        let root = prepared.document.entry_resource().root();
        let schemas = root.get("components").unwrap().get("schemas").unwrap();
        let first = schemas.get("S0").unwrap();
        let cycle = schemas.get("A").unwrap();
        let cancellation = Cancellation::default();
        let never = std::sync::atomic::AtomicBool::new(false);
        let mut short =
            Projector::new(&prepared, &never, &cancellation, N - 1, &Default::default());
        let err = short.flagged(&first, 0, Side::Request).unwrap_err();
        assert_eq!(err.code(), "pull-result-limit");
        assert!(short.flags.is_empty());
        let mut full = Projector::new(
            &prepared,
            &never,
            &cancellation,
            2 * N + 3,
            &Default::default(),
        );
        for index in 0..N {
            let alias = schemas.get(&format!("S{index}")).unwrap();
            assert!(full.flagged(&alias, 0, Side::Request).unwrap());
            assert!(!full.flagged(&alias, 0, Side::Response).unwrap());
        }
        assert_eq!(full.budget, 3);
        assert!(!full.flagged(&cycle, 0, Side::Request).unwrap());
        assert!(full.flagged(&cycle, 0, Side::Response).unwrap());
        assert_eq!(full.budget, 0);
        // The same annotations apply to the different written views.
        for (request, response) in [
            (Side::RequestPredicate, Side::ResponsePredicate),
            (Side::RequestGuard, Side::ResponseGuard),
        ] {
            assert!(full.flagged(&first, 0, request).unwrap());
            assert!(!full.flagged(&first, 0, response).unwrap());
            assert!(!full.flagged(&cycle, 0, request).unwrap());
            assert!(full.flagged(&cycle, 0, response).unwrap());
        }
        assert_eq!(full.budget, 0);
    }

    #[test]
    fn a_wide_request_schema_leaves_out_read_only_and_repeated_requirements() {
        // Twenty thousand properties, every other one read-only, each required twice.
        const WIDE: usize = 20_000;
        let properties: serde_json_compat::Map<_, _> = (0..WIDE)
            .map(|n| {
                let schema = if n % 2 == 0 {
                    json!({"type": "string", "readOnly": true})
                } else {
                    json!({"type": "string"})
                };
                (format!("f{n}"), schema)
            })
            .collect();
        let required: Vec<String> = (0..2 * WIDE).map(|n| format!("f{}", n % WIDE)).collect();
        let schema = json!({"type": "object", "properties": properties, "required": required});
        let prepared = prepared(&posting(schema, serde_json_compat::Map::new()));
        let (_, projection) = project(&prepared);
        let input: Json = serde_json_compat::from_str(&projection.input).unwrap();
        let body = &input["properties"]["payload"];
        let kept: Vec<String> = (0..WIDE)
            .filter(|n| n % 2 == 1)
            .map(|n| format!("f{n}"))
            .collect();
        assert_eq!(body["properties"].as_object().unwrap().len(), WIDE);
        assert_eq!(body["required"], json!(kept));
    }

    #[test]
    fn schemas_sharing_a_name_claim_their_keys_in_linear_steps() {
        // Every definition's pointer ends in a number, so each is relocated under the name
        // of the keyword holding them, suffixed.
        const SHARED: usize = 2000;
        let definitions: serde_json_compat::Map<_, _> = (0..SHARED)
            .map(|n| {
                (
                    n.to_string(),
                    json!({"type": "string", "title": n.to_string()}),
                )
            })
            .collect();
        let properties: serde_json_compat::Map<_, _> = (0..SHARED)
            .map(|n| {
                (
                    format!("p{n}"),
                    json!({"$ref": format!("#/components/schemas/Holder/$defs/{n}")}),
                )
            })
            .collect();
        let mut schemas = serde_json_compat::Map::new();
        schemas.insert("Holder".into(), json!({"$defs": definitions}));
        let prepared = prepared(&posting(
            json!({"type": "object", "properties": properties}),
            schemas,
        ));
        let (projector, _) = project(&prepared);
        assert_eq!(projector.relocated.len(), SHARED);
        assert!(projector.relocated.contains_key(&format!("_defs_{SHARED}")));
        assert!(
            projector.steps <= 4 * SHARED,
            "{} steps for {SHARED} shared names",
            projector.steps
        );
    }

    #[test]
    fn form_members_are_projected_as_base64_in_linear_work() {
        // Every member of a form body without `type` is sent as octets (OA31-078), so each
        // is projected as a Base64 string or null, with one look at each property.
        const MEMBERS: usize = 2000;
        let properties: serde_json_compat::Map<_, _> = (0..MEMBERS)
            .map(|n| (format!("m{n:05}"), json!({})))
            .collect();
        let description = json!({
            "openapi": "3.1.2",
            "info": {"title": "Projection work", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/items": {"post": {
                "requestBody": {"required": true, "content": {"application/x-www-form-urlencoded": {
                    "schema": {"type": "object", "properties": properties}
                }}},
                "responses": {"204": {"description": "empty"}}
            }}}
        });
        let prepared = prepared(&description);
        BASE64_EXAMINED.with(|e| e.set(0));
        let (_, projection) = project(&prepared);
        let examined = BASE64_EXAMINED.with(std::cell::Cell::get);
        assert!(
            examined <= 2 * MEMBERS,
            "{examined} properties examined for {MEMBERS} members"
        );
        let input: Json = serde_json_compat::from_str(&projection.input).unwrap();
        let body = &input["properties"]["payload"]["properties"];
        assert_eq!(
            body["m01999"],
            json!({"type": ["string", "null"], "contentEncoding": "base64"})
        );
        // The rewriting is charged to the budget and stops when the pull is cancelled.
        static CANCELLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        static NEVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let cancellation = Cancellation::default();
        let limits = dynamic_openapi_client::Limits::default();
        let members = [(
            "m".to_owned(),
            crate::form::Projected::Base64 { nullable: false },
        )];
        let object = || J::obj(vec![("properties", J::obj(vec![("m", J::any())]))]);
        let mut root = object();
        let source = prepared.document.entry_resource().root();
        let mut cancelled =
            Projector::new(&prepared, &CANCELLED, &cancellation, usize::MAX, &limits);
        let error = cancelled
            .as_base64(&mut root, &source, &members)
            .unwrap_err();
        assert_eq!(error.kind(), crate::ErrorKind::Cancelled);
        let written = J::string(true).text().len();
        let mut short = Projector::new(&prepared, &NEVER, &cancellation, written - 1, &limits);
        let error = short
            .as_base64(&mut object(), &source, &members)
            .unwrap_err();
        assert_eq!(error.code(), "pull-result-limit");
        let mut enough = Projector::new(&prepared, &NEVER, &cancellation, written, &limits);
        assert!(enough.as_base64(&mut object(), &source, &members).is_ok());
    }
}
