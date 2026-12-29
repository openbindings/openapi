//! The native request `{path, query, header, cookie, body, filename}`: the operation's input value
//! itself, or what a binding's member map takes from it.
//!
//! A member map is the native request's shape with each value replaced by the name of the
//! top-level input member that supplies it, `{"const": <value>}` for a literal, or, for
//! `body`, `"*"` for the input's members that no other slot names. Nothing is evaluated: a
//! slot whose member is absent is omitted, a member present as `null` supplies `null`, and
//! members the map does not name never reach the request. No schema of the description is
//! evaluated either: the value's own JSON type selects how it is written.
use crate::content::ValueProblem;
use crate::{Kind, Message, RefusalClass, Remedy};
use crate::{
    analysis::{Profile, QueryKind, QueryStyle, Representation, Style, SwaggerArray},
    binding::{FILE_NAMES, FORM_DATA, NATIVE, PART_HEADERS, Slot},
    content_type::FIELD,
    stop::{Stop, refused_because},
};
use dynamic_openapi_client::{Limits, ParameterLocation, RequestBuilder, exact::Value};
use openbindings::{JsonKind, JsonRef, JsonValue, WorkControl};
use openbindings_invocation::InvocationError;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

/// The request content's value. It has no text of its own: a value selected from a native
/// input would have to serialize its whole parent for one, so JSON content is measured with
/// `encoded_len` and exported with `export_json`, the selected value alone.
pub(crate) enum Body<'a> {
    /// A value of the input or a literal of the binding.
    Value(JsonRef<'a>),
    /// The input's members that no other slot names, as one object.
    Rest(JsonValue),
}
impl Body<'_> {
    /// The value itself.
    pub fn view(&self) -> JsonRef<'_> {
        match self {
            Self::Value(value) => *value,
            Self::Rest(value) => value.view(),
        }
    }
}

/// What the client counts over all of a call's input values, which it refuses past its
/// limits after any challenge: the octets of each value's JSON source text, of each
/// parameter's and form field's name, of the media type and of each header line and base URL,
/// against `document_bytes`, and the JSON values the sources hold against `nodes`. Context's
/// values count too; the adapter sums those it holds before reading context.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Totals {
    bytes: usize,
    nodes: usize,
}
impl Totals {
    /// Octets the client counts with no value, such as a name.
    pub fn text(&mut self, octets: usize) {
        self.bytes = self.bytes.saturating_add(octets);
    }
    /// A value the client takes, read from its own JSON source text.
    pub fn value(&mut self, value: &Value) {
        self.text(value.source().len());
        self.nodes = self.nodes.saturating_add(json_nodes(value.source()));
    }
    pub fn add(&mut self, other: Self) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.nodes = self.nodes.saturating_add(other.nodes);
    }
    /// Whether the client takes values of these totals.
    pub fn check(&self, limits: &Limits) -> Result<(), Stop> {
        let (setting, actual, maximum, unit) = if self.bytes > limits.document_bytes {
            (
                "limits.document_bytes",
                self.bytes,
                limits.document_bytes,
                "bytes",
            )
        } else if self.nodes > limits.nodes {
            ("limits.nodes", self.nodes, limits.nodes, "JSON values")
        } else {
            return Ok(());
        };
        Err(refused_because(
            "input-limit",
            message!(
                "The input and context take {} {}, more than {}, {}.",
                actual,
                Message::from(unit),
                Message::from(setting),
                maximum
            ),
            Remedy::implementation_limit(setting),
        ))
    }
}

/// The JSON values in valid JSON text, as the client counts a value's nodes: the value, and
/// every value an array or object holds at any depth. Outside strings, an array's or
/// object's first value opens a container that is not empty, and each later one follows a
/// `,`. Linear in the text: whitespace after an opening bracket is looked through once.
fn json_nodes(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut nodes = 1usize;
    let mut string = false;
    let mut i = 0;
    while i < bytes.len() {
        match (string, bytes[i]) {
            (true, b'\\') => i += 1,
            (_, b'"') => string = !string,
            (false, b',') => nodes += 1,
            (false, b'[' | b'{') => {
                let next = bytes[i + 1..]
                    .iter()
                    .find(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
                if !matches!(next, Some(b']' | b'}')) {
                    nodes += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    nodes
}

/// Why a string holding an unpaired surrogate cannot be sent (OA31-053).
pub(crate) const SURROGATE: &str =
    "it holds a string or member name with an unpaired surrogate (OA31-053)";

/// Whether every string `value` holds decodes, member names included, at any depth: one
/// holding an unpaired surrogate does not. Native octets stand for canonical Base64, which
/// holds none, so they are passed without being encoded. The walk keeps its own stack, so
/// depth costs no recursion, and visits each value once.
pub(crate) fn decodes(value: JsonRef<'_>) -> bool {
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        if value.native_octets().is_some() {
            continue;
        }
        match value.kind() {
            JsonKind::String if value.as_str().is_none() => return false,
            JsonKind::Array => pending.extend(value.elements().into_iter().flatten()),
            JsonKind::Object => {
                for member in value.members().into_iter().flatten() {
                    if member.name.as_str().is_none() {
                        return false;
                    }
                    pending.push(member.value);
                }
            }
            _ => {}
        }
    }
    true
}

/// The refusal of input that is not a native request, for `why`, which names the part by
/// its JSON Pointer into the input value.
fn not_native(why: impl Into<Message>) -> Stop {
    refused_because(
        "input-not-native",
        why.into().fixed(" (OA31-053)."),
        crate::Remedy::input(""),
    )
}
/// Check the full input budget before inspecting a duplicate-bearing value.
/// `show` says where; without it the refusal names no member of the input.
pub(crate) fn duplicate_name(root: JsonRef<'_>, limits: &Limits, show: bool) -> Stop {
    let text = root.text();
    let totals = Totals {
        bytes: text.len(),
        nodes: if text.len() <= limits.document_bytes {
            json_nodes(&text)
        } else {
            0
        },
    };
    if let Err(stop) = totals.check(limits) {
        return stop;
    }

    if !show {
        return refused_because(
            "input-duplicate-name",
            "The input names an object member twice. Send each member once.".into(),
            Remedy::input("").stated(),
        );
    }
    let target = duplicate_pointer(root);
    refused_because(
        "input-duplicate-name",
        message!(
            "The input repeats a member at {:?}. Send that member once.",
            target
        ),
        Remedy::input(target).stated(),
    )
}

/// Use one path buffer and retain only the iterators for the current ancestors.
fn duplicate_pointer(root: JsonRef<'_>) -> String {
    use std::fmt::Write;

    enum Token<'a> {
        Name(Option<Cow<'a, str>>),
        Index(usize),
    }

    fn children(value: JsonRef<'_>) -> impl Iterator<Item = (Token<'_>, JsonRef<'_>, bool)> {
        let mut names = BTreeSet::new();
        let members = value.members().into_iter().flatten().map(move |member| {
            let repeated = !names.insert(member.name.utf16_units());
            (Token::Name(member.name.as_str()), member.value, repeated)
        });
        let elements = value
            .elements()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, value)| (Token::Index(index), value, false));
        members.chain(elements)
    }

    let mut stack = vec![(0, true, children(root))];
    let mut path = String::new();
    // An unpaired surrogate cannot be represented in a Unicode JSON Pointer.
    // Return the addressable ancestor when one occurs on the path.
    while let Some((parent_len, parent_addressable, current)) = stack.last_mut() {
        let Some((token, child, repeated)) = current.next() else {
            stack.pop();
            continue;
        };
        path.truncate(*parent_len);
        let mut addressable = *parent_addressable;
        if addressable {
            match token {
                Token::Name(Some(name)) => {
                    path.push('/');
                    for ch in name.chars() {
                        match ch {
                            '~' => path.push_str("~0"),
                            '/' => path.push_str("~1"),
                            ch => path.push(ch),
                        }
                    }
                }
                Token::Name(None) => addressable = false,
                Token::Index(index) => write!(path, "/{index}").expect("writing to a string"),
            }
        }
        if repeated {
            return path;
        }
        if matches!(child.kind(), JsonKind::Object | JsonKind::Array) {
            stack.push((path.len(), addressable, children(child)));
        }
    }
    String::new()
}
/// The refusal of a member map this implementation cannot read, which the binding data's
/// reading admitted.
fn map_invalid() -> Stop {
    refused_because(
        "binding-data-invalid",
        "The binding's member map is not the native request's shape (OA31-024, OA31-053).".into(),
        Remedy::binding_data("/input"),
    )
}

/// Where a parameter value came from, for a refusal that names its input.
#[derive(Clone)]
enum ParameterInput<'a> {
    Native,
    Member(Cow<'a, str>),
    Constant,
}
impl<'a> ParameterInput<'a> {
    fn remedy(&self, location: &str, name: &str) -> Remedy {
        match self {
            Self::Native => Remedy::input(parameter_pointer(location, name)),
            Self::Member(member) => Remedy::input(format!("/{}", pointer_token(member))),
            Self::Constant => {
                Remedy::binding_data(format!("/input{}/const", parameter_pointer(location, name)))
            }
        }
    }

    /// Where a value of a query or form parameter is, as a message names it.
    fn pointer(&self, location: &str, name: &str) -> String {
        match self {
            Self::Native => parameter_pointer(location, name),
            Self::Member(member) => format!("/{}", pointer_token(member)),
            Self::Constant => format!("/input{}/const", parameter_pointer(location, name)),
        }
    }
}

fn parameter_pointer(location: &str, name: &str) -> String {
    format!("/{location}/{}", pointer_token(name))
}

/// One native request: its parameters in the order it presents them, and its body.
pub(crate) struct Native<'a> {
    input_map: Option<JsonRef<'a>>,
    parameters: Vec<(&'static str, Cow<'a, str>, JsonRef<'a>, ParameterInput<'a>)>,
    pub body: Option<Body<'a>>,
    /// Where the body is in the input value, as a JSON Pointer: `/body` for the native
    /// request itself, `/<member>` for the input member a member map names, and the empty
    /// pointer for the input's members no other slot names. `None` for a literal of the
    /// binding.
    pub body_at: Option<String>,
    /// The field that goes in place of a supplied Swagger 2.0 `Accept` parameter's value once
    /// a redirect left the destination's origin (OA20-032).
    pub accept: Option<Value>,
    /// Whether the request gives a Swagger 2.0 form, an empty one included, whose parameters
    /// are among `parameters` (OA20-020).
    pub form: bool,
    /// The value given as the file name of each form member ([`Self::file_names`]).
    files: Vec<(Cow<'a, str>, JsonRef<'a>, ParameterInput<'a>)>,
    /// The value given as the headers of each unnamed part, by JSON Pointer into the body.
    headers: Vec<(Cow<'a, str>, JsonRef<'a>, ParameterInput<'a>)>,
}

/// A body to send, with where it is in the input value ([`Native::body_at`]) and the names of
/// its files.
pub(crate) struct GivenBody<'n> {
    pub body: &'n Body<'n>,
    pub at: Option<&'n str>,
    pub names: FileNames,
    pub headers: PartHeaders<'n>,
    /// A Swagger header parameter that a change of media alone would leave in place.
    pub content_type: Option<JsonRef<'n>>,
}

/// The headers a request gives unnamed parts (OA32-043).
#[derive(Default)]
pub(crate) struct PartHeaders<'n> {
    pub given: Vec<PartHeader<'n>>,
    /// The request that gives them.
    native: Option<&'n Native<'n>>,
}
impl PartHeaders<'_> {
    /// Why a part whose required header `name` has no value cannot be sent, with the place to
    /// give one: in the input, or by a slot where the member map has none for the part.
    pub fn absent(&self, at: &str, name: &str) -> ValueProblem {
        let given = self.given.iter().find(|given| given.at == at);
        let place = given.map(|given| given.remedy.clone()).or_else(|| {
            let native = self.native?;
            Some(native.absent_input(PART_HEADERS, at))
        });
        if given.is_none()
            && let Some(slot) = place.as_ref().filter(|place| place.kind() == "bindingData")
        {
            return ValueProblem::from(message!(
                "its Encoding Object requires the header {:?}, and the binding's input has no partHeaders entry {:?} to give it (OA32-043)",
                name,
                at
            ))
            .with_remedy(slot.clone());
        }
        let why = ValueProblem::from(message!(
            "its Encoding Object requires the header {:?}, and partHeaders gives it no value (OA32-043)",
            name
        ));
        match place {
            Some(place) => why.with_remedy(place.member(&pointer_token(name)).missing()),
            None => why,
        }
    }
}
pub(crate) struct PartHeader<'n> {
    /// The JSON Pointer into the body that names the part.
    pub at: Cow<'n, str>,
    /// An object from header name to value.
    pub value: JsonRef<'n>,
    /// Where the object comes from.
    pub remedy: Remedy,
    /// Whether the binding gives it as a constant.
    pub constant: bool,
}
impl PartHeader<'_> {
    /// Why this gives a part no headers, or not the header `name`.
    pub fn refused(&self, name: Option<&str>, why: &'static str) -> ValueProblem {
        let (message, remedy) = match name {
            Some(name) => (
                message!(
                    "partHeaders gives it the header {:?}, {} (OA32-043)",
                    name,
                    Message::from(why)
                ),
                self.remedy.clone().member(&pointer_token(name)),
            ),
            None => (
                message!("its partHeaders value {} (OA32-043)", Message::from(why)),
                self.remedy.clone(),
            ),
        };
        ValueProblem::from(message).with_remedy(remedy)
    }
    /// Why headers for something other than an unnamed part of the body cannot be sent.
    pub fn unplaced(&self) -> ValueProblem {
        ValueProblem::from(message!(
            "partHeaders names {:?}, which is no part of it without a name (OA32-043)",
            &*self.at
        ))
        .with_remedy(self.remedy.clone())
    }
}

/// The value of a header that a part's Encoding Object declares as `declared`, as the client
/// takes it, or `None` for one that is undefined (OA31-061). It is written like a header
/// parameter with that `schema` or `content` (OA31-070, OA31-071).
pub(crate) fn part_header(
    value: JsonRef<'_>,
    declared: &Value,
    limits: &Limits,
) -> Result<Option<Value>, ValueProblem> {
    let mut budget = limits.document_bytes;
    let limit = ("limits.document_bytes", limits.document_bytes);
    if !decodes(value) {
        return Err(SURROGATE.into());
    }
    let text = match declared.get("content") {
        Some(content) => {
            let kind = Kind::OpenApi32;
            match crate::analysis::representation(&content, kind, "header") {
                Some(Ok(content)) if content.written => {
                    let content = content.representation;
                    representation(value, content, "header", kind, limits, &mut budget, limit)?
                        .json()?
                }
                Some(Err(unsent)) => {
                    return Err(ValueProblem {
                        class: Some(unsent.class),
                        ..unsent.why.into()
                    });
                }
                _ => {
                    return Err(ValueProblem {
                        class: Some(RefusalClass::NotSupported),
                        ..ValueProblem::from(
                            "the client does not write the media type of its content",
                        )
                    });
                }
            }
        }
        None if undefined(value, None) => return Ok(None),
        None => canonical(value, "header", None, limits, &mut budget, limit)?,
    };
    client_value(&text, limits).map(Some)
}

