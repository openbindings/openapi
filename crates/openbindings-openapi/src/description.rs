//! Kind description and source checking for the three kinds.
//!
//! A provider lists all three kinds. It claims pull and source checking for each, and
//! invocation only once a transport is bound, exactly as [`CanActOnKind`] answers.
//!
//! [`CanActOnKind`]: openbindings_invocation::CanActOnKind
use crate::Message;
use crate::{Error, ErrorKind, Kind, OpenApi, check, sealed::Slot};
use openbindings_kind_description::{
    CHECK_SOURCE, CancellationToken, CheckDescription, CheckFailure, CheckRejection, CheckResult,
    CheckSourceRequest, DescribeKindRequest, InvokeDescription, KindDescription, KindDescriptor,
    KindSummary, PullDescription, SourceChecker, SourceEntry,
};
use serde_json_compat::{Value, json};
use std::future::{Ready, ready};

/// The operation keys this provider performs under each kind.
fn supports<T: Slot>() -> Vec<&'static str> {
    let mut supports = Vec::with_capacity(3);
    if T::INVOKES {
        supports.push(openbindings_invocation::INVOKE_BINDING);
    }
    supports.push(openbindings_source_pull::PULL_SOURCE);
    supports.push(CHECK_SOURCE);
    supports
}

impl Kind {
    /// The OpenAPI minor version this kind reads, and the patch text it applies.
    fn versions(self) -> (&'static str, &'static str) {
        match self {
            Self::OpenApi32 => ("3.2", "3.2.1"),
            Self::OpenApi31 => ("3.1", "3.1.2"),
            Self::OpenApi30 => ("3.0", "3.0.4"),
        }
    }
    /// The kind's overview: what it reads, what a binding names, and the context members a
    /// call reads, `server.baseUrl` only where the host accepts a caller's base URL.
    fn description(self, caller_base_url: bool) -> String {
        let (minor, text) = self.versions();
        let base_url = if caller_base_url {
            " server.baseUrl, an absolute http or https URL with no userinfo, query or \
             fragment, replaces the declared servers, so a call reaches the service when a sole \
             declared server is wrong or a placeholder."
        } else {
            ""
        };
        let (method, locations) = if self == Self::OpenApi32 {
            (
                "lowercase method or exact additionalMethod token",
                "path, query, querystring, header, cookie, body",
            )
        } else {
            ("lowercase method", "path, query, header, cookie, body")
        };
        format!(
            "OpenAPI {minor} descriptions, read under OpenAPI {text}. A source embeds the entry \
             document, optionally with its location; a binding names one operation by its exact \
             Paths key and {method}, with the request media when the declarations do not \
             decide it. The operation's input is the native HTTP request {{{locations}}}, or a member map \
             in the binding names the input member that fills \
             each slot. Context selects the server and security and holds credentials: \
             server.url names one of the operation's declared servers by its URL as written, \
             and server.variables gives that server's variables their values by name, in place \
             of their defaults.{base_url} security names the security alternative by its scheme \
             names, and credentials holds each credential under the destination's canonical \
             origin, then its scheme name. A private kind of the OpenBindings OpenAPI adapter, \
             not a published standard."
        )
    }
    /// The schema of this kind's source data: `document`, `location`, or both, and members
    /// beginning `x-`, which carry no meaning.
    fn source_data(self) -> Value {
        let (minor, _) = self.versions();
        let version = format!("^{}\\.(0|[1-9][0-9]*)$", minor.replace('.', "\\."));
        json!({
            "type": "object",
            "properties": {
                "document": {
                    "title": "Entry document",
                    "description": format!("The entry OpenAPI {minor} document, embedded as a JSON object or as a string of its JSON or YAML text."),
                    "oneOf": [
                        {
                            "title": "JSON object",
                            "type": "object",
                            "properties": {"openapi": {"type": "string", "pattern": version}},
                            "required": ["openapi"]
                        },
                        {"title": "JSON or YAML text", "type": "string"}
                    ]
                },
                "location": {
                    "title": "Location",
                    "description": "An absolute URI with no fragment and no userinfo: the entry document's retrieval URI and the base for its relative references and relative server URLs. With location alone, the host supplies the original document bytes at that URI. The adapter does not fetch them.",
                    "type": "string",
                    "pattern": "^[A-Za-z][A-Za-z0-9+.-]*:[^#]*$"
                }
            },
            "patternProperties": {"^x-": true},
            "additionalProperties": false,
            "anyOf": [{"required": ["document"]}, {"required": ["location"]}]
        })
    }
}

