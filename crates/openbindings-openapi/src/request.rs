//! The native request `{path, query, header, cookie, body}`: the operation's input value
//! itself, or what a binding's member map takes from it.
//!
//! A member map is the native request's shape with each value replaced by the name of the
//! top-level input member that supplies it, `{"const": <value>}` for a literal, or, for
//! `body`, `"*"` for the input's members that no other slot names. Nothing is evaluated: a
//! slot whose member is absent is omitted, a member present as `null` supplies `null`, and
//! members the map does not name never reach the request. No schema of the description is
//! evaluated either: the value's own JSON type selects how it is written.
use crate::{
    analysis::{Profile, Representation},
    binding::{NATIVE, Slot},
};
use dynamic_openapi_client::{Limits, ParameterLocation, RequestBuilder, exact::Value};
use openbindings::{JsonKind, JsonRef, JsonValue, WorkControl};
use openbindings_invocation::InvocationError;
use std::{borrow::Cow, collections::BTreeSet};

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

/// One native request: its parameters in the order it presents them, and its body.
pub(crate) struct Native<'a> {
    parameters: Vec<(&'static str, &'a str, JsonRef<'a>)>,
    pub body: Option<Body<'a>>,
}

/// The input value as the native request. No value is the native request with nothing in
/// it. Any member outside the native request refuses, and so does a repeated member name
/// anywhere in the value, which the kinds allow.
pub(crate) fn identity(value: Option<&JsonValue>) -> Result<Native<'_>, InvocationError> {
    let refused = InvocationError::refused;
    let mut native = Native {
        parameters: Vec::new(),
        body: None,
    };
    let Some(value) = value else {
        return Ok(native);
    };
    if value.has_duplicate_names() {
        return Err(refused());
    }
    for member in value.view().members().ok_or_else(refused)? {
        let name = member.name.as_str().ok_or_else(refused)?;
        let location = NATIVE
            .iter()
            .find(|n| **n == name)
            .copied()
            .ok_or_else(refused)?;
        if location == "body" {
            native.body = Some(Body::Value(member.value));
            continue;
        }
        for parameter in member.value.members().ok_or_else(refused)? {
            let parameter_name = parameter.name.as_str().ok_or_else(refused)?;
            native
                .parameters
                .push((location, parameter_name, parameter.value));
        }
    }
    Ok(native)
}

/// What a member map takes from the input value. An input that is not an object has no
/// members, so every member slot is omitted; literals are supplied whatever the input. A
/// repeated member name anywhere in the value refuses, which the kinds allow.
pub(crate) fn mapped<'a>(
    map: JsonRef<'a>,
    value: Option<&'a JsonValue>,
) -> Result<Native<'a>, InvocationError> {
    let refused = InvocationError::refused;
    if value.is_some_and(JsonValue::has_duplicate_names) {
        return Err(refused());
    }
    let input = value.and_then(|v| v.view().members().map(|_| v.view()));
    let member = |name: &str| input.and_then(|i| i.get(name));
    let mut native = Native {
        parameters: Vec::new(),
        body: None,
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
                Slot::Member(name) => member(name).map(Body::Value),
                Slot::Const(value) => Some(Body::Value(value)),
                Slot::Rest => {
                    rest = true;
                    None
                }
            };
            continue;
        }
        for slot in location.value.members().ok_or_else(refused)? {
            let parameter = slot.name.as_str().ok_or_else(refused)?;
            let supplied = match Slot::read(slot.value, false).ok_or_else(refused)? {
                Slot::Member(name) => {
                    named.insert(name);
                    member(name)
                }
                Slot::Const(value) => Some(value),
                Slot::Rest => return Err(refused()),
            };
            if let Some(supplied) = supplied {
                native.parameters.push((location_name, parameter, supplied));
            }
        }
    }
    if rest && let Some(input) = input {
        let mut text = String::from("{");
        for member in input.members().ok_or_else(refused)? {
            let name = member.name.as_str().ok_or_else(refused)?;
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
        native.body = Some(Body::Rest(JsonValue::parse(text).map_err(|_| refused())?));
    }
    Ok(native)
}

/// Whether a member map can be used with the target: each parameter slot names a
/// parameter the target declares in that location, and a `body` slot needs a declared
/// request body.
pub(crate) fn usable(map: JsonRef<'_>, profile: &Profile) -> bool {
    map.members().is_some_and(|mut locations| {
        locations.all(|location| match location.name.as_str() {
            Some("body") => profile.body.is_some(),
            Some(name) => location.value.members().is_some_and(|mut slots| {
                slots.all(|slot| {
                    slot.name
                        .as_str()
                        .is_some_and(|parameter| profile.declares(name, parameter))
                })
            }),
            None => false,
        })
    })
}

