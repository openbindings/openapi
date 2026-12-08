//! Binding data under the kinds: `{path, method, media?, partMedia?, responseMedia?, input?, output?, failure?}`.
//!
//! The data is closed. Any other member makes it not valid under the kind, except members
//! whose names begin with `x-`, which carry no meaning. `input` and `output` are each a
//! member map (an object) or a JSONata expression (a string); `failure` is an array of
//! response keys or a JSONata expression. No evaluator is adopted, so the expression forms
//! are valid data this implementation refuses before any effect.
use crate::Message;
use openbindings::{JsonKind, JsonRef};
use std::collections::BTreeSet;

/// The Path Item method fields a binding's `method` names.
const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];
/// The native request's members, which a member map mirrors.
pub(crate) const NATIVE: [&str; 5] = ["path", "query", "header", "cookie", "body"];

/// Why binding data cannot be acted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unacted {
    /// The data is not valid under the kind: what is wrong, as a clause naming the member
    /// at fault and what the kind admits there.
    Invalid(&'static str),
    /// The data is valid but carries an expression, which needs an evaluator.
    Expression,
}
impl Unacted {
    /// The reason a call refuses such data, as a pull reports it.
    pub fn reason(self) -> &'static str {
        match self {
            Self::Invalid(_) => "binding-data-invalid",
            Self::Expression => "adaptation-unimplemented",
        }
    }
}
const NOT_OBJECT: Unacted = Unacted::Invalid("the binding data is not an object");
const NAME: Unacted = Unacted::Invalid("a member name holds an unpaired surrogate");
const REPEATED: Unacted = Unacted::Invalid("a member name is repeated");
const PATH: Unacted =
    Unacted::Invalid("path is not a string beginning with /, a key of the Paths Object");
const METHOD: Unacted = Unacted::Invalid(
    "method is not one of the lowercase Path Item method keys get, put, post, delete, options, head, patch and trace",
);
const MEDIA: Unacted =
    Unacted::Invalid("media is not a media type with no *, CR, LF or boundary parameter");
const PART_MEDIA: Unacted = Unacted::Invalid(
    "partMedia must be an object of concrete media types with no *, CR or LF, keyed by distinct form member names",
);
const RESPONSE_MEDIA: Unacted =
    Unacted::Invalid("responseMedia is not a media type with no *, CR, LF or q parameter");
const INPUT: Unacted = Unacted::Invalid("input is neither a member map nor a JSONata expression");
const OUTPUT: Unacted =
    Unacted::Invalid("output is neither an output member map nor a JSONata expression");
const FAILURE: Unacted = Unacted::Invalid(
    "failure is neither a JSONata expression nor an array of distinct non-2xx response keys other than default, such as 404 or 5XX",
);
const UNDEFINED: Unacted = Unacted::Invalid(
    "it holds a member the kind does not define. The members are path, method, media, partMedia, responseMedia, input, output, failure and members beginning x-",
);
const TARGET: Unacted = Unacted::Invalid("it lacks path or method, which name the target");
const MAP: Unacted = Unacted::Invalid(
    "input is not the native request's shape: path, query, header and cookie each an object of slots by parameter name, body one slot, a slot being an input member's name or {\"const\": value}, body also \"*\", and no two header slots equal ignoring case",
);
const OUTPUT_MAP: Unacted = Unacted::Invalid(
    "output is not an output member map: body an output member's name or \"*\", header an object of field names, tokens none repeated ignoring case, to output member names, and no output member named twice",
);

/// Binding data this implementation can act on, borrowed from the binding.
pub(crate) struct BindingData<'a> {
    pub path: &'a str,
    pub method: &'a str,
    /// The request content's media type, when the binding names one.
    pub media: Option<&'a str>,
    /// The media type selected for each named multipart member.
    pub part_media: Option<JsonRef<'a>>,
    /// The representation selected for final success content.
    pub response_media: Option<crate::media::Media>,
    /// The member map, when `input` is one; without it the input is the native request.
    pub input: Option<JsonRef<'a>>,
    /// The response keys `failure` maps, empty without `failure`.
    pub failure: Vec<Selector>,
    /// The output member map, when `output` is one; without it a 2xx's value is the
    /// output value.
    pub output: Option<OutputMap<'a>>,
}