/// The schema of one kind's binding data: the target, the request media, and the value
/// adaptation members. The data is closed but for members beginning `x-`.
fn binding_data(kind: Kind) -> Value {
    let expression =
        |text: &str| json!({"title": "JSONata expression", "type": "string", "description": text});
    let slot = json!({
        "oneOf": [
            {"title": "Input member", "type": "string", "description": "The name of the top-level input member that supplies this slot; an absent member omits it."},
            {
                "title": "Literal",
                "type": "object",
                "properties": {"const": {"description": "The value sent as if supplied."}},
                "required": ["const"],
                "additionalProperties": false
            }
        ]
    });
    let slots = json!({"type": "object", "additionalProperties": {"$ref": "#/$defs/slot"}});
    let mut data = json!({
        "type": "object",
        "properties": {
            "path": {
                "title": "Path",
                "description": "An exact key of the document's Paths Object.",
                "type": "string",
                "pattern": "^/"
            },
            "method": {
                "title": "Method",
                "description": "A lowercase Path Item method key.",
                "enum": ["get", "put", "post", "delete", "options", "head", "patch", "trace"]
            },
            "media": {
                "title": "Request media",
                "description": "The concrete media type the request content is sent as, with no *, CR, LF or boundary parameter, matched to the most specific declared key. Needed only when the declarations do not decide it.",
                "type": "string",
                "pattern": "^[^*\\r\\n]*$",
                "not": {"pattern": ";[ \\t]*[Bb][Oo][Uu][Nn][Dd][Aa][Rr][Yy][ \\t]*="}
            },
            "partMedia": {
                "title": "Form member media",
                "description": "Concrete media types keyed by exact multipart or URL-encoded member name. A choice matches a type or range in that member's contentType list or range.",
                "type": "object",
                "additionalProperties": {"type": "string", "pattern": "^[^*\\r\\n]*$"}
            },
            "responseMedia": {
                "title": "Response media",
                "description": "The concrete media type for final 2xx content. It must match a success response declaration and contain no *, CR, LF or q parameter.",
                "type": "string",
                "pattern": "^[^*\\r\\n]*$"
            },
            "input": {
                "title": "Input",
                "description": r#"How the operation's input becomes the native request. Without it, the input is the native request. A member map names the input member that fills each request part, or gives a fixed value as {"const": VALUE}, and "*" in the body slot takes the members no other slot names, such as {"path": {"id": "id"}, "query": {"view": {"const": "brief"}}}."#,
                "oneOf": [
                    {
                        "title": "Member map",
                        "description": "The native request's shape, each value naming the input member that supplies it, or a literal. A body slot of \"*\" gathers the input members no other slot names. A supplied member with no slot or rest slot prevents sending.",
                        "type": "object",
                        "properties": {
                            "path": slots.clone(),
                            "query": slots.clone(),
                            "header": slots.clone(),
                            "cookie": slots,
                            "body": {"$ref": "#/$defs/slot"}
                        },
                        "additionalProperties": false
                    },
                    expression("A JSONata expression from the operation's input to the native request.")
                ]
            },
            "output": {
                "title": "Output",
                "description": r#"How a final 2xx response becomes the output value. Without it, the content's value is the output value. A member map puts the body in a member, or spreads it with "*", and response headers in members, such as {"body": "item", "header": {"ETag": "etag"}}."#,
                "oneOf": [
                    {
                        "title": "Member map",
                        "description": "The response view's shape, each value naming the output member that holds it: body, the value the content becomes, or \"*\" for the members of an object value; header, field values by field name. The output value is an object; the status is never available.",
                        "type": "object",
                        "properties": {
                            "body": {"type": "string"},
                            "header": {"type": "object", "additionalProperties": {"type": "string"}}
                        },
                        "additionalProperties": false
                    },
                    expression("A JSONata expression from a final 2xx response to the output value.")
                ]
            },
            "failure": {
                "title": "Failure",
                "description": "Which final non-2xx responses become output values.",
                "oneOf": [
                    {
                        "title": "Response keys",
                        "description": "Response keys in OpenAPI Responses syntax for 3xx, 4xx and 5xx, other than default: a final non-2xx whose status matches one succeeds with its content's value.",
                        "type": "array",
                        "items": {"type": "string", "pattern": "^[345]([0-9]{2}|XX)$"},
                        "uniqueItems": true
                    },
                    expression("A JSONata expression from a final non-2xx response to an output value; producing nothing leaves the call unsuccessful.")
                ]
            }
        },
        "required": ["path", "method"],
        "patternProperties": {"^x-": true},
        "additionalProperties": false,
        "$defs": {"slot": slot}
    });
    let formats = json!({"type":"object","additionalProperties":{"enum":["brackets","indices","repeat","comma"]}});
    let mut places = json!({"query":formats, "body":formats});
    if kind == Kind::OpenApi32 {
        data["required"] = json!(["path"]);
        data["oneOf"] = json!([{"required":["method"]}, {"required":["additionalMethod"]}]);
        data["properties"]["additionalMethod"] = json!({
            "title": "Additional method",
            "description": "The exact, case-sensitive HTTP method token under additionalOperations.",
            "type": "string",
            "pattern": "^[!#$%&'*+.^_`|~0-9A-Za-z-]+$"
        });
        data["properties"]["method"]["enum"]
            .as_array_mut()
            .unwrap()
            .push(json!("query"));
        places["querystring"] = formats;
        data["properties"]["input"]["oneOf"][0]["properties"]["querystring"] = slots;
    }
    data["properties"]["arrayFormat"] =
        json!({"type":"object","properties":places,"additionalProperties":false});
    data
}

