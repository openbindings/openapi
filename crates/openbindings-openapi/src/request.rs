//! The native request `{path, query, header, cookie, body}`: the operation's input value
//! itself, or what a binding's member map takes from it.
//!
//! A member map is the native request's shape with each value replaced by the name of the
//! top-level input member that supplies it, `{"const": <value>}` for a literal, or, for
//! `body`, `"*"` for the input's members that no other slot names. Nothing is evaluated: a
//! slot whose member is absent is omitted, a member present as `null` supplies `null`, and
//! members the map does not name never reach the request. No schema of the description is
//! evaluated either: the value's own JSON type selects how it is written.
use crate::content::ValueProblem;
use crate::{Message, Remedy};
use crate::{
    analysis::{PathStyle, Profile, QueryKind, QueryStyle, Representation, Style},
    binding::{NATIVE, Slot},
    stop::{Stop, quoted, refused_because},
};
use dynamic_openapi_client::{Limits, ParameterLocation, RequestBuilder, exact::Value};
use openbindings::{JsonKind, JsonRef, JsonValue, WorkControl};
use openbindings_invocation::InvocationError;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

/// The request content's value.
pub(crate) enum Body<'a> {
    /// A value of the input or a literal of the binding.
    Value(JsonRef<'a>),
    /// The input's members that no other slot names, as one object.
    Rest(JsonValue),
}
impl Body<'_> {
    pub fn text(&self) -> &str {
        match self {
            Self::Value(value) => value.text(),
            Self::Rest(value) => value.text(),
        }
    }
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
            Message::from("Building the request from input and context requires ")
                .value(actual)
                .fixed(" ")
                .fixed(unit)
                .fixed(", exceeding ")
                .fixed(setting)
                .fixed(" (maximum ")
                .value(maximum)
                .fixed(")."),
            Remedy::implementation_limit(setting),
        )
        .with_limit(Some(setting)))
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

/// Why a native request that is not the kinds' shape cannot be sent (OA31-053).
const NOT_NATIVE: &str = "a native request is an object whose members are among path, query, header, cookie and body, the first four objects of parameters by name (OA31-053)";
/// Why a string holding an unpaired surrogate cannot be sent (OA31-053).
pub(crate) const SURROGATE: &str =
    "it holds a string or member name with an unpaired surrogate, which cannot be sent (OA31-053)";

