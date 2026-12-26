//! Binding data under the kinds: `{path, method, media?, partMedia?, querystringPartMedia?, responseMedia?, responseRecords?, input?, output?, failure?}`.
//!
//! The data is closed. Any other member makes it not valid under the kind, except members
//! whose names begin with `x-`, which carry no meaning. `input` and `output` are each a
//! member map (an object) or a JSONata expression (a string); `failure` is an array of
//! response keys or a JSONata expression. Reading takes an expression as text, and
//! [`crate::expression`] checks and evaluates it.
use crate::{Message, RefusalClass, Remedy, request::pointer_token};
use openbindings::{JsonKind, JsonRef};
use std::{borrow::Cow, collections::BTreeSet};

/// The Path Item method fields a binding's `method` names.
pub(crate) const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];
/// The native request's members, which a member map mirrors.
pub(crate) const NATIVE: [&str; 9] = [
    "path",
    "query",
    "header",
    "cookie",
    "body",
    "querystring",
    FORM_DATA,
    FILE_NAMES,
    PART_HEADERS,
];
/// The member that gives a Swagger 2.0 form's parameters (OA20-019).
pub(crate) const FORM_DATA: &str = "formData";
/// The member that names the files of a `multipart/form-data` body, by form member (OA31-136).
pub(crate) const FILE_NAMES: &str = "filename";

/// The member that gives the headers of a body's unnamed parts under 3.2, by JSON Pointer into
/// the body (OA32-043).
pub(crate) const PART_HEADERS: &str = "partHeaders";

/// Why binding data cannot be acted on: it is not valid under the kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unacted {
    /// What is wrong, as a clause naming the member at fault and what the kind admits there.
    pub cause: &'static str,
    /// Where it is in the data.
    pub pointer: Cow<'static, str>,
}
impl Unacted {
    pub const fn invalid(cause: &'static str, pointer: &'static str) -> Self {
        let pointer = Cow::Borrowed(pointer);
        Self { cause, pointer }
    }
    fn member(cause: &'static str, parent: &str, name: &str) -> Self {
        let pointer = Cow::Owned(format!("{parent}/{}", pointer_token(name)));
        Self { cause, pointer }
    }
}
const MEMBERS: &str = "the member is undefined. The defined members are path, method, media, partMedia, arrayFormat, responseMedia, responseRecords, input, output, failure and members beginning x-";
const INPUT_SHAPE: &str = "the input location must be an object of parameter or file name slots";
const OUTPUT_SHAPE: &str = "the header slots must be an object of field names and output members";
const NOT_OBJECT: Unacted = Unacted::invalid("the binding data is not an object", "");
const NAME: Unacted = Unacted::invalid("a member name holds an unpaired surrogate", "");
const PATH: Unacted = Unacted::invalid(
    "path is not a string beginning with /, a key of the Paths Object",
    "/path",
);
const METHOD: Unacted = Unacted::invalid(
    "method is not a lowercase Path Item method key, such as get",
    "/method",
);
const MEDIA: Unacted = Unacted::invalid(
    "media is not a media type with no *, CR, LF or boundary parameter",
    "/media",
);
const PART_MEDIA: Unacted = Unacted::invalid(
    "partMedia must map distinct form members to concrete media types, or under the OpenAPI 3.2 kind to the choices of nested content",
    "/partMedia",
);
/// The member that chooses types for the members of a 3.2 whole-query form (OA32-014).
pub(crate) const QUERY_PART_MEDIA: &str = "querystringPartMedia";
const QUERY_PART_MEDIA_SHAPE: Unacted = Unacted::invalid(
    "querystringPartMedia must map distinct form members to concrete media types or to the choices of nested content",
    "/querystringPartMedia",
);
/// The member that says a whole query's content is already percent-encoded (OA32-014).
pub(crate) const QUERY_ENCODED: &str = "querystringEncoded";
const QUERY_ENCODED_SHAPE: Unacted =
    Unacted::invalid("querystringEncoded takes only true", "/querystringEncoded");
const RESPONSE_MEDIA: Unacted = Unacted::invalid(
    "responseMedia is not a media type with no *, CR, LF or q parameter",
    "/responseMedia",
);
const RESPONSE_RECORDS: Unacted =
    Unacted::invalid("responseRecords takes only true", "/responseRecords");
