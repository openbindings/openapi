//! Binding data under the kinds: `{path, method, media?, partMedia?, responseMedia?, input?, output?, failure?}`.
//!
//! The data is closed. Any other member makes it not valid under the kind, except members
//! whose names begin with `x-`, which carry no meaning. `input` and `output` are each a
//! member map (an object) or a JSONata expression (a string); `failure` is an array of
//! response keys or a JSONata expression. No evaluator is adopted, so the expression forms
//! are valid data this implementation refuses before any effect.
use crate::{Message, Remedy, request::pointer_token};
use openbindings::{JsonKind, JsonRef};
use std::{borrow::Cow, collections::BTreeSet};

/// The Path Item method fields a binding's `method` names.
pub(crate) const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];
/// The native request's members, which a member map mirrors.
pub(crate) const NATIVE: [&str; 6] = ["path", "query", "header", "cookie", "body", "querystring"];

/// Why binding data cannot be acted on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unacted {
    /// The data is not valid under the kind: what is wrong, as a clause naming the member
    /// at fault and what the kind admits there.
    Invalid(&'static str, Cow<'static, str>),
    /// The data is valid but carries an expression, which needs an evaluator.
    Expression,
}
impl Unacted {
    const fn invalid(cause: &'static str, pointer: &'static str) -> Self {
        Self::Invalid(cause, Cow::Borrowed(pointer))
    }
    fn member(cause: &'static str, parent: &str, name: &str) -> Self {
        Self::Invalid(
            cause,
            Cow::Owned(format!("{parent}/{}", pointer_token(name))),
        )
    }
    /// The reason a call refuses such data, as a pull reports it.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Invalid(..) => "binding-data-invalid",
            Self::Expression => "adaptation-unimplemented",
        }
    }
}
const MEMBERS: &str = "the member is undefined. The defined members are path, method, media, partMedia, arrayFormat, responseMedia, input, output, failure and members beginning x-";
const INPUT_SHAPE: &str = "the input location must be an object of parameter slots. The map uses path, query, header and cookie objects keyed by parameter name, and one body slot. OpenAPI 3.2 also admits a querystring object keyed by parameter name. Each slot names an input member or gives a {\"const\": value} literal, and body also accepts \"*\". Header names must be distinct ignoring case";
const OUTPUT_SHAPE: &str = "output header slots must form an object of field names mapped to output member names. Field names are HTTP tokens distinct ignoring case. The body slot takes an output member's name or \"*\", and no output member may be named twice";
const NOT_OBJECT: Unacted = Unacted::invalid("the binding data is not an object", "");
const NAME: Unacted = Unacted::invalid("a member name holds an unpaired surrogate", "");
const PATH: Unacted = Unacted::invalid(
    "path is not a string beginning with /, a key of the Paths Object",
    "/path",
);
const METHOD: Unacted = Unacted::invalid(
    "method is not one of the lowercase Path Item method keys get, put, post, delete, options, head, patch and trace",
    "/method",
);
const MEDIA: Unacted = Unacted::invalid(
    "media is not a media type with no *, CR, LF or boundary parameter",
    "/media",
);
const PART_MEDIA: Unacted = Unacted::invalid(
    "partMedia must be an object of concrete media types with no *, CR or LF, keyed by distinct form member names",
    "/partMedia",
);
const RESPONSE_MEDIA: Unacted = Unacted::invalid(
    "responseMedia is not a media type with no *, CR, LF or q parameter",
    "/responseMedia",
);
const INPUT: Unacted = Unacted::invalid(
    "input is neither a member map nor a JSONata expression",
    "/input",
);
const OUTPUT: Unacted = Unacted::invalid(
    "output is neither an output member map nor a JSONata expression",
    "/output",
);
const FAILURE: Unacted = Unacted::invalid(
    "failure is neither a JSONata expression nor an array of distinct non-2xx response keys other than default, such as 404 or 5XX",
    "/failure",
);
/// Binding data this implementation can act on, borrowed from the binding.
pub(crate) struct BindingData<'a> {
    pub path: &'a str,
    pub method: &'a str,
    pub additional: bool,
    /// The request content's media type, when the binding names one.
    pub media: Option<&'a str>,
    /// The media type selected for each named multipart member.
    pub array_format: Option<JsonRef<'a>>,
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
        self.unusable_because(profile).map(|(reason, _, _)| reason)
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
    ) -> Option<(&'static str, Message, Remedy)> {
        if let Some((said, remedy)) = crate::formats::problem(self, profile) {
            return Some(("array-format-unusable", said, remedy));
        }
        if let Some((said, remedy)) = self
            .input
            .and_then(|map| crate::request::unusable(map, profile))
        {
            return Some(("member-map-unusable", said, remedy));
        }
        if let Some((said, remedy)) = self.rest_body_mismatch(profile) {
            return Some(("member-map-unusable", said, remedy));
        }
        if let Some(said) = self.unmatched_response(profile) {
            return Some((
                "response-media-unmatched",
                said,
                Remedy::binding_data("/responseMedia"),
            ));
        }
        if self.media.is_none()
            && let Some(body) = profile.body.as_ref().filter(|b| b.sole_malformed)
        {
            return Some((
                "request-media-unchosen",
                body.unchosen(None),
                Remedy::binding_data("/media").stated(),
            ));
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
                Remedy::binding_data("/media").stated(),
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
                Remedy::binding_data("/media"),
            )),
            Some(_) => None,
        }
    }

    pub(crate) fn rest_body_mismatch(
        &self,
        profile: &crate::analysis::Profile,
    ) -> Option<(Message, Remedy)> {
        if !matches!(Slot::read(self.input?.get("body")?, true), Some(Slot::Rest)) {
            return None;
        }
        let body = profile.body.as_ref()?;
        let (sent, _) = body.elect(self.media)?;
        let reason = match crate::media::Media::parse(sent)?.row() {
            crate::media::Row::Text => Message::from("a text media type sends a string (OA31-073). To send text, name one input member in the body slot and let that member supply a string."),
            crate::media::Row::Other => Message::default().value(crate::stop::quoted(sent)).fixed(" takes a Base64 string (OA31-073). To send those bytes, name one input member in the body slot and let that member supply a canonical Base64 string."),
            _ => return None,
        };
        let mut message =
            Message::from("The binding's body slot \"*\" gathers an object (OA31-043), and ")
                .part(&reason);
        let remedy = if let Some(media) = body.object_json_media() {
            message = message
                .fixed(" To send the gathered object, set the binding's media to ")
                .value(crate::stop::quoted(media))
                .fixed(".");
            Remedy::binding_data("/media")
        } else {
            Remedy::binding_data("/input/body")
        };
        Some((message, remedy.stated()))
    }
}