/// Whether every string `value` holds decodes, member names included, at any depth: one
/// holding an unpaired surrogate does not. The walk keeps its own stack, so depth costs no
/// recursion, and visits each value once.
pub(crate) fn decodes(value: JsonRef<'_>) -> bool {
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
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

/// The refusal of input that is not a native request: `what` names the part, by its JSON
/// Pointer into the input value.
fn not_native(what: impl Into<Message>) -> Stop {
    refused_because(
        "input-not-native",
        what.into()
            .fixed(" cannot be sent: ")
            .fixed(NOT_NATIVE)
            .fixed("."),
        crate::Remedy::input(""),
    )
}
/// Check the full input budget before inspecting a duplicate-bearing value.
fn duplicate_name(root: JsonRef<'_>, limits: &Limits) -> Stop {
    let text = root.text();
    let totals = Totals {
        bytes: text.len(),
        nodes: if text.len() <= limits.document_bytes {
            json_nodes(text)
        } else {
            0
        },
    };
    if let Err(stop) = totals.check(limits) {
        return stop;
    }

    let target = duplicate_pointer(root);
    refused_because(
        "input-duplicate-name",
        Message::from("The input repeats a member at ")
            .value(quoted(&target))
            .fixed(". Send that member once."),
        Remedy::input(target).stated(),
    )
}

/// Use one path buffer and retain only the iterators for the current ancestors.
fn duplicate_pointer(root: JsonRef<'_>) -> String {
    use std::fmt::Write;

    enum Token<'a> {
        Name(Option<&'a str>),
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
        "The binding's member map is not the native request's shape with a member name or a {\"const\": value} literal in each slot (OA31-024, OA31-053).".into(),
        Remedy::binding_data("/input"),
    )
}

/// Where a parameter value came from, for a refusal that names its input.
#[derive(Clone, Copy)]
enum ParameterInput<'a> {
    Native,
    Member(&'a str),
    Constant,
}
impl<'a> ParameterInput<'a> {
    fn member(self, name: &'a str) -> Option<&'a str> {
        match self {
            Self::Native => Some(name),
            Self::Member(member) => Some(member),
            Self::Constant => None,
        }
    }

    fn remedy(self, location: &str, name: &str) -> Remedy {
        match self {
            Self::Native => Remedy::input(parameter_pointer(location, name)),
            Self::Member(member) => Remedy::input(format!("/{}", pointer_token(member))),
            Self::Constant => {
                Remedy::binding_data(format!("/input{}/const", parameter_pointer(location, name)))
            }
        }
    }

    fn query_pointer(self, name: &str) -> String {
        match self {
            Self::Native => parameter_pointer("query", name),
            Self::Member(member) => format!("/{}", pointer_token(member)),
            Self::Constant => format!("/input/query/{}/const", pointer_token(name)),
        }
    }
}

fn parameter_pointer(location: &str, name: &str) -> String {
    format!("/{location}/{}", pointer_token(name))
}

/// One native request: its parameters in the order it presents them, and its body.
pub(crate) struct Native<'a> {
    input_map: Option<JsonRef<'a>>,
    parameters: Vec<(&'static str, &'a str, JsonRef<'a>, ParameterInput<'a>)>,
    pub body: Option<Body<'a>>,
    /// Where the body is in the input value, as a JSON Pointer: `/body` for the native
    /// request itself, `/<member>` for the input member a member map names, and the empty
    /// pointer for the input's members no other slot names. `None` for a literal of the
    /// binding.
    pub body_at: Option<String>,
}
impl<'a> Native<'a> {
    pub(crate) fn parameter_remedy(&self, location: &str, name: Option<&str>) -> Remedy {
        let mut supplied = self.parameters.iter().filter(|(at, key, _, _)| {
            *at == location
                && name.is_none_or(|name| {
                    name == *key || location == "header" && name.eq_ignore_ascii_case(key)
                })
        });
        if let Some((_, key, _, origin)) = supplied.next() {
            let first = origin.remedy(location, key);
            if supplied.all(|(_, key, _, origin)| origin.remedy(location, key) == first) {
                return first;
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
        match slot.and_then(JsonRef::as_str) {
            Some("*") => Remedy::input(""),
            Some(member) => Remedy::input(format!("/{}", pointer_token(member))),
            None if location == "body" => Remedy::input("/body"),
            None => Remedy::input(parameter_pointer(location, name)),
        }
    }

    /// A native request of one parameter and no body.
    pub fn one(location: &'static str, name: &'a str, member: &'a str, value: JsonRef<'a>) -> Self {
        Self {
            parameters: vec![(location, name, value, ParameterInput::Member(member))],
            input_map: None,
            body: None,
            body_at: None,
        }
    }
}

/// The input value as the native request. No value is the native request with nothing in
/// it. Any member outside the native request refuses, and so does a repeated member name
/// anywhere in the value, which the kinds allow.
pub(crate) fn identity<'a>(
    value: Option<&'a JsonValue>,
    limits: &Limits,
) -> Result<Native<'a>, Stop> {
    let mut native = Native {
        input_map: None,
        parameters: Vec::new(),
        body: None,
        body_at: None,
    };
    let Some(value) = value else {
        return Ok(native);
    };
    if value.has_duplicate_names() {
        return Err(duplicate_name(value.view(), limits));
    }
    let members = value
        .view()
        .members()
        .ok_or_else(|| not_native("The input value, which is not an object,"))?;
    for member in members {
        let Some(name) = member.name.as_str() else {
            return Err(not_native(
                "An input member whose name holds an unpaired surrogate",
            ));
        };
        let Some(location) = NATIVE.iter().find(|n| **n == name).copied() else {
            return Err(not_native(
                Message::from("The input member at /").value(pointer_token(name)),
            ));
        };
        if location == "body" {
            native.body = Some(Body::Value(member.value));
            native.body_at = Some("/body".into());
            continue;
        }
        let parameters = member.value.members().ok_or_else(|| {
            not_native(
                Message::from("The input member at /")
                    .value(location)
                    .fixed(", which is not an object,"),
            )
        })?;
        for parameter in parameters {
            let Some(parameter_name) = parameter.name.as_str() else {
                return Err(not_native(
                    Message::from("A member of /")
                        .value(location)
                        .fixed(" whose name holds an unpaired surrogate"),
                ));
            };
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

/// A name as one JSON Pointer reference token (RFC 6901): `~` written `~0`, `/` `~1`.
pub(crate) fn pointer_token(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

/// What a member map takes from the input value. An input that is not an object has no
/// members, so every member slot is omitted; literals are supplied whatever the input. A
/// repeated member name anywhere in the value refuses, which the kinds allow.
pub(crate) fn mapped<'a>(
    map: JsonRef<'a>,
    value: Option<&'a JsonValue>,
    limits: &Limits,
) -> Result<Native<'a>, Stop> {
    // The map was read as binding data before the input; a shape it cannot have is data the
    // kind does not admit.
    let refused = map_invalid;
    if let Some(value) = value.filter(|v| v.has_duplicate_names()) {
        return Err(duplicate_name(value.view(), limits));
    }
    let input = value.and_then(|v| v.view().members().map(|_| v.view()));
    let member = |name: &str| input.and_then(|i| i.get(name));
    let mut native = Native {
        input_map: Some(map),
        parameters: Vec::new(),
        body: None,
        body_at: None,
    };
    // Every member a parameter slot names, which a rest body leaves out.
    let mut named = BTreeSet::new();
    let mut rest = false;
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
                    native.body_at = Some(format!("/{}", pointer_token(name)));
                    member(name).map(Body::Value)
                }
                Slot::Const(value) => Some(Body::Value(value)),
                Slot::Rest => {
                    rest = true;
                    native.body_at = Some(String::new());
                    None
                }
            };
            continue;
        }
        for slot in location.value.members().ok_or_else(refused)? {
            let parameter = slot.name.as_str().ok_or_else(refused)?;
            let (supplied, origin) = match Slot::read(slot.value, false).ok_or_else(refused)? {
                Slot::Member(name) => {
                    named.insert(name);
                    (member(name), ParameterInput::Member(name))
                }
                Slot::Const(value) => (Some(value), ParameterInput::Constant),
                Slot::Rest => return Err(refused()),
            };
            if let Some(supplied) = supplied {
                native
                    .parameters
                    .push((location_name, parameter, supplied, origin));
            }
        }
    }
    if rest && let Some(input) = input {
        let not_native = || {
            not_native(
                "An input member gathered by the body slot, whose name holds an unpaired surrogate,",
            )
        };
        let mut text = String::from("{");
        for member in input.members().ok_or_else(not_native)? {
            let name = member.name.as_str().ok_or_else(not_native)?;
            if named.contains(name) {
                continue;
            }
            if text.len() > 1 {
                text.push(',');
            }
            text.push_str(member.name.text());
            text.push(':');
            text.push_str(member.value.text());
        }
        text.push('}');
        native.body = Some(Body::Rest(
            JsonValue::parse(text).map_err(|_| not_native())?,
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
/// sendable.
pub(crate) fn unusable(map: JsonRef<'_>, profile: &Profile) -> Option<(Message, Remedy)> {
    let shape = || {
        Some((
            "The binding's member map is not the native request's shape (OA31-024).".into(),
            Remedy::binding_data("/input"),
        ))
    };
    let Some(locations) = map.members() else {
        return shape();
    };
    let mut slots = BTreeSet::new();
    let mut body = false;
    for location in locations {
        match location.name.as_str() {
            Some("body") if profile.body.is_some() => body = true,
            Some("body") => {
                return Some((
                    "The binding's member map has a body slot, and the operation declares no request body (OA31-054). Remove the body slot.".into(),
                    Remedy::binding_data("/input/body").stated(),
                ));
            }
            Some(name @ ("path" | "query" | "header" | "cookie")) => {
                let Some(members) = location.value.members() else {
                    return shape();
                };
                for slot in members {
                    let Some(parameter) = slot.name.as_str() else {
                        return shape();
                    };
                    if !profile.declares(name, parameter) {
                        return Some((
                            Message::from("The binding's member map has a slot for the ")
                                .value(name)
                                .fixed(" parameter ")
                                .value(quoted(parameter))
                                .fixed(", which the operation does not declare in ")
                                .value(name)
                                .fixed(
                                    " (OA31-054). Remove the slot or name a declared parameter.",
                                ),
                            Remedy::binding_data(format!(
                                "/input{}",
                                parameter_pointer(name, parameter)
                            ))
                            .stated(),
                        ));
                    }
                    slots.insert(if name == "header" {
                        (name, Cow::Owned(parameter.to_ascii_lowercase()))
                    } else {
                        (name, Cow::Borrowed(parameter))
                    });
                }
            }
            _ => return shape(),
        }
    }
    if !body && profile.body_required {
        return Some((
            "The operation's request body is required, and the binding's member map has no body slot, so no call could send one (OA31-055). Add a body slot.".into(),
            Remedy::binding_data("/input/body").stated(),
        ));
    }
    profile
        .required()
        .find(|(location, name)| !slots.contains(&(*location, Cow::Borrowed(*name))))
        .map(|(location, name)| {
            let declared = profile.declared_name(location, name);
            (
                Message::from("The ")
                    .value(location)
                    .fixed(" parameter ")
                    .value(quoted(declared))
                    .fixed(" is required, and the binding's member map has no slot for it (OA31-055). Add a slot."),
                Remedy::binding_data(format!("/input{}", parameter_pointer(location, declared))).stated(),
            )
        })
}

/// The query names only the input's values emit that a credential could share: the member
/// names of an exploded `form` object, each of which is a pair's name. A credential of the
/// elected alternative sharing one cannot be sent (OA31-099). A `deepObject` parameter's
/// pairs, `name[member]`, come from the value too, but hold `[` and `]`, which no usable API
/// key's name holds: one whose name is not a token makes its alternative unusable
/// (OA31-098). Every other query name is a declared parameter's.
pub(crate) fn emitted<'a>(native: &Native<'a>, profile: &Profile) -> BTreeSet<&'a str> {
    let mut names = BTreeSet::new();
    for (location, name, value, _) in &native.parameters {
        let exploded = *location == "query"
            && profile
                .query_styles
                .get(*name)
                .is_some_and(|q| q.style == QueryKind::Form && q.explode);
        if exploded && let Some(members) = value.members() {
            names.extend(members.filter_map(|m| m.name.as_str()));
        }
    }
    names
}

/// Give the native request's parameters to the builder, after the checks that need no
/// context ([`checked`]): every required parameter is present and defined, and a body is
/// present exactly where the target declares one and requires it, or allows it. With the
/// builder, what the client counts of the parameters ([`Totals`]).
pub(crate) fn parameters(
    native: &Native<'_>,
    profile: &Profile,
    limits: &Limits,
    control: &dyn WorkControl,
    input: RequestBuilder,
) -> Result<(RequestBuilder, Totals), Stop> {
    let mut input = Some(input);
    let (values, totals) = checked(native, profile, limits, control, |location, name, value| {
        input = input.take().map(|input| {
            if location == ParameterLocation::Header {
                input.sensitive_parameter(location, name, &HeaderParameter(value))
            } else {
                input.parameter_exact(location, name, value)
            }
        });
    })?;
    // An absent or undefined required parameter, every path parameter included, cannot be
    // sent.
    for (location, name) in profile.required() {
        #[cfg(test)]
        EXAMINED.with(|e| e.set(e.get() + 1));
        let cause = match values.get(&(location, Cow::Borrowed(name))) {
            Some(Presence::Defined) => continue,
            Some(Presence::EmptyObject) => "an empty object sends nothing under a style",
            None => "the request gives it no value",
        };
        let mut message = Message::from("The ")
            .value(location)
            .fixed(" parameter ")
            .value(quoted(profile.declared_name(location, name)))
            .fixed(" is required, and ")
            .fixed(cause)
            .fixed(" (OA31-055, OA31-061).");
        let mut remedy = native.required_input(location, name);
        if location == "query"
            && matches!(
                values.get(&(location, Cow::Borrowed(name))),
                Some(Presence::EmptyObject)
            )
        {
            message.push_str(NONEMPTY_QUERY_EXAMPLE);
            remedy = remedy.stated();
        }
        return Err(refused_because(
            "parameter-required-absent",
            message,
            remedy,
        ));
    }
    match (&native.body, &profile.body, input) {
        (Some(_), None, _) => Err(body_undeclared("The request gives a body")),
        (None, Some(_), _) if profile.body_required => Err(refused_because(
            "body-required-absent",
            "The operation's request body is required, and the request gives no body (OA31-055)."
                .into(),
            native.required_input("body", ""),
        )),
        (_, _, Some(input)) => Ok((input, totals)),
        (_, _, None) => unreachable!("the builder is taken back after every parameter"),
    }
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
        Message::from(what).fixed(
            ", and the operation declares no request body, so it cannot be sent (OA31-055).",
        ),
        crate::Remedy::input("/body"),
    )
}