impl BindingData<'_> {
    /// Why a call cannot use this data with `profile`'s target, before it reads its input, or
    /// `None` when it can: a member map slot naming a parameter the target does not declare
    /// in that location, or a `body` slot for a target without a request body
    /// (`member-map-unusable`), and a `media` with no body declaration or no match for required content.
    /// A call refuses with this reason, and a pull proposes a repair only where it is `None`.
    pub fn unusable(&self, profile: &crate::analysis::Profile) -> Option<&'static str> {
        self.unusable_because(profile).map(|(reason, _)| reason)
    }
    pub(crate) fn unmatched_response(&self, profile: &crate::analysis::Profile) -> Option<Message> {
        let selected = self.response_media.as_ref()?;
        (!profile.responses.supports(selected)).then(|| {
            Message::from("The binding's responseMedia ")
                .value(crate::stop::quoted(&selected.canonical()))
                .fixed(" matches no content key for a 2xx response (OA31-105).")
        })
    }
    /// [`Self::unusable`], with what a refusal says: the slot or `media` at fault, the rule,
    /// and what to change.
    pub fn unusable_because(
        &self,
        profile: &crate::analysis::Profile,
    ) -> Option<(&'static str, Message)> {
        if let Some(said) = self
            .input
            .and_then(|map| crate::request::unusable(map, profile))
        {
            return Some(("member-map-unusable", said));
        }
        if let Some(said) = self.unmatched_response(profile) {
            return Some(("response-media-unmatched", said));
        }
        let media = self.media?;
        let quoted = crate::stop::quoted(media);
        match &profile.body {
            None => Some((
                "media-unmatched",
                Message::from("The binding names the request media ")
                    .value(quoted)
                    .fixed(concat!(
                        ", and the operation declares no request body (OA31-024); ",
                        "remove media.",
                    )),
            )),
            Some(body) if profile.body_required && !body.matches(media) => Some((
                "media-unmatched",
                Message::from("The binding's media ")
                    .value(quoted)
                    .fixed(concat!(
                        " matches no declared request media key, or two equally ",
                        "specific ones, so the required body cannot be sent ",
                        "(OA31-033); the keys are ",
                    ))
                    .part(&body.keys())
                    .fixed("."),
            )),
            Some(_) => None,
        }
    }
}

/// The fields named by an output map that OA31-123 always leaves out of the
/// response view, with a warning suitable for validation or a pull notice.
pub fn unexposed_output_headers(data: JsonRef<'_>) -> impl Iterator<Item = (&str, String)> {
    data.get("output").and_then(|m| m.get("header")).and_then(|h| h.members())
        .into_iter().flatten().filter_map(|field| {
            let name = field.name.as_str()?;
            let member = field.value.as_str()?;
            crate::response::ABSENT.iter().any(|absent| name.eq_ignore_ascii_case(absent)).then(|| (
                name, format!("The output map names the header {}. The response view always omits this field, so it cannot supply the output member {} (OA31-123).",
                crate::stop::quoted(name), crate::stop::quoted(member))
            ))
        })
}