/// The names a request gives the files of its form, by form member (OA31-136).
#[derive(Default)]
pub(crate) struct FileNames(BTreeMap<String, FileName>);
pub(crate) struct FileName {
    pub given: Names,
    /// Where the name comes from.
    remedy: Remedy,
}
pub(crate) enum Names {
    /// The name of a member that gives one part.
    One(String),
    /// One name, or none, for each item of an array member.
    Items(Vec<Option<String>>),
}
impl FileName {
    /// Whether it names a file, and not only lists none.
    fn any(&self) -> bool {
        match &self.given {
            Names::One(_) => true,
            Names::Items(names) => names.iter().any(Option::is_some),
        }
    }
    /// Whether every name is ASCII.
    pub fn ascii(&self) -> bool {
        match &self.given {
            Names::One(name) => name.is_ascii(),
            Names::Items(names) => names.iter().flatten().all(|name| name.is_ascii()),
        }
    }
    /// The refusal of a name that cannot be sent, for `why`.
    pub fn refused(&self, member: &str, why: impl Into<Message>) -> Stop {
        refused_because(
            "file-name-unsendable",
            message!(
                "The file name given for the form member {:?} cannot be sent: {}",
                member,
                why.into()
            )
            .fixed(" (OA31-136)."),
            self.remedy.clone(),
        )
    }
}
impl FileNames {
    pub fn get(&self, member: &str) -> Option<&FileName> {
        self.0.get(member)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&str, &FileName)> {
        self.0.iter().map(|(member, name)| (member.as_str(), name))
    }
    /// Refuse a name when nothing sent can carry one, for `why`.
    pub fn none(&self, why: impl Into<Message>) -> Result<(), Stop> {
        match self.iter().find(|(_, name)| name.any()) {
            Some((member, name)) => Err(name.refused(member, why)),
            None => Ok(()),
        }
    }
}

/// Whether text can stand between the quotation marks of `filename="..."` as it is: no
/// control character, and `"` and `\` only as `\"` and `\\` (OA31-082).
fn quotable(name: &str) -> bool {
    let mut bytes = name.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'"' | 0..=0x1F | 0x7F => return false,
            b'\\' if !matches!(bytes.next(), Some(b'"' | b'\\')) => return false,
            _ => {}
        }
    }
    true
}

/// The values that stand in for a parameter only a call's input gives ([`Native::stand_in`]).
pub(crate) struct StandIns {
    text: JsonValue,
    form: JsonValue,
}
impl Default for StandIns {
    fn default() -> Self {
        let parse = |text: &str| JsonValue::parse(text).expect("a JSON text");
        Self {
            text: parse("\"x\""),
            form: parse("{}"),
        }
    }
}

impl<'a> Native<'a> {
    pub(crate) fn is_empty(&self) -> bool {
        self.parameters.is_empty()
            && self.body.is_none()
            && !self.form
            && self.files.is_empty()
            && self.headers.is_empty()
    }

    /// The headers given to unnamed parts.
    pub(crate) fn part_headers(&self) -> PartHeaders<'_> {
        let given = (self.headers.iter())
            .map(|(at, value, origin)| PartHeader {
                at: Cow::Borrowed(&**at),
                value: *value,
                remedy: origin.remedy(PART_HEADERS, at),
                constant: matches!(origin, ParameterInput::Constant),
            })
            .collect();
        PartHeaders {
            given,
            native: Some(self),
        }
    }

    /// The file names given, each a string, or an array of one string or `null` for each item
    /// of an array member. `null` gives none (OA31-136).
    pub(crate) fn file_names(&self) -> Result<FileNames, Stop> {
        let mut names = FileNames::default();
        for (member, value, origin) in &self.files {
            let refused = |why: &'static str| {
                let given = Names::Items(Vec::new());
                let remedy = origin.remedy(FILE_NAMES, member);
                FileName { given, remedy }.refused(member, why)
            };
            let name = |value: JsonRef<'_>| {
                let name = value.as_str().ok_or_else(|| {
                    refused(match value.kind() {
                        JsonKind::String => SURROGATE,
                        _ => "it must be a string, or for an array member an array of one string or null per item",
                    })
                })?;
                if !quotable(&name) {
                    return Err(refused(
                        "it holds a control character, or a quotation mark or backslash without a backslash before it. It is sent as given, so write \\\" and \\\\",
                    ));
                }
                Ok(name.into_owned())
            };
            let given = match value.kind() {
                JsonKind::Null => continue,
                JsonKind::Array => Names::Items(
                    (value.elements().into_iter().flatten())
                        .map(|item| match item.kind() {
                            JsonKind::Null => Ok(None),
                            _ => name(item).map(Some),
                        })
                        .collect::<Result<_, _>>()?,
                ),
                _ => Names::One(name(*value)?),
            };
            let remedy = origin.remedy(FILE_NAMES, member);
            (names.0).insert(member.to_string(), FileName { given, remedy });
        }
        Ok(names)
    }

    /// The body with the names of its files, or `None` without a body.
    pub(crate) fn given_body(&self) -> Result<Option<GivenBody<'_>>, Stop> {
        let names = self.file_names()?;
        let Some(body) = &self.body else {
            return Ok(None);
        };
        let at = self.body_at.as_deref();
        let headers = self.part_headers();
        Ok(Some(GivenBody {
            content_type: self.header(FIELD),
            body,
            at,
            names,
            headers,
        }))
    }

    /// Give the header parameter `Accept` the value `line` when the request gives it none.
    pub(crate) fn fill_accept(&mut self, line: &'a JsonValue, profile: &'a Profile) {
        if !self.gives_header("accept") {
            let name = profile.declared_name("header", "accept");
            (self.parameters).push(("header", name.into(), line.view(), ParameterInput::Native));
        }
    }

    /// Give each required parameter that has no value one of `values`, so that the client goes
    /// on to the others, and say whether any was given. A parameter that is also an API key is
    /// left to its credential. A style that cannot write the stand-in refuses the stand-in,
    /// which says nothing of a call.
    pub(crate) fn stand_in(&mut self, profile: &'a Profile, values: &'a StandIns) -> bool {
        let given: BTreeSet<_> = (self.parameters.iter())
            .map(|(location, name, _, _)| match *location {
                "header" => (*location, name.to_ascii_lowercase()),
                _ => (*location, name.to_string()),
            })
            .collect();
        let before = self.parameters.len();
        let accept = profile.fills_accept.then_some(("header", "accept"));
        for (location, name) in profile.required().chain(accept) {
            let slot = (location, name.to_owned());
            // The client takes no form parameter: a form is content.
            if location == FORM_DATA
                || given.contains(&slot)
                || profile.shared_keys.contains_key(&slot)
            {
                continue;
            }
            let value = match location {
                "querystring" => &values.form,
                _ => &values.text,
            };
            self.parameters.push((
                location,
                Cow::Borrowed(name),
                value.view(),
                ParameterInput::Native,
            ));
        }
        self.parameters.len() > before
    }

    /// The values the request gives the parameters of a Swagger 2.0 form.
    pub(crate) fn form_values<'n>(&'n self, profile: &'n Profile) -> FormValues<'n> {
        let form = self.parameters.iter().filter(|p| p.0 == FORM_DATA);
        FormValues {
            values: form
                .map(|(_, name, v, origin)| (&**name, (*v, origin)))
                .collect(),
            profile,
        }
    }

    /// Whether the request gives a header parameter `name`, whatever its value.
    pub(crate) fn gives_header(&self, name: &str) -> bool {
        self.header(name).is_some()
    }

    /// The value the request gives the header parameter `name`.
    pub(crate) fn header(&self, name: &str) -> Option<JsonRef<'a>> {
        (self.parameters.iter())
            .find(|(at, key, _, _)| *at == "header" && key.eq_ignore_ascii_case(name))
            .map(|(_, _, value, _)| *value)
    }

    /// Whether the binding gives this parameter a constant, and one that is sent.
    pub(crate) fn gives_constant(&self, location: &str, name: &str, profile: &Profile) -> bool {
        self.parameters.iter().any(|(at, key, value, origin)| {
            *at == location
                && (name == *key || location == "header" && name.eq_ignore_ascii_case(key))
                && matches!(origin, ParameterInput::Constant)
                && !undefined(
                    *value,
                    profile
                        .query_styles
                        .get(name)
                        .filter(|_| location == "query"),
                )
        })
    }

    /// Whether no value of the path is the input's.
    pub(crate) fn path_is_constant(&self) -> bool {
        (self.parameters.iter())
            .filter(|(location, _, _, _)| *location == "path")
            .all(|(_, _, _, origin)| matches!(origin, ParameterInput::Constant))
    }

    /// The value of a named field in the supplied whole query, before writing it.
    pub(crate) fn query_field(&self, field: &str) -> Option<JsonRef<'a>> {
        let (_, _, value, _) = self.parameters.iter().find(|p| p.0 == "querystring")?;
        value.get(field)
    }

    pub(crate) fn supplied_query_form(&self) -> bool {
        self.parameters
            .iter()
            .any(|(at, _, value, _)| *at == "querystring" && value.kind() == JsonKind::Object)
    }

    /// With multiple alternatives check only fields actually supplied by
    /// the elected credentials. The sole alternative was checked already.
    pub(crate) fn check_nested_query_choices(
        &self,
        profile: &Profile,
        sources: &crate::security::CredentialSources<'_>,
        parts: Option<JsonRef<'_>>,
        reading: &mut crate::form::QueryRead<'_>,
    ) -> Result<(), Stop> {
        let Some(form) = &profile.whole_query else {
            return Ok(());
        };
        if profile.distinct.len() == 1 || !self.supplied_query_form() {
            return Ok(());
        }
        for ((location, name), schemes) in &profile.shared_keys {
            reading.active()?;
            if *location == "querystring" && sources.supplies(schemes) {
                let unique = match schemes.as_slice() {
                    [key] => Some(key.as_str()),
                    _ => None,
                };
                Self::check_key_value(form, name, unique, parts, reading)?;
            }
        }
        Ok(())
    }

    /// An uncoded sequence always needs an array. If the writer first rejected
    /// the elected key's text, changing that text cannot help (OA32-041).
    pub(crate) fn check_rejected_query_key(
        &self,
        diagnostic: &dynamic_openapi_client::Diagnostic,
        profile: &Profile,
        sources: &crate::security::CredentialSources<'_>,
        parts: Option<JsonRef<'_>>,
        reading: &mut crate::form::QueryRead<'_>,
    ) -> Result<(), Stop> {
        use crate::diagnostics::{Code, DiagnosticContext, DiagnosticReason};
        use dynamic_openapi_client::form::FormReason;
        if profile.kind == Kind::OpenApi32
            && profile.distinct.len() > 1
            && diagnostic.query_form_credential() == Some(true)
            && diagnostic.code() == Code::UnsupportedValue
            && matches!(
                diagnostic.reason(),
                Some(DiagnosticReason::Form(FormReason::ValueShape))
            )
            && let Some(DiagnosticContext::FormField {
                name, item: None, ..
            }) = diagnostic.context()
            && self.supplied_query_form()
            && let Some(form) = &profile.whole_query
            && let Some(schemes) = profile.shared_keys.get(&("querystring", name.to_string()))
            && sources.supplies(schemes)
            && !crate::binding::part_choice(parts, name).is_some_and(|choice| choice.nested())
            && form.sequence_field(name, parts)
        {
            let unique = match schemes.as_slice() {
                [key] => Some(key.as_str()),
                _ => None,
            };
            Self::check_key_value(form, name, unique, parts, reading)?;
        }
        Ok(())
    }

    /// Before asking for context, refuse only if every answer would still
    /// need a field the key cannot supply (OA31-057, OA32-014).
    /// Do not elect an alternative or remove any choices here.
    pub(crate) fn check_nested_query_key(
        &self,
        profile: &Profile,
        emitted: &crate::security::SuppliedFields,
        explicit_choice: Option<usize>,
        parts: Option<JsonRef<'_>>,
        reading: &mut crate::form::QueryRead<'_>,
    ) -> Result<(), Stop> {
        // Use the same distinct scheme sets as election (OA31-097).
        let Some(form) = &profile.whole_query else {
            return Ok(());
        };
        let choices = explicit_choice.as_slice();
        let choices = if choices.is_empty() {
            profile.distinct.as_slice()
        } else {
            choices
        };
        if profile.security_failure.is_some() || choices.is_empty() || !self.supplied_query_form() {
            return Ok(());
        }
        let [index] = choices else {
            // Record each alternative once per field, even with aliases.
            let mut names = BTreeMap::new();
            for ((location, name), schemes) in &profile.shared_keys {
                reading.active()?;
                if *location == "querystring" {
                    for key in schemes {
                        reading.active()?;
                        if !emitted.keys.contains(key) && !emitted.open.contains(key) {
                            names.insert(key, name);
                        }
                    }
                }
            }
            if names.is_empty() {
                return Ok(());
            }
            let mut required_by = BTreeMap::<_, Vec<_>>::new();
            let mut all_known = true;
            for &i in choices {
                reading.active()?;
                let alternative = &profile.security[i];
                if alternative.defective || alternative.schemes.is_empty() {
                    return Ok(());
                }
                all_known &= !alternative.unavailable;
                for (key, family) in &alternative.schemes {
                    reading.active()?;
                    if matches!(family, crate::security::Family::Key("query"))
                        && let Some(&name) = names.get(key)
                    {
                        let indices = required_by.entry(name).or_default();
                        if indices.last() != Some(&i) {
                            indices.push(i);
                        }
                    }
                }
            }
            // Keep the specific refusal for a compulsory field, including
            // any limit on reading its schema, before considering others.
            for (name, indices) in &required_by {
                reading.active()?;
                if indices.len() == choices.len() {
                    Self::check_key_value(form, name, None, parts, reading)?;
                }
            }
            if !all_known {
                return Ok(());
            }
            // No answer can supply an omitted binding choice or give a
            // URL field a multipart boundary. Count only definite obstacles
            // and only against the alternatives that need this field.
            let mut excluded = BTreeSet::new();
            let mut missing = BTreeMap::new();
            for (name, indices) in required_by {
                reading.active()?;
                if indices.len() == choices.len() {
                    continue;
                }
                if !form.excludes_multipart_key(name, parts, reading)? {
                    if crate::binding::part_choice(parts, name).is_some() {
                        continue;
                    }
                    let choice = form.check_open_choice(name, true, reading);
                    reading.active()?;
                    match choice {
                        Err(Stop::Refused(reason))
                            if reason.class() == Some(RefusalClass::CannotBeSent)
                                && reason.remedy().kind() == "bindingData" =>
                        {
                            for i in indices {
                                reading.active()?;
                                missing.entry(i).or_insert(name);
                            }
                            continue;
                        }
                        Err(ended @ Stop::Ended(_)) => return Err(ended),
                        _ => continue,
                    }
                }
                for i in indices {
                    reading.active()?;
                    excluded.insert(i);
                }
            }
            // Report a field for an alternative that does not also need
            // a boundary. A different alternative may need a different field.
            let mut field = None;
            for i in choices {
                reading.active()?;
                if !excluded.contains(i) {
                    let Some(&name) = missing.get(i) else {
                        return Ok(());
                    };
                    // A change in security declaration order does not
                    // change the available repairs.
                    field = Some(field.map_or(name, |other| std::cmp::min(name, other)));
                }
            }
            if let Some(name) = field {
                let (_, remedy) = crate::form::query_part_media_required(name);
                return Err(crate::stop::classified(
                    "body-unsendable",
                    message!(
                        "No security alternative can supply the whole query as declared. For an alternative using member {:?}, choose its media type in querystringPartMedia (OA32-014, OA31-078). This client may still be unable to apply the choice to an API key.",
                        name
                    ),
                    RefusalClass::CannotBeSent,
                    remedy,
                ));
            }
            if excluded.len() == choices.len() {
                return Err(crate::stop::classified(
                    "body-unsendable",
                    "With the declared or selected media types, every security alternative needs a multipart field in the whole query. A URL-encoded field cannot declare a multipart boundary (OA32-030).".into(),
                    RefusalClass::Excluded,
                    Remedy::ruled_limit("OA32-026"),
                ));
            }
            return Ok(());
        };
        let alternative = &profile.security[*index];
        if alternative.defective {
            return Ok(());
        }
        for ((location, name), schemes) in &profile.shared_keys {
            reading.active()?;
            // Part choices are per member. A choice on another field
            // cannot change the representation of this one.
            if *location != "querystring" {
                continue;
            }
            // Aliases share one wire field (OA31-098). Direct input
            // supplies the entire group regardless of the alias used.
            let mut required = schemes.iter().filter(|key| {
                matches!(
                    alternative.schemes.get(*key),
                    Some(crate::security::Family::Key("query"))
                )
            });
            let Some(key) = required.next() else {
                continue;
            };
            if emitted.keys.contains(key) || emitted.open.contains(key) {
                continue;
            }
            let unique = required.next().is_none().then_some(key.as_str());
            Self::check_key_value(form, name, unique, parts, reading)?;
        }
        Ok(())
    }

    fn check_key_value(
        form: &crate::form::WholeQuery,
        name: &str,
        unique: Option<&str>,
        parts: Option<JsonRef<'_>>,
        reading: &mut crate::form::QueryRead<'_>,
    ) -> Result<(), Stop> {
        use crate::form::QueryShape;
        if crate::binding::part_choice(parts, name).is_some_and(|choice| choice.nested()) {
            return Err(crate::form::query_nested_form(name));
        }
        if crate::binding::part_choice(parts, name).is_none() {
            form.check_open_choice(name, true, reading)?;
        }
        let Some(shape) = form.missing_shape(name, parts, reading)? else {
            return Ok(());
        };
        let (why, rule) = match shape {
            QueryShape::NeedsChoice => {
                let (message, remedy) = crate::form::query_part_media_required(name);
                return Err(crate::stop::classified(
                    "body-unsendable",
                    message,
                    crate::RefusalClass::CannotBeSent,
                    remedy,
                ));
            }
            QueryShape::NestedForm => (
                "This nested URL form needs an object (OA32-030).",
                "OA32-030",
            ),
            QueryShape::Multipart => {
                return Err(crate::stop::classified(
                    "body-unsendable",
                    message!(
                        "The whole-query member {:?} cannot be sent: a URL-encoded field cannot declare a multipart boundary (OA32-030).",
                        name
                    ),
                    crate::RefusalClass::Excluded,
                    Remedy::ruled_limit("OA32-026"),
                ));
            }
            QueryShape::Sequence => ("This sequence needs an array (OA32-041).", "OA32-041"),
        };
        let reason = if let Some(key) = unique {
            message!(
                "The API key for security scheme {:?} can supply only text for query form member {:?}. No applicable contentEncoding was found for the string. {} A different key value cannot change its type.",
                crate::needs::display_uri(key),
                name,
                Message::from(why)
            )
        } else {
            message!(
                "An API key can supply only text for query form member {:?}. No applicable contentEncoding was found for the string. {} A different key value cannot change its type.",
                name,
                Message::from(why)
            )
        };
        Err(refused_because(
            "credential-unsendable",
            reason,
            Remedy::ruled_limit(rule).stated(),
        ))
    }

    pub(crate) fn parameter_remedy(&self, location: &str, name: Option<&str>) -> Remedy {
        let mut supplied = self.parameters.iter().filter(|(at, key, _, _)| {
            *at == location
                && name.is_none_or(|name| {
                    name == *key || location == "header" && name.eq_ignore_ascii_case(key)
                })
        });
        if let Some((_, key, _, origin)) = supplied.next() {
            let first = origin.remedy(location, key);
            if supplied
                .clone()
                .all(|(_, key, _, origin)| origin.remedy(location, key) == first)
            {
                return first;
            }
            // The caller cannot amend any of a template's constant slots.
            if location == "path"
                && name.is_none()
                && matches!(origin, ParameterInput::Constant)
                && supplied.all(|(_, _, _, origin)| matches!(origin, ParameterInput::Constant))
            {
                return Remedy::binding_data("/input/path");
            }
        }
        if let Some(name) = name {
            return self.required_input(location, name);
        }
        if self.input_map.is_some() {
            Remedy::input("")
        } else {
            Remedy::input(format!("/{location}"))
        }
    }

    fn required_input(&self, location: &str, name: &str) -> Remedy {
        let slot = self
            .input_map
            .and_then(|map| map.get(location))
            .and_then(|slot| {
                if location == "body" {
                    Some(slot)
                } else if location == "header" {
                    slot.members()?
                        .find(|member| {
                            member
                                .name
                                .as_str()
                                .is_some_and(|key| key.eq_ignore_ascii_case(name))
                        })
                        .map(|member| member.value)
                } else {
                    slot.get(name)
                }
            });
        match slot.and_then(JsonRef::as_str).as_deref() {
            Some("*") => Remedy::input(""),
            Some(member) => Remedy::input(format!("/{}", pointer_token(member))),
            None if location == "body" => Remedy::input("/body"),
            None => Remedy::input(parameter_pointer(location, name)),
        }
    }

    /// How to give a parameter without a value one: in the input, or by a slot where the member
    /// map has none for it.
    fn absent_input(&self, location: &str, name: &str) -> Remedy {
        let slot = |map: JsonRef<'_>| {
            let slots = map.get(location)?.members()?;
            Some(slots.into_iter().any(|slot| {
                slot.name.as_str().is_some_and(|key| {
                    key == name || location == "header" && key.eq_ignore_ascii_case(name)
                })
            }))
        };
        match self.input_map {
            Some(map) if slot(map) != Some(true) => {
                Remedy::binding_data(format!("/input{}", parameter_pointer(location, name)))
                    .stated()
            }
            _ => self.required_input(location, name),
        }
    }

    /// A native request of one parameter and no body.
    pub fn one(location: &'static str, name: &'a str, member: &'a str, value: JsonRef<'a>) -> Self {
        Self {
            parameters: vec![(
                location,
                Cow::Borrowed(name),
                value,
                ParameterInput::Member(Cow::Borrowed(member)),
            )],
            input_map: None,
            body: None,
            body_at: None,
            accept: None,
            form: false,
            files: Vec::new(),
            headers: Vec::new(),
        }
    }
}