/// The checks [`parameters`] makes of a member map's constants, which every call of its
/// binding supplies (`constants`, the native request [`mapped`] takes from no input): a
/// constant that cannot be sent, or that leaves a required parameter undefined, refuses
/// every call, whatever its input. A parameter a member fills is not judged here. Returns
/// what the client counts of the constants ([`Totals`]).
pub(crate) fn constants(
    constants: &Native<'_>,
    profile: &Profile,
    limits: &Limits,
    control: &dyn WorkControl,
) -> Result<Totals, Stop> {
    let (values, totals) = checked(constants, profile, limits, control, |_, _, _| {})?;
    for (location, name, _, _) in &constants.parameters {
        let compared = if *location == "header" {
            Cow::Owned(name.to_ascii_lowercase())
        } else {
            Cow::Borrowed(*name)
        };
        let required = profile
            .parameters
            .get(location)
            .and_then(|declared| declared.get(compared.as_ref()))
            .copied()
            .unwrap_or(false);
        if !required {
            continue;
        }
        let slot = (*location, compared);
        let cause = match values.get(&slot) {
            Some(Presence::Defined) => continue,
            Some(Presence::EmptyObject) => "an empty object, which sends nothing under a style",
            None => "a constant that gives no value: null, [] or {}",
        };
        let mut message = Message::from("The binding's member map gives the required ")
            .value(location)
            .fixed(" parameter ")
            .value(quoted(profile.declared_name(location, &slot.1)))
            .fixed(" ")
            .fixed(cause)
            .fixed(" (OA31-055, OA31-061).");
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

const NONEMPTY_QUERY_EXAMPLE: &str = r#" Supply a nonempty object with a scalar member the parameter schema admits, such as {"page":0} when it declares a numeric page member."#;

/// The parameters that contribute something or supply an empty style object, by location
/// and the name they compare by.
type ParameterValues<'n> = BTreeMap<(&'static str, Cow<'n, str>), Presence>;

/// Each of the native request's parameters checked and serialized in turn, given to `place`
/// in its location with the exact value the client takes, after the checks that need no
/// context: each names a parameter the target declares in its location; a null value, an
/// empty array and an empty object are undefined in the style branch and contribute nothing; a value with a
/// style is a scalar, or an array or object of scalars; a `content` parameter's value is
/// its representation; and a path value that would be an empty segment cannot be sent.
/// Returns which parameters contribute something or supply empty style objects, and
/// what the client counts of their names and values ([`Totals`]).
fn checked<'n>(
    native: &Native<'n>,
    profile: &Profile,
    limits: &Limits,
    control: &dyn WorkControl,
    mut place: impl FnMut(ParameterLocation, &str, &Value),
) -> Result<(ParameterValues<'n>, Totals), Stop> {
    // This implementation's bound on the parameters one request names, which OA31-006
    // permits.
    if native.parameters.len() > limits.reference_steps {
        return Err(refused_because(
            "parameter-limit",
            Message::from("The request names ")
                .value(native.parameters.len())
                .fixed(" parameters, more than the ")
                .value(limits.reference_steps)
                .fixed(" this implementation takes in one request (limits.reference_steps)."),
            crate::Remedy::implementation_limit("limits.reference_steps"),
        ));
    }
    let mut totals = Totals::default();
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
    for (location, name, value, origin) in &native.parameters {
        if control.is_cancelled() {
            return Err(InvocationError::cancelled().into());
        }
        if !profile.declares(location, name) {
            return Err(refused_because(
                "parameter-undeclared",
                Message::from("The request gives the ")
                    .value(location)
                    .fixed(" parameter ")
                    .value(quoted(name))
                    .fixed(", which the operation does not declare in ")
                    .value(location)
                    .part(&declared_names(profile, location))
                    .fixed(", so it cannot be sent (OA31-053)."),
                origin.remedy(location, name),
            ));
        }
        if *location == "header" && !headers.insert(name.to_ascii_lowercase()) {
            return Err(refused_because(
                "header-parameter-repeated",
                Message::from("The request gives the header parameter ")
                    .value(quoted(
                        profile.declared_name(location, &name.to_ascii_lowercase()),
                    ))
                    .fixed(
                        " twice, under names equal ignoring case, so it cannot be sent (OA31-053).",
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
            Cow::Borrowed(*name)
        };
        let slot = (*location, compared.to_string());
        let content = profile.content.get(&slot).copied();
        let unsent = profile.unsendable.get(&slot);
        // OA31-061 defines empty values only for the style branch.
        if content.is_none()
            && unsent != Some(&crate::analysis::UNSENT_MISSING_DESCRIPTION)
            && undefined(*value)
        {
            if value.kind() == JsonKind::Object {
                values
                    .entry((*location, compared))
                    .or_insert(Presence::EmptyObject);
            }
            continue;
        }
        if let Some(unsent) = unsent {
            if *unsent == crate::analysis::UNSENT_DEEP_OBJECT {
                return Err(crate::stop::classified(
                    "parameter-unsendable",
                    Message::from("The ")
                        .value(location)
                        .fixed(" parameter ")
                        .value(quoted(profile.declared_name(location, &compared)))
                        .fixed(" cannot be sent because ")
                        .fixed(unsent.why)
                        .fixed("."),
                    unsent.class,
                    origin.remedy(location, name),
                ));
            }
            let reason = Message::from("The ")
                .value(location)
                .fixed(" parameter ")
                .value(quoted(profile.declared_name(location, &compared)))
                .fixed(" is declared, but a value for it cannot be sent: ")
                .fixed(unsent.why)
                .fixed(". Leave it out of the request.");
            return Err(crate::stop::classified(
                "parameter-unsendable",
                reason,
                unsent.class,
                profile
                    .parameter_repairs
                    .get(&slot)
                    .filter(|_| !matches!(origin, ParameterInput::Constant))
                    .map_or_else(
                        || origin.remedy(location, name).stated(),
                        |pointer| Remedy::description(pointer.clone()),
                    ),
            ));
        }
        if content.is_none()
            && *location == "cookie"
            && matches!(value.kind(), JsonKind::Array | JsonKind::Object)
        {
            let mut remedy = origin.remedy(location, name);
            let mut message = Message::from("The cookie parameter ")
                .value(quoted(name))
                .fixed(concat!(
                    " is given an array or object, and a cookie parameter is ",
                    "one name=value pair, which carries one scalar (OA31-072).",
                ));
            if profile
                .parameters
                .get("cookie")
                .and_then(|slots| slots.get(*name))
                == Some(&false)
                && let Some(member) = origin.member(name)
            {
                remedy = remedy.stated();
                message.push(
                    &Message::from(" Supply a scalar the schema admits, or leave ")
                        .value(quoted(member))
                        .fixed(" out if the operation's input allows it."),
                );
            }
            return Err(refused_because("parameter-unsendable", message, remedy));
        }
        let slot = values
            .entry((*location, compared))
            .insert_entry(Presence::Defined);
        let declared = profile.declared_name(location, &slot.key().1);
        let parameter_location = match *location {
            "path" => ParameterLocation::Path,
            "query" => ParameterLocation::Query,
            "header" => ParameterLocation::Header,
            _ => ParameterLocation::Cookie,
        };
        let budget = if matches!(*location, "path" | "query") {
            &mut target
        } else {
            &mut fields
        };
        let unsendable = |why: ValueProblem| {
            value_problem(location, declared, why, origin.remedy(location, name))
        };
        if !decodes(*value) {
            return Err(unsendable(SURROGATE.into()));
        }
        let limit = if matches!(*location, "path" | "query") {
            ("limits.target_bytes", limits.target_bytes)
        } else {
            ("limits.document_bytes", limits.document_bytes)
        };
        if let Some(Some(content)) = content {
            let optional = || {
                let required = profile
                    .parameters
                    .get(*location)?
                    .get(slot.key().1.as_ref())?;
                if *required { None } else { origin.member(name) }
            };
            let represented = represented(*value, content, location, limits, budget, limit, || {
                let publisher_can_repair = !matches!(origin, ParameterInput::Constant)
                    && profile
                        .parameter_repairs
                        .contains_key(&(*location, slot.key().1.to_string()));
                (optional(), publisher_can_repair)
            })
            .and_then(|text| client_value(&text, limits));
            let value = represented.map_err(unsendable)?;
            totals.text(name.len());
            totals.value(&value);
            place(parameter_location, name, &value);
            continue;
        }
        // A `simple` path expansion that is empty names another resource.
        if *location == "path"
            && profile
                .path_styles
                .get(*name)
                .is_some_and(|path| path.style == Style::Simple)
            && (value.as_str() == Some("")
                || value.elements().is_some_and(|mut items| {
                    items.next().and_then(|i| i.as_str()) == Some("") && items.next().is_none()
                }))
        {
            return Err(refused_because(
                "path-segment-empty",
                Message::from("The path parameter ")
                    .value(quoted(name))
                    .fixed(concat!(
                        " expands to an empty segment, which names another ",
                        "resource, so it cannot be sent (OA31-068).",
                    )),
                origin.remedy(location, name),
            ));
        }
        // A query value holding its style's delimiter cannot be sent, and under
        // `allowReserved` its values keep the characters OA31-066 encodes encoded.
        let query = if *location == "query" {
            profile.query_styles.get(*name).copied()
        } else {
            None
        };
        if let Some(query) = query
            && let Some(why) = query_problem(*value, query, *origin, name)
        {
            return Err(unsendable(why));
        }
        let reserved = query.is_some_and(|query| query.reserved);
        let value = canonical(
            declared,
            *value,
            *location == "header",
            reserved,
            limits,
            budget,
            limit,
        )
        .and_then(|text| client_value(&text, limits))
        .map_err(unsendable)?;
        totals.text(name.len());
        totals.value(&value);
        place(parameter_location, name, &value);
    }
    Ok((values, totals))
}

/// The parameters the target declares in `location`, as a refusal of an undeclared one
/// lists them after a `;`: at most eight, in order, and how many more.
fn declared_names(profile: &Profile, location: &str) -> Message {
    const SHOWN: usize = 8;
    let declared: Vec<&String> = profile
        .parameters
        .get(location)
        .map(|names| names.keys().collect())
        .unwrap_or_default();
    match declared.len() {
        0 => Message::from("; it declares no ")
            .value(location)
            .fixed(" parameter"),
        n => {
            let shown: Vec<String> = declared
                .iter()
                .take(SHOWN)
                .map(|n| quoted(profile.declared_name(location, n)))
                .collect();
            let more = if n > SHOWN {
                Message::from(" and ").value(n - SHOWN).fixed(" more")
            } else {
                Message::default()
            };
            Message::from("; it declares ")
                .part(&Message::list(shown, ", "))
                .part(&more)
        }
    }
}

/// A `parameter-value-unsendable` refusal for the parameter `name` in `location`, saying
/// `why` its value cannot be sent. It names the parameter, a header by its declared spelling,
/// and the rules, never the value.
pub(crate) fn value_unsendable(location: &str, name: &str, why: impl Into<ValueProblem>) -> Stop {
    value_problem(
        location,
        name,
        why.into(),
        Remedy::input(parameter_pointer(location, name)),
    )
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
        Message::from("The ")
            .value(location)
            .fixed(" parameter ")
            .value(quoted(name))
            .fixed(" holds a value that cannot be sent: ")
            .part(&why.message)
            .fixed("."),
        why.class,
        remedy,
    )
    .with_limit(why.limit)
}
/// Why an exploded `label` path value cannot be sent.
const LABEL_DOT: &str =
    "under the exploded label style, an item or member holding . reads as its delimiter";
/// Why an item or member value under a style cannot be sent.
const NESTED: &str = "an array item or object member that is itself an array, an object or null has no serialization under a style (OA31-059)";
/// Why a header item or member holding a delimiter cannot be sent.
const HEADER_DELIMITER: &str =
    "an item or member holding , or = reads as a delimiter of the header's value";
/// Why a header value that is not a field value cannot be sent.
const FIELD_VALUE: &str = "a header carries only a field value: visible US-ASCII characters, space and tab, not beginning or ending with space or tab (OA31-071)";
/// Why a number whose numeral is too long cannot be sent.
fn numeral(limits: &Limits) -> ValueProblem {
    ValueProblem::limited(
        "limits.number_conversion_chars",
        Message::from("a number's numeral is longer than limits.number_conversion_chars, ")
            .value(limits.number_conversion_chars),
    )
}
/// Why a value past `limit` cannot be sent.
/// The exact value the client takes for a parameter's JSON text, or why it does not take
/// it: JSON deeper or larger than its limits.
fn client_value(text: &str, limits: &Limits) -> Result<Value, ValueProblem> {
    Value::parse(text.as_bytes(), limits.clone())
        .map_err(|cause| ValueProblem::json_limit(&cause, limits))
}
fn query_accepts_kind(style: QueryKind, kind: JsonKind) -> bool {
    match style {
        QueryKind::DeepObject => kind == JsonKind::Object,
        QueryKind::SpaceDelimited | QueryKind::PipeDelimited => {
            matches!(kind, JsonKind::Object | JsonKind::Array)
        }
        QueryKind::Form => true,
    }
}

/// The path a templated Paths key expands to with the native request's path values, each
/// written as the client writes its style (RFC 6570's `{id}`, `{.id}` and `{;id}`, exploded
/// or not, OAS section 4.8.12.6): every octet of a name, member name or value outside RFC
/// 3986's unreserved set percent-encoded in uppercase, a `content` parameter's
/// representation percent-encoded once, and the key's own percent-encoded triples in
/// uppercase, as the concrete keys it is compared with are kept.
///
/// The expansion is never longer than `limits.target_bytes`: each piece is checked before it
/// is written, and a longer path refuses, as the client would refuse its target. Data holding
/// an exploded `label` item's delimiter refuses too (OA31-067), and so does a path with a `.`
/// or `..` segment (OA31-068). `Ok(None)` when the client
/// alone writes the expansion: a value a style cannot carry, which the client refuses.
pub(crate) fn expanded_path(
    template: &str,
    native: &Native<'_>,
    profile: &Profile,
    limits: &Limits,
) -> Result<Option<String>, Stop> {
    let mut out = PathWriter {
        text: String::new(),
        limit: limits.target_bytes,
    };
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.literal(&rest[..open])?;
        let Some(close) = rest[open..].find('}').map(|close| close + open) else {
            return Ok(None);
        };
        let name = &rest[open + 1..close];
        let Some(value) = native
            .parameters
            .iter()
            .find(|(location, n, _, _)| *location == "path" && *n == name)
            .map(|(_, _, value, _)| *value)
        else {
            return Ok(None);
        };
        let written = match profile.content.get(&("path", name.to_owned())) {
            Some(Some(content)) => match representation(
                value,
                *content,
                "path",
                limits,
                &mut limits.target_bytes.clone(),
                ("limits.target_bytes", limits.target_bytes),
            ) {
                Ok((text, _)) => {
                    out.encoded(&text)?;
                    true
                }
                Err(_) => false,
            },
            Some(None) => false,
            None => match profile.path_styles.get(name) {
                Some(style) => out.styled(name, value, *style, limits.number_conversion_chars)?,
                None => false,
            },
        };
        if !written {
            return Ok(None);
        }
        rest = &rest[close + 1..];
    }
    out.literal(rest)?;
    // A value producing a `.` or `..` segment cannot be sent (OA31-068): RFC 3986 would
    // remove it, and the client refuses it.
    if out
        .text
        .split('/')
        .any(|segment| matches!(segment, "." | ".."))
    {
        return Err(refused_because(
            "path-dot-segment",
            Message::from("The path ")
                .value(quoted(template))
                .fixed(concat!(
                    " expands, with the values given, to a path with a . or .. ",
                    "segment, which would be removed, so it cannot be sent ",
                    "(OA31-068).",
                )),
            crate::Remedy::input("/path"),
        ));
    }
    Ok(Some(out.text))
}

/// A path written within a byte budget: nothing is appended past it.
struct PathWriter {
    text: String,
    limit: usize,
}
impl PathWriter {
    fn reserve(&mut self, bytes: usize) -> Result<(), Stop> {
        if self
            .text
            .len()
            .checked_add(bytes)
            .is_none_or(|n| n > self.limit)
        {
            return Err(refused_because(
                "target-limit",
                Message::from(
                    "The path the values given expand to passes the client's limits.target_bytes, ",
                )
                .value(self.limit)
                .fixed(", so it cannot be sent."),
                crate::Remedy::implementation_limit("limits.target_bytes"),
            ));
        }
        Ok(())
    }
    /// A delimiter, written as it is.
    fn delimiter(&mut self, text: &str) -> Result<(), Stop> {
        self.reserve(text.len())?;
        self.text.push_str(text);
        Ok(())
    }
    /// The key's own text, each percent-encoded triple's hexadecimal digits in uppercase.
    fn literal(&mut self, text: &str) -> Result<(), Stop> {
        self.reserve(text.len())?;
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
            {
                self.text.push('%');
                self.text
                    .push(char::from(bytes[i + 1].to_ascii_uppercase()));
                self.text
                    .push(char::from(bytes[i + 2].to_ascii_uppercase()));
                i += 3;
            } else {
                let c = text[i..].chars().next().unwrap_or_default();
                self.text.push(c);
                i += c.len_utf8();
            }
        }
        Ok(())
    }
    /// Data, with every octet outside RFC 3986's unreserved set percent-encoded in uppercase.
    fn encoded(&mut self, text: &str) -> Result<(), Stop> {
        let unreserved = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
        let length = text.bytes().fold(0usize, |n, b| {
            n.saturating_add(if unreserved(b) { 1 } else { 3 })
        });
        self.reserve(length)?;
        for b in text.bytes() {
            if unreserved(b) {
                self.text.push(char::from(b));
            } else {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                self.text.push('%');
                self.text.push(char::from(HEX[usize::from(b >> 4)]));
                self.text.push(char::from(HEX[usize::from(b & 15)]));
            }
        }
        Ok(())
    }
    /// One styled path value, as the client writes it. `Ok(false)` for a value the style
    /// cannot carry: an item or member value that is not a scalar, or an undefined value.
    fn styled(
        &mut self,
        name: &str,
        value: JsonRef<'_>,
        path: PathStyle,
        chars: usize,
    ) -> Result<bool, Stop> {
        let explode = path.explode;
        let dotted = |text: &str| path.style == Style::Label && explode && text.contains('.');
        match value.kind() {
            JsonKind::Array => {
                let Some(items) = value.elements().and_then(|items| {
                    items
                        .map(|item| text(item, chars))
                        .collect::<Option<Vec<_>>>()
                }) else {
                    return Ok(false);
                };
                if items.is_empty() {
                    return Ok(false);
                }
                if items.iter().any(|item| dotted(item)) {
                    return Err(value_unsendable(
                        "path",
                        name,
                        ValueProblem::delimiter(LABEL_DOT),
                    ));
                }
                match path.style {
                    Style::Matrix if explode => {
                        for item in &items {
                            self.delimiter(";")?;
                            self.encoded(name)?;
                            if !item.is_empty() {
                                self.delimiter("=")?;
                            }
                            self.encoded(item)?;
                        }
                    }
                    style => {
                        match style {
                            Style::Label => self.delimiter(".")?,
                            Style::Matrix => {
                                self.delimiter(";")?;
                                self.encoded(name)?;
                                self.delimiter("=")?;
                            }
                            Style::Simple => {}
                        }
                        let separator = if style == Style::Label && explode {
                            "."
                        } else {
                            ","
                        };
                        for (i, item) in items.iter().enumerate() {
                            if i > 0 {
                                self.delimiter(separator)?;
                            }
                            self.encoded(item)?;
                        }
                    }
                }
            }
            JsonKind::Object => {
                let Some(mut members) = value.members().and_then(|members| {
                    members
                        .map(|m| Some((m.name.as_str()?, text(m.value, chars)?)))
                        .collect::<Option<Vec<_>>>()
                }) else {
                    return Ok(false);
                };
                if members.is_empty() {
                    return Ok(false);
                }
                if members.iter().any(|(k, v)| dotted(k) || dotted(v)) {
                    return Err(value_unsendable(
                        "path",
                        name,
                        ValueProblem::delimiter(LABEL_DOT),
                    ));
                }
                members.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
                match path.style {
                    Style::Matrix if explode => {
                        for (key, member) in &members {
                            self.delimiter(";")?;
                            self.encoded(key)?;
                            if !member.is_empty() {
                                self.delimiter("=")?;
                            }
                            self.encoded(member)?;
                        }
                    }
                    style => {
                        match style {
                            Style::Label => self.delimiter(".")?,
                            Style::Matrix => {
                                self.delimiter(";")?;
                                self.encoded(name)?;
                                self.delimiter("=")?;
                            }
                            Style::Simple => {}
                        }
                        let separator = if style == Style::Label && explode {
                            "."
                        } else {
                            ","
                        };
                        let joiner = if explode { "=" } else { "," };
                        for (i, (key, member)) in members.iter().enumerate() {
                            if i > 0 {
                                self.delimiter(separator)?;
                            }
                            self.encoded(key)?;
                            self.delimiter(joiner)?;
                            self.encoded(member)?;
                        }
                    }
                }
            }
            _ => {
                let Some(scalar) = text(value, chars) else {
                    return Ok(false);
                };
                match path.style {
                    Style::Simple => {}
                    Style::Label => self.delimiter(".")?,
                    Style::Matrix => {
                        self.delimiter(";")?;
                        self.encoded(name)?;
                        if !scalar.is_empty() {
                            self.delimiter("=")?;
                        }
                    }
                }
                self.encoded(&scalar)?;
            }
        }
        Ok(true)
    }
}

/// A scalar's text under a style: a string's characters, a boolean, or a number's canonical
/// numeral within the client's numeral limit. `None` for anything else.
fn text(value: JsonRef<'_>, chars: usize) -> Option<Cow<'_, str>> {
    match value.kind() {
        JsonKind::String => value.as_str().map(Cow::Borrowed),
        JsonKind::Boolean => Some(Cow::Borrowed(value.text())),
        JsonKind::Number => value.as_number()?.canonical_text(chars),
        _ => None,
    }
}

/// Why a query value cannot be sent under its style before the client writes it. A value
/// shape OAS's style table has no row for cannot be (OA31-059): a `deepObject` value that is
/// not an object, and a `spaceDelimited` or `pipeDelimited` value that is a scalar. Nor can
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
    origin: ParameterInput<'_>,
    name: &str,
) -> Option<ValueProblem> {
    let style = match query.style {
        QueryKind::SpaceDelimited => "spaceDelimited",
        QueryKind::PipeDelimited => "pipeDelimited",
        QueryKind::DeepObject => "deepObject",
        QueryKind::Form => "form",
    };
    if !query_accepts_kind(query.style, value.kind()) {
        let needs = if query.style == QueryKind::DeepObject {
            " takes an object"
        } else {
            " takes an array or object"
        };
        let kind = match value.kind() {
            JsonKind::Array => "an array",
            JsonKind::Number => "a number",
            JsonKind::Boolean => "a boolean",
            JsonKind::String => "a string",
            _ => "an undefined value",
        };
        return Some(ValueProblem::excluded(
            Message::from(if matches!(origin, ParameterInput::Constant) {
                "the binding's constant at "
            } else {
                "the value at "
            })
            .value(origin.query_pointer(name))
            .fixed(" is ")
            .fixed(kind)
            .fixed(", and ")
            .fixed(style)
            .fixed(needs)
            .fixed(" (OA31-059)"),
        ));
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
        ValueProblem::delimiter(
            Message::from(lead)
                .value(format!(
                    "{}/{}",
                    origin.query_pointer(name),
                    pointer_token(token)
                ))
                .fixed(" holds ")
                .fixed(delimiter)
                .fixed(", which reads as a delimiter of ")
                .fixed(style),
        )
    };
    if let Some(items) = value.elements() {
        items.enumerate().find_map(|(i, item)| {
            let reason = delimiter(item.as_str()?, false)?;
            Some(issue(&i.to_string(), false, reason))
        })
    } else {
        value.members()?.find_map(|member| {
            let name = member.name.as_str()?;
            if let Some(problem) = delimiter(name, true) {
                Some(issue(name, true, problem))
            } else {
                Some(issue(
                    name,
                    false,
                    delimiter(member.value.as_str()?, false)?,
                ))
            }
        })
    }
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
    parameter: &str,
    value: JsonRef<'v>,
    header: bool,
    reserved: bool,
    limits: &Limits,
    budget: &mut usize,
    limit: (&'static str, usize),
) -> Result<String, ValueProblem> {
    let chars = limits.number_conversion_chars;
    let delimited = |text: &str| header && text.contains([',', '=']);
    let mut charge = |text: &str| -> Result<(), ValueProblem> {
        *budget = budget
            .checked_sub(text.len())
            .ok_or_else(|| crate::content::past(limit.0, limit.1))?;
        Ok(())
    };
    // A scalar's text, escaped under `allowReserved` when it is a string that holds a kept
    // character, and the JSON text the client reads for it: a string's own token unless
    // escaping changed it, then the escaped string's.
    let scalar_of = |value: JsonRef<'v>,
                     member: Option<&str>|
     -> Result<(Cow<'v, str>, Option<String>), ValueProblem> {
        let scalar = self::text(value, chars).ok_or_else(|| match value.kind() {
            JsonKind::Number => numeral(limits),
            JsonKind::String => SURROGATE.into(),
            _ => match member {
                Some(name) => ValueProblem::excluded(
                    Message::from("the object member ")
                        .value(quoted(name))
                        .fixed(concat!(
                            " has no serialization under a style because its value is ",
                            "an array, an object or null (OA31-059). If the operation's ",
                            "input allows it, leave ",
                        ))
                        .value(quoted(name))
                        .fixed(" out of ")
                        .value(quoted(parameter))
                        .fixed(" to send the remaining members"),
                )
                .with_remedy(Remedy::input("").stated()),
                None => ValueProblem::excluded(NESTED),
            },
        })?;
        if reserved
            && value.kind() == JsonKind::String
            && let Some(escaped) = reserved_escaped(&scalar)
        {
            let json = serde_json_compat::to_string(&escaped).map_err(|_| SURROGATE)?;
            return Ok((Cow::Owned(escaped), Some(json)));
        }
        Ok((scalar, None))
    };
    let push =
        |text: &mut String, value: JsonRef<'_>, scalar: &str, json: Option<String>| match json {
            Some(json) => text.push_str(&json),
            None if value.kind() == JsonKind::String => text.push_str(value.text()),
            None => text.push_str(scalar),
        };
    // The pieces in the order the field value writes them, for the header check.
    let mut pieces: Vec<Cow<'_, str>> = Vec::new();
    let text = match value.kind() {
        JsonKind::Array => {
            let mut text = String::from("[");
            for (i, item) in value.elements().into_iter().flatten().enumerate() {
                if i > 0 {
                    text.push(',');
                }
                if item.as_str().is_some_and(delimited) {
                    return Err(ValueProblem::delimiter(HEADER_DELIMITER));
                }
                let (scalar, json) = scalar_of(item, None)?;
                charge(&scalar)?;
                push(&mut text, item, &scalar, json);
                if header {
                    pieces.push(scalar);
                }
            }
            text.push(']');
            text
        }
        JsonKind::Object => {
            let mut members: Vec<_> = value.members().into_iter().flatten().collect();
            for member in &members {
                let name = member.name.as_str().ok_or(SURROGATE)?;
                if delimited(name) || member.value.as_str().is_some_and(delimited) {
                    return Err(ValueProblem::delimiter(HEADER_DELIMITER));
                }
            }
            members.sort_by(|a, b| {
                let (a, b) = (a.name.as_str(), b.name.as_str());
                let (a, b) = (a.unwrap_or_default(), b.unwrap_or_default());
                a.encode_utf16().cmp(b.encode_utf16())
            });
            let mut text = String::from("{");
            for (i, member) in members.iter().enumerate() {
                if i > 0 {
                    text.push(',');
                }
                text.push_str(member.name.text());
                text.push(':');
                let name = member.name.as_str().unwrap_or_default();
                let (scalar, json) = scalar_of(member.value, Some(name))?;
                charge(name)?;
                charge(&scalar)?;
                push(&mut text, member.value, &scalar, json);
                if header {
                    pieces.push(Cow::Borrowed(name));
                    pieces.push(scalar);
                }
            }
            text.push('}');
            text
        }
        _ => {
            let (scalar, json) = scalar_of(value, None)?;
            charge(&scalar)?;
            let mut text = String::new();
            push(&mut text, value, &scalar, json);
            if header {
                pieces.push(scalar);
            }
            text
        }
    };
    if header && !field_pieces(&pieces) {
        return Err(FIELD_VALUE.into());
    }
    Ok(text)
}

/// Whether the pieces of a `simple` header value, joined by its delimiters `,` and `=`, make
/// a field value a header parameter can carry: visible US-ASCII characters, space and tab,
/// not beginning or ending with space or tab (RFC 9110 section 5.5, without obs-text). The
/// delimiters are visible, so only the first and last pieces can put space at an edge.
fn field_pieces(pieces: &[Cow<'_, str>]) -> bool {
    let edge = |b: Option<&u8>| b.is_some_and(|b| b" \t".contains(b));
    pieces.iter().all(|piece| {
        piece
            .bytes()
            .all(|b| b == b'\t' || (0x20..=0x7E).contains(&b))
    }) && !pieces.first().is_some_and(|p| edge(p.as_bytes().first()))
        && !pieces.last().is_some_and(|p| edge(p.as_bytes().last()))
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

/// A `content` parameter's value as the JSON text the client takes for it (OA31-063): under
/// JSON, its compact JSON text, which the client writes as it is; under text, a JSON string
/// of a string's characters or a number's or boolean's text. The client percent-encodes
/// the representation once in a path, form-serializes it in a query and sends it as it is
/// in a header or cookie. A cookie representation must be cookie-octets (OA31-072).
fn represented<'a>(
    value: JsonRef<'_>,
    content: Representation,
    location: &str,
    limits: &Limits,
    budget: &mut usize,
    limit: (&'static str, usize),
    cookie_repairs: impl FnOnce() -> (Option<&'a str>, bool),
) -> Result<String, ValueProblem> {
    let (representation, json) = representation(value, content, location, limits, budget, limit)?;
    if location == "cookie" && !crate::analysis::cookie_octets(&representation) {
        let cause = if json && representation.contains('"') {
            crate::analysis::QUOTED_JSON_COOKIE
        } else {
            "a cookie carries only cookie-octets: US-ASCII characters other than controls, whitespace, the double quote, comma, semicolon and backslash (OA31-072)"
        };
        let mut why = Message::from(cause);
        if json {
            let (optional, publisher_can_repair) = cookie_repairs();
            if let Some(member) = optional {
                why = why
                    .fixed(". If the operation's input allows it, leave ")
                    .value(quoted(member))
                    .fixed(" out");
                return Err(ValueProblem::from(why).with_remedy(Remedy::input("").stated()));
            }
            if publisher_can_repair {
                why = why.fixed(concat!(
                    ". If you must send a value that meets the publisher's schema, ",
                    "ask the publisher to declare a representation that fits in one cookie pair"
                ));
            }
        }
        return Err(why.into());
    }
    Ok(if json {
        representation.into_owned()
    } else {
        serde_json_compat::to_string(representation.as_ref()).map_err(|_| SURROGATE)?
    })
}

/// A `content` parameter's representation, and whether it is JSON text. `Err` with why it
/// cannot be sent: an array or object under text (OA31-063), a non-ASCII string under text
/// without `charset=utf-8` in a header or cookie (OA31-074; in a path or query, text with no
/// `charset` is sent as UTF-8, which the URL carries percent-encoded, ruling R3-7), a path
/// representation that is empty, `.` or `..` (OA31-068), a header representation that is not
/// a field value a header parameter can carry (OA31-071). In a query, a line break in text
/// is first made CR LF, as a
/// media-branch form value's is (OA31-081). The representation is charged against `budget`,
/// standing for `limit`, and JSON text is never written past it nor past the client's depth.
fn representation<'v>(
    value: JsonRef<'v>,
    content: Representation,
    location: &str,
    limits: &Limits,
    budget: &mut usize,
    limit: (&'static str, usize),
) -> Result<(Cow<'v, str>, bool), ValueProblem> {
    let chars = limits.number_conversion_chars;
    let (representation, json) = match content {
        Representation::Json => {
            let text =
                crate::form::compact(value, chars, limits.depth, *budget).map_err(|stopped| {
                    match stopped {
                        crate::form::Unwritten::Depth => ValueProblem::limited(
                            "limits.depth",
                            Message::from("its JSON representation is deeper than limits.depth, ")
                                .value(limits.depth),
                        ),
                        crate::form::Unwritten::Length => crate::content::past(limit.0, limit.1),
                        crate::form::Unwritten::Numeral => numeral(limits),
                        crate::form::Unwritten::Undecoded => SURROGATE.into(),
                    }
                })?;
            (Cow::Owned(text), true)
        }
        Representation::Text { utf8 } => {
            let text = text(value, chars).ok_or_else(|| match value.kind() {
                JsonKind::Number => numeral(limits),
                JsonKind::String => SURROGATE.into(),
                _ => "its content media type is text, which represents a string, a number or a boolean, and the value is an array or object (OA31-063)".into(),
            })?;
            if !utf8 && !text.is_ascii() && matches!(location, "header" | "cookie") {
                return Err("it holds non-ASCII text, which a header or cookie carries only under a content media type with charset=utf-8 (OA31-074)".into());
            }
            let text = if location == "query" && text.contains(['\r', '\n']) {
                Cow::Owned(
                    text.replace("\r\n", "\n")
                        .replace('\r', "\n")
                        .replace('\n', "\r\n"),
                )
            } else {
                text
            };
            (text, false)
        }
    };
    *budget = budget
        .checked_sub(representation.len())
        .ok_or_else(|| crate::content::past(limit.0, limit.1))?;
    match location {
        "path" if matches!(representation.as_ref(), "" | "." | "..") => {
            Err("its representation is empty, . or .., which is no path segment (OA31-068)".into())
        }
        "header" if !ascii_field_value(representation.as_bytes()) => Err(FIELD_VALUE.into()),
        _ => Ok((representation, json)),
    }
}

/// Whether a parameter value is undefined in RFC 6570's sense: `null`, `[]` or `{}`.
fn undefined(value: JsonRef<'_>) -> bool {
    match value.kind() {
        JsonKind::Null => true,
        JsonKind::Array => value.elements().is_some_and(|mut e| e.next().is_none()),
        JsonKind::Object => value.members().is_some_and(|mut m| m.next().is_none()),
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
        let Stop::Refused(duplicate) = duplicate_name(input.view(), &Limits::default()) else {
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
            let Stop::Refused(limit) = duplicate_name(input.view(), &limits) else {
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
        let native = identity(Some(&input), &Limits::default()).unwrap();
        let limits = Limits {
            reference_steps: N,
            ..Limits::default()
        };
        EXAMINED.with(|e| e.set(0));
        assert!(
            parameters(
                &native,
                profile,
                &limits,
                &control,
                unit.operation.request()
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
                .map(|(l, n, v, _)| (l.to_string(), n.to_string(), v.text().to_owned()))
                .collect(),
            native.body.as_ref().map(|b| b.text().to_owned()),
        )
    }
    fn p(location: &str, name: &str, value: &str) -> (String, String, String) {
        (location.into(), name.into(), value.into())
    }

    #[test]
    fn a_member_map_takes_named_members_and_literals() {
        let map = r#"{"path":{"id":"id"},"query":{"limit":"limit","v":{"const":"2024-01-01"}},"body":"task"}"#;
        assert_eq!(
            native(
                map,
                Some(r#"{"task":{"n":1.50},"id":"t-1","limit":10,"other":true}"#)
            ),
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
        // No input, or an input that is not an object, has no members.
        for input in [None, Some("[1]"), Some("7")] {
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
    fn a_path_expansion_is_never_longer_than_the_target_budget() {
        use crate::{Kind, Options, analysis};
        // One template naming the same parameter 2,048 times.
        let template: String = "/{id}".repeat(2048);
        let document = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Long", "version": "1"},
            "servers": [{"url": "https://a.test"}],
            "paths": {
                "/health": {"get": {"responses": {"204": {"description": "empty"}}}},
                template.as_str(): {"get": {
                    "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
                    "responses": {"204": {"description": "empty"}}
                }}
            }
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
        let profile = prepared
            .unit(&template, "get")
            .unwrap()
            .1
            .profile
            .as_ref()
            .unwrap();
        let input =
            JsonValue::parse(format!(r#"{{"path":{{"id":"{}"}}}}"#, "a".repeat(64))).unwrap();
        let native = identity(Some(&input), &Limits::default()).unwrap();
        let limits = Limits {
            target_bytes: 4096,
            ..Limits::default()
        };
        // The expansion would be 133,120 bytes; it refuses at the budget instead of being
        // built, and one that fits is written in full.
        let Err(Stop::Refused(why)) = expanded_path(&template, &native, profile, &limits) else {
            panic!("expected target limit")
        };
        assert_eq!(why.code(), "target-limit");
        assert_eq!(crate::test_reason::refusal_values(&why), ["4096"]);
        let fits = Limits {
            target_bytes: 2048 * 65,
            ..Limits::default()
        };
        let path = expanded_path(&template, &native, profile, &fits)
            .unwrap()
            .unwrap();
        assert_eq!(path.len(), 2048 * 65);
        let short = Limits {
            target_bytes: 2048 * 65 - 1,
            ..Limits::default()
        };
        assert!(expanded_path(&template, &native, profile, &short).is_err());
    }

    #[test]
    fn each_path_style_is_expanded_as_the_client_writes_it() {
        use crate::{Kind, Options, analysis};
        // Every path style and `explode`, with scalars, arrays and objects, compared with
        // the path of the target the client builds from the same values.
        let mut paths = serde_json_compat::Map::new();
        let styles = [
            ("simple", false),
            ("simple", true),
            ("label", false),
            ("label", true),
            ("matrix", false),
            ("matrix", true),
        ];
        for (style, explode) in styles {
            paths.insert(
                format!("/{style}/{explode}/{{p}}/x%2fy/{{p}}"),
                serde_json_compat::json!({"get": {
                    "parameters": [{"name": "p", "in": "path", "required": true, "style": style, "explode": explode, "schema": {}}],
                    "responses": {"204": {"description": "empty"}}
                }}),
            );
        }
        paths.insert(
            "/content/{p}".into(),
            serde_json_compat::json!({"get": {
                "parameters": [{"name": "p", "in": "path", "required": true, "content": {"application/json": {}}}],
                "responses": {"204": {"description": "empty"}}
            }}),
        );
        let document = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Styles", "version": "1"},
            "servers": [{"url": "https://a.test/base"}],
            "paths": paths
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
        let limits = Limits::default();
        let values = [
            r#""a b/c~é""#,
            r#""""#,
            "1e2",
            "-0.50",
            "true",
            r#"["x","y z",""]"#,
            r#"["","w"]"#,
            r#"{"b":"2","a":"1 1","é":""}"#,
            r#"{"k":""}"#,
            r#"[1,false]"#,
        ];
        let mut compared = 0;
        let templates = styles
            .iter()
            .map(|(style, explode)| format!("/{style}/{explode}/{{p}}/x%2fy/{{p}}"))
            .chain(["/content/{p}".to_owned()]);
        for template in templates {
            let (_, unit) = prepared.unit(&template, "get").unwrap();
            let profile = unit.profile.as_ref().unwrap();
            for value in values {
                let input = JsonValue::parse(format!(r#"{{"path":{{"p":{value}}}}}"#)).unwrap();
                let native = identity(Some(&input), &Limits::default()).unwrap();
                let control = std::sync::atomic::AtomicBool::new(false);
                // A value the adapter refuses before expanding, such as an empty `simple`
                // expansion, is not expanded at all.
                let Ok((given, _)) = parameters(
                    &native,
                    profile,
                    &limits,
                    &control,
                    unit.operation.request(),
                ) else {
                    continue;
                };
                let built = dynamic_openapi_client::advanced::prepare(given).0.ok();
                let expanded = expanded_path(&template, &native, profile, &limits);
                match (built, expanded) {
                    (Some(request), Ok(Some(path))) => {
                        let target = request.target();
                        let built = target.strip_prefix("https://a.test/base").unwrap();
                        assert_eq!(
                            analysis::uppercase_escapes(built),
                            path,
                            "{template} {value}"
                        );
                        compared += 1;
                    }
                    // The client refuses a value the adapter does not expand or refuses.
                    (None, Ok(None) | Err(_)) => {}
                    (built, expanded) => panic!(
                        "{template} {value}: the client built {:?}, the adapter expanded {:?}",
                        built.map(|r| r.target().to_owned()),
                        expanded.map_err(|e| format!("{e:?}"))
                    ),
                }
            }
        }
        assert!(compared >= 50, "{compared} expansions compared");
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
        assert!(canonical("p", value.view(), false, false, &limits, &mut budget, limit).is_ok());
        assert_eq!(budget, 0);
        let mut short = 100 * 201 - 1;
        assert_eq!(
            canonical("p", value.view(), false, false, &limits, &mut short, limit),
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
        assert_eq!(native(map, Some("[]")).1, None);
    }
}