/// Give the native request's parameters to the builder, after the checks that need no
/// context: each names a parameter the target declares in its location; a null value, an
/// empty array and an empty object are undefined and contribute nothing; a value with a
/// style is a scalar, or an array or object of scalars; a `content` parameter's value is its
/// representation; a path value that would be an empty segment cannot be sent; every
/// required parameter is present and defined; and a body is present exactly where the
/// target declares one and requires it, or allows it.
pub(crate) fn parameters(
    native: &Native<'_>,
    profile: &Profile,
    limits: &Limits,
    control: &dyn WorkControl,
    mut input: RequestBuilder,
) -> Result<RequestBuilder, InvocationError> {
    let refused = InvocationError::refused;
    if native.parameters.len() > limits.reference_steps {
        return Err(refused());
    }
    // The parameters that contribute something: a null value, an empty array and an empty
    // object are undefined (RFC 6570 section 2.3) and contribute nothing.
    let mut defined = Vec::with_capacity(native.parameters.len());
    for (location, name, value) in &native.parameters {
        if control.is_cancelled() {
            return Err(InvocationError::cancelled());
        }
        if !profile.declares(location, name) {
            return Err(refused());
        }
        if undefined(*value) {
            continue;
        }
        // Header names compare ignoring ASCII case; a value for a header or cookie parameter
        // whose field or pair cannot be sent is refused. A cookie parameter is one pair, so
        // it carries one scalar.
        let compared = if *location == "header" {
            Cow::Owned(name.to_ascii_lowercase())
        } else {
            Cow::Borrowed(*name)
        };
        let content = profile
            .content
            .get(&(*location, compared.to_string()))
            .copied();
        if profile
            .unsendable
            .contains(&(*location, compared.to_string()))
            || (content.is_none()
                && *location == "cookie"
                && matches!(value.kind(), JsonKind::Array | JsonKind::Object))
        {
            return Err(refused());
        }
        defined.push((*location, compared));
        let parameter_location = match *location {
            "path" => ParameterLocation::Path,
            "query" => ParameterLocation::Query,
            "header" => ParameterLocation::Header,
            _ => ParameterLocation::Cookie,
        };
        if let Some(content) = content {
            let text = represented(*value, content, location, limits).ok_or_else(refused)?;
            let value = Value::parse(text.as_bytes(), limits.clone()).map_err(|_| refused())?;
            input = input.parameter_exact(parameter_location, name, &value);
            continue;
        }
        // A `simple` path expansion that is empty names another resource.
        if *location == "path"
            && profile.simple_paths.contains(*name)
            && (value.as_str() == Some("")
                || value.elements().is_some_and(|mut items| {
                    items.next().and_then(|i| i.as_str()) == Some("") && items.next().is_none()
                }))
        {
            return Err(refused());
        }
        let text = canonical(*value, *location == "header", limits).ok_or_else(refused)?;
        let value = Value::parse(text.as_bytes(), limits.clone()).map_err(|_| refused())?;
        input = input.parameter_exact(parameter_location, name, &value);
    }
    // An absent or undefined required parameter, every path parameter included, cannot be
    // sent.
    for (location, name) in profile.required() {
        if !defined.iter().any(|(l, n)| *l == location && n == name) {
            return Err(refused());
        }
    }
    match (&native.body, &profile.body) {
        (Some(_), None) => Err(refused()),
        (None, Some(_)) if profile.body_required => Err(refused()),
        _ => Ok(input),
    }
}

