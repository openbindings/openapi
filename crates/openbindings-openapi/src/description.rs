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
    fn description(self) -> String {
        let (minor, text) = self.versions();
        format!(
            "OpenAPI {minor} descriptions, read under OpenAPI {text}. A source embeds the entry \
             document, optionally with its location; a binding names one operation by its exact \
             Paths key and lowercase method. Without an input adaptation in the binding, the \
             operation's input is the native HTTP request {{path, query, header, cookie, body}}. \
             A private kind of the OpenBindings OpenAPI adapter, not a published standard."
        )
    }
    /// The schema of this kind's source data: `document`, `location`, or both.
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
                    "description": "An absolute URI with no fragment naming the entry document: its identity, and the base for its relative references and relative server URLs. Without a document, the entry document is the one obtained from it. It grants no permission to fetch.",
                    "type": "string",
                    "pattern": "^[A-Za-z][A-Za-z0-9+.-]*:[^#]*$"
                }
            },
            "minProperties": 1
        })
    }
}

/// The schema of both kinds' binding data: the target, plus the JSONata adaptation members.
/// Like the source data schema, it describes the kinds, so a member they do not define is
/// allowed and has no meaning; this implementation refuses one as unsupported.
fn binding_data() -> Value {
    let adaptation = |text: &str| json!({"type": "string", "description": text});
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
            "input": adaptation("A JSONata expression from the operation's input to the native request. Without it, the input is the native request."),
            "output": adaptation("A JSONata expression from a final 2xx response to the output value."),
            "failure": adaptation("A JSONata expression from a final non-2xx response to an output value; producing nothing leaves the call unsuccessful.")
        },
        "required": ["path", "method"]
    })
}

fn disclosure(text: &str) -> Value {
    json!({"description": text, "executes": false})
}

fn describe<T: Slot>(kind: Kind) -> Result<KindDescription, Error> {
    let mut value = json!({
        "kind": kind.label(),
        "description": kind.description(),
        "supports": supports::<T>(),
        "check": disclosure("Reads the embedded document and the resources this provider was configured with, and returns the source unchanged; it fetches nothing."),
        "pull": disclosure("Reads the embedded document and the configured resources, and proposes one operation and binding for each operation it can represent; it fetches nothing."),
        "sourceData": kind.source_data(),
        "bindingData": binding_data()
    });
    if T::INVOKES {
        value["invoke"] = disclosure(
            "Sends one HTTP request to a server the document declares, through the host's transport, plus the redirects it follows.",
        );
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
            describe::<T>(kind)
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