/// The values a request gives a Swagger 2.0 form, by parameter name. [`checked`] has found
/// each one but a file's sendable.
pub(crate) struct FormValues<'n> {
    values: BTreeMap<&'n str, (JsonRef<'n>, &'n ParameterInput<'n>)>,
    profile: &'n Profile,
}
impl<'n> FormValues<'n> {
    pub fn get(&self, name: &str) -> Option<JsonRef<'n>> {
        self.values.get(name).map(|(value, _)| *value)
    }
    /// The refusal of the value given for the parameter `name`, for `why`.
    pub fn refused(&self, name: &str, why: ValueProblem) -> Stop {
        let remedy = (self.values.get(name)).map_or_else(
            || Remedy::input(parameter_pointer(FORM_DATA, name)),
            |(_, origin)| origin.remedy(FORM_DATA, name),
        );
        value_problem(FORM_DATA, name, why, remedy)
    }
    /// The text of each field the parameter `name` sends, `None` when it has no value: one,
    /// or one per item under `multi`. A `file` in URL-encoded content is its Base64 text, and
    /// one of no octets is an empty value there (OA20-024, OA20-029).
    pub fn texts(
        &self,
        name: &str,
        file: bool,
        limits: &Limits,
    ) -> Result<Option<Vec<Cow<'n, str>>>, Stop> {
        let Some((value, origin)) = self.values.get(name) else {
            return Ok(None);
        };
        let refused = |why| self.refused(name, why);
        let slot = (FORM_DATA, name.to_owned());
        if file {
            crate::content::decoded(*value, limits.body_bytes, limits.body_bytes)
                .map_err(refused)?;
            let empty = self.profile.empty_refused.contains(&slot);
            if let Some(why) = empty_pair(*value, None, empty, origin, FORM_DATA, name) {
                return Err(refused(why));
            }
            return Ok(value.as_str().map(|text| vec![text]));
        }
        let text = |value: JsonRef<'n>| {
            scalar_text(value, limits.number_conversion_chars)
                .ok_or_else(|| refused(numeral(limits)))
        };
        let Some(array) = self.profile.swagger_arrays.get(&slot) else {
            return Ok(Some(vec![text(*value)?]));
        };
        let text = |value, array| {
            swagger_text(value, array, limits).ok_or_else(|| refused(numeral(limits)))
        };
        if array.delimiter.is_some() {
            return Ok(Some(vec![text(*value, Some(array))?]));
        }
        swagger_items(*value)
            .map(|item| text(item, array.items.as_deref()))
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }
}

/// The input value as the native request. No value is the native request with nothing in
/// it. Any member outside the native request of the `kind` refuses, and so does a repeated member name
/// anywhere in the value, which the kinds allow.
pub(crate) fn identity<'a>(
    value: Option<&'a JsonValue>,
    limits: &Limits,
    kind: crate::Kind,
) -> Result<Native<'a>, Stop> {
    let mut native = Native {
        input_map: None,
        parameters: Vec::new(),
        body: None,
        body_at: None,
        accept: None,
        form: false,
        files: Vec::new(),
        headers: Vec::new(),
    };
    let Some(value) = value else {
        return Ok(native);
    };
    if value.has_duplicate_names() {
        return Err(duplicate_name(value.view(), limits, true));
    }
    let members = value
        .view()
        .members()
        .ok_or_else(|| not_native("The input is not an object"))?;
    for member in members {
        let Some(name) = member.name.as_str() else {
            return Err(not_native(
                "An input member's name holds an unpaired surrogate",
            ));
        };
        let known = |n: &str| {
            n == name
                && (n != "querystring" || kind == crate::Kind::OpenApi32)
                && (n != FORM_DATA || kind == crate::Kind::Swagger20)
                && (n != PART_HEADERS || kind == crate::Kind::OpenApi32)
        };
        let Some(location) = NATIVE.iter().find(|n| known(n)).copied() else {
            return Err(not_native(message!(
                "The input member {:?} is none of {}",
                format!("/{}", pointer_token(&name)),
                Message::from(if kind == crate::Kind::Swagger20 {
                    "path, query, header, formData, body and filename"
                } else if kind == crate::Kind::OpenApi32 {
                    "path, query, querystring, header, cookie, body, filename and partHeaders"
                } else {
                    "path, query, header, cookie, body and filename"
                })
            )));
        };
        if location == "body" {
            native.body = Some(Body::Value(member.value));
            native.body_at = Some("/body".into());
            continue;
        }
        native.form |= location == FORM_DATA;
        let parameters = member.value.members().ok_or_else(|| {
            not_native(message!(
                "The input member at /{} is not an object",
                Message::word(location)
            ))
        })?;
        for parameter in parameters {
            let Some(parameter_name) = parameter.name.as_str() else {
                return Err(not_native(message!(
                    "A name in the input at /{} holds an unpaired surrogate",
                    Message::word(location)
                )));
            };
            if location == FILE_NAMES {
                (native.files).push((parameter_name, parameter.value, ParameterInput::Native));
                continue;
            }
            if location == PART_HEADERS {
                (native.headers).push((parameter_name, parameter.value, ParameterInput::Native));
                continue;
            }
            native.parameters.push((
                location,
                parameter_name,
                parameter.value,
                ParameterInput::Native,
            ));
        }
    }
    Ok(native)
}

/// A name in a refusal can come from a gathered input or a concrete Paths key.
/// Compare only when a refusal has evidence to display. A member supplying more
/// than one slot keeps its credential protection in every placement. A header named
/// `Cookie` holds credentials as its pairs do.
pub(crate) fn protect_credentials(
    mut stop: Stop,
    map: Option<JsonRef<'_>>,
    input: Option<&JsonValue>,
    profile: &Profile,
) -> Stop {
    let secret = |location, name: String| {
        location == "header" && name == "cookie"
            || location != "querystring" && profile.shared_keys.contains_key(&(location, name))
    };
    if profile.shared_keys.is_empty()
        && !(profile.parameters.get("header")).is_some_and(|names| names.contains_key("cookie"))
    {
        return stop;
    }
    let (Stop::Refused(refusal), Some(input)) = (&mut stop, input) else {
        return stop;
    };
    let mut tokens = BTreeSet::new();
    for &location in profile.parameters.keys() {
        let Some(slots) = map.unwrap_or(input.view()).get(location) else {
            continue;
        };
        for slot in slots.members().into_iter().flatten() {
            let Some(name) = slot.name.as_str() else {
                continue;
            };
            let key = if location == "header" {
                name.to_ascii_lowercase()
            } else {
                name.into_owned()
            };
            let value = match map {
                None => Some(slot.value),
                Some(_) => slot
                    .value
                    .as_str()
                    .and_then(|member| input.view().get(&member)),
            };
            if !secret(location, key) {
                continue;
            }
            let mut pending: Vec<_> = value.into_iter().collect();
            while let Some(value) = pending.pop() {
                if let Some(text) = value.as_str() {
                    tokens.insert(text);
                }
                if value.kind() == JsonKind::Number {
                    tokens.extend(value.number_text().map(Cow::Borrowed));
                }
                if let Some(flag) = value.as_bool() {
                    tokens.insert(Cow::Borrowed(if flag { "true" } else { "false" }));
                }
                for entry in value.members().into_iter().flatten() {
                    if let Some(name) = entry.name.as_str() {
                        tokens.insert(name);
                    }
                    pending.push(entry.value);
                }
                pending.extend(value.elements().into_iter().flatten());
            }
        }
    }
    tokens.remove("");
    if !tokens.is_empty() {
        refusal.mask_values(|text| spells(text, &tokens));
    }
    stop
}

/// Whether a value shown in a refusal spells one of `tokens`, in any form it can take there.
pub(crate) fn spells(text: &str, tokens: &BTreeSet<impl AsRef<str>>) -> bool {
    let matches = |text: &str| {
        tokens
            .iter()
            .any(|secret| text.contains(AsRef::<str>::as_ref(secret)))
    };
    if matches(text) {
        return true;
    }
    // Authored keys can spell an input as percent escapes of either case.
    // A remedy can also contain JSON Pointer escapes, and a name in a
    // message can be a quoted JSON string.
    let quoted = serde_json_compat::from_str::<String>(text).ok();
    let unescaped = quoted
        .as_deref()
        .unwrap_or(text)
        .replace("~1", "/")
        .replace("~0", "~");
    if matches(&unescaped) {
        return true;
    }
    let encoded = format!("v={}", unescaped.replace('&', "%26"));
    [encoded.replace('+', "%2B"), encoded]
        .iter()
        .any(|form| url::form_urlencoded::parse(form.as_bytes()).any(|(_, value)| matches(&value)))
}