const INPUT: Unacted = Unacted::invalid(
    "input is neither a member map nor a JSONata expression",
    "/input",
);
const OUTPUT: Unacted = Unacted::invalid(
    "output is neither an output member map nor a JSONata expression",
    "/output",
);
const FAILURE: Unacted = Unacted::invalid(
    "failure is neither a JSONata expression nor an array of distinct non-2xx response keys, such as 404 or 5XX",
    "/failure",
);
/// Binding data this implementation can act on, borrowed from the binding.
pub(crate) struct BindingData<'a> {
    pub path: Cow<'a, str>,
    pub method: Cow<'a, str>,
    pub additional: bool,
    /// The request content's media type, when the binding names one.
    pub media: Option<Cow<'a, str>>,
    pub array_format: Option<JsonRef<'a>>,
    /// The media type selected for each named member of the body's form.
    pub part_media: Option<JsonRef<'a>>,
    /// The media type selected for each named member of a whole-query form.
    pub query_part_media: Option<JsonRef<'a>>,
    /// Whether the caller gives the whole query's content already percent-encoded (OA32-014).
    pub query_encoded: bool,
    /// The representation selected for final success content.
    pub response_media: Option<crate::media::Media>,
    /// Whether a final 2xx of records or events gives one value for each (OA31-137).
    pub response_records: bool,
    /// The member map, when `input` is one; without it the input is the native request.
    pub input: Option<JsonRef<'a>>,
    /// The response keys `failure` maps, empty without `failure`.
    pub failure: Vec<Selector>,
    /// The output member map, when `output` is one; without it a 2xx's value is the
    /// output value.
    pub output: Option<OutputMap<'a>>,
    /// The members written as JSONata expressions, which the three fields above leave out.
    pub expressions: Expressions<'a>,
}

/// The text of each member written as a JSONata expression.
#[derive(Clone, Default)]
pub(crate) struct Expressions<'a> {
    pub input: Option<Cow<'a, str>>,
    pub output: Option<Cow<'a, str>>,
    pub failure: Option<Cow<'a, str>>,
}
impl Expressions<'_> {
    /// Each expression with the pointer of its member.
    pub fn each(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("/input", &self.input),
            ("/output", &self.output),
            ("/failure", &self.failure),
        ]
        .into_iter()
        .filter_map(|(at, text)| Some((at, text.as_deref()?)))
    }
}