/// The top-level operation input members placed by this binding (OA31-044).
#[derive(Debug, PartialEq, Eq)]
pub struct InputMembers<'a> {
    /// Exact names taken by slots. A constant consumes no input member.
    pub names: BTreeSet<&'a str>,
    /// Whether the body slot takes all remaining members.
    pub rest: bool,
}

/// Read the places in a member map using binding data alone. Native input and
/// expressions do not declare a member map and give no report.
pub fn input_members(data: JsonRef<'_>) -> Option<InputMembers<'_>> {
    let map = data.get("input")?;
    member_map(map).ok()?;
    Some(mapped_members(map))
}

pub(crate) fn mapped_members(map: JsonRef<'_>) -> InputMembers<'_> {
    let mut taken = InputMembers {
        names: BTreeSet::new(),
        rest: false,
    };
    for part in map.members().into_iter().flatten() {
        if part.name.as_str() == Some("body") {
            match Slot::read(part.value, true) {
                Some(Slot::Member(name)) => {
                    taken.names.insert(name);
                }
                Some(Slot::Rest) => taken.rest = true,
                _ => {}
            }
        } else {
            for slot in part.value.members().into_iter().flatten() {
                if let Some(name) = slot.value.as_str() {
                    taken.names.insert(name);
                }
            }
        }
    }
    taken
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
        let mut header_seen = false;
        let parent = |cause| Unacted::invalid(cause, "/output");
        for slot in map
            .members()
            .ok_or_else(|| parent("output must be a member map"))?
        {
            let slot_name = slot
                .name
                .as_str()
                .ok_or_else(|| parent("an output location has an unpaired surrogate"))?;
            match slot_name {
                "body" if output.body.is_none() => {
                    let name = slot.value.as_str().ok_or_else(|| {
                        Unacted::invalid(
                            "the output body slot must name a member or use \"*\"",
                            "/output/body",
                        )
                    })?;
                    output.body = Some(if name == "*" {
                        Slot::Rest
                    } else {
                        if !members.insert(name) {
                            return Err(Unacted::invalid(
                                "the output member is already used",
                                "/output/body",
                            ));
                        }
                        Slot::Member(name)
                    });
                }
                "header" if !header_seen => {
                    header_seen = true;
                    let invalid_header = |cause| Unacted::invalid(cause, "/output/header");
                    let mut fields = BTreeSet::new();
                    for field in slot
                        .value
                        .members()
                        .ok_or_else(|| invalid_header(OUTPUT_SHAPE))?
                    {
                        let name = field.name.as_str().ok_or_else(|| {
                            invalid_header("an output header name has an unpaired surrogate")
                        })?;
                        let invalid = |cause| Unacted::member(cause, "/output/header", name);
                        let member = field
                            .value
                            .as_str()
                            .ok_or_else(|| invalid("the header slot must name an output member"))?;
                        let lower = name.to_ascii_lowercase();
                        if !token(name) {
                            return Err(invalid(
                                "the output header name is outside the HTTP field name grammar",
                            ));
                        }
                        if !fields.insert(lower.clone()) {
                            return Err(invalid(
                                "the output header name repeats another ignoring case",
                            ));
                        }
                        if !members.insert(member) {
                            return Err(invalid("the output member is already used"));
                        }
                        output.header.push((lower, member));
                    }
                }
                "body" | "header" => {
                    return Err(Unacted::member(
                        "the output location is repeated",
                        "/output",
                        slot_name,
                    ));
                }
                _ => {
                    return Err(Unacted::member(
                        "the output location is undefined",
                        "/output",
                        slot_name,
                    ));
                }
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
    pub fn for_kind(data: JsonRef<'a>, kind: crate::Kind) -> Result<Self, Unacted> {
        if kind != crate::Kind::OpenApi32 {
            if data.get("additionalMethod").is_some() {
                return Err(Unacted::member(MEMBERS, "", "additionalMethod"));
            }
            if data.get("method").and_then(|m| m.as_str()) == Some("query") {
                return Err(METHOD);
            }
            for location in ["input", "arrayFormat"] {
                if data
                    .get(location)
                    .and_then(|m| m.get("querystring"))
                    .is_some()
                {
                    return Err(Unacted::member(
                        "querystring is available only under the OpenAPI 3.2 kind",
                        &format!("/{location}"),
                        "querystring",
                    ));
                }
            }
        }
        Self::read(data)
    }
    pub fn read(data: JsonRef<'a>) -> Result<Self, Unacted> {
        let members = data.members().ok_or(NOT_OBJECT)?;
        let mut names = BTreeSet::new();
        let (mut path, mut method, mut media, mut input, mut failure, mut output) =
            (None, None, None, None, Vec::new(), None);
        let mut additional = false;
        let mut response_media = None;
        let mut part_media = None;
        let mut array_format = None;
        let mut expression = false;
        for member in members {
            let name = member.name.as_str().ok_or(NAME)?;
            if !names.insert(name) {
                return Err(Unacted::member("a member is repeated", "", name));
            }
            let value = member.value;
            match name {
                "path" => {
                    path = Some(value.as_str().filter(|p| p.starts_with('/')).ok_or(PATH)?);
                }
                "additionalMethod" | "method" if method.is_some() => {
                    return Err(Unacted::invalid(
                        "choose exactly one of method and additionalMethod",
                        "/additionalMethod",
                    ));
                }
                "additionalMethod" => {
                    additional = true;
                    method = Some(value.as_str().filter(|m| token(m)).ok_or_else(|| {
                        Unacted::invalid(
                            "additionalMethod must be an HTTP method token",
                            "/additionalMethod",
                        )
                    })?);
                }
                "method" => {
                    method = Some(
                        value
                            .as_str()
                            .filter(|m| METHODS.contains(m) || *m == "query")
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
                "arrayFormat" => {
                    let invalid = || {
                        Unacted::invalid(
                            "arrayFormat must map a location and exact field name to brackets, indices, repeat or comma",
                            "/arrayFormat",
                        )
                    };
                    let mut locations = BTreeSet::new();
                    for location in value.members().ok_or_else(invalid)? {
                        let at = location.name.as_str().ok_or_else(invalid)?;
                        if !matches!(at, "query" | "body" | "querystring") || !locations.insert(at)
                        {
                            return Err(invalid());
                        }
                        let mut names = BTreeSet::new();
                        for field in location.value.members().ok_or_else(invalid)? {
                            if !names.insert(field.name.as_str().ok_or_else(invalid)?)
                                || field
                                    .value
                                    .as_str()
                                    .and_then(crate::formats::parse)
                                    .is_none()
                            {
                                return Err(invalid());
                            }
                        }
                    }
                    array_format = Some(value);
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
                _ => return Err(Unacted::member(MEMBERS, "", name)),
            }
        }
        let (Some(path), Some(method)) = (path, method) else {
            return Err(if path.is_none() {
                Unacted::invalid("the target path is missing", "/path")
            } else {
                Unacted::invalid("the target method is missing", "/method")
            });
        };
        if expression {
            return Err(Unacted::Expression);
        }
        Ok(Self {
            path,
            method,
            additional,
            media,
            part_media,
            array_format,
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
    for member in map.members().ok_or(INPUT)? {
        let name = member.name.as_str().ok_or_else(|| {
            Unacted::invalid("an input location has an unpaired surrogate", "/input")
        })?;
        let invalid = |cause| Unacted::member(cause, "/input", name);
        if !NATIVE.contains(&name) {
            return Err(invalid("the input location is undefined"));
        }
        if !names.insert(name) {
            return Err(invalid("the input location is repeated"));
        }
        if name == "body" {
            Slot::read(member.value, true).ok_or_else(|| {
                invalid(
                    "the body slot must be an input member name, \"*\" or a single const member",
                )
            })?;
            continue;
        }
        let mut slots = BTreeSet::new();
        let parameters = member.value.members().ok_or_else(|| invalid(INPUT_SHAPE))?;
        for slot in parameters {
            let parameter = slot
                .name
                .as_str()
                .ok_or_else(|| invalid("a parameter slot name has an unpaired surrogate"))?;
            let invalid_slot = |cause| Unacted::member(cause, &format!("/input/{name}"), parameter);
            Slot::read(slot.value, false).ok_or_else(|| {
                invalid_slot(
                    "the parameter slot must be an input member name or a single const member",
                )
            })?;
            let key = if name == "header" {
                parameter.to_ascii_lowercase()
            } else {
                parameter.to_owned()
            };
            if !slots.insert(key) {
                return Err(invalid_slot("the parameter slot repeats an earlier slot"));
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
            assert!(matches!(read(text), Err(Unacted::Invalid(..))), "{text}");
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
            Err(Unacted::member(MEMBERS, "", "other"))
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