/// A name as one JSON Pointer reference token (RFC 6901): `~` written `~0`, `/` `~1`.
pub(crate) fn pointer_token(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

/// What a member map takes from an object input. A member no slot names is ignored,
/// whatever its value, as an expression that does not read it ignores it (OA31-044).
/// Literals are supplied independently of the input. A repeated member name anywhere in
/// the value refuses, which the kinds allow.
pub(crate) fn mapped<'a>(
    map: JsonRef<'a>,
    value: Option<&'a JsonValue>,
    limits: &Limits,
) -> Result<Native<'a>, Stop> {
    // The map was read as binding data before the input; a shape it cannot have is data the
    // kind does not admit.
    let refused = map_invalid;
    if let Some(value) = value.filter(|v| v.has_duplicate_names()) {
        return Err(duplicate_name(value.view(), limits, true));
    }
    let input = value.map(JsonValue::view);
    if input.is_some_and(|v| v.kind() != JsonKind::Object) {
        return Err(refused_because(
            "input-not-object",
            "The binding's member map takes an object, and the input is not one (OA31-044).".into(),
            Remedy::input(""),
        ));
    }
    let taken = crate::binding::mapped_members(map);
    let member = |name: &str| input.and_then(|i| i.get(name));
    let mut native = Native {
        input_map: Some(map),
        parameters: Vec::new(),
        body: None,
        body_at: None,
        accept: None,
        form: false,
        files: Vec::new(),
        headers: Vec::new(),
    };
    let mut rest_form = false;
    for location in map.members().ok_or_else(refused)? {
        let location_name = location.name.as_str().ok_or_else(refused)?;
        let location_name = NATIVE
            .iter()
            .find(|n| **n == location_name)
            .copied()
            .ok_or_else(refused)?;
        if location_name == "body" {
            native.body = match Slot::read(location.value, true).ok_or_else(refused)? {
                Slot::Member(name) => {
                    native.body_at = Some(format!("/{}", pointer_token(&name)));
                    member(&name).map(Body::Value)
                }
                Slot::Const(value) => Some(Body::Value(value)),
                Slot::Rest => {
                    native.body_at = Some(String::new());
                    None
                }
            };
            continue;
        }
        if location_name == FORM_DATA && crate::binding::rest_form(location.value) {
            native.form = true;
            rest_form = true;
            continue;
        }
        for slot in location.value.members().ok_or_else(refused)? {
            let parameter = slot.name.as_str().ok_or_else(refused)?;
            let (supplied, origin) = match Slot::read(slot.value, false).ok_or_else(refused)? {
                Slot::Member(name) => (member(&name), ParameterInput::Member(name)),
                Slot::Const(value) => (Some(value), ParameterInput::Constant),
                Slot::Rest => return Err(refused()),
            };
            match supplied {
                Some(supplied) if location_name == FILE_NAMES => {
                    native.files.push((parameter, supplied, origin));
                }
                Some(supplied) if location_name == PART_HEADERS => {
                    native.headers.push((parameter, supplied, origin));
                }
                Some(supplied) => {
                    native.form |= location_name == FORM_DATA;
                    (native.parameters).push((location_name, parameter, supplied, origin));
                }
                None => {}
            }
        }
    }
    if rest_form {
        for member in input.iter().flat_map(|i| i.members()).flatten() {
            let name = (member.name.as_str())
                .ok_or_else(|| not_native("An input member's name holds an unpaired surrogate"))?;
            if !taken.names.contains(&*name) {
                let origin = ParameterInput::Member(name.clone());
                (native.parameters).push((FORM_DATA, name, member.value, origin));
            }
        }
    } else if taken.rest
        && let Some(input) = input
    {
        let not_native = || not_native("An input member's name holds an unpaired surrogate");
        let mut text = String::from("{");
        for member in input.members().ok_or_else(not_native)? {
            let name = member.name.as_str().ok_or_else(not_native)?;
            if taken.names.contains(&*name) {
                continue;
            }
            if text.len() > 1 {
                text.push(',');
            }
            text.push_str(&member.name.text());
            text.push(':');
            // Each member's own JSON, never a native input's whole text.
            text.push_str(&member.value.export_json());
        }
        text.push('}');
        native.body = Some(Body::Rest(
            JsonValue::parse_owned_with_limits(text.into_bytes(), crate::admitted_json_limits())
                .map_err(|_| not_native())?,
        ));
    }
    Ok(native)
}

/// Why a member map cannot be used with the target, as a refusal says it, naming the first
/// slot at fault by its location and parameter name, or the slot it lacks; `None` when it
/// can be. It can be used when each parameter slot names a parameter the target declares in
/// that location, a `body` slot has a declared request body, and the map can fill every
/// value the target requires, with a slot for each required parameter and, for a required
/// request body, a `body` slot. Without one, no input could make a call of the binding
/// sendable. The kind says of that call alone that it cannot be sent (OA31-055), so the
/// class says which it is.
pub(crate) fn unusable(
    map: JsonRef<'_>,
    profile: &Profile,
) -> Option<(RefusalClass, Message, Remedy)> {
    use RefusalClass::{CannotBeSent, Unusable};
    let shape = || {
        Some((
            Unusable,
            "The binding's member map is not the native request's shape (OA31-024).".into(),
            Remedy::binding_data("/input"),
        ))
    };
    let Some(locations) = map.members() else {
        return shape();
    };
    let mut slots = BTreeSet::new();
    let (mut body, mut rest_form) = (false, false);
    for location in locations {
        match location.name.as_str().as_deref() {
            Some(FORM_DATA) if profile.form.is_none() => {
                return Some((
                    Unusable,
                    "The operation declares no formData parameter for the member map's formData slot (OA20-020). Remove the slot.".into(),
                    Remedy::binding_data("/input/formData").stated(),
                ));
            }
            Some(FORM_DATA) if crate::binding::rest_form(location.value) => rest_form = true,
            Some("body") if profile.body.is_some() => body = true,
            Some("body") => {
                return Some((
                    Unusable,
                    "The operation declares no request body for the member map's body slot (OA31-054). Remove the slot.".into(),
                    Remedy::binding_data("/input/body").stated(),
                ));
            }
            Some(name @ ("path" | "query" | "header" | "cookie" | "querystring" | FORM_DATA)) => {
                let name = NATIVE.iter().copied().find(|n| *n == name)?;
                let Some(members) = location.value.members() else {
                    return shape();
                };
                for slot in members {
                    let Some(parameter) = slot.name.as_str() else {
                        return shape();
                    };
                    if let Some(why) = profile.unavailable(name, &parameter) {
                        return Some((
                            Unusable,
                            message!(
                                "Remove the slot for the {} parameter {:?} because {}.",
                                Message::word(name),
                                &*parameter,
                                Message::from(why)
                            ),
                            Remedy::binding_data(format!(
                                "/input{}",
                                parameter_pointer(name, &parameter)
                            ))
                            .stated(),
                        ));
                    }
                    if !profile.declares(name, &parameter) {
                        return Some((
                            Unusable,
                            message!(
                                "The operation declares no {} parameter {:?} for the member map's slot (OA31-054). Remove the slot.",
                                Message::word(name),
                                &*parameter
                            ),
                            Remedy::binding_data(format!(
                                "/input{}",
                                parameter_pointer(name, &parameter)
                            ))
                            .stated(),
                        ));
                    }
                    slots.insert(if name == "header" {
                        (name, Cow::Owned(parameter.to_ascii_lowercase()))
                    } else {
                        (name, parameter)
                    });
                }
            }
            // `BindingData::misplaced_file_name` and `BindingData::misplaced_part_headers`
            // judge these against the request media.
            Some(FILE_NAMES | PART_HEADERS) => {}
            _ => return shape(),
        }
    }
    if !body && profile.body_required {
        return Some((
            CannotBeSent,
            "The request body is required, and the member map has no body slot (OA31-055). Add one.".into(),
            Remedy::binding_data("/input/body").stated(),
        ));
    }
    profile
        .required()
        .filter(|(location, name)| !profile.shared_keys.contains_key(&(*location, name.to_string())))
        .find(|(location, name)| {
            !(rest_form && *location == FORM_DATA)
                && !slots.contains(&(*location, Cow::Borrowed(*name)))
        })
        .map(|(location, name)| {
            let declared = profile.declared_name(location, name);
            (
                CannotBeSent,
                message!("The {} parameter {:?} is required, and the member map has no slot for it (OA31-055). Add one.", Message::word(location), declared),
                Remedy::binding_data(format!("/input{}", parameter_pointer(location, declared))).stated(),
            )
        })
}

fn form_member_defined(value: JsonRef<'_>, style: Option<&QueryStyle>) -> bool {
    // The media branch leaves out only a null.
    let empty =
        |v: JsonRef<'_>| v.kind() == JsonKind::Null || style.is_some() && undefined(v, style);
    let nulls = style.copied().is_some_and(QueryStyle::keeps_nulls);
    let written = |v: JsonRef<'_>| !empty(v) || nulls && v.kind() == JsonKind::Null;
    !empty(value) && value.elements().is_none_or(|mut items| items.any(written))
}

/// Supplied fields and known query occupancy. Even before input, a required
/// whole query that is no form, or a mapped constant, occupies the query on every sendable call.
/// An optional parameter without a known value is still open at preflight, which holds only a
/// member map's constants: `known` is whether `native` is a call's whole request.
pub(crate) fn emitted(
    native: Option<&Native<'_>>,
    known: bool,
    profile: &Profile,
    path: &str,
) -> Result<crate::security::SuppliedFields, Stop> {
    let mut fields = profile.fixed_keys.clone();
    let mut given = BTreeSet::new();
    let mut occupied = profile
        .required()
        .find(|(location, _)| *location == "querystring" && profile.whole_query.is_none())
        .map(|(_, name)| name);
    for (location, name, value, _) in native.into_iter().flat_map(|n| &n.parameters) {
        if *location == "querystring" {
            if profile.whole_query.is_none() {
                occupied = Some(&**name);
                continue;
            }
            for member in value.members().into_iter().flatten() {
                if let Some(name) = member.name.as_str()
                    && let Some(groups) =
                        profile.shared_keys.get(&("querystring", name.to_string()))
                    && form_member_defined(member.value, profile.query_styles.get(&*name))
                {
                    fields.extend(groups.iter().cloned());
                }
            }
            continue;
        }
        let slot = (
            *location,
            if *location == "header" {
                name.to_ascii_lowercase()
            } else {
                name.to_string()
            },
        );
        let Some(groups) = profile.shared_keys.get(&slot) else {
            continue;
        };
        let style = profile.query_styles.get(&**name);
        let swagger = profile.kind == Kind::Swagger20;
        if !swagger && undefined(*value, style) && !profile.content.contains_key(&slot) {
            continue;
        }
        given.insert(slot);
        // An exploded object sends its members, and only one of the key's name is the key.
        let exploded = !swagger
            && *location == "query"
            && value.members().is_some()
            && style.is_some_and(|q| q.style == QueryKind::Form && q.explode);
        if !exploded || (value.get(name)).is_some_and(|member| member.kind() != JsonKind::Null) {
            fields.extend(groups.iter().cloned());
        }
    }
    if let Some(name) = occupied
        && !dynamic_openapi_client::inspect::path_components(path)
            .1
            .is_empty()
    {
        return Err(value_problem(
            "querystring",
            name,
            "the Paths key already supplies a query, and its content must be the entire query (OA32-014)".into(),
            native.map_or_else(|| Remedy::description("/parameters"), |n| n.parameter_remedy("querystring", Some(name))),
        ));
    }
    // A whole query's keys are members of its form, which it does not require.
    let absent = profile
        .required()
        .filter(|(location, _)| *location != "querystring")
        .filter_map(|(location, name)| {
            let slot = (location, name.to_owned());
            let schemes = profile.shared_keys.get(&slot)?;
            if given.contains(&slot) || schemes.iter().any(|n| fields.contains(n)) {
                return None;
            }
            let name = profile.declared_name(location, name);
            let remedy = native.map_or_else(
                || Remedy::input(parameter_pointer(location, name)),
                |native| native.absent_input(location, name),
            );
            Some(crate::security::Absent {
                location,
                name: name.to_owned(),
                schemes: schemes.clone(),
                remedy,
            })
        })
        .collect();
    let open = (profile.shared_keys.values().flatten())
        .filter(|name| !known && !fields.contains(*name))
        .cloned()
        .collect();
    Ok(crate::security::SuppliedFields {
        keys: fields,
        open,
        absent,
        json_query: occupied.is_some(),
    })
}

/// Give the native request's parameters to the builder, after the checks that need no
/// context ([`checked`]): every required parameter is present and defined, and a body is
/// present exactly where the target declares one and requires it, or allows it. With the
/// builder, what the client counts of the parameters ([`Totals`]).
pub(crate) fn parameters(
    native: &Native<'_>,
    reading: &mut crate::form::QueryRead<'_>,
    profile: &Profile,
    limits: &Limits,
    control: &dyn WorkControl,
    input: RequestBuilder,
    data: Option<&crate::binding::BindingData<'_>>,
) -> Result<(RequestBuilder, Totals), Stop> {
    let prepared = parameter_fields(native, reading, profile, limits, control, input, data)?;
    if native.form && profile.form.is_none() {
        return Err(refused_because(
            "body-undeclared",
            "The request gives a form, and the operation declares no formData parameter (OA20-020)."
                .into(),
            Remedy::input("/formData"),
        ));
    }
    match (&native.body, &profile.body) {
        (Some(_), None) => Err(body_undeclared("The request gives a body")),
        (None, Some(_)) if profile.body_required => Err(refused_because(
            "body-required-absent",
            "The request body is required, and the request gives none (OA31-055).".into(),
            native.required_input("body", ""),
        )),
        _ => Ok(prepared),
    }
}

/// Parameter placement independent of body presence. A path-only preflight
/// cannot provide a body that the operation input will supply.
pub(crate) fn parameter_fields(
    native: &Native<'_>,
    reading: &mut crate::form::QueryRead<'_>,
    profile: &Profile,
    limits: &Limits,
    control: &dyn WorkControl,
    input: RequestBuilder,
    data: Option<&crate::binding::BindingData<'_>>,
) -> Result<(RequestBuilder, Totals), Stop> {
    let formats = data.and_then(|d| d.array_format);
    let encoded = data.is_some_and(|d| d.query_encoded);
    let query_parts = data.and_then(|d| d.query_part_media);
    if let Some(query) = &profile.whole_query
        && let Some((_, name, value, origin)) =
            native.parameters.iter().find(|p| p.0 == "querystring")
    {
        if let Some(parts) = query_parts {
            crate::form::check_choices(query.view(), false, parts)?;
        }
        let problem = query.misgiven(*value, query_parts, reading);
        reading.active()?;
        // A concrete shape mismatch can already prove a choice is needed
        // (for example, a number with text and event-stream alternatives).
        // An inconclusive coding analysis must not obscure that remedy.
        let needs_choice = problem.as_ref().is_some_and(|(_, why)| {
            why.remedy
                .as_ref()
                .is_some_and(|r| r.kind() == "bindingData")
        });
        if !needs_choice {
            query.check_direct_choices(*value, query_parts, reading)?;
        }
        if let Some((member, why)) = problem {
            let remedy = (origin.remedy("querystring", name)).member(&pointer_token(&member));
            return Err(crate::stop::classified(
                "body-unsendable",
                message!(
                    "The form member {:?} cannot be sent: {}.",
                    member,
                    why.message
                ),
                why.class,
                match why.remedy {
                    Some(choice) if matches!(choice.kind(), "bindingData" | "implementation") => {
                        *choice
                    }
                    Some(stated) if stated.is_stated() => remedy.stated(),
                    _ => remedy,
                },
            ));
        }
    }
    if profile.whole_query.is_some()
        && let Some((_, _, value, _)) = native.parameters.iter().find(|p| p.0 == "querystring")
        && let Some((name, _)) = crate::binding::part_entries(query_parts).find(|(name, choice)| {
            choice.nested() && value.get(name).is_some_and(|v| v.kind() != JsonKind::Null)
        })
    {
        return Err(crate::form::query_nested_form(&name));
    }
    let choices: Vec<_> = crate::binding::part_types(query_parts).collect();
    let mut input = Some(input);
    // The field that goes with content stands for the parameter, whose value only has to name
    // the same type ([`crate::content_type`]).
    let content = native.body.is_some() || native.form;
    let typed =
        |name: &str| content && profile.content_type.is_some() && name.eq_ignore_ascii_case(FIELD);
    let (values, totals) = checked(
        native,
        profile,
        encoded,
        limits,
        control,
        |location, name, value| {
            if location == ParameterLocation::Header && typed(name) {
                return;
            }
            input = input.take().map(|input| {
                let value = match value {
                    Given::Value(value) => value,
                    Given::Content(content) => {
                        let accept = native.accept.as_ref().filter(|_| {
                            location == ParameterLocation::Header
                                && name.eq_ignore_ascii_case("accept")
                        });
                        let content = match accept.and_then(Value::as_str) {
                            Some(accept) => accept.as_bytes().to_vec(),
                            None => content,
                        };
                        return input.serialized_parameter(location, name, content);
                    }
                    Given::Encoded(query) => return input.encoded_querystring(name, query),
                };
                if location == ParameterLocation::QueryString && profile.whole_query.is_some() {
                    let fields: Vec<_> = value
                        .members()
                        .into_iter()
                        .flatten()
                        .map(|(field, value)| (field.to_owned(), value))
                        .collect();
                    return crate::form::send_fields(
                        input,
                        Some(name),
                        &fields,
                        |name| crate::form::chosen(&choices, name),
                        Default::default(),
                        formats,
                        true,
                    );
                }
                if location == ParameterLocation::Header
                    && name.eq_ignore_ascii_case("accept")
                    && let Some(accept) = &native.accept
                {
                    return input.parameter_exact(location, name, accept);
                }
                // A content coding describes the content, which a redirect to another origin
                // keeps, so it is no secret (OA31-115).
                let input = if location == ParameterLocation::Header
                    && !name.eq_ignore_ascii_case("content-encoding")
                {
                    input.sensitive_parameter(location, name, &HeaderParameter(value))
                } else {
                    input.parameter_exact(location, name, value)
                };
                if location == ParameterLocation::Query
                    && let Some(f) = crate::formats::get(formats, "query", name)
                {
                    input.array_format(f)
                } else {
                    input
                }
            });
        },
    )?;
    // An absent or undefined required parameter, every path parameter included, cannot be
    // sent.
    let untyped = (profile.content_type.as_ref())
        .filter(|declared| declared.required && !content)
        .map(|_| ("header", FIELD));
    for (location, name) in profile.required().chain(untyped) {
        #[cfg(test)]
        EXAMINED.with(|e| e.set(e.get() + 1));
        if profile
            .shared_keys
            .contains_key(&(location, name.to_owned()))
        {
            continue;
        }
        let cause = match values.get(&(location, Cow::Borrowed(name))) {
            Some(Presence::Defined) => continue,
            Some(Presence::EmptyObject) => "an empty object sends nothing",
            None => "the request gives it no value",
        };
        let mut message = message!(
            "The {} parameter {:?} is required, and {} (OA31-055, OA31-061).",
            Message::word(location),
            profile.declared_name(location, name),
            Message::from(cause)
        );
        let mut remedy = native.required_input(location, name);
        if location == "query"
            && matches!(
                values.get(&(location, Cow::Borrowed(name))),
                Some(Presence::EmptyObject)
            )
        {
            message.push_str(NONEMPTY_QUERY_EXAMPLE);
            remedy = remedy.stated();
        } else if !values.contains_key(&(location, Cow::Borrowed(name))) {
            remedy = remedy.missing();
        }
        return Err(refused_because(
            "parameter-required-absent",
            message,
            remedy,
        ));
    }
    Ok((
        input.expect("the builder is taken back after every parameter"),
        totals,
    ))
}