impl BindingData<'_> {
    /// Why a call cannot use this data with `profile`'s target, before it reads its input, or
    /// `None` when it can: a member map slot naming a parameter the target does not declare
    /// in that location, or a `body` slot for a target without a request body
    /// (`member-map-unusable`), and a `media` with no body declaration or no match for required content.
    /// A call refuses with this reason, and a pull proposes a repair only where it is `None`.
    pub fn unusable(&self, profile: &crate::analysis::Profile) -> Option<&'static str> {
        self.unusable_because(profile).map(|(reason, ..)| reason)
    }
    pub(crate) fn unmatched_response(&self, profile: &crate::analysis::Profile) -> Option<Message> {
        let selected = self.response_media.as_ref()?;
        (!profile.responses.supports(selected)).then(|| {
            message!(
                "The binding's responseMedia {:?} matches {}.",
                selected.canonical(),
                Message::from(match profile.kind {
                    crate::Kind::Swagger20 =>
                        "no type that the effective produces lists (OA20-041)",
                    _ => "no content key for a 2xx response (OA31-105)",
                })
            )
        })
    }
    /// [`Self::unusable`], with the refusal's class, `None` for the reason's own, and what it
    /// says: the slot or `media` at fault, the rule, and what to change.
    pub fn unusable_because(
        &self,
        profile: &crate::analysis::Profile,
    ) -> Option<(&'static str, Option<RefusalClass>, Message, Remedy)> {
        if let Some((said, remedy)) = crate::formats::problem(self, profile) {
            return Some(("array-format-unusable", None, said, remedy));
        }
        if self.query_part_media.is_some() && profile.whole_query.is_none() {
            return Some((
                "part-media-unmatched",
                None,
                "The binding's querystringPartMedia chooses types for a form that is the whole query, and the operation declares none (OA32-014). Remove it.".into(),
                Remedy::binding_data("/querystringPartMedia").stated(),
            ));
        }
        if self.query_encoded && !profile.whole_query_given_as_text() {
            return Some((
                "querystring-encoded-unmatched",
                None,
                "The binding's querystringEncoded says that a whole query is already percent-encoded, and the operation declares none whose content the call gives as text or Base64 (OA32-014). Remove it.".into(),
                Remedy::binding_data("/querystringEncoded").stated(),
            ));
        }
        if let Some((class, said, remedy)) = self
            .input
            .and_then(|map| crate::request::unusable(map, profile))
        {
            return Some(("member-map-unusable", Some(class), said, remedy));
        }
        if let Some((said, remedy)) = self.rest_body_mismatch(profile) {
            return Some(("member-map-unusable", None, said, remedy));
        }
        if let Some((said, remedy)) = self.misplaced_file_name(profile) {
            return Some(("member-map-unusable", None, said, remedy));
        }
        if let Some((said, remedy)) = self.misplaced_part_headers(profile) {
            return Some(("member-map-unusable", None, said, remedy));
        }
        if let Some(said) = self.unmatched_response(profile) {
            return Some((
                "response-media-unmatched",
                None,
                said,
                Remedy::binding_data("/responseMedia"),
            ));
        }
        self.request_media_problem(profile)
            .map(|(reason, said, remedy)| (reason, None, said, remedy))
    }

    pub(crate) fn request_media_problem(
        &self,
        profile: &crate::analysis::Profile,
    ) -> Option<(&'static str, Message, Remedy)> {
        // A required body whose format only `media` can choose refuses before input, and so
        // does a body under a sole malformed key, but for an optional Swagger 2.0 one. An
        // optional body needing election stays omissible without `media`, and a call refuses a
        // supplied one.
        if self.media.is_none()
            && let Some(body) = profile.body.as_ref().filter(|b| {
                b.sole_malformed && (profile.body_required || !b.omissible())
                    || b.unelected_before_input() && profile.body_required
            })
        {
            return Some((
                "request-media-unchosen",
                body.unchosen(None),
                Remedy::binding_data("/media").stated(),
            ));
        }
        // A form's type is judged when content is sent (OA20-020), as each call that must
        // send a form does.
        if let Some(form) = &profile.form {
            return (form.unsendable(self.media.as_deref()))
                .filter(|(_, every)| *every)
                .map(|((reason, _, said, remedy), _)| (reason, said, remedy));
        }
        let media = self.media.as_deref()?;
        match &profile.body {
            None => Some((
                "media-unmatched",
                message!(
                    "The binding names the request media {:?}, but the operation declares no request body (OA31-024). Remove media.",
                    media
                ),
                Remedy::binding_data("/media").stated(),
            )),
            Some(body) if profile.body_required && !body.matches(media) => Some((
                "media-unmatched",
                body.unchosen(Some(media)),
                Remedy::binding_data("/media"),
            )),
            // An optional body stays omissible, and only a call that supplies it is refused.
            Some(_) => None,
        }
    }

    /// A `filename` slot where no `multipart/form-data` body can be sent (OA31-054).
    fn misplaced_file_name(&self, profile: &crate::analysis::Profile) -> Option<(Message, Remedy)> {
        if profile.kind == crate::Kind::Swagger20 {
            let slots = self.input?.get(FILE_NAMES)?;
            return slots.members()?.find_map(|slot| {
                let member = slot.name.as_str()?;
                let at = format!("/input/filename/{}", pointer_token(&member));
                let why = match &profile.form {
                    Some(form) => form.misplaced_name(&member, self.media.as_deref())?,
                    None => "The operation declares no formData parameter for the member map's file name slot (OA20-020). Remove the slot.".into(),
                };
                Some((why, Remedy::binding_data(at)))
            });
        }
        let slot = self.input?.get(FILE_NAMES)?.members()?.next()?;
        let member = slot.name.as_str()?;
        let remedy = Remedy::binding_data(format!("/input/filename/{}", pointer_token(&member)));
        Some(match file_name_media(profile, self.media.as_deref()).err()? {
            None => (
                "The operation declares no request body for the member map's file name slot (OA31-054). Remove the slot.".into(),
                remedy.stated(),
            ),
            Some(sent) => (
                message!(
                    "The binding's filename slot {:?} names a file, and only multipart/form-data carries a file name. The request body is sent as {:?} (OA31-054, OA31-136).",
                    &*member,
                    sent
                ),
                remedy,
            ),
        })
    }

    /// A `partHeaders` slot where the request content is not `multipart/*` (OA32-043).
    fn misplaced_part_headers(
        &self,
        profile: &crate::analysis::Profile,
    ) -> Option<(Message, Remedy)> {
        let slot = self.input?.get(PART_HEADERS)?.members()?.next()?;
        let at = slot.name.as_str()?;
        let remedy = Remedy::binding_data(format!("/input/{PART_HEADERS}/{}", pointer_token(&at)));
        Some(match part_headers_media(profile, self.media.as_deref()).err()? {
            Some(sent) => (
                message!(
                    "The binding's partHeaders slot {:?} gives a part headers, and the request body is sent as {:?}, which has no parts (OA32-043).",
                    &*at,
                    sent
                ),
                remedy,
            ),
            None => (
                "The operation declares no request body for the member map's part header slot (OA31-054). Remove the slot.".into(),
                remedy.stated(),
            ),
        })
    }

    pub(crate) fn rest_body_mismatch(
        &self,
        profile: &crate::analysis::Profile,
    ) -> Option<(Message, Remedy)> {
        if !matches!(Slot::read(self.input?.get("body")?, true), Some(Slot::Rest)) {
            return None;
        }
        let body = profile.body.as_ref()?;
        let (sent, _) = body.elect(self.media.as_deref())?;
        let sent_as = crate::media::Media::parse(sent)?;
        let takes = match sent_as.row() {
            _ if profile.kind == crate::Kind::OpenApi32
                && crate::sequence::Framing::of(&sent_as).is_some() =>
            {
                "an array"
            }
            crate::media::Row::Text => "a string",
            crate::media::Row::Other => "a Base64 string",
            _ => return None,
        };
        let cause = message!(
            "The binding's body slot \"*\" gathers an object, and {:?} takes {} (OA31-043, OA31-073).",
            sent,
            Message::from(takes)
        );
        Some(match body.object_json_media() {
            Some(media) => (
                message!("{} Set the binding's media to {:?}.", cause, media),
                Remedy::binding_data("/media").stated(),
            ),
            None => (
                cause.fixed(" Name one input member in the body slot."),
                Remedy::binding_data("/input/body").stated(),
            ),
        })
    }
}