/// An output member map: the response view's shape with each value replaced by the name
/// of the output member that holds it. Nothing is evaluated.
pub(crate) struct OutputMap<'a> {
    /// The output member holding the value the content becomes, or `"*"` for its members.
    pub body: Option<Slot<'a>>,
    /// Each header field's lowercase name, with the output member holding its value.
    pub header: Vec<(String, &'a str)>,
}
impl<'a> OutputMap<'a> {
    /// Read an `output` object: `body` names a member or is `"*"`; `header` maps field
    /// names, tokens none of which is repeated ignoring case, to member names. No output
    /// member is named twice.
    fn read(map: JsonRef<'a>) -> Result<Self, Unacted> {
        let mut output = Self {
            body: None,
            header: Vec::new(),
        };
        let mut members = BTreeSet::new();
        for slot in map.members().ok_or(OUTPUT_MAP)? {
            match slot.name.as_str() {
                Some("body") if output.body.is_none() => {
                    let name = slot.value.as_str().ok_or(OUTPUT_MAP)?;
                    output.body = Some(if name == "*" {
                        Slot::Rest
                    } else {
                        if !members.insert(name) {
                            return Err(OUTPUT_MAP);
                        }
                        Slot::Member(name)
                    });
                }
                Some("header") if output.header.is_empty() => {
                    let mut fields = BTreeSet::new();
                    for field in slot.value.members().ok_or(OUTPUT_MAP)? {
                        let name = field.name.as_str().ok_or(OUTPUT_MAP)?;
                        let member = field.value.as_str().ok_or(OUTPUT_MAP)?;
                        let lower = name.to_ascii_lowercase();
                        if !token(name) || !fields.insert(lower.clone()) || !members.insert(member)
                        {
                            return Err(OUTPUT_MAP);
                        }
                        output.header.push((lower, member));
                    }
                }
                _ => return Err(OUTPUT_MAP),
            }
        }
        Ok(output)
    }
}
/// Whether `name` is a token (RFC 9110 section 5.6.2), as a field name must be.
fn token(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}
impl<'a> BindingData<'a> {
    /// Read binding data. An invalid member outranks an expression.
    pub fn read(data: JsonRef<'a>) -> Result<Self, Unacted> {
        let members = data.members().ok_or(NOT_OBJECT)?;
        let mut names = BTreeSet::new();
        let (mut path, mut method, mut media, mut input, mut failure, mut output) =
            (None, None, None, None, Vec::new(), None);
        let mut response_media = None;
        let mut part_media = None;
        let mut expression = false;
        for member in members {
            let name = member.name.as_str().ok_or(NAME)?;
            if !names.insert(name) {
                return Err(REPEATED);
            }
            let value = member.value;
            match name {
                "path" => {
                    path = Some(value.as_str().filter(|p| p.starts_with('/')).ok_or(PATH)?);
                }
                "method" => {
                    method = Some(
                        value
                            .as_str()
                            .filter(|m| METHODS.contains(m))
                            .ok_or(METHOD)?,
                    );
                }
                "media" => {
                    media = Some(
                        value
                            .as_str()
                            .filter(|m| crate::media::valid(m))
                            .ok_or(MEDIA)?,
                    );
                }
                "partMedia" => {
                    let mut members = BTreeSet::new();
                    for choice in value.members().ok_or(PART_MEDIA)? {
                        let name = choice.name.as_str().ok_or(PART_MEDIA)?;
                        if !members.insert(name)
                            || !choice.value.as_str().is_some_and(|media| {
                                !media.contains('*') && crate::media::Media::parse(media).is_some()
                            })
                        {
                            return Err(PART_MEDIA);
                        }
                    }
                    part_media = Some(value);
                }
                "responseMedia" => {
                    response_media = Some(
                        value
                            .as_str()
                            .filter(|s| !s.contains('*'))
                            .and_then(crate::media::Media::parse)
                            .filter(|m| m.parameter("q").is_none())
                            .ok_or(RESPONSE_MEDIA)?,
                    );
                }
                "input" => match value.kind() {
                    JsonKind::String => expression = true,
                    JsonKind::Object => {
                        member_map(value)?;
                        input = Some(value);
                    }
                    _ => return Err(INPUT),
                },
                "output" => match value.kind() {
                    JsonKind::String => expression = true,
                    JsonKind::Object => output = Some(OutputMap::read(value)?),
                    _ => return Err(OUTPUT),
                },
                "failure" => match value.kind() {
                    JsonKind::String => expression = true,
                    JsonKind::Array => {
                        for key in value.elements().ok_or(FAILURE)? {
                            let key = key.as_str().and_then(Selector::parse).ok_or(FAILURE)?;
                            // The keys are distinct.
                            if failure.contains(&key) {
                                return Err(FAILURE);
                            }
                            failure.push(key);
                        }
                    }
                    _ => return Err(FAILURE),
                },
                _ if name.starts_with("x-") => {}
                _ => return Err(UNDEFINED),
            }
        }
        let (Some(path), Some(method)) = (path, method) else {
            return Err(TARGET);
        };
        if expression {
            return Err(Unacted::Expression);
        }
        Ok(Self {
            path,
            method,
            media,
            part_media,
            response_media,
            input,
            failure,
            output,
        })
    }
}