/// Preserve the sorted member order and exact numbers through the client's
/// Serde-only sensitive parameter setter (OA31-115).
struct HeaderParameter<'a>(&'a Value);

impl serde::Serialize for HeaderParameter<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{Error as _, SerializeMap as _};
        if let Some(members) = self.0.members() {
            let mut map = serializer.serialize_map(Some(members.len()))?;
            for (name, value) in members {
                map.serialize_entry(name, &HeaderParameter(&value))?;
            }
            map.end()
        } else {
            let value = serde_json_compat::from_str::<serde_json_compat::Value>(self.0.raw())
                .map_err(S::Error::custom)?;
            value.serialize(serializer)
        }
    }
}

/// The refusal of content for a target without a Request Body Object, which `what` gives.
pub(crate) fn body_undeclared(what: &'static str) -> Stop {
    refused_because(
        "body-undeclared",
        message!(
            "{}, and the operation declares no request body (OA31-055).",
            Message::from(what)
        ),
        crate::Remedy::input("/body"),
    )
}

/// The checks [`parameters`] makes of a member map's constants, which every call of its
/// binding supplies (`constants`, the native request [`mapped`] takes from no input): a
/// constant that cannot be sent, or that leaves a required parameter undefined, refuses
/// every call, whatever its input. A parameter a member fills is not judged here. Returns
/// what the client counts of the constants ([`Totals`]). `encoded` as in [`checked`].
pub(crate) fn constants(
    constants: &Native<'_>,
    profile: &Profile,
    encoded: bool,
    limits: &Limits,
    control: &dyn WorkControl,
) -> Result<Totals, Stop> {
    let (values, totals) = checked(constants, profile, encoded, limits, control, |_, _, _| {})?;
    for (location, name, _, _) in &constants.parameters {
        let compared = if *location == "header" {
            Cow::Owned(name.to_ascii_lowercase())
        } else {
            Cow::Borrowed(&**name)
        };
        let required = profile
            .parameters
            .get(location)
            .and_then(|declared| declared.get(compared.as_ref()))
            .copied()
            .unwrap_or(false);
        if !required
            || profile
                .shared_keys
                .contains_key(&(*location, compared.to_string()))
        {
            continue;
        }
        let slot = (*location, compared);
        let cause = match values.get(&slot) {
            Some(Presence::Defined) => continue,
            Some(Presence::EmptyObject) => "an empty object, which sends nothing",
            None => "a constant that sends nothing",
        };
        let mut message = message!(
            "The binding's member map gives the required {} parameter {:?} {} (OA31-055, OA31-061).",
            Message::word(location),
            profile.declared_name(location, &slot.1),
            Message::from(cause)
        );
        let mut remedy =
            Remedy::binding_data(format!("/input{}/const", parameter_pointer(location, name)));
        if *location == "query" && matches!(values.get(&slot), Some(Presence::EmptyObject)) {
            message.push_str(NONEMPTY_QUERY_EXAMPLE);
            remedy = remedy.stated();
        }
        return Err(refused_because(
            "parameter-required-absent",
            message,
            remedy,
        ));
    }
    match (&constants.body, &profile.body) {
        (Some(_), None) => Err(body_undeclared(
            "The binding's member map gives a constant body",
        )),
        _ => Ok(totals),
    }
}

enum Presence {
    Defined,
    EmptyObject,
}

const NONEMPTY_QUERY_EXAMPLE: &str = " Supply an object with a scalar member.";

/// What the client takes for one parameter.
enum Given<'a> {
    /// The logical value, which the client writes.
    Value(&'a Value),
    /// Content that this adapter has written.
    Content(Vec<u8>),
    /// A whole query that is already percent-encoded.
    Encoded(String),
}

/// The parameters that contribute something or supply an empty style object, by location
/// and the name they compare by.
type ParameterValues<'n> = BTreeMap<(&'static str, Cow<'n, str>), Presence>;

/// Each of the native request's parameters checked and serialized in turn, given to `place`
/// in its location with the exact value the client takes, after the checks that need no
/// context: each names a parameter the target declares in its location; a null value, an
/// empty array and an empty object are undefined in the style branch and contribute nothing,
/// except in Swagger 2.0, where every supplied value is sent or refused; a value with a
/// style is a scalar, or an array or object of scalars; a `content` parameter's value is
/// its representation; and a path value whose text is empty cannot be sent.
/// Returns which parameters contribute something or supply empty style objects, and
/// what the client counts of their names and values ([`Totals`]). `encoded`: a whole query's
/// content is already percent-encoded.
fn checked<'n>(
    native: &'n Native<'_>,
    profile: &Profile,
    encoded: bool,
    limits: &Limits,
    control: &dyn WorkControl,
    mut place: impl FnMut(ParameterLocation, &str, Given<'_>),
) -> Result<(ParameterValues<'n>, Totals), Stop> {
    // This implementation's bound on the parameters one request names, which OA31-006
    // permits.
    if native.parameters.len() > limits.reference_steps {
        return Err(refused_because(
            "parameter-limit",
            message!(
                "The request names {} parameters, more than limits.reference_steps, {}.",
                native.parameters.len(),
                limits.reference_steps
            ),
            crate::Remedy::implementation_limit("limits.reference_steps"),
        ));
    }
    let mut totals = Totals::default();
    let mut place_value = |location, name: &str, value: Given<'_>| {
        totals.text(name.len());
        match &value {
            Given::Value(value) => totals.value(value),
            Given::Content(content) => totals.text(content.len()),
            Given::Encoded(query) => totals.text(query.len()),
        }
        place(location, name, value);
    };
    // The parameters that contribute something: a null value, an empty array and an empty
    // object are undefined (RFC 6570 section 2.3) and contribute nothing. Remember empty
    // objects to explain why a required parameter supplied as one is still undefined.
    let mut values = BTreeMap::new();
    // Every supplied header member by its name compared ignoring ASCII case, undefined ones
    // included: two equal names cannot be sent, whatever their values.
    let mut headers = BTreeSet::new();
    // What the values may still contribute, charged as the client charges what it writes:
    // path and query values against `target_bytes`, header and cookie values against
    // `document_bytes`. A value is charged its characters, which its serialization never
    // shortens, so nothing past the client's own limits is built.
    let (mut target, mut fields) = (limits.target_bytes, limits.document_bytes);
    let mut form = limits.body_bytes;
    for (location, name, value, origin) in &native.parameters {
        let name: &str = name;
        if control.is_cancelled() {
            return Err(InvocationError::cancelled().into());
        }
        if let Some(why) = profile.unavailable(location, name) {
            return Err(refused_because(
                "parameter-unsendable",
                message!(
                    "The {} parameter {:?} cannot be sent: {}.",
                    Message::word(location),
                    name,
                    Message::from(why)
                ),
                origin.remedy(location, name),
            ));
        }
        if !profile.declares(location, name) {
            return Err(refused_because(
                "parameter-undeclared",
                message!(
                    "The operation declares no {} parameter {:?}{} (OA31-053).",
                    Message::word(location),
                    name,
                    declared_names(profile, location)
                ),
                origin.remedy(location, name),
            ));
        }
        if *location == "header" && !headers.insert(name.to_ascii_lowercase()) {
            return Err(refused_because(
                "header-parameter-repeated",
                message!(
                    "The request gives the header parameter {:?} twice, ignoring case (OA31-053).",
                    profile.declared_name(location, &name.to_ascii_lowercase())
                ),
                origin.remedy(location, name),
            ));
        }
        // Header names compare ignoring ASCII case; a value for a header or cookie parameter
        // whose field or pair cannot be sent is refused. A cookie parameter is one pair, so
        // it carries one scalar.
        let compared = if *location == "header" {
            Cow::Owned(name.to_ascii_lowercase())
        } else {
            Cow::Borrowed(name)
        };
        let slot = (*location, compared.to_string());
        let content = profile.content.get(&slot).copied();
        let unsent = profile.unsendable.get(&slot);
        let owned = unsent.is_some_and(|why| why.rule == "OA31-104");
        let swagger = profile.kind == Kind::Swagger20;
        if owned && !swagger && value.kind() == JsonKind::Null {
            continue;
        }
        // No Swagger 2.0 value is undefined: a null, an object, and an array for a parameter
        // whose `type` is not `array` cannot be sent (OA20-023).
        let array = profile.swagger_arrays.get(&slot);
        let scalar = |kind| {
            matches!(
                kind,
                JsonKind::String | JsonKind::Number | JsonKind::Boolean
            )
        };
        if swagger && unsent.is_none() && array.is_none() && !scalar(value.kind()) {
            let remedy = origin.remedy(location, name);
            return Err(value_problem(location, name, SWAGGER_SCALAR.into(), remedy));
        }
        if let Some(array) = array
            && unsent.is_none()
            && !swagger_shape(*value, array, control)?
        {
            let why = if array.items.is_some() {
                SWAGGER_NESTED
            } else {
                SWAGGER_ITEMS
            };
            let remedy = origin.remedy(location, name);
            return Err(value_problem(location, name, why.into(), remedy));
        }
        // OA31-061 defines undefined values only for the style branch.
        if *location != "querystring"
            && content.is_none()
            && !owned
            && !swagger
            && unsent != Some(&crate::analysis::UNSENT_MISSING_DESCRIPTION)
            && undefined(*value, profile.query_styles.get(name))
        {
            if value.kind() == JsonKind::Object {
                values
                    .entry((*location, compared))
                    .or_insert(Presence::EmptyObject);
            }
            continue;
        }
        if let Some(unsent) = unsent {
            let mut message = message!(
                "The {} parameter {:?} cannot be sent: {}.",
                Message::word(location),
                profile.declared_name(location, &compared),
                Message::from(unsent.why)
            );
            let repair = profile
                .parameter_repairs
                .get(&slot)
                .filter(|_| !matches!(origin, ParameterInput::Constant));
            let remedy = match repair {
                _ if *unsent == crate::analysis::UNSENT_DEEP_OBJECT => {
                    origin.remedy(location, name)
                }
                Some(pointer) => Remedy::description(pointer.clone()),
                None => {
                    message.push_str(" Leave it out of the request.");
                    origin.remedy(location, name).stated()
                }
            };
            return Err(crate::stop::classified(
                "parameter-unsendable",
                message,
                unsent.class,
                remedy,
            ));
        }
        let file = *location == FORM_DATA && profile.form.as_ref().is_some_and(|f| f.file(name));
        if matches!(*location, "query" | FORM_DATA)
            && !file
            && let Some(why) = empty_pair(
                *value,
                array,
                profile.empty_refused.contains(&slot),
                origin,
                location,
                name,
            )
        {
            return Err(value_problem(
                location,
                name,
                why,
                origin.remedy(location, name),
            ));
        }
        // A form is content, which the adapter writes ([`crate::form::swagger`]). A file's
        // value is judged there.
        if *location == FORM_DATA {
            values.insert((*location, compared), Presence::Defined);
            let why = if !decodes(*value) {
                Err(SURROGATE.into())
            } else if let Some(array) = array {
                let limit = ("limits.body_bytes", limits.body_bytes);
                collected(*value, array, location, name, limits, &mut form, limit).map(drop)
            } else if !file && scalar_text(*value, limits.number_conversion_chars).is_none() {
                Err(numeral(limits))
            } else {
                Ok(())
            };
            why.map_err(|why| value_problem(location, name, why, origin.remedy(location, name)))?;
            continue;
        }
        let form_cookie =
            *location == "cookie" && content.is_none() && !profile.raw_cookies.contains(name);
        let sole_item = form_cookie
            .then(|| value.elements())
            .flatten()
            .and_then(|items| {
                let mut items = items.filter(|item| item.kind() != JsonKind::Null);
                let first = items.next()?;
                items.next().is_none().then_some(first)
            })
            .filter(|item| {
                matches!(
                    item.kind(),
                    JsonKind::Number | JsonKind::String | JsonKind::Boolean
                )
            });
        let value = sole_item.as_ref().unwrap_or(value);
        if form_cookie && matches!(value.kind(), JsonKind::Array | JsonKind::Object) {
            return Err(refused_because(
                "parameter-unsendable",
                message!(
                    "The cookie parameter {:?} holds an array or object, which does not make one cookie pair under its name (OA31-072).",
                    name
                ),
                origin.remedy(location, name),
            ));
        }
        let slot = values
            .entry((*location, compared))
            .insert_entry(Presence::Defined);
        let declared = profile.declared_name(location, &slot.key().1);
        let parameter_location =
            ParameterLocation::parse(location).expect("a native parameter location");
        let budget = if matches!(*location, "path" | "query" | "querystring") {
            &mut target
        } else {
            &mut fields
        };
        let problem = |mut why: ValueProblem, check_encoding: bool| {
            let mut remedy = origin.remedy(location, name);
            if profile
                .shared_keys
                .contains_key(&(*location, slot.key().1.to_string()))
            {
                why.message = "the supplied value cannot be serialized for this parameter".into();
                why.remedy = None;
            } else if check_encoding {
                remedy = remedy.encoded_query();
            }
            value_problem(location, declared, why, remedy)
        };
        let unsendable = |why| problem(why, false);
        if !decodes(*value) {
            return Err(unsendable(SURROGATE.into()));
        }
        let limit = if matches!(*location, "path" | "query" | "querystring") {
            ("limits.target_bytes", limits.target_bytes)
        } else {
            ("limits.document_bytes", limits.document_bytes)
        };
        if let Some(Some(content)) = content {
            let written = representation(
                *value,
                content.representation,
                location,
                profile.kind,
                limits,
                budget,
                limit,
            )
            .map_err(unsendable)?;
            let given = if encoded && *location == "querystring" {
                let bad_encoding = |why| problem(why, true);
                Given::Encoded(encoded_query(written.octets()).map_err(bad_encoding)?)
            } else if content.written {
                let value = written
                    .json()
                    .and_then(|text| client_value(&text, limits))
                    .map_err(unsendable)?;
                place_value(parameter_location, name, Given::Value(&value));
                continue;
            } else {
                Given::Content(written.into_octets())
            };
            place_value(parameter_location, name, given);
            continue;
        }
        if *location == "querystring" && value.kind() != JsonKind::Object {
            return Err(unsendable(
                "a whole query takes a form object (OA32-014)".into(),
            ));
        }
        if *location == "querystring" {
            if let Some(query) = &profile.whole_query
                && let Some((member, why)) = crate::form::deep_object_member(*value, query.view())
            {
                return Err(crate::stop::classified(
                    "body-unsendable",
                    message!(
                        "The form member {:?} cannot be sent: {}.",
                        member,
                        why.message
                    ),
                    crate::RefusalClass::CannotBeSent,
                    origin
                        .remedy(location, name)
                        .member(&pointer_token(&member)),
                ));
            }
            let value = crate::form::canonical_field(*value, limits).map_err(unsendable)?;
            place_value(parameter_location, name, Given::Value(&value));
            continue;
        }
        // 3.1 leaves a scalar or array under `deepObject` undefined, which OA31-059 fills in.
        // 3.2's style table admits an object alone.
        if *location == "query"
            && profile.kind == Kind::OpenApi32
            && value.kind() != JsonKind::Object
            && let Some(style) = profile.query_styles.get(name)
            && style.style == QueryKind::DeepObject
            && !undefined(*value, Some(style))
        {
            return Err(unsendable(wrong_kind(
                *value,
                origin,
                name,
                "deepObject takes an object (OA32-031)",
            )));
        }
        if *location == "cookie" && profile.raw_cookies.contains(name)
            || *location == "query"
                && profile.query_formats.contains_key(name)
                && profile.query_styles.get(name).is_none_or(|style| {
                    query_accepts_kind(style.style, value.kind())
                        && (value.elements().into_iter().flatten().any(|v| {
                            matches!(
                                v.kind(),
                                JsonKind::Array | JsonKind::Object | JsonKind::Null
                            )
                        }) || value.members().into_iter().flatten().any(|v| {
                            matches!(
                                v.value.kind(),
                                JsonKind::Array | JsonKind::Object | JsonKind::Null
                            )
                        }))
                })
        {
            let value = client_value(&value.text(), limits).map_err(unsendable)?;
            place_value(parameter_location, name, Given::Value(&value));
            continue;
        }
        // A `simple` path expansion that is empty names another resource, also where it is only a
        // part of its segment.
        if *location == "path"
            && let Some(path) = profile.path_styles.get(name)
            && path.style == Style::Simple
            && (value.as_str().as_deref() == Some("")
                || value.elements().is_some_and(|items| {
                    let mut items = items.filter(|i| i.kind() != JsonKind::Null);
                    items.next().and_then(|i| i.as_str()).as_deref() == Some("")
                        && items.next().is_none()
                })
                || array.is_some() && empty_item(*value))
        {
            return Err(refused_because(
                "path-segment-empty",
                message!(
                    "The path parameter {:?} expands to {}, which names another resource (OA31-068).",
                    name,
                    Message::from(if path.segment {
                        "an empty segment"
                    } else {
                        "nothing"
                    })
                ),
                origin.remedy(location, name),
            ));
        }
        if let Some(array) = array {
            let value = collected(*value, array, location, name, limits, budget, limit)
                .and_then(|text| client_value(&text, limits))
                .map_err(unsendable)?;
            place_value(parameter_location, name, Given::Value(&value));
            continue;
        }
        // A query value holding its style's delimiter cannot be sent, and under
        // `allowReserved` its values keep the characters OA31-066 encodes encoded.
        let query = if *location == "query" {
            profile.query_styles.get(name).copied()
        } else {
            None
        };
        if let Some(query) = query
            && let Some(why) = query_problem(*value, query, origin, name)
        {
            return Err(unsendable(why));
        }
        let value = canonical(*value, location, query, limits, budget, limit)
            .and_then(|text| client_value(&text, limits))
            .map_err(unsendable)?;
        place_value(parameter_location, name, Given::Value(&value));
    }
    Ok((values, totals))
}