/// Whether a body sent under `media` can name its files, or the media type it is sent as
/// instead, `None` without a body. Where the call is still to be told the media type, that
/// choice can be the form.
pub(crate) fn file_name_media<'p>(
    profile: &'p crate::analysis::Profile,
    media: Option<&'p str>,
) -> Result<(), Option<&'p str>> {
    let body = (profile.body.as_ref())
        .filter(|_| profile.kind != crate::Kind::Swagger20)
        .ok_or(None)?;
    let sent = body.elect(media).map(|(sent, _)| sent);
    let form = |sent| {
        crate::media::Media::parse(sent).is_some_and(|sent| sent.is("multipart", "form-data"))
    };
    sent.filter(|sent| !form(sent))
        .map_or(Ok(()), |sent| Err(Some(sent)))
}

/// Whether a body sent under `media` can have unnamed parts, which take headers (OA32-043), as
/// [`file_name_media`] says of files.
pub(crate) fn part_headers_media<'p>(
    profile: &'p crate::analysis::Profile,
    media: Option<&'p str>,
) -> Result<(), Option<&'p str>> {
    let body = profile.body.as_ref().ok_or(None)?;
    let sent = body.elect(media).map(|(sent, _)| sent);
    let parts =
        |sent| crate::media::Media::parse(sent).is_some_and(|sent| sent.kind() == "multipart");
    sent.filter(|sent| !parts(sent))
        .map_or(Ok(()), |sent| Err(Some(sent)))
}