fn describe<T: Slot>(kind: Kind, caller_base_url: bool) -> Result<KindDescription, Error> {
    let limit = |_| {
        Error::new(
            ErrorKind::Limit,
            "result-limit",
            crate::Remedy::implementation_limit("result_bytes"),
        )
    };
    let mut builder = KindDescription::builder(kind.label(), kind.description(caller_base_url))
        .supports(supports::<T>())
        .check(CheckDescription::new("Reads the embedded or host-supplied entry document and the configured resources, and returns the source unchanged. It fetches nothing.", false).map_err(limit)?)
        .pull(PullDescription::new("Reads the embedded or host-supplied entry document and the configured resources, and proposes one operation and binding for each operation it can represent. It fetches nothing.", false).map_err(limit)?)
        .source_data(crate::json(&kind.source_data())?)
        .binding_data(crate::json(&binding_data(kind))?);
    if T::INVOKES {
        let text = if caller_base_url {
            "Sends one HTTP request to a server the document declares, or to a base URL the caller's context supplies at server.baseUrl, through the host's transport, plus the redirects it follows, with credentials only for the destination's origin. A server variable the document declares without enum takes the value the caller's context supplies at server.variables, so the caller can choose the host."
        } else {
            "Sends one HTTP request to a server the document declares through the host's transport, plus the redirects it follows, with credentials only for the destination's origin. A server variable the document declares without enum takes the value the caller's context supplies at server.variables, so the caller can choose the host."
        };
        builder = builder.invoke(InvokeDescription::new(text, false).map_err(limit)?);
    }
    builder.build().map_err(limit)
}

impl<T: Slot> KindDescriptor for OpenApi<T> {
    type Error = Error;
    type List<'a>
        = Ready<Result<Vec<KindSummary>, Error>>
    where
        Self: 'a;
    type Describe<'a>
        = Ready<Result<KindDescription, Error>>
    where
        Self: 'a;
    fn handle_list_kinds(&self, control: CancellationToken) -> Self::List<'_> {
        let list = || {
            check(&control)?;
            Kind::ALL
                .into_iter()
                .map(|kind| {
                    KindSummary::builder(kind.label())
                        .description(format!("OpenAPI {} descriptions.", kind.versions().0))
                        .supports(supports::<T>())
                        .build()
                        .map_err(|_| {
                            Error::new(
                                ErrorKind::Limit,
                                "result-limit",
                                crate::Remedy::implementation_limit("result_bytes"),
                            )
                        })
                })
                .collect()
        };
        ready(list())
    }
    fn handle_describe_kind(
        &self,
        request: DescribeKindRequest,
        control: CancellationToken,
    ) -> Self::Describe<'_> {
        let described = || {
            check(&control)?;
            let kind = request
                .kind()
                .as_str()
                .and_then(Kind::from_label)
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::Unsupported,
                        "unsupported-kind",
                        crate::Remedy::implementation("the requested kind"),
                    )
                })?;
            describe::<T>(kind, self.options.caller_base_url)
        };
        ready(described())
    }
}