/// The parameters the target declares in `location`, as a refusal of an undeclared one
/// lists them.
fn declared_names(profile: &Profile, location: &str) -> Message {
    let declared = profile.parameters.get(location);
    let names = declared.into_iter().flat_map(|names| names.keys());
    let names = Message::list(names.map(|name| profile.declared_name(location, name)));
    if names.is_empty() {
        names
    } else {
        message!(", only {}", names)
    }
}

pub(crate) fn value_problem(
    location: &str,
    name: &str,
    why: ValueProblem,
    mut remedy: Remedy,
) -> Stop {
    if let Some(setting) = why.limit {
        remedy = Remedy::implementation_limit(setting);
    } else if let Some(action) = why.remedy.as_deref() {
        remedy = if action.target().is_empty() && action.is_stated() {
            remedy.stated()
        } else {
            action.clone()
        };
    }
    crate::stop::classified(
        "parameter-value-unsendable",
        message!(
            "The {} parameter {:?} holds a value that cannot be sent: {}.",
            Message::word(location),
            name,
            why.message
        ),
        why.class,
        remedy,
    )
}
/// Why an item or member value under a style cannot be sent.
const NESTED: &str = "an item is an array or object that its style cannot write (OA31-059)";
/// Why a header item or member holding a delimiter cannot be sent.
const HEADER_DELIMITER: &str =
    "an item or member holds , or =, which delimit the header's value (OA31-067)";
/// Why a header value that is not a field value cannot be sent.
pub(crate) const FIELD_VALUE: &str =
    "it holds a character a header cannot carry, or begins or ends with space or tab (OA31-071)";
/// Why JSON text within `limit` was not written.
pub(crate) fn unwritten(
    stopped: crate::form::Unwritten,
    limits: &Limits,
    limit: (&'static str, usize),
) -> ValueProblem {
    match stopped {
        crate::form::Unwritten::Depth => ValueProblem::limited(
            "limits.depth",
            message!(
                "its JSON representation is deeper than limits.depth, {}",
                limits.depth
            ),
        ),
        crate::form::Unwritten::Length => crate::content::past(limit.0, limit.1),
        crate::form::Unwritten::Numeral => numeral(limits),
        crate::form::Unwritten::Undecoded => SURROGATE.into(),
    }
}
/// Why a number whose numeral is too long cannot be sent.
pub(crate) fn numeral(limits: &Limits) -> ValueProblem {
    ValueProblem::limited(
        "limits.number_conversion_chars",
        message!(
            "a number's numeral is longer than limits.number_conversion_chars, {}",
            limits.number_conversion_chars
        ),
    )
}
/// Why a value past `limit` cannot be sent.
/// The exact value the client takes for a parameter's JSON text, or why it does not take
/// it: JSON deeper or larger than its limits.
pub(super) fn client_value(text: &str, limits: &Limits) -> Result<Value, ValueProblem> {
    Value::parse(text.as_bytes(), limits.clone())
        .map_err(|cause| ValueProblem::json_limit(&cause, limits))
}
fn query_accepts_kind(style: QueryKind, kind: JsonKind) -> bool {
    matches!(style, QueryKind::DeepObject | QueryKind::Form)
        || matches!(kind, JsonKind::Object | JsonKind::Array)
}

/// A scalar's text under a style: a string's characters, a boolean, or a number's canonical
/// numeral within the client's numeral limit. `None` for anything else.
pub(super) fn scalar_text(value: JsonRef<'_>, chars: usize) -> Option<Cow<'_, str>> {
    match value.kind() {
        JsonKind::String => value.as_str(),
        JsonKind::Boolean => value
            .as_bool()
            .map(|flag| Cow::Borrowed(if flag { "true" } else { "false" })),
        JsonKind::Number => value.as_number()?.canonical_text(chars),
        _ => None,
    }
}

/// Why a query value of this JSON type cannot be sent, with what its style `needs`.
fn wrong_kind(
    value: JsonRef<'_>,
    origin: &ParameterInput<'_>,
    name: &str,
    needs: &'static str,
) -> ValueProblem {
    ValueProblem::from(message!(
        "{}{:?} is {}, and {}",
        Message::from(if matches!(origin, ParameterInput::Constant) {
            "the binding's constant at "
        } else {
            "the value at "
        }),
        origin.pointer("query", name),
        Message::from(kind_name(value.kind())),
        Message::from(needs)
    ))
}

/// A JSON type as a refusal names a value of it.
pub(super) fn kind_name(kind: JsonKind) -> &'static str {
    match kind {
        JsonKind::Array => "an array",
        JsonKind::Object => "an object",
        JsonKind::Number => "a number",
        JsonKind::Boolean => "a boolean",
        JsonKind::String => "a string",
        JsonKind::Null => "null",
    }
}

/// Why a query value cannot be sent under its style before the client writes it. A
/// `spaceDelimited` or `pipeDelimited` scalar has no row in OAS's style table and cannot be.
/// A `deepObject` scalar has none either, but the kinds up to 3.1 send it as one pair
/// (OA31-059), and 3.2 refuses it first (OA32-031). Nor can
/// data whose written form holds the written form of its style's delimiter (OA31-067).
/// So under `spaceDelimited` and `pipeDelimited` a name or value holding a space or `|`,
/// which encode to the delimiter's `%20` or `%7C`, cannot be sent, nor, under
/// `allowReserved`, a value holding that triple, which passes unencoded; nor a `deepObject`
/// member name holding `[` or `]`; nor, under `allowReserved`, a value in a `form`
/// collection that is not exploded holding a `,`, which passes as the delimiter does. A
/// name is always percent-encoded, so its triples and commas are data. Numbers and booleans
/// hold none of these.
fn query_problem(
    value: JsonRef<'_>,
    query: QueryStyle,
    origin: &ParameterInput<'_>,
    name: &str,
) -> Option<ValueProblem> {
    let style = match query.style {
        QueryKind::SpaceDelimited => "spaceDelimited",
        QueryKind::PipeDelimited => "pipeDelimited",
        QueryKind::DeepObject => "deepObject",
        QueryKind::Form => "form",
    };
    if !query_accepts_kind(query.style, value.kind()) {
        let needs = match query.style {
            QueryKind::SpaceDelimited => "spaceDelimited takes an array or object (OA31-059)",
            _ => "pipeDelimited takes an array or object (OA31-059)",
        };
        return Some(wrong_kind(value, origin, name, needs));
    }
    let triple = |text: &str, hex: &[u8]| {
        text.as_bytes()
            .windows(3)
            .any(|w| w[0] == b'%' && w[1..].eq_ignore_ascii_case(hex))
    };
    let delimiter = |text: &str, key: bool| match query.style {
        QueryKind::SpaceDelimited if text.contains(' ') => Some("a space"),
        QueryKind::SpaceDelimited if !key && query.reserved && triple(text, b"20") => {
            Some("%20 under allowReserved")
        }
        QueryKind::PipeDelimited if text.contains('|') => Some("|"),
        QueryKind::PipeDelimited if !key && query.reserved && triple(text, b"7C") => {
            Some("%7C under allowReserved")
        }
        QueryKind::DeepObject if key && text.contains('[') => Some("["),
        QueryKind::DeepObject if key && text.contains(']') => Some("]"),
        QueryKind::Form if !key && query.reserved && !query.explode && text.contains(',') => {
            Some("a comma under allowReserved")
        }
        _ => None,
    };
    let issue = |token: &str, key, delimiter: &'static str| {
        let lead = match (key, value.kind(), origin) {
            (true, _, ParameterInput::Constant) => "the member name in the binding's constant at ",
            (false, JsonKind::Object, ParameterInput::Constant) => {
                "the member in the binding's constant at "
            }
            (false, _, ParameterInput::Constant) => "the item in the binding's constant at ",
            (true, _, _) => "the member name at ",
            (false, JsonKind::Object, _) => "the member at ",
            (false, _, _) => "the item at ",
        };
        ValueProblem::from(message!(
            "{}{:?} holds {}, which reads as a delimiter of {} (OA31-067)",
            Message::from(lead),
            format!("{}/{}", origin.pointer("query", name), pointer_token(token)),
            Message::from(delimiter),
            Message::from(style)
        ))
    };
    if let Some(items) = value.elements() {
        items.enumerate().find_map(|(i, item)| {
            let reason = delimiter(&item.as_str()?, false)?;
            Some(issue(&i.to_string(), false, reason))
        })
    } else {
        value
            .members()?
            .filter(|member| {
                query.style == QueryKind::DeepObject || member.value.kind() != JsonKind::Null
            })
            .find_map(|member| {
                let name = member.name.as_str()?;
                if let Some(problem) = delimiter(&name, true) {
                    Some(issue(&name, true, problem))
                } else {
                    Some(issue(
                        &name,
                        false,
                        delimiter(&member.value.as_str()?, false)?,
                    ))
                }
            })
    }
}

/// Whether a JSON value is the empty string.
fn empty_string(value: JsonRef<'_>) -> bool {
    value.kind() == JsonKind::String && value.as_str().is_some_and(|text| text.is_empty())
}

/// Whether a Swagger 2.0 array, or an item of one, has the empty string as its text at whatever
/// depth it holds nothing else (OA20-024).
fn empty_item(item: JsonRef<'_>) -> bool {
    let mut items = item.elements().into_iter().flatten();
    empty_string(item)
        || item.kind() == JsonKind::Array
            && items.next().is_none_or(empty_item)
            && items.next().is_none()
}

/// Why a Swagger 2.0 query or form value cannot be sent when it writes a pair with an empty value and
/// its declaration does not set `allowEmptyValue: true`, that is `refused` (OA20-024). A
/// scalar declaration writes one pair, which is empty for the empty string. The client
/// refuses an array or object given to one, so only the value itself is checked here. Under
/// `multi` each item is its own pair, so any empty item counts, and `[]` writes nothing that
/// would tell it from absence, so it cannot be sent either way. Other formats join the items
/// into one pair, which is empty for `[]` and when its sole item is. A null writes no pair,
/// and a string holding any character, a space included, is not empty. `None` when the value
/// can be sent.
fn empty_pair(
    value: JsonRef<'_>,
    array: Option<&SwaggerArray>,
    refused: bool,
    origin: &ParameterInput<'_>,
    location: &str,
    name: &str,
) -> Option<ValueProblem> {
    let constant = matches!(origin, ParameterInput::Constant);
    // One value for an array parameter writes one pair, as for any other.
    let array = array.filter(|_| value.kind() == JsonKind::Array);
    if array.is_some_and(|array| array.delimiter.is_none()) && value.elements()?.next().is_none() {
        return Some(ValueProblem::from(message!(
            "{}{:?} is an empty array, which collectionFormat multi cannot tell from an absent parameter (OA20-024). To leave the parameter out, supply no value for it",
            Message::from(if constant {
                "the binding's constant at "
            } else {
                "the value at "
            }),
            origin.pointer(location, name)
        )));
    }
    if !refused {
        return None;
    }
    let mut held = "an empty string";
    let mut item = None;
    if let Some(array) = array {
        let count = value.elements()?.count();
        if count == 0 {
            held = "an empty array, which is one empty value";
        } else if array.delimiter.is_none() || count == 1 {
            let index = value.elements()?.position(empty_item)?;
            if (value.elements()?.nth(index)).is_some_and(|item| item.kind() == JsonKind::Array) {
                held = "an array whose text is empty";
            }
            item = Some(index);
        } else {
            return None;
        }
    }
    let (lead, token) = match item {
        Some(index) if constant => (
            "the item in the binding's constant at ",
            format!("/{index}"),
        ),
        Some(index) => ("the item at ", format!("/{index}")),
        None if array.is_none() && !empty_string(value) => return None,
        None if constant => ("the binding's constant at ", String::new()),
        None => ("the value at ", String::new()),
    };
    Some(ValueProblem::from(message!(
        "{}{:?} is {}, which its declaration admits only with allowEmptyValue: true (Swagger 2.0 §6.4.9)",
        Message::from(lead),
        format!("{}{token}", origin.pointer(location, name)),
        Message::from(held)
    )))
}