/// The top-level operation input members this binding takes (OA31-044). A map may take a
/// part of the input, so a member missing here is no fault. A tool can use it to show an
/// author what a binding leaves out.
#[derive(Debug, PartialEq, Eq)]
pub struct InputMembers<'a> {
    /// Exact names taken by slots. A constant consumes no input member.
    pub names: BTreeSet<Cow<'a, str>>,
    /// Whether the body slot, or a Swagger 2.0 form's, takes all remaining members.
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
        if part.name.as_str().as_deref() == Some("body") {
            match Slot::read(part.value, true) {
                Some(Slot::Member(name)) => {
                    taken.names.insert(name);
                }
                Some(Slot::Rest) => taken.rest = true,
                _ => {}
            }
        } else if part.name.as_str().as_deref() == Some(FORM_DATA) && rest_form(part.value) {
            taken.rest = true;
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
            // A member name borrows from the data whenever it is scalar text.
            let Cow::Borrowed(name) = field.name.as_str()? else {
                return None;
            };
            let member = field.value.as_str()?;
            crate::response::ABSENT.iter().any(|absent| name.eq_ignore_ascii_case(absent)).then(|| (
                name, format!("The response view always omits the header {}, so it cannot supply the output member {} (OA31-123).",
                crate::stop::quoted(name), crate::stop::quoted(&member))
            ))
        })
}

