//! Kind description and source checking for the two kinds.
//!
//! A provider lists both kinds. It claims pull and source checking for each, and
//! invocation only once a transport is bound, exactly as [`InvocationSupport`] answers.
//!
//! [`InvocationSupport`]: openbindings_invocation::InvocationSupport
use crate::{Error, ErrorKind, Kind, OpenApi, check, sealed::Slot};
use openbindings::JsonValue;
use openbindings_kind_description::{
    CHECK_SOURCE, CancellationToken, CheckFailure, CheckRejection, CheckSourceRequest,
    CheckedSource, DescribeKindRequest, KindDescription, KindDescriptor, KindSummary,
    SourceChecker,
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
        format!(
            "OpenAPI {minor} descriptions, read under OpenAPI {text}. A source embeds the entry \
             document, optionally with its location; a binding names one operation by its exact \
             Paths key and lowercase method, with the request media when the declarations do not \
             decide it. The operation's input is the native HTTP request {{path, query, header, \
             cookie, body}}, or a member map in the binding names the input member that fills \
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
                    "description": format!("The entry OpenAPI {minor} document, embedded as a JSON object, or as a string of JSON or YAML text."),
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
                    "description": "An absolute URI with no fragment: the entry document's retrieval URI and the base for its relative references and relative server URLs. Beside a document it is never dereferenced; alone, the entry document is the one obtained from it.",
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

/// The schema of both kinds' binding data: the target, the request media, and the value
/// adaptation members. The data is closed but for members beginning `x-`.
fn binding_data() -> Value {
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
    json!({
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
                "description": "The concrete media type the request content is sent as, with no boundary parameter, matched to the most specific declared key. Needed only when the declarations do not decide it.",
                "type": "string"
            },
            "input": {
                "title": "Input",
                "description": "How the operation's input becomes the native request. Without it, the input is the native request.",
                "oneOf": [
                    {
                        "title": "Member map",
                        "description": "The native request's shape, each value naming the input member that supplies it, or a literal. A body of \"*\" is the input's members no other slot names. Members the map does not name never reach the request.",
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
                "description": "How a final 2xx response becomes the output value. Without it, the content's value is the output value.",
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
    })
}

fn disclosure(text: &str) -> Value {
    json!({"description": text, "executes": false})
}

fn describe<T: Slot>(kind: Kind, caller_base_url: bool) -> Result<KindDescription, Error> {
    let mut value = json!({
        "kind": kind.label(),
        "description": kind.description(caller_base_url),
        "supports": supports::<T>(),
        "check": disclosure("Reads the embedded document and the resources this provider was configured with, and returns the source unchanged; it fetches nothing."),
        "pull": disclosure("Reads the embedded document and the configured resources, and proposes one operation and binding for each operation it can represent; it fetches nothing."),
        "sourceData": kind.source_data(),
        "bindingData": binding_data()
    });
    if T::INVOKES {
        value["invoke"] = disclosure(if caller_base_url {
            "Sends one HTTP request to a server the document declares, or to a base URL the caller's context supplies at server.baseUrl, through the host's transport, plus the redirects it follows, with credentials only for the destination's origin. A server variable the document declares without enum takes the value the caller's context supplies at server.variables, so the caller can choose the host."
        } else {
            "Sends one HTTP request to a server the document declares through the host's transport, plus the redirects it follows, with credentials only for the destination's origin. A server variable the document declares without enum takes the value the caller's context supplies at server.variables, so the caller can choose the host."
        });
    }
    KindDescription::from_json(crate::json(&value)?)
        .map_err(|_| Error::new(ErrorKind::Limit, "result-limit"))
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
                    let value = json!({
                        "kind": kind.label(),
                        "description": format!("OpenAPI {} descriptions.", kind.versions().0),
                        "supports": supports::<T>()
                    });
                    KindSummary::from_json(crate::json(&value)?)
                        .map_err(|_| Error::new(ErrorKind::Limit, "result-limit"))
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
                .ok_or_else(|| Error::new(ErrorKind::Unsupported, "unsupported-kind"))?;
            describe::<T>(kind, self.options.caller_base_url)
        };
        ready(described())
    }
}

impl<T> SourceChecker for OpenApi<T> {
    type Error = Error;
    type Check<'a>
        = Ready<Result<CheckedSource, CheckFailure<Error>>>
    where
        Self: 'a;
    /// Analyze the proposed source as invocation and pull would, and stand behind it
    /// unchanged. Neither kind completes its data, so nothing is fetched or filled in.
    fn handle_check_source(
        &self,
        request: CheckSourceRequest,
        control: CancellationToken,
    ) -> Self::Check<'_> {
        let checked = || {
            let kind = request.kind();
            let kind = kind.as_str().unwrap_or_default();
            let data = request.data();
            self.prepare(kind, data.as_ref(), &control)
                .map_err(failure)?;
            let mut entry = vec![("kind", JsonValue::string(kind).map_err(limit)?)];
            entry.extend(data.map(|data| ("data", data)));
            let entry = JsonValue::from_serializable(&std::collections::BTreeMap::from_iter(entry))
                .map_err(limit)?;
            CheckedSource::from_json(entry).map_err(limit)
        };
        ready(checked())
    }
}
fn limit<E>(_: E) -> CheckFailure<Error> {
    CheckFailure::Operational(Error::new(ErrorKind::Limit, "result-limit"))
}
/// A source the kinds or this implementation cannot stand behind is rejected with its
/// code; an exhausted budget or unreadable resources are operational failures.
fn failure(error: Error) -> CheckFailure<Error> {
    match error.kind() {
        ErrorKind::Cancelled => CheckFailure::Cancelled,
        ErrorKind::InvalidInput | ErrorKind::Unsupported => {
            let rejection =
                json!({"code": error.qualified(), "message": rejection_message(&error)});
            match crate::json(&rejection).map(CheckRejection::from_json) {
                Ok(Ok(rejection)) => CheckFailure::Rejected(rejection),
                _ => CheckFailure::Operational(error),
            }
        }
        ErrorKind::Unreadable | ErrorKind::Limit => CheckFailure::Operational(error),
    }
}
fn rejection_message(error: &Error) -> &'static str {
    match (error.kind(), error.code()) {
        (_, "unsupported-kind") => "This provider does not read sources of this kind.",
        (ErrorKind::Unsupported, _) => {
            "The source is within the kind, but this implementation does not support it."
        }
        _ => "The source data is not valid under this kind.",
    }
}
