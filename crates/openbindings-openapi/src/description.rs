//! Kind description and source checking for the three kinds.
//!
//! A provider lists all three kinds. It claims pull and source checking for each, and
//! invocation only once a transport is bound, exactly as [`CanActOnKind`] answers.
//!
//! [`CanActOnKind`]: openbindings_invocation::CanActOnKind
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
    /// The kind's one-line summary in the listing.
    fn summary(self) -> String {
        let (minor, _) = self.versions();
        if self == Self::OpenApi32 {
            format!(
                "OpenAPI {minor} descriptions, each JSON sequence record or dispatched event its own output."
            )
        } else {
            format!("OpenAPI {minor} descriptions.")
        }
    }
    /// The OpenAPI minor version this kind reads, and the patch text it applies.
    fn versions(self) -> (&'static str, &'static str) {
        match self {
            Self::Swagger20 => ("2.0", "2.0"),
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
        if self == Self::Swagger20 {
            return format!(
                "Experimental Swagger 2.0 profile. A source embeds the original description or names its location. Each binding names a Paths key and a lowercase method. The client reads scheme, host and basePath, consumes and produces, and securityDefinitions from Swagger. Context supplies server choice and credentials.{base_url} Inspect pull omissions before invoking."
            );
        }
        let (method, locations, records) = if self == Self::OpenApi32 {
            (
                "lowercase method or exact additionalMethod token",
                "path, query, querystring, header, cookie, body",
                " A final 2xx response whose content is a JSON sequence the binding accepts, \
                 application/json-seq or a +json-seq type, application/jsonl or \
                 application/x-ndjson, delivers each record as its own output value, as the \
                 record is received; a binding's output applies to each record once. An empty \
                 sequence delivers no output values. A sequence that fails partway may deliver \
                 the values of the records before the failure, and the call then fails. A final \
                 2xx text/event-stream response with content that the binding accepts delivers \
                 each event it dispatches the same way, as an event object; events dispatched \
                 before the content ends early stay delivered. A complete \
                 application/json array remains one output value, unchanged.",
            )
        } else {
            ("lowercase method", "path, query, header, cookie, body", "")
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
             origin, then its scheme name.{records} A private kind of the OpenBindings OpenAPI \
             adapter, not a published standard."
        )
    }
    /// The schema of this kind's source data: `document`, `location`, or both, and members
    /// beginning `x-`, which carry no meaning.
    fn source_data(self) -> Value {
        let (minor, _) = self.versions();
        let marker = if self == Self::Swagger20 {
            "swagger"
        } else {
            "openapi"
        };
        let version = if self == Self::Swagger20 {
            r"^2\.0$".to_owned()
        } else {
            format!("^{}\\.(0|[1-9][0-9]*)$", minor.replace('.', "\\."))
        };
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
                            "properties": {(marker): {"type": "string", "pattern": version}},
                            "required": [marker]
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
    let mut file_names = slots.clone();
    file_names["title"] = json!("File names");
    file_names["description"] = json!(
        "The file names of a multipart/form-data body, keyed by form member: each part's filename in Content-Disposition, as in {\"filename\": {\"photo\": \"photoName\"}, \"body\": \"*\"}. The value is a string, or for an array member an array of one string or null per item. It is sent as given, so a quotation mark or backslash in it is written \\\" or \\\\. A part without one is sent as blob when it is binary, and without a file name otherwise."
    );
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
                        "description": "The native request's shape, each value naming the input member that supplies it, or a literal. A body slot of \"*\" gathers the input members no other slot names. A member that no slot takes is ignored.",
                        "type": "object",
                        "properties": {
                            "path": slots.clone(),
                            "query": slots.clone(),
                            "header": slots.clone(),
                            "cookie": slots.clone(),
                            "body": {"$ref": "#/$defs/slot"},
                            "filename": file_names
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
    if kind == Kind::Swagger20 {
        let map = &mut data["properties"]["input"]["oneOf"][0]["properties"];
        map["formData"] = json!({
            "title": "Form",
            "description": "The formData parameters by name, as in {\"formData\": {\"title\": \"title\"}}, or \"*\" for the input members no other slot names. A file is the Base64 text of its octets.",
            "oneOf": [{"const": "*"}, slots]
        });
        map["filename"]["description"] = json!(
            "The file names of a multipart/form-data form, keyed by the name of a formData parameter of type file: the part's filename in Content-Disposition, as in {\"formData\": {\"photo\": \"photo\"}, \"filename\": {\"photo\": \"photoName\"}}. The value is a string. It is sent as given, so a quotation mark or backslash in it is written \\\" or \\\\. A file without one is sent as blob."
        );
        data["properties"]["partMedia"]["description"] = json!(
            "Concrete media types keyed by the name of a formData parameter of type file: the Content-Type of its part in a multipart/form-data form. A file without one is sent as application/octet-stream."
        );
        data["properties"]["failure"]["oneOf"][0]["items"]["pattern"] = json!("^[345][0-9]{2}$");
        data["properties"]["method"]["enum"] =
            json!(["get", "put", "post", "delete", "options", "head", "patch"]);
    }
    if kind != Kind::OpenApi32 {
        data["properties"]["responseRecords"] = json!({
            "title": "Response records",
            "description": "Gives one output value for each record or event of a final 2xx, as it arrives. It applies to application/jsonl, application/x-ndjson, application/json-seq, subtypes ending in +json-seq, and text/event-stream. An event is an object with its data, event, id and retry fields. Without it, such content is one value, given when it is complete.",
            "const": true
        });
    }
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
        let media = json!({"type": "string", "pattern": "^[^*\\r\\n]*$"});
        let choices = json!({"oneOf": [media, {
            "title": "Nested content",
            "description": "The choices inside a member or part that holds a form or multipart content of its own. media chooses the outer type and stands only where its contentType is a list or range. partMedia and arrayFormat hold for the nested content what the binding's own hold for a body.",
            "type": "object",
            "properties": {
                "media": media,
                "partMedia": {"type": "object", "additionalProperties": media},
                "arrayFormat": formats
            },
            "anyOf": [{"required": ["partMedia"]}, {"required": ["arrayFormat"]}],
            "additionalProperties": false
        }]});
        data["properties"]["partMedia"]["description"] = json!(
            "Concrete media types keyed by exact multipart or URL-encoded member name or, where the declaration gives prefixEncoding or itemEncoding, by a part's position from \"0\", with \"*\" for every later part under itemEncoding. A choice matches a type or range in that entry's contentType list or range. Nested content takes an object of choices."
        );
        data["properties"]["partMedia"]["additionalProperties"] = choices.clone();
        data["properties"]["querystringPartMedia"] = json!({
            "title": "Whole-query member media",
            "description": "Concrete media types keyed by exact member name of a form that is the whole query. A choice matches a type or range in that member's contentType list or range. A nested form takes an object of choices.",
            "type": "object",
            "additionalProperties": choices
        });
        data["properties"]["querystringEncoded"] = json!({
            "title": "Whole query already encoded",
            "description": "The text or Base64 content of the whole query is already percent-encoded and is sent as it is.",
            "const": true
        });
        places["querystring"] = formats;
        let mut part_headers = slots.clone();
        part_headers["title"] = json!("Part headers");
        part_headers["description"] = json!(
            "The headers of a multipart body's parts without names, as in {\"partHeaders\": {\"/0\": \"links\"}, \"body\": \"parts\"}. A key is a JSON Pointer into the body: /0 is its first part, and /file/0/1 the second part inside the first item of the member file. The value is an object from the name of a header that the part's Encoding Object declares to its value."
        );
        let map = &mut data["properties"]["input"]["oneOf"][0]["properties"];
        map["partHeaders"] = part_headers;
        map["filename"]["description"] = json!(
            "The file names of a multipart/form-data body, keyed by form member or, where the body is an array, by an item's position from \"0\": each part's filename in Content-Disposition, as in {\"filename\": {\"photo\": \"photoName\"}, \"body\": \"*\"}. The value is a string, or for an array member an array of one string or null per item. It is sent as given, so a quotation mark or backslash in it is written \\\" or \\\\. A part without one is sent as blob when it is binary, and without a file name otherwise."
        );
        map["querystring"] = slots;
    }
    data["properties"]["arrayFormat"] =
        json!({"type":"object","properties":places,"additionalProperties":false});
    data
}

fn describe<T: Slot>(kind: Kind, caller_base_url: bool) -> Result<KindDescription, Error> {
    let limit = |_| Error::over_results("result-limit");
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
                        .description(kind.summary())
                        .supports(supports::<T>())
                        .build()
                        .map_err(|_| Error::over_results("result-limit"))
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
                .as_deref()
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
        ready(match self.prepare(&kind, data.as_ref(), &control) {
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
    CheckFailure::Operational(Error::over_results("result-limit"))
}
/// A source the kinds or this implementation cannot stand behind is rejected with its
/// code; an exhausted budget or unreadable resources are operational failures.
fn failure(error: Error) -> Result<CheckResult, CheckFailure<Error>> {
    match error.kind() {
        ErrorKind::Cancelled => Err(CheckFailure::Cancelled),
        ErrorKind::InvalidInput | ErrorKind::Unsupported => {
            let refusal = error.refusal().expect("a denied source");
            let details = crate::json(&serde_json_compat::json!({
                "remedy": refusal.remedy().details(),
                "class": refusal.class().map(|class| class.as_str()),
            }));
            CheckRejection::new(error.qualified(), refusal.sentence(), details.ok())
                .map(CheckResult::Rejected)
                .map_err(|_| CheckFailure::Operational(error))
        }
        ErrorKind::Unreadable | ErrorKind::Limit => Err(CheckFailure::Operational(error)),
    }
}