/// An output member map: the response view's shape with each value replaced by the name
/// of the output member that holds it. Nothing is evaluated.
pub(crate) struct OutputMap<'a> {
    /// The output member holding the value the content becomes, or `"*"` for its members.
    pub body: Option<Slot<'a>>,
    /// Each header field's lowercase name, with the output member holding its value.
    pub header: Vec<(String, Cow<'a, str>)>,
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
            match &*slot_name {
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
                        if !members.insert(name.clone()) {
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
                        let invalid = |cause| Unacted::member(cause, "/output/header", &name);
                        let member = field
                            .value
                            .as_str()
                            .ok_or_else(|| invalid("the header slot must name an output member"))?;
                        let lower = name.to_ascii_lowercase();
                        if !token(&name) {
                            return Err(invalid(
                                "the output header name is outside the HTTP field name grammar",
                            ));
                        }
                        if !fields.insert(lower.clone()) {
                            return Err(invalid(
                                "the output header name repeats another ignoring case",
                            ));
                        }
                        if !members.insert(member.clone()) {
                            return Err(invalid("the output member is already used"));
                        }
                        output.header.push((lower, member));
                    }
                }
                "body" | "header" => {
                    return Err(Unacted::member(
                        "the output location is repeated",
                        "/output",
                        &slot_name,
                    ));
                }
                _ => {
                    return Err(Unacted::member(
                        "the output location is undefined",
                        "/output",
                        &slot_name,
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
        if kind == crate::Kind::Swagger20 {
            if data.get("method").and_then(|m| m.as_str()).as_deref() == Some("trace") {
                return Err(METHOD);
            }
            if data
                .get("failure")
                .and_then(|v| v.elements())
                .is_some_and(|mut rows| rows.any(|v| v.as_str().is_some_and(|v| v.ends_with("XX"))))
            {
                return Err(Unacted::member(
                    "Swagger 2.0 status selections use exact codes",
                    "",
                    "failure",
                ));
            }
        } else if data.get("input").and_then(|m| m.get(FORM_DATA)).is_some() {
            return Err(Unacted::member(
                "formData is available only under the Swagger 2.0 kind",
                "/input",
                FORM_DATA,
            ));
        }
        if kind == crate::Kind::OpenApi32 && data.get("responseRecords").is_some() {
            return Err(Unacted::member(
                "responseRecords is not available under the OpenAPI 3.2 kind, where each record or event is a value without it",
                "",
                "responseRecords",
            ));
        }
        if kind != crate::Kind::OpenApi32 {
            if part_entries(data.get("partMedia")).any(|(_, choice)| choice.nested()) {
                return Err(PART_MEDIA);
            }
            if data
                .get("input")
                .and_then(|m| m.get(PART_HEADERS))
                .is_some()
            {
                return Err(Unacted::member(
                    "partHeaders is available only under the OpenAPI 3.2 kind",
                    "/input",
                    PART_HEADERS,
                ));
            }
            if data.get("additionalMethod").is_some() {
                return Err(Unacted::member(MEMBERS, "", "additionalMethod"));
            }
            for (name, why) in [
                (
                    QUERY_PART_MEDIA,
                    "querystringPartMedia is available only under the OpenAPI 3.2 kind",
                ),
                (
                    QUERY_ENCODED,
                    "querystringEncoded is available only under the OpenAPI 3.2 kind",
                ),
            ] {
                if data.get(name).is_some() {
                    return Err(Unacted::member(why, "", name));
                }
            }
            if data.get("method").and_then(|m| m.as_str()).as_deref() == Some("query") {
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
    /// The data of a binding that adapts by maps alone, which a pull can judge, or `None`
    /// for one with an expression, whose text does not say what it takes or gives.
    pub fn mapped(data: JsonRef<'a>) -> Result<Option<Self>, Unacted> {
        Self::read(data).map(|data| {
            let mapped = data.expressions.each().next().is_none();
            mapped.then_some(data)
        })
    }
    pub fn read(data: JsonRef<'a>) -> Result<Self, Unacted> {
        let members = data.members().ok_or(NOT_OBJECT)?;
        let mut names = BTreeSet::new();
        let (mut path, mut method, mut media, mut input, mut failure, mut output) =
            (None, None, None, None, Vec::new(), None);
        let mut additional = false;
        let mut response_media = None;
        let mut response_records = false;
        let mut part_media = None;
        let mut query_part_media = None;
        let mut query_encoded = false;
        let mut array_format = None;
        let mut expressions = Expressions::default();
        for member in members {
            let name = member.name.as_str().ok_or(NAME)?;
            if !names.insert(name.clone()) {
                return Err(Unacted::member("a member is repeated", "", &name));
            }
            let value = member.value;
            match &*name {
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
                            .filter(|m| METHODS.contains(&&**m) || *m == "query")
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
                        if !matches!(&*at, "query" | "body" | "querystring")
                            || !locations.insert(at)
                        {
                            return Err(invalid());
                        }
                        let mut names = BTreeSet::new();
                        for field in location.value.members().ok_or_else(invalid)? {
                            if !names.insert(field.name.as_str().ok_or_else(invalid)?)
                                || field
                                    .value
                                    .as_str()
                                    .as_deref()
                                    .and_then(crate::formats::parse)
                                    .is_none()
                            {
                                return Err(invalid());
                            }
                        }
                    }
                    array_format = Some(value);
                }
                "partMedia" => part_media = Some(part_choices(value).ok_or(PART_MEDIA)?),
                QUERY_PART_MEDIA => {
                    query_part_media = Some(part_choices(value).ok_or(QUERY_PART_MEDIA_SHAPE)?);
                }
                QUERY_ENCODED => {
                    query_encoded = value.as_bool().filter(|&b| b).ok_or(QUERY_ENCODED_SHAPE)?;
                }
                "responseMedia" => {
                    response_media = Some(
                        value
                            .as_str()
                            .as_deref()
                            .filter(|s| !s.contains('*'))
                            .and_then(crate::media::Media::parse)
                            .filter(|m| m.parameter("q").is_none())
                            .ok_or(RESPONSE_MEDIA)?,
                    );
                }
                "responseRecords" => {
                    response_records = value.as_bool().filter(|&b| b).ok_or(RESPONSE_RECORDS)?;
                }
                "input" => match value.kind() {
                    JsonKind::String => expressions.input = Some(value.as_str().ok_or(INPUT)?),
                    JsonKind::Object => {
                        member_map(value)?;
                        input = Some(value);
                    }
                    _ => return Err(INPUT),
                },
                "output" => match value.kind() {
                    JsonKind::String => expressions.output = Some(value.as_str().ok_or(OUTPUT)?),
                    JsonKind::Object => output = Some(OutputMap::read(value)?),
                    _ => return Err(OUTPUT),
                },
                "failure" => match value.kind() {
                    JsonKind::String => expressions.failure = Some(value.as_str().ok_or(FAILURE)?),
                    JsonKind::Array => {
                        for key in value.elements().ok_or(FAILURE)? {
                            let key = key
                                .as_str()
                                .as_deref()
                                .and_then(Selector::parse)
                                .ok_or(FAILURE)?;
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
                _ => return Err(Unacted::member(MEMBERS, "", &name)),
            }
        }
        let Some(path) = path else {
            return Err(Unacted::invalid("the target path is missing", "/path"));
        };
        let Some(method) = method else {
            return Err(Unacted::invalid("the target method is missing", "/method"));
        };
        Ok(Self {
            path,
            method,
            additional,
            media,
            part_media,
            query_part_media,
            query_encoded,
            array_format,
            response_media,
            response_records,
            input,
            failure,
            output,
            expressions,
        })
    }
}

/// `value` as media choices: distinct form members or positions, each with a concrete media
/// type or the choices of its nested content.
fn part_choices(value: JsonRef<'_>) -> Option<JsonRef<'_>> {
    choices(value, |choice| {
        concrete(choice) || nested_choices(choice).is_some()
    })
}

fn choices<'a>(value: JsonRef<'a>, admits: impl Fn(JsonRef<'a>) -> bool) -> Option<JsonRef<'a>> {
    let mut members = BTreeSet::new();
    value
        .members()?
        .all(|choice| {
            choice
                .name
                .as_str()
                .is_some_and(|name| members.insert(name))
                && admits(choice.value)
        })
        .then_some(value)
}

fn concrete(choice: JsonRef<'_>) -> bool {
    choice
        .as_str()
        .is_some_and(|media| !media.contains('*') && crate::media::Media::parse(&media).is_some())
}

/// The object form of a choice (OA32-030): `partMedia`, `arrayFormat` or both, and beside them
/// `media`. The nested choices are strings.
fn nested_choices(choice: JsonRef<'_>) -> Option<()> {
    let mut names = BTreeSet::new();
    let mut nested = false;
    for member in choice.members()? {
        let name = member.name.as_str()?;
        let value = member.value;
        let valid = match &*name {
            "media" => concrete(value),
            "partMedia" => {
                nested = true;
                choices(value, concrete).is_some()
            }
            "arrayFormat" => {
                nested = true;
                let known = |format: JsonRef<'_>| {
                    (format.as_str().as_deref().and_then(crate::formats::parse)).is_some()
                };
                choices(value, known).is_some()
            }
            _ => false,
        };
        if !valid || !names.insert(name) {
            return None;
        }
    }
    nested.then_some(())
}

/// What a binding chooses for one form member or position: its media type, and for nested
/// content the choices inside it (OA32-030).
#[derive(Clone, Copy)]
pub(crate) struct MediaChoice<'a>(JsonRef<'a>);
impl<'a> MediaChoice<'a> {
    pub fn media(&self) -> Option<Cow<'a, str>> {
        match self.0.kind() {
            JsonKind::Object => self.0.get("media")?.as_str(),
            _ => self.0.as_str(),
        }
    }
    /// Whether this is the object form.
    pub fn nested(&self) -> bool {
        self.0.kind() == JsonKind::Object
    }
    pub fn parts(&self) -> Option<JsonRef<'a>> {
        self.0.get("partMedia")
    }
    pub fn formats(&self) -> Option<JsonRef<'a>> {
        self.0.get("arrayFormat")
    }
    /// The choice as the binding writes it.
    pub fn text(&self) -> Cow<'a, str> {
        self.0.text()
    }
}
impl PartialEq for MediaChoice<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.text() == other.text()
            || self.0.to_owned().semantic_eq(&other.0.to_owned()) == Some(true)
    }
}