/// A string value under `allowReserved` with the reserved characters OA31-066 keeps encoded
/// already percent-encoded: `#`, `&`, `+`, `=`, `[` and `]`, so a value never introduces a
/// pair or a fragment, and `'`, which the URL Standard's parser would encode. The client
/// then passes reserved characters and valid triples as they are, these among them. `None`
/// when the value holds none of them.
fn reserved_escaped(text: &str) -> Option<String> {
    const KEPT: &[u8] = b"#&+=[]'";
    if !text.bytes().any(|b| KEPT.contains(&b)) {
        return None;
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '#' => out.push_str("%23"),
            '&' => out.push_str("%26"),
            '+' => out.push_str("%2B"),
            '=' => out.push_str("%3D"),
            '[' => out.push_str("%5B"),
            ']' => out.push_str("%5D"),
            '\'' => out.push_str("%27"),
            c => out.push(c),
        }
    }
    Some(out)
}

/// A parameter value as the client serializes it under a style: a scalar, an array of
/// scalars, or an object of scalars with its members in ascending order of their names'
/// UTF-16 code units. A number is the canonical decimal numeral of its exact value, within
/// the client's numeral limit. With `reserved`, each string item, member value or scalar is
/// first escaped as [`reserved_escaped`] says; member names never are. `Err` with why the
/// value cannot be sent: an item or member value that is an array, an object or null, which
/// OAS leaves undefined (OA31-059); in a header, an item or member holding `,` or `=`, which
/// the recipient could not tell from the delimiters (OA31-067), or a field value the header
/// could not carry (OA31-071); a numeral past the client's limit. Each scalar's characters
/// are charged against `budget` before the text grows: past it, the value passes `limit`,
/// the setting and bound the budget stands for.
fn canonical<'v>(
    value: JsonRef<'v>,
    location: &str,
    query: Option<QueryStyle>,
    limits: &Limits,
    budget: &mut usize,
    limit: (&'static str, usize),
) -> Result<String, ValueProblem> {
    let deep = query.is_some_and(QueryStyle::keeps_nulls);
    let reserved = query.is_some_and(|q| q.reserved);
    let chars = limits.number_conversion_chars;
    let header = location == "header";
    let delimited = |text: &str| header && text.contains([',', '=']);
    let mut charge = |text: &str| -> Result<(), ValueProblem> {
        *budget = budget
            .checked_sub(text.len())
            .ok_or_else(|| crate::content::past(limit.0, limit.1))?;
        Ok(())
    };
    let mut pieces = Vec::new();
    let mut append = |out: &mut String,
                      value: JsonRef<'v>,
                      member: Option<Cow<'v, str>>|
     -> Result<(), ValueProblem> {
        let nested = |message: Message| {
            if location == "query" {
                ValueProblem::from(message)
            } else {
                ValueProblem::excluded(message)
            }
        };
        let scalar = scalar_text(value, chars).ok_or_else(|| match value.kind() {
            JsonKind::Number => numeral(limits),
            JsonKind::String => SURROGATE.into(),
            _ => match member.as_deref() {
                Some(name) => nested(message!(
                    "the object member {:?} cannot be written in its style (OA31-059)",
                    name
                )),
                None => nested(NESTED.into()),
            },
        })?;
        if let Some(name) = member {
            charge(&name)?;
            if header {
                pieces.push(name);
            }
        }
        if value.kind() != JsonKind::String {
            charge(&scalar)?;
            out.push_str(&scalar);
        } else if let Some(escaped) = reserved.then(|| reserved_escaped(&scalar)).flatten() {
            charge(&escaped)?;
            out.push_str(&serde_json_compat::to_string(&escaped).map_err(|_| SURROGATE)?);
        } else {
            charge(&scalar)?;
            out.push_str(&value.text());
        }
        if header {
            pieces.push(scalar);
        }
        Ok(())
    };
    let mut text = String::new();
    match value.kind() {
        JsonKind::Array => {
            text.push('[');
            for (i, item) in value
                .elements()
                .into_iter()
                .flatten()
                .filter(|item| deep || item.kind() != JsonKind::Null)
                .enumerate()
            {
                if i > 0 {
                    text.push(',');
                }
                if item.as_str().as_deref().is_some_and(delimited) {
                    return Err(HEADER_DELIMITER.into());
                }
                append(&mut text, item, None)?;
            }
            text.push(']');
        }
        JsonKind::Object => {
            let mut members: Vec<_> = value
                .members()
                .into_iter()
                .flatten()
                .filter(|member| deep || member.value.kind() != JsonKind::Null)
                .collect();
            for member in &members {
                let name = member.name.as_str().ok_or(SURROGATE)?;
                if delimited(&name) || member.value.as_str().as_deref().is_some_and(delimited) {
                    return Err(HEADER_DELIMITER.into());
                }
            }
            members.sort_by(|a, b| {
                let (a, b) = (a.name.as_str(), b.name.as_str());
                let (a, b) = (a.unwrap_or_default(), b.unwrap_or_default());
                a.encode_utf16().cmp(b.encode_utf16())
            });
            text.push('{');
            for (i, member) in members.iter().enumerate() {
                if i > 0 {
                    text.push(',');
                }
                text.push_str(&member.name.text());
                text.push(':');
                let name = member.name.as_str().unwrap_or_default();
                append(&mut text, member.value, Some(name))?;
            }
            text.push('}');
        }
        _ => append(&mut text, value, None)?,
    }
    if header && !ascii_field_value(pieces.join(",").as_bytes()) {
        return Err(FIELD_VALUE.into());
    }
    Ok(text)
}

/// Why a null, array or object cannot be sent for a Swagger 2.0 parameter declaring no array.
const SWAGGER_SCALAR: &str = "a Swagger 2.0 parameter that declares no array needs a string, number or boolean value, and is left out by giving it no value";
/// Why a value for a Swagger 2.0 array parameter is neither a scalar nor an array of them, all
/// it can write.
const SWAGGER_ITEMS: &str = "a Swagger 2.0 array parameter needs an array of string, number or boolean values, or one such value";

/// [`SWAGGER_ITEMS`] for a parameter whose items are declared to be arrays.
const SWAGGER_NESTED: &str = "a Swagger 2.0 array parameter needs an array of string, number or boolean values, or one such value, and an array inside it only where its declaration has one";