impl<T> SourceChecker for OpenApi<T> {
    type Error = Error;
    type Check<'a>
        = Ready<Result<CheckResult, CheckFailure<Error>>>
    where
        Self: 'a;
    /// Analyze the proposed source as invocation and pull would, and stand behind it
    /// unchanged. Neither kind completes its data, so nothing is fetched or filled in.
    fn handle_check_source(
        &self,
        request: CheckSourceRequest,
        control: CancellationToken,
    ) -> Self::Check<'_> {
        let kind_ref = request.kind();
        let kind = kind_ref.as_str().unwrap_or_default();
        let data = request.data();
        ready(match self.prepare(kind, data.as_ref(), &control) {
            Ok(_) => SourceEntry::new_with_limits(
                kind,
                data,
                self.options.document_json_limits.unwrap_or_default(),
            )
            .map(CheckResult::Checked)
            .map_err(limit),
            Err(error) => failure(error),
        })
    }
}
fn limit<E>(_: E) -> CheckFailure<Error> {
    CheckFailure::Operational(Error::new(
        ErrorKind::Limit,
        "result-limit",
        crate::Remedy::implementation_limit("result_bytes"),
    ))
}
/// A source the kinds or this implementation cannot stand behind is rejected with its
/// code; an exhausted budget or unreadable resources are operational failures.
fn failure(error: Error) -> Result<CheckResult, CheckFailure<Error>> {
    match error.kind() {
        ErrorKind::Cancelled => Err(CheckFailure::Cancelled),
        ErrorKind::InvalidInput | ErrorKind::Unsupported => {
            let details = error.remedy().and_then(|remedy| {
                crate::json(&serde_json_compat::json!({
                    "remedy": remedy.details(),
                    "class": error.refusal_class.map(|class| class.as_str()),
                }))
                .ok()
            });
            CheckRejection::new(error.qualified(), source_message(&error), details)
                .map(CheckResult::Rejected)
                .map_err(|_| CheckFailure::Operational(error))
        }
        ErrorKind::Unreadable | ErrorKind::Limit => Err(CheckFailure::Operational(error)),
    }
}
/// What a rejection of a source, and a call's refusal of a binding whose source cannot be
/// prepared, says: what is wrong with the source data, the rule, and what to change; or,
/// for a source within the kind, what this implementation does not support.
pub(crate) fn source_message(error: &Error) -> Message {
    let cause = error.message.clone().unwrap_or_else(|| source_cause(error));
    match error.remedy() {
        Some(remedy) => remedy.render(cause),
        None => cause,
    }
}

fn source_cause(error: &Error) -> Message {
    let said = match error.code() {
        "unsupported-kind" => {
            "This provider does not read sources of this kind; it reads local.openapi-3.0.r3, local.openapi-3.1.r3 and local.openapi-3.2.r3."
        }
        "expected-object" => {
            "The source data is not an object holding document, location or both (OA31-010)."
        }
        "document-invalid" => {
            "The source data's document is neither an object nor a string of the entry document's text, so it is not valid under the kind (OA31-010)."
        }
        "document-required" => {
            "The source data holds neither document nor location, so it is not valid under the kind (OA31-010); embed the entry document as document."
        }
        "location-invalid" => {
            "The source data's location is not an absolute URI with no fragment and no userinfo, so it is not valid under the kind (OA31-010)."
        }
        "location-unsupported" => {
            "The source data's location is an absolute URI the client cannot use as the entry document's identity, which the kind admits and this implementation does not support; give an http or https location, or none."
        }
        "missing-source-data" => {
            "The source has no data; the kind requires an object holding document (OA31-010)."
        }
        "result-limit" => "The result exceeds result_bytes.",
        "pull-result-limit" => "The proposed pull additions and changes exceed result_bytes.",
        "pull-report-limit" => "The pull report exceeds result_bytes.",
        "target-limit" => "The request target exceeds limits.target_bytes.",
        "missing-source" => "The pull request names a source absent from the interface.",
        "poisoned-cache" => {
            "Source preparation stopped while accessing the saved analysis. Create a new provider and retry."
        }
        _ => match error.kind() {
            ErrorKind::Unsupported => {
                "The source is within the kind, but this implementation does not support it."
            }
            ErrorKind::Limit => "A budget stopped description analysis.",
            _ => "The source data is not valid under this kind.",
        },
    };
    said.into()
}