/// The media choices a binding makes, by form member or position.
pub(crate) fn part_entries(
    parts: Option<JsonRef<'_>>,
) -> impl Iterator<Item = (Cow<'_, str>, MediaChoice<'_>)> {
    parts
        .and_then(|parts| parts.members())
        .into_iter()
        .flatten()
        .filter_map(|part| Some((part.name.as_str()?, MediaChoice(part.value))))
}

/// The binding's choice for one form member or position.
pub(crate) fn part_choice<'a>(parts: Option<JsonRef<'a>>, name: &str) -> Option<MediaChoice<'a>> {
    parts?.get(name).map(MediaChoice)
}

/// The media type a binding chooses for each form member, where it chooses one.
pub(crate) fn part_types(
    parts: Option<JsonRef<'_>>,
) -> impl Iterator<Item = (Cow<'_, str>, Cow<'_, str>)> {
    part_entries(parts).filter_map(|(name, choice)| Some((name, choice.media()?)))
}

/// One slot of a member map: the name of the input member that supplies it, or a literal.
#[derive(Clone)]
pub(crate) enum Slot<'a> {
    Member(Cow<'a, str>),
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
                (members.next().is_none() && only.name.as_str().as_deref() == Some("const"))
                    .then_some(Self::Const(only.value))
            }
            _ => None,
        }
    }
}