/// The items of a Swagger 2.0 array parameter's value: a value that is no array is one item,
/// whatever the declared `type` (OA20-023).
fn swagger_items(value: JsonRef<'_>) -> impl Iterator<Item = JsonRef<'_>> {
    let one = (value.kind() != JsonKind::Array).then_some(value);
    (value.elements().into_iter().flatten()).chain(one)
}

/// Whether every item of `value` is a string, number or boolean, or an array where `array`
/// declares one.
fn swagger_shape(
    value: JsonRef<'_>,
    array: &SwaggerArray,
    control: &dyn WorkControl,
) -> Result<bool, InvocationError> {
    for item in swagger_items(value) {
        if control.is_cancelled() {
            return Err(InvocationError::cancelled());
        }
        let fits = match (item.kind(), &array.items) {
            (JsonKind::String | JsonKind::Number | JsonKind::Boolean, _) => true,
            (JsonKind::Array, Some(items)) => swagger_shape(item, items, control)?,
            _ => false,
        };
        if !fits {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The text of an item under the format of its declaration, an array joined by its own.
/// `None` for a number past the limit, since [`collected`] has admitted the value.
fn swagger_text<'a>(
    item: JsonRef<'a>,
    array: Option<&SwaggerArray>,
    limits: &Limits,
) -> Option<Cow<'a, str>> {
    let Some(array) = array.filter(|_| item.kind() == JsonKind::Array) else {
        return scalar_text(item, limits.number_conversion_chars);
    };
    let texts = swagger_items(item)
        .map(|item| swagger_text(item, array.items.as_deref(), limits))
        .collect::<Option<Vec<_>>>()?;
    let mut delimiter = [0; 4];
    let delimiter = array.delimiter.map(|d| &*d.encode_utf8(&mut delimiter));
    Some(Cow::Owned(texts.join(delimiter.unwrap_or_default())))
}

/// A Swagger 2.0 array parameter's value as the JSON array the client writes under `array`:
/// the client percent-encodes each item once, outside a header, and puts the delimiter
/// between items, for an array inside it the one of its own declaration. An empty joined array
/// is one empty value (OA20-024). A number is the
/// canonical numeral of its exact value, as in [`canonical`]. An item holding the delimiter
/// of its array or of one around it cannot be sent, since the recipient would read two items
/// (OA20-025), nor can a
/// header whose joined items are no field value. Each item, and each delimiter or repeated
/// name, is charged against `budget` before the text grows.
fn collected(
    value: JsonRef<'_>,
    array: &SwaggerArray,
    location: &str,
    name: &str,
    limits: &Limits,
    budget: &mut usize,
    limit: (&'static str, usize),
) -> Result<String, ValueProblem> {
    let mut collecting = Collecting {
        limits,
        charge: &mut |bytes| {
            *budget = budget
                .checked_sub(bytes)
                .ok_or_else(|| crate::content::past(limit.0, limit.1))?;
            Ok(())
        },
        // The name and `=` of each pair.
        pair: name.len().saturating_add(1),
        around: Vec::new(),
        at: String::new(),
        text: String::new(),
        joined: String::new(),
    };
    collecting.array(value, array)?;
    if location == "header" && !ascii_field_value(collecting.joined.as_bytes()) {
        return Err(FIELD_VALUE.into());
    }
    Ok(collecting.text)
}

/// What [`collected`] has written of a value.
struct Collecting<'c> {
    limits: &'c Limits,
    charge: &'c mut dyn FnMut(usize) -> Result<(), ValueProblem>,
    pair: usize,
    /// The arrays around an item, the outermost first.
    around: Vec<&'c SwaggerArray>,
    /// The item's position in the value, as a JSON Pointer names it, without the first `/`.
    at: String,
    /// The JSON the client takes.
    text: String,
    /// The text without percent-encoding.
    joined: String,
}
impl<'c> Collecting<'c> {
    fn array(&mut self, value: JsonRef<'_>, array: &'c SwaggerArray) -> Result<(), ValueProblem> {
        self.around.push(array);
        self.text.push('[');
        let parent = self.at.len();
        let mut empty = true;
        for (index, item) in swagger_items(value).enumerate() {
            if parent > 0 {
                self.at.push('/');
            }
            self.at.push_str(&index.to_string());
            if index > 0 {
                self.text.push(',');
            }
            match array.delimiter {
                None => (self.charge)(self.pair)?,
                Some(delimiter) if index > 0 => {
                    (self.charge)(delimiter.len_utf8())?;
                    self.joined.push(delimiter);
                }
                Some(_) => {}
            }
            self.item(item, array.items.as_deref())?;
            self.at.truncate(parent);
            empty = false;
        }
        if empty {
            self.text.push_str(r#""""#);
        }
        self.text.push(']');
        self.around.pop();
        Ok(())
    }

    fn item(
        &mut self,
        item: JsonRef<'_>,
        array: Option<&'c SwaggerArray>,
    ) -> Result<(), ValueProblem> {
        if let Some(array) = array.filter(|_| item.kind() == JsonKind::Array) {
            let start = self.joined.len();
            self.array(item, array)?;
            // Its items hold no separator of an array around it, so only its own can be one.
            let joined = &self.joined[start..];
            return match self.around.iter().find(|a| a.holds_separator(joined)) {
                Some(around) => Err(self.divided(around)),
                None => Ok(()),
            };
        }
        let scalar = scalar_text(item, self.limits.number_conversion_chars).ok_or_else(|| {
            match item.kind() {
                JsonKind::Number => numeral(self.limits),
                JsonKind::String => SURROGATE.into(),
                _ => SWAGGER_ITEMS.into(),
            }
        })?;
        if let Some(around) = self
            .around
            .iter()
            .rev()
            .find(|a| a.holds_separator(&scalar))
        {
            return Err(self.divided(around));
        }
        (self.charge)(scalar.len())?;
        self.joined.push_str(&scalar);
        if item.kind() == JsonKind::String {
            self.text.push_str(&item.text());
        } else {
            self.text.push_str(&scalar);
        }
        Ok(())
    }

    /// Why the current item cannot be sent: its text holds what `around` writes between items.
    fn divided(&self, around: &SwaggerArray) -> ValueProblem {
        message!(
            "its item {} holds {}, which collectionFormat {} writes between items (OA20-025)",
            &self.at,
            Message::from(match around.delimiter {
                Some(' ') => "a space",
                Some('\t') => "a tab",
                Some('|') => "a pipe",
                _ => "a comma",
            }),
            Message::from(around.format)
        )
        .into()
    }
}

/// Whether a header parameter's value can be sent: visible US-ASCII characters, space and
/// tab, not beginning or ending with space or tab (RFC 9110 section 5.5, without obs-text).
pub(crate) fn ascii_field_value(value: &[u8]) -> bool {
    value
        .iter()
        .all(|&b| b == b'\t' || (0x20..=0x7E).contains(&b))
        && !value.first().is_some_and(|b| b" \t".contains(b))
        && !value.last().is_some_and(|b| b" \t".contains(b))
}

/// A `content` parameter's representation.
enum Written<'v> {
    /// Compact JSON text, which the client takes and writes as it is.
    Json(String),
    Text(Cow<'v, str>),
    Octets(Vec<u8>),
}
impl Written<'_> {
    fn octets(&self) -> &[u8] {
        match self {
            Self::Json(text) => text.as_bytes(),
            Self::Text(text) => text.as_bytes(),
            Self::Octets(octets) => octets,
        }
    }
    fn into_octets(self) -> Vec<u8> {
        match self {
            Self::Json(text) => text.into_bytes(),
            Self::Text(text) => text.into_owned().into_bytes(),
            Self::Octets(octets) => octets,
        }
    }
    /// The JSON text of the value from which the client writes this representation itself.
    fn json(self) -> Result<String, ValueProblem> {
        match self {
            Self::Json(text) => Ok(text),
            Self::Text(text) => serde_json_compat::to_string(&*text).map_err(|_| SURROGATE.into()),
            Self::Octets(_) => unreachable!("the client writes no octets itself"),
        }
    }
}

/// A `content` parameter's representation. `Err` with why it cannot be sent: an array or
/// object under text (OA31-063), a non-ASCII string under text without `charset=utf-8` in a
/// header or cookie (OA31-074; in a path or query, text with no `charset` is sent as UTF-8,
/// which the URL carries percent-encoded, ruling R3-7), a path representation that is empty,
/// `.` or `..` (OA31-068), a header representation that is not a field value a header
/// parameter can carry (OA31-071), and a cookie representation that is not cookie-octets
/// (OA31-072). In a query, a line break in text is first made CR LF, as a media-branch form
/// value's is (OA31-081), but not under 3.2, which sends it as given (OA32-018). The
/// representation is charged against `budget`, standing for `limit`, and is never written past
/// it nor past the client's depth. The client percent-encodes it once in a path or whole query,
/// form-serializes it in a query and sends it as it is in a header or cookie.
fn representation<'v>(
    value: JsonRef<'v>,
    content: Representation,
    location: &str,
    kind: Kind,
    limits: &Limits,
    budget: &mut usize,
    limit: (&'static str, usize),
) -> Result<Written<'v>, ValueProblem> {
    let chars = limits.number_conversion_chars;
    let written = match content {
        Representation::Linkset => {
            Written::Text(Cow::Owned(crate::linkset::write(value, *budget, limit)?))
        }
        Representation::Json => Written::Json(
            crate::form::compact(value, chars, limits.depth, *budget)
                .map_err(|stopped| unwritten(stopped, limits, limit))?,
        ),
        Representation::Sequence { framing, charset } => Written::Text(Cow::Owned(
            crate::sequence::write(value, framing, charset, limits, *budget, limit)?,
        )),
        Representation::Text { charset } => {
            let text = scalar_text(value, chars).ok_or_else(|| match value.kind() {
                JsonKind::Number => numeral(limits),
                JsonKind::String => SURROGATE.into(),
                _ => "its content media type is text, which takes a string, number or boolean (OA31-063)"
                    .into(),
            })?;
            let field = matches!(location, "header" | "cookie");
            if let Some(why) = crate::content::charset(charset, text.is_ascii(), !field) {
                return Err(why);
            }
            let breaks = location == "query" && kind != Kind::OpenApi32;
            Written::Text(if breaks {
                crate::form::line_breaks(text)
            } else {
                text
            })
        }
        Representation::Base64 => Written::Octets(
            crate::content::decoded(value, *budget, *budget).map_err(|why| match why.limit {
                Some(_) => crate::content::past(limit.0, limit.1),
                None => why,
            })?,
        ),
    };
    let octets = written.octets();
    *budget = budget
        .checked_sub(octets.len())
        .ok_or_else(|| crate::content::past(limit.0, limit.1))?;
    match location {
        "path" if matches!(octets, b"" | b"." | b"..") => {
            Err("its representation is empty, . or .., which is no path segment (OA31-068)".into())
        }
        "header" if !ascii_field_value(octets) => Err(FIELD_VALUE.into()),
        "cookie" if !crate::analysis::cookie_octets(octets) => Err(match &written {
            Written::Json(text) if text.contains('"') => crate::analysis::QUOTED_JSON_COOKIE,
            _ => "it holds a character a cookie cannot carry (OA31-072)",
        }
        .into()),
        _ => Ok(written),
    }
}

/// A whole query that `querystringEncoded` says is already percent-encoded, or why it cannot
/// be sent: it must match RFC 3986 section 3.4's `query` (OA32-014).
fn encoded_query(content: &[u8]) -> Result<String, ValueProblem> {
    let mut rest = content;
    while let [first, tail @ ..] = rest {
        rest = match (first, tail) {
            (b'%', [a, b, tail @ ..]) if a.is_ascii_hexdigit() && b.is_ascii_hexdigit() => tail,
            (b'%', _) => {
                return Err("invalid % escape, yet the binding's querystringEncoded says that it is already encoded (OA32-014)".into());
            }
            (b, tail) if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(b) => tail,
            _ => {
                return Err("an unescaped character, yet the binding's querystringEncoded says that it is already encoded (OA32-014)".into());
            }
        };
    }
    Ok(String::from_utf8_lossy(content).into_owned())
}

/// Whether a parameter value is undefined in RFC 6570's sense: `null`, `[]` or `{}`.
fn undefined(value: JsonRef<'_>, query: Option<&QueryStyle>) -> bool {
    // `deepObject`, and a delimited style that explodes, leave none of their nulls out.
    let whole = query.copied().is_some_and(QueryStyle::keeps_nulls);
    match value.kind() {
        JsonKind::Null => true,
        JsonKind::Array => value
            .elements()
            .is_some_and(|mut e| e.all(|item| !whole && item.kind() == JsonKind::Null)),
        JsonKind::Object => value
            .members()
            .is_some_and(|mut m| m.all(|member| !whole && member.value.kind() == JsonKind::Null)),
        _ => false,
    }
}

#[cfg(test)]
thread_local! {
    /// Lookups made while checking that every required parameter is supplied.
    static EXAMINED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_pointer_respects_input_budget() {
        let input = JsonValue::parse(r#"{"body":{"a/b~c":[{"x":1,"x":2}]}}"#).unwrap();
        let Stop::Refused(duplicate) = duplicate_name(input.view(), &Limits::default(), true)
        else {
            panic!("expected a duplicate-name refusal");
        };
        assert_eq!(duplicate.code(), "input-duplicate-name");
        assert_eq!(duplicate.remedy().target(), "/body/a~1b~0c/0/x");

        let siblings = vec!["[]"; 2_000].join(",");
        let long = "a".repeat(1024);
        let wide = JsonValue::parse(format!(
            r#"{{"body":{{"{long}":[{siblings}],"d":{{"x":1,"x":2}}}}}}"#
        ))
        .unwrap();
        let start = std::time::Instant::now();
        assert_eq!(duplicate_pointer(wide.view()), "/body/d/x");
        assert!(start.elapsed() < std::time::Duration::from_secs(1));

        for (limits, setting) in [
            (
                Limits {
                    nodes: 3,
                    ..Limits::default()
                },
                "limits.nodes",
            ),
            (
                Limits {
                    document_bytes: 8,
                    ..Limits::default()
                },
                "limits.document_bytes",
            ),
        ] {
            let Stop::Refused(limit) = duplicate_name(input.view(), &limits, true) else {
                panic!("expected an input-limit refusal");
            };
            assert_eq!(limit.code(), "input-limit");
            assert_eq!(limit.remedy().target(), setting);
        }
    }

    #[test]
    fn required_parameters_are_checked_in_linear_work() {
        use crate::{Kind, Options, analysis};
        // A target requiring 2,000 query parameters, all supplied, under a host that raises
        // the client's parameter limit to admit them.
        const N: usize = 2000;
        let declared: Vec<_> = (0..N)
            .map(|i| serde_json_compat::json!({"name": format!("p{i}"), "in": "query", "required": true, "schema": {"type": "string"}}))
            .collect();
        let document = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Wide", "version": "1"},
            "servers": [{"url": "https://a.test"}],
            "paths": {"/wide": {"get": {
                "parameters": declared,
                "responses": {"204": {"description": "empty"}}
            }}}
        });
        let data =
            JsonValue::parse(serde_json_compat::json!({"document": document}).to_string()).unwrap();
        let control = std::sync::atomic::AtomicBool::new(false);
        let prepared = analysis::prepare(
            Kind::OpenApi31,
            &data,
            &Options::default(),
            &control,
            &dynamic_openapi_client::Cancellation::default(),
        )
        .unwrap();
        let (_, unit) = prepared.unit("/wide", "get").unwrap();
        let profile = unit.profile.as_ref().unwrap();
        let query: serde_json_compat::Map<_, _> = (0..N)
            .map(|i| (format!("p{i}"), serde_json_compat::json!("v")))
            .collect();
        let input =
            JsonValue::parse(serde_json_compat::json!({"query": query}).to_string()).unwrap();
        let native = identity(Some(&input), &Limits::default(), crate::Kind::OpenApi32).unwrap();
        let limits = Limits {
            reference_steps: N,
            ..Limits::default()
        };
        EXAMINED.with(|e| e.set(0));
        assert!(
            parameters(
                &native,
                &mut crate::form::QueryRead::new(
                    &prepared.document,
                    &limits,
                    &control,
                    &dynamic_openapi_client::Cancellation::default(),
                ),
                profile,
                &limits,
                &control,
                unit.operation.request(),
                None
            )
            .is_ok()
        );
        let examined = EXAMINED.with(std::cell::Cell::get);
        assert!(examined <= 2 * N, "{examined} examined for {N} parameters");
    }

    fn native(map: &str, input: Option<&str>) -> (Vec<(String, String, String)>, Option<String>) {
        let map = JsonValue::parse(map).unwrap();
        let input = input.map(|i| JsonValue::parse(i).unwrap());
        let native = mapped(map.view(), input.as_ref(), &Limits::default()).unwrap();
        (
            native
                .parameters
                .iter()
                .map(|(l, n, v, _)| (l.to_string(), n.to_string(), v.text().into_owned()))
                .collect(),
            native
                .body
                .as_ref()
                .map(|b| b.view().export_json().into_owned()),
        )
    }
    fn p(location: &str, name: &str, value: &str) -> (String, String, String) {
        (location.into(), name.into(), value.into())
    }

    #[test]
    fn a_gathered_body_preserves_the_hosts_admitted_depth() {
        let depth = openbindings::JsonLimits::default().max_depth;
        let text = format!(r#"{{"field":{}0{}}}"#, "[".repeat(depth), "]".repeat(depth));
        let input = JsonValue::parse_with_limits(&text, crate::admitted_json_limits()).unwrap();
        let map = JsonValue::parse(r#"{"body":"*"}"#).unwrap();
        let request = mapped(map.view(), Some(&input), &Limits::default()).unwrap();
        let body = request.body.unwrap();
        assert_eq!(body.view().encoded_len(), text.len());
        assert_eq!(body.view().export_json(), text);
    }

    #[test]
    fn a_body_from_a_native_input_is_the_selected_value_alone() {
        // A native input with 1 MiB beside the body: the body, a member a slot names and a
        // rest body each export only their own JSON. Keys sort as `serde_json` keeps them.
        let blob = "u".repeat(1 << 20);
        let input = JsonValue::from_native(&serde_json_compat::json!({
            "a": "x", "b": [true, null], "blob": blob, "c": {"d": false}
        }))
        .expect("a native value");
        let tiny = r#"{"d":false}"#;
        let map =
            JsonValue::parse(r#"{"body":"c","path":{"a":"a","b":"b"},"query":{"blob":"blob"}}"#)
                .unwrap();
        let request = mapped(map.view(), Some(&input), &Limits::default()).unwrap();
        let body = request.body.unwrap();
        assert_eq!(request.body_at.as_deref(), Some("/c"));
        assert_eq!(body.view().encoded_len(), tiny.len());
        assert_eq!(body.view().export_json(), tiny);

        let map = JsonValue::parse(r#"{"query":{"blob":"blob"},"body":"*"}"#).unwrap();
        let request = mapped(map.view(), Some(&input), &Limits::default()).unwrap();
        let rest = r#"{"a":"x","b":[true,null],"c":{"d":false}}"#;
        let body = request.body.unwrap();
        assert!(matches!(body, Body::Rest(_)));
        assert_eq!(body.view().encoded_len(), rest.len());
        assert_eq!(body.view().export_json(), rest);
    }

    #[test]
    fn a_body_from_a_parsed_input_keeps_its_exact_token() {
        // Numbers, escapes and inner spacing stay as written in a selected or rest body.
        let pad = "p".repeat(1 << 20);
        let token =
            r#"{"n":1.50,"e":-0E+2,"big":123456789012345678901234567890,"s":"é\/", "z":[ ]}"#;
        let text = format!(r#"{{"pad":"{pad}","task":{token}}}"#);
        let input = JsonValue::parse_with_limits(&text, crate::admitted_json_limits()).unwrap();
        let map = JsonValue::parse(r#"{"query":{"pad":"pad"},"body":"task"}"#).unwrap();
        let body = mapped(map.view(), Some(&input), &Limits::default())
            .unwrap()
            .body
            .unwrap();
        assert_eq!(body.view().encoded_len(), token.len());
        assert_eq!(body.view().export_json(), token);
        let map = JsonValue::parse(r#"{"query":{"pad":"pad"},"body":"*"}"#).unwrap();
        let body = mapped(map.view(), Some(&input), &Limits::default())
            .unwrap()
            .body
            .unwrap();
        let rest = format!(r#"{{"task":{token}}}"#);
        assert_eq!(body.view().encoded_len(), rest.len());
        assert_eq!(body.view().export_json(), rest);
    }

    #[test]
    fn a_member_map_takes_named_members_and_literals() {
        let map = r#"{"path":{"id":"id"},"query":{"limit":"limit","v":{"const":"2024-01-01"}},"body":"task"}"#;
        assert_eq!(
            native(map, Some(r#"{"task":{"n":1.50},"id":"t-1","limit":10}"#)),
            (
                vec![
                    p("path", "id", r#""t-1""#),
                    p("query", "limit", "10"),
                    p("query", "v", r#""2024-01-01""#)
                ],
                Some(r#"{"n":1.50}"#.into())
            )
        );
        // An absent member omits its slot; null is supplied; literals stay.
        assert_eq!(
            native(map, Some(r#"{"id":null}"#)),
            (
                vec![p("path", "id", "null"), p("query", "v", r#""2024-01-01""#)],
                None
            )
        );
        // An input that is not an object has no members to take.
        for text in ["[1]", "7"] {
            let input = JsonValue::parse(text).unwrap();
            let binding = JsonValue::parse(map).unwrap();
            assert!(mapped(binding.view(), Some(&input), &Limits::default()).is_err());
        }
        // Without input, or with members no slot names, the constants alone stay.
        for input in [None, Some(r#"{"other":true}"#)] {
            assert_eq!(
                native(map, input),
                (vec![p("query", "v", r#""2024-01-01""#)], None),
                "{input:?}"
            );
        }
        // One member may supply several slots.
        assert_eq!(
            native(
                r#"{"path":{"a":"x"},"query":{"b":"x"}}"#,
                Some(r#"{"x":"v"}"#)
            )
            .0,
            vec![p("path", "a", r#""v""#), p("query", "b", r#""v""#)]
        );
        assert_eq!(
            native(r#"{"body":{"const":[1,{"a":null}]}}"#, None)
                .1
                .as_deref(),
            Some(r#"[1,{"a":null}]"#)
        );
    }

    #[test]
    fn json_values_are_counted_as_the_client_counts_them() {
        // The least `nodes` under which the client reads each text is its count of values.
        for text in [
            "0",
            r#""a,b[c{""#,
            "[]",
            "{ \n}",
            "[ ]",
            "[1,[2,3],{}]",
            r#"{"a":1,"b":{"c":[true,null]}}"#,
            r#"["\"]",",{\\","[\\\"",{"":[]}]"#,
            " [ [ ] , { \"k\" : [ 1 , 2 ] } , \"\\u005b\" ] ",
        ] {
            let count = json_nodes(text);
            let reads = |nodes| {
                Value::parse(
                    text.as_bytes(),
                    Limits {
                        nodes,
                        ..Limits::default()
                    },
                )
                .is_ok()
            };
            assert!(reads(count), "{text}: {count}");
            assert!(!reads(count - 1), "{text}: {count}");
        }
    }

    #[test]
    fn parameter_text_is_charged_before_it_grows() {
        // A number's numeral can be 40 times longer than its text: 100 of them are charged
        // 201 characters each, and one character short of that refuses.
        let value = JsonValue::parse(format!("[{}]", vec!["1e200"; 100].join(","))).unwrap();
        let limits = Limits::default();
        let mut budget = 100 * 201;
        let limit = ("limits.target_bytes", limits.target_bytes);
        assert!(canonical(value.view(), "query", None, &limits, &mut budget, limit).is_ok());
        assert_eq!(budget, 0);
        let mut short = 100 * 201 - 1;
        assert_eq!(
            canonical(value.view(), "query", None, &limits, &mut short, limit),
            Err(crate::content::past(
                "limits.target_bytes",
                limits.target_bytes
            ))
        );
    }

    #[test]
    fn a_rest_body_holds_the_members_no_parameter_slot_names() {
        let map = r#"{"path":{"id":"id"},"query":{"q":{"const":"x"}},"body":"*"}"#;
        assert_eq!(
            native(map, Some(r#"{"id":"t","title":"雪","n":1e2}"#))
                .1
                .as_deref(),
            Some(r#"{"title":"雪","n":1e2}"#)
        );
        assert_eq!(native(map, Some(r#"{"id":"t"}"#)).1.as_deref(), Some("{}"));
        // Without an object there is no rest body.
        assert_eq!(native(map, None).1, None);
        let binding = JsonValue::parse(map).unwrap();
        let array = JsonValue::parse("[]").unwrap();
        assert!(mapped(binding.view(), Some(&array), &Limits::default()).is_err());
    }

    #[test]
    fn native_octets_decode_and_a_parsed_unpaired_surrogate_does_not() {
        struct Octets;
        impl serde::Serialize for Octets {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_bytes(&[0x00, 0xD8, 0xFF])
            }
        }
        struct Nested;
        impl serde::Serialize for Nested {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap as _;
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("octets", &[Octets])?;
                map.end()
            }
        }
        let native = JsonValue::from_native(&Nested).unwrap();
        assert!(decodes(native.view()));
        let parsed = JsonValue::parse(r#"{"octets":["\ud800"]}"#).unwrap();
        assert!(!decodes(parsed.view()));
    }
}