/// One slot of a member map: the name of the input member that supplies it, or a literal.
#[derive(Clone, Copy)]
pub(crate) enum Slot<'a> {
    Member(&'a str),
    /// The body slot `"*"`: the input's members that no other slot names.
    Rest,
    Const(JsonRef<'a>),
}
impl<'a> Slot<'a> {
    /// A slot's value as written in the map; `body` admits `"*"`.
    pub fn read(value: JsonRef<'a>, body: bool) -> Option<Self> {
        match value.kind() {
            JsonKind::String => {
                let name = value.as_str()?;
                Some(if body && name == "*" {
                    Self::Rest
                } else {
                    Self::Member(name)
                })
            }
            JsonKind::Object => {
                let mut members = value.members()?;
                let only = members.next()?;
                (members.next().is_none() && only.name.as_str() == Some("const"))
                    .then_some(Self::Const(only.value))
            }
            _ => None,
        }
    }
}

/// Check a member map's shape: the native request's members only, each parameter location
/// an object of slots, `body` one slot. Two `header` slots equal ignoring ASCII case make
/// the binding unusable; whether each slot names a declared parameter is the target's.
fn member_map(map: JsonRef<'_>) -> Result<(), Unacted> {
    let mut names = BTreeSet::new();
    for member in map.members().ok_or(MAP)? {
        let name = member.name.as_str().ok_or(MAP)?;
        if !NATIVE.contains(&name) || !names.insert(name) {
            return Err(MAP);
        }
        if name == "body" {
            Slot::read(member.value, true).ok_or(MAP)?;
            continue;
        }
        let mut slots = BTreeSet::new();
        for slot in member.value.members().ok_or(MAP)? {
            let parameter = slot.name.as_str().ok_or(MAP)?;
            Slot::read(slot.value, false).ok_or(MAP)?;
            let key = if name == "header" {
                parameter.to_ascii_lowercase()
            } else {
                parameter.to_owned()
            };
            if !slots.insert(key) {
                return Err(MAP);
            }
        }
    }
    Ok(())
}

/// A response key in OpenAPI Responses syntax for a non-2xx status, other than `default`:
/// a 3xx, 4xx or 5xx status code, or a class such as `4XX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Selector {
    Code(u16),
    Class(u16),
}
impl Selector {
    fn parse(key: &str) -> Option<Self> {
        let bytes = key.as_bytes();
        if bytes.len() != 3 || !(b'3'..=b'5').contains(&bytes[0]) {
            return None;
        }
        let class = u16::from(bytes[0] - b'0');
        if &bytes[1..] == b"XX" {
            return Some(Self::Class(class));
        }
        bytes[1..]
            .iter()
            .all(u8::is_ascii_digit)
            .then(|| key.parse().ok().map(Self::Code))
            .flatten()
    }
    /// Whether a final response of `status` matches this key.
    pub fn matches(self, status: u16) -> bool {
        match self {
            Self::Code(code) => code == status,
            Self::Class(class) => status / 100 == class,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openbindings::JsonValue;

    fn read(text: &str) -> Result<(), Unacted> {
        let value = JsonValue::parse(text).unwrap();
        BindingData::read(value.view()).map(|_| ())
    }

    #[test]
    fn data_is_closed_but_for_extension_members() {
        assert_eq!(read(r#"{"path":"/a","method":"get"}"#), Ok(()));
        assert_eq!(
            read(r#"{"path":"/a","method":"get","x-note":{"any":1}}"#),
            Ok(())
        );
        assert_eq!(
            read(r#"{"path":"/a","method":"get","media":"application/json"}"#),
            Ok(())
        );
        for output in [
            r#"{}"#,
            r#"{"body":"task"}"#,
            r#"{"body":"*","header":{"ETag":"etag","x-total":"total"}}"#,
        ] {
            assert_eq!(
                read(&format!(
                    r#"{{"path":"/a","method":"get","output":{output}}}"#
                )),
                Ok(()),
                "{output}"
            );
        }
        for text in [
            r#"{"path":"/a","method":"get","faliure":["404"]}"#,
            r#"{"path":"/a","method":"GET"}"#,
            r#"{"path":"a","method":"get"}"#,
            r#"{"path":"/a"}"#,
            r#"{"path":"/a","method":"get","media":1}"#,
            r#"{"path":"/a","method":"get","output":[]}"#,
            r#"{"path":"/a","method":"get","output":{"status":"s"}}"#,
            r#"{"path":"/a","method":"get","output":{"body":1}}"#,
            r#"{"path":"/a","method":"get","output":{"header":{"bad name":"a"}}}"#,
            r#"{"path":"/a","method":"get","output":{"header":{"ETag":"a","etag":"b"}}}"#,
            r#"{"path":"/a","method":"get","output":{"body":"a","header":{"etag":"a"}}}"#,
            r#"{"path":"/a","method":"get","output":{"header":{"etag":"a","date":"a"}}}"#,
            r#"{"path":"/a","method":"get","failure":["default"]}"#,
            r#"{"path":"/a","method":"get","failure":["4xx"]}"#,
            r#"{"path":"/a","method":"get","failure":["600"]}"#,
            r#"{"path":"/a","method":"get","failure":["200"]}"#,
            r#"{"path":"/a","method":"get","failure":["1XX"]}"#,
            r#"{"path":"/a","method":"get","failure":["404","404"]}"#,
            r#"{"path":"/a","method":"get","input":{"other":{}}}"#,
            r#"{"path":"/a","method":"get","input":{"query":{"a":1}}}"#,
            r#"{"path":"/a","method":"get","input":{"query":{"a":{"const":1,"x":2}}}}"#,
            r#"{"path":"/a","method":"get","input":{"header":{"A":"a","a":"b"}}}"#,
            r#"[]"#,
        ] {
            assert!(matches!(read(text), Err(Unacted::Invalid(_))), "{text}");
        }
        for text in [
            r#"{"path":"/a","method":"get","input":"$"}"#,
            r#"{"path":"/a","method":"get","output":"$"}"#,
            r#"{"path":"/a","method":"get","failure":"$status = 404"}"#,
        ] {
            assert_eq!(read(text), Err(Unacted::Expression), "{text}");
        }
        // An invalid member outranks an expression.
        assert_eq!(
            read(r#"{"path":"/a","method":"get","output":"$","other":1}"#),
            Err(UNDEFINED)
        );
    }

    #[test]
    fn failure_keys_select_codes_and_classes() {
        let value =
            JsonValue::parse(r#"{"path":"/a","method":"get","failure":["404","5XX","3XX"]}"#)
                .unwrap();
        let data = BindingData::read(value.view()).unwrap();
        for (status, mapped) in [
            (404, true),
            (403, false),
            (503, true),
            (599, true),
            (304, true),
        ] {
            let maps = data.failure.iter().any(|key| key.matches(status));
            assert_eq!(maps, mapped, "{status}");
        }
    }
}