/// The path a templated Paths key expands to with the native request's path values, each
/// written as the client writes a scalar in `simple` style: its text, with every octet
/// outside RFC 3986's unreserved set percent-encoded in uppercase. `None` when a value is
/// not a scalar in `simple` style, whose expansion only the client writes.
pub(crate) fn expanded_path(
    template: &str,
    native: &Native<'_>,
    profile: &Profile,
    limits: &Limits,
) -> Option<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let close = rest[open..].find('}')? + open;
        let name = &rest[open + 1..close];
        if !profile.simple_paths.contains(name) {
            return None;
        }
        let value = native
            .parameters
            .iter()
            .find(|(location, n, _)| *location == "path" && *n == name)
            .map(|(_, _, value)| *value)?;
        let text = match value.kind() {
            JsonKind::String => Cow::Borrowed(value.as_str()?),
            JsonKind::Boolean => Cow::Borrowed(value.text()),
            JsonKind::Number => {
                crate::number::canonical(value.number_text()?, limits.number_conversion_chars)?
            }
            _ => return None,
        };
        for byte in text.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                out.push(char::from(byte));
            } else {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// A parameter value as the client serializes it under a style: a scalar, an array of
/// scalars, or an object of scalars with its members in ascending order of their names'
/// UTF-16 code units. A number is the canonical decimal numeral of its exact value, within
/// the client's numeral limit. `None` when the value cannot be sent: an item or member
/// value that is an array, an object or null, which OAS leaves undefined, or, in a header,
/// an item or member holding `,` or `=`, which the recipient could not tell from the
/// delimiters.
fn canonical(value: JsonRef<'_>, header: bool, limits: &Limits) -> Option<String> {
    fn scalar(value: JsonRef<'_>, chars: usize) -> Option<Cow<'_, str>> {
        match value.kind() {
            JsonKind::String | JsonKind::Boolean => Some(Cow::Borrowed(value.text())),
            JsonKind::Number => crate::number::canonical(value.number_text()?, chars),
            _ => None,
        }
    }
    let chars = limits.number_conversion_chars;
    let delimited = |text: &str| header && text.contains([',', '=']);
    match value.kind() {
        JsonKind::Array => {
            let mut text = String::from("[");
            for (i, item) in value.elements()?.enumerate() {
                if i > 0 {
                    text.push(',');
                }
                if item.as_str().is_some_and(delimited) {
                    return None;
                }
                text.push_str(&scalar(item, chars)?);
            }
            text.push(']');
            Some(text)
        }
        JsonKind::Object => {
            let mut members: Vec<_> = value.members()?.collect();
            for member in &members {
                if member.name.as_str().is_none_or(delimited)
                    || member.value.as_str().is_some_and(delimited)
                {
                    return None;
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
                text.push_str(&scalar(member.value, chars)?);
            }
            text.push('}');
            Some(text)
        }
        _ => scalar(value, chars).map(Cow::into_owned),
    }
}

/// A `content` parameter's value as the JSON text the client takes for it (OA31-063): under
/// JSON, its compact JSON text, which the client writes as it is; under text, a JSON string
/// of a string's characters or a number's or boolean's text. The client percent-encodes
/// the representation once in a path, form-serializes it in a query and sends it as it is
/// in a header or cookie. `None` when it cannot be sent: an array or object under text, a
/// non-ASCII string under text without `charset=utf-8`, a path representation that is
/// empty, `.` or `..`, or a cookie representation that is not cookie-octets. In a query, a
/// line break in text is first made CR LF, as a media-branch form value's is (OA31-081).
fn represented(
    value: JsonRef<'_>,
    content: Representation,
    location: &str,
    limits: &Limits,
) -> Option<String> {
    let chars = limits.number_conversion_chars;
    let (representation, json) = match content {
        Representation::Json => {
            let text = crate::form::compact(value, chars)?;
            (Cow::Owned(text), true)
        }
        Representation::Text { utf8 } => {
            let text = match value.kind() {
                JsonKind::String => Cow::Borrowed(value.as_str()?),
                JsonKind::Boolean => Cow::Borrowed(value.text()),
                JsonKind::Number => crate::number::canonical(value.number_text()?, chars)?,
                _ => return None,
            };
            if !utf8 && !text.is_ascii() {
                return None;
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
    match location {
        "path" if matches!(representation.as_ref(), "" | "." | "..") => return None,
        "cookie" if !crate::analysis::cookie_octets(&representation) => return None,
        _ => {}
    }
    Some(if json {
        representation.into_owned()
    } else {
        serde_json_compat::to_string(representation.as_ref()).ok()?
    })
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
mod tests {
    use super::*;

    fn native(map: &str, input: Option<&str>) -> (Vec<(String, String, String)>, Option<String>) {
        let map = JsonValue::parse(map).unwrap();
        let input = input.map(|i| JsonValue::parse(i).unwrap());
        let native = mapped(map.view(), input.as_ref()).unwrap();
        (
            native
                .parameters
                .iter()
                .map(|(l, n, v)| (l.to_string(), n.to_string(), v.text().to_owned()))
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