/// Whether a member map takes any part's headers from the input, so that its constants alone
/// do not say which headers a part has.
pub(crate) fn headers_from_input(map: JsonRef<'_>) -> bool {
    (map.get(PART_HEADERS).and_then(|slots| slots.members()))
        .is_some_and(|mut slots| slots.any(|slot| slot.value.as_str().is_some()))
}

/// Whether a Swagger 2.0 `formData` slot is `"*"`, which gives the form every input member no
/// other slot names (OA20-019).
pub(crate) fn rest_form(slot: JsonRef<'_>) -> bool {
    slot.as_str().as_deref() == Some("*")
}

/// Check a member map's shape: the native request's members only, each parameter location
/// an object of slots, `body` one slot. Two `header` slots equal ignoring ASCII case make
/// the binding unusable; whether each slot names a declared parameter is the target's.
fn member_map(map: JsonRef<'_>) -> Result<(), Unacted> {
    let mut names = BTreeSet::new();
    // Whether a slot already takes the input's remaining members.
    let mut rest = false;
    for member in map.members().ok_or(INPUT)? {
        let name = member.name.as_str().ok_or_else(|| {
            Unacted::invalid("an input location has an unpaired surrogate", "/input")
        })?;
        let invalid = |cause| Unacted::member(cause, "/input", &name);
        if !NATIVE.contains(&&*name) {
            return Err(invalid("the input location is undefined"));
        }
        if !names.insert(name.clone()) {
            return Err(invalid("the input location is repeated"));
        }
        if name == "body" {
            let slot = Slot::read(member.value, true).ok_or_else(|| {
                invalid(
                    "the body slot must name an input member, be \"*\" or hold one const member",
                )
            })?;
            if matches!(slot, Slot::Rest) {
                if rest {
                    return Err(invalid("a member map takes the remaining members once"));
                }
                rest = true;
            }
            continue;
        }
        if name == FORM_DATA && rest_form(member.value) {
            if rest {
                return Err(invalid("a member map takes the remaining members once"));
            }
            rest = true;
            continue;
        }
        let mut slots = BTreeSet::new();
        let parameters = member.value.members().ok_or_else(|| invalid(INPUT_SHAPE))?;
        for slot in parameters {
            let parameter = slot
                .name
                .as_str()
                .ok_or_else(|| invalid("a parameter slot name has an unpaired surrogate"))?;
            let invalid_slot =
                |cause| Unacted::member(cause, &format!("/input/{name}"), &parameter);
            Slot::read(slot.value, false).ok_or_else(|| {
                invalid_slot("the slot must name an input member or hold one const member")
            })?;
            let key = if name == "header" {
                parameter.to_ascii_lowercase()
            } else {
                (*parameter).to_owned()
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
            r#"{"path":"/a","method":"get","responseRecords":false}"#,
            r#"{"path":"/a","method":"get","responseRecords":"true"}"#,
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
            r#"{"path":"/a","method":"get","input":{"filename":"name"}}"#,
            r#"{"path":"/a","method":"get","input":{"filename":{"file":["a"]}}}"#,
            r#"{"path":"/a","method":"get","input":{"query":{"a":1}}}"#,
            r#"{"path":"/a","method":"get","input":{"query":{"a":{"const":1,"x":2}}}}"#,
            r#"{"path":"/a","method":"get","input":{"header":{"A":"a","a":"b"}}}"#,
            r#"[]"#,
        ] {
            assert!(read(text).is_err(), "{text}");
        }
        for text in [
            r#"{"path":"/a","method":"get","input":"$"}"#,
            r#"{"path":"/a","method":"get","output":"$"}"#,
            r#"{"path":"/a","method":"get","failure":"$status = 404"}"#,
        ] {
            assert_eq!(read(text), Ok(()), "{text}");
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
