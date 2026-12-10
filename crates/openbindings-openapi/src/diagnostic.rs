//! Local evidence from a failed invocation.
use crate::{Diagnostic, Refusal, RefusalClass, ResponseDiagnostics};
use crate::{Message, Remedy};
use std::{error::Error, fmt};

/// Why this invocation failed, reported through the SDK's invocation control.
/// Display gives the sentence a host can show. Only the kind-specific host reads
/// the response fields, which can contain credentials and need redaction.
#[derive(Debug)]
pub struct OpenApiDiagnostic {
    reason: Reason,
    pub(crate) response_reason: Option<crate::ResponseReason>,
    pub(crate) json_parse_position: Option<crate::JsonParsePosition>,
    pub(crate) response: Option<ResponseDiagnostics>,
    pub(crate) cause: Option<Box<Diagnostic>>,
    pub(crate) limit: Option<&'static str>,
}

#[derive(Debug)]
enum Reason {
    Refusal(Refusal),
    Failure(Message, Remedy),
}

impl OpenApiDiagnostic {
    pub(crate) fn failure(sentence: Message, remedy: Remedy) -> Self {
        Self {
            reason: Reason::Failure(remedy.render(sentence), remedy),
            cause: None,
            response: None,
            response_reason: None,
            json_parse_position: None,
            limit: None,
        }
    }

    pub(crate) fn not_dispatched(
        outcome: &crate::Outcome,
        first_request: bool,
        resend_redirect: Option<ResponseDiagnostics>,
    ) -> Self {
        // The transport can refuse the next hop before dispatch. Only treat its
        // confirmation outcome as such when that hop would resend a body across origins.
        if let Some(response) = resend_redirect
            && let Some(detail) = outcome.host_error_detail()
            && let Some(reason) = resend_confirmation(detail)
        {
            let mut why = Self::failure(
                Message::from(reason).fixed(" The earlier request was already sent. Confirm resending the request body at a terminal, or correct the server address in the source or context server.baseUrl."),
                Remedy::confirmation("resending the request body to the redirect origin").stated(),
            );
            why.cause = outcome.error().cloned().map(Box::new);
            why.response = Some(response);
            return why;
        }
        let sentence = match outcome.error() {
            Some(cause) => {
                let cause = client_message(cause);
                Message::from("The transport did not send the request. The client reports ")
                    .part(&cause)
                    .fixed(".")
            }
            None => "The transport did not send the request.".into(),
        };
        let remedy = outcome.error().map_or_else(
            || Remedy::implementation("dispatch diagnostics"),
            |cause| transport_remedy(cause, false),
        );
        let mut why = if first_request {
            let mut refusal = Refusal::new("transport-refused", sentence, remedy);
            if outcome.error().is_some_and(|cause| {
                matches!(
                    cause.code(),
                    crate::diagnostics::Code::CredentialOrigin
                        | crate::diagnostics::Code::InvalidDestination
                )
            }) {
                refusal.set_class(crate::RefusalClass::CannotBeSent);
            }
            refusal.into()
        } else {
            Self::failure(sentence, remedy)
        };
        why.limit = outcome.error().and_then(client_limit);
        why.cause = outcome.error().cloned().map(Box::new);
        why
    }

    pub(crate) fn exchange(
        outcome: &crate::Outcome,
        redirect: Option<Diagnostic>,
        safe_to_resend: bool,
    ) -> Option<Self> {
        use crate::transport::BodyState;
        let cause = redirect.or_else(|| outcome.error().cloned()).or_else(|| {
            // This read returns the client's incomplete-body reason before any parsing.
            if matches!(
                outcome.body_state(),
                Some(BodyState::Truncated | BodyState::Failed)
            ) {
                outcome.body_json().err()
            } else {
                None
            }
        })?;
        // Native transport details are untrusted text. Only its fixed categories
        // identify a cause we can describe to a person.
        let retry = safe_to_resend
            && outcome.status().is_none()
            && outcome.dispatch() == crate::transport::DispatchEvidence::Dispatched
            && cause.code() == crate::diagnostics::Code::TransportFailure;
        let sentence = match outcome.host_error_detail() {
            Some("connection closed before a response was received") if retry => {
                "The connection closed before a response was received.".into()
            }
            Some("DNS resolution failed") => {
                "DNS resolution failed before the transport sent the request.".into()
            }
            Some("connection refused") => {
                "The connection was refused before the transport sent the request.".into()
            }
            Some("TLS establishment failed") => {
                "The transport could not establish a TLS session before sending the request.".into()
            }
            Some("connection or TLS establishment failed") => {
                "The transport could not establish the connection or TLS session.".into()
            }
            Some("request deadline exceeded") => {
                "The transport reached its request deadline.".into()
            }
            Some("response body deadline exceeded") => {
                "The transport reached its response body deadline.".into()
            }
            Some("the connection closed before the whole body arrived") => {
                "The connection closed before the whole body arrived.".into()
            }
            Some("response body delivery failed") => {
                "The transport could not deliver the response body.".into()
            }
            _ => {
                let detail = client_message(&cause);
                Message::from("The HTTP exchange failed. The client reports ")
                    .part(&detail)
                    .fixed(".")
            }
        };
        let remedy = match outcome.host_error_detail() {
            Some("DNS resolution failed") => Remedy::service("the destination's DNS records"),
            Some("connection refused") => Remedy::service("the destination's listener"),
            Some("TLS establishment failed") => {
                Remedy::service("the destination's TLS configuration")
            }
            Some("connection or TLS establishment failed") => {
                Remedy::service("the destination's connection and TLS configuration")
            }
            Some("request deadline exceeded") => Remedy::service("the destination's response time"),
            Some("response body deadline exceeded") => {
                Remedy::service("the response body delivery time")
            }
            Some(
                "the connection closed before the whole body arrived"
                | "response body delivery failed",
            ) => Remedy::service("the response body delivery"),
            _ if retry => Remedy::retry("the request"),
            _ => transport_remedy(&cause, true),
        };
        let mut why = Self::failure(sentence, remedy);
        why.limit = client_limit(&cause);
        why.cause = Some(Box::new(cause));
        Some(why)
    }

    /// The action a host can take after this diagnostic.
    pub fn remedy(&self) -> &Remedy {
        match &self.reason {
            Reason::Refusal(refusal) => refusal.remedy(),
            Reason::Failure(_, remedy) => remedy,
        }
    }

    /// The fixed words and the value ranges in the displayed reason, in display order.
    /// Every adapter reason has spans. A client diagnostic quoted in the reason is a value.
    pub fn message_spans(&self) -> Option<&[crate::MessageSpan]> {
        match &self.reason {
            Reason::Refusal(r) => r.message_spans(),
            Reason::Failure(sentence, _) => Some(sentence.spans()),
        }
    }

    /// The client cause in words suitable for a host's diagnostic, including the
    /// observed lower bound and maximum when the client reported a limit.
    pub fn client_message(&self) -> Option<String> {
        self.cause
            .as_deref()
            .map(|cause| client_message(cause).into())
    }

    /// The refusal, with its stable reason code, when the call was refused.
    pub fn refusal(&self) -> Option<&Refusal> {
        match &self.reason {
            Reason::Refusal(reason) => Some(reason),
            Reason::Failure(..) => None,
        }
    }

    /// The refusal's OA31-135 class when known.
    pub fn class(&self) -> Option<RefusalClass> {
        self.refusal().and_then(Refusal::class)
    }

    /// The setting whose bound stopped the call, when known.
    pub fn limit(&self) -> Option<&str> {
        self.limit
    }

    /// The typed cause when successful response content could not be read or had different media.
    pub fn response_reason(&self) -> Option<crate::ResponseReason> {
        self.response_reason
    }

    /// The parser coordinates of malformed JSON response content, when available.
    pub fn json_parse_position(&self) -> Option<crate::JsonParsePosition> {
        self.json_parse_position
    }

    /// Facts about the response that ended the call (OA31-134).
    pub fn response(&self) -> Option<&ResponseDiagnostics> {
        self.response.as_ref()
    }
}

impl From<Refusal> for OpenApiDiagnostic {
    fn from(refusal: Refusal) -> Self {
        Self {
            limit: refusal.limit,
            reason: Reason::Refusal(refusal),
            response: None,
            response_reason: None,
            json_parse_position: None,
            cause: None,
        }
    }
}

impl fmt::Display for OpenApiDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.reason {
            Reason::Refusal(r) => f.write_str(r.message().unwrap_or(r.code())),
            Reason::Failure(sentence, _) => f.write_str(sentence),
        }
    }
}

impl Error for OpenApiDiagnostic {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.cause.as_deref().map(|cause| cause as _)
    }
}

fn resend_confirmation(detail: &str) -> Option<&'static str> {
    if detail.starts_with("redirect would resend the request body to ") {
        Some("The redirect would resend the request body to another origin and needs confirmation.")
    } else if detail.starts_with("redirect of the request body was declined; ") {
        Some("Resending the request body to the redirect origin was declined.")
    } else if detail.starts_with("terminal input ended; the earlier request to ") {
        Some("Terminal input ended before confirming the resend to the redirect origin.")
    } else if detail
        .rsplit_once("; the earlier request to ")
        .is_some_and(|(_, earlier)| earlier.ends_with(" was already sent"))
    {
        Some(
            "Terminal confirmation to resend the request body to the redirect origin was unavailable.",
        )
    } else {
        None
    }
}

fn transport_remedy(cause: &Diagnostic, dispatched: bool) -> Remedy {
    use crate::diagnostics::{Code, DiagnosticReason, HostRefusal, RedirectRefusal};
    if let Some(setting) = client_limit(cause) {
        return Remedy::implementation_limit(setting);
    }
    match cause.reason() {
        Some(DiagnosticReason::Host(HostRefusal::Configuration)) => {
            return Remedy::implementation("TLS trust configuration").stated();
        }
        Some(DiagnosticReason::Host(HostRefusal::Redirects)) => {
            return Remedy::implementation("explicit redirect handling");
        }
        Some(DiagnosticReason::Host(HostRefusal::AmbientAuth)) => {
            return Remedy::implementation("requests without ambient authentication");
        }
        Some(DiagnosticReason::Host(
            HostRefusal::ExactTargets | HostRefusal::EncodedDotSegment,
        )) => return Remedy::implementation("exact request targets"),
        Some(DiagnosticReason::Host(HostRefusal::ForbiddenHeader)) => {
            return Remedy::implementation("the request header fields");
        }
        Some(DiagnosticReason::Host(HostRefusal::Replay)) => {
            return Remedy::implementation("the request replay policy");
        }
        Some(DiagnosticReason::Host(HostRefusal::Method)) => {
            return Remedy::implementation("the request method");
        }
        Some(DiagnosticReason::Host(HostRefusal::RequestBody)) => {
            return Remedy::implementation("a body for the request method");
        }
        Some(DiagnosticReason::Redirect(
            RedirectRefusal::Location | RedirectRefusal::Downgrade,
        )) => return Remedy::service("the Location response field"),
        Some(DiagnosticReason::Host(HostRefusal::Unavailable)) => {
            return Remedy::implementation("the transport execution APIs");
        }
        Some(DiagnosticReason::Redirect(RedirectRefusal::HeaderDelivery)) => {
            return Remedy::implementation("complete redirect response headers");
        }
        _ => {}
    }
    match cause.code() {
        Code::EmptyBody if !dispatched => {
            Remedy::implementation("consistent dispatch and response evidence")
        }
        Code::HostCapability => Remedy::implementation("faithful request dispatch"),
        Code::InvalidHostEvidence | Code::IncompleteHeaders => {
            Remedy::implementation("complete response metadata")
        }
        Code::OpaqueRedirect => Remedy::implementation("inspectable redirect responses"),
        Code::CredentialOrigin => Remedy::context("/credentials"),
        Code::InvalidDestination => Remedy::context("/server"),
        Code::IncompleteBody => Remedy::service("the response body delivery"),
        Code::TransportFailure if dispatched => Remedy::service("whether the request took effect"),
        Code::TransportFailure => Remedy::service("the connection to the destination"),
        Code::Limit => {
            Remedy::implementation("transport diagnostics that identify the exhausted resource")
        }
        Code::Cancelled => Remedy::input("").stated(),
        Code::InvalidHeader => Remedy::implementation("valid HTTP header fields"),
        Code::InvalidMedia | Code::UnsupportedMedia => {
            Remedy::service("the Content-Type response field")
        }
        Code::UnsupportedCoding => Remedy::service("the Content-Encoding response field"),
        Code::EmptyBody
        | Code::InvalidJson
        | Code::InvalidUtf8
        | Code::UnsupportedString
        | Code::DuplicateMember
        | Code::Deserialization => Remedy::service("the response body representation"),
        Code::HttpStatus => Remedy::service("the reported HTTP status"),
        _ => preparation_remedy(cause),
    }
}

/// The pinned client keeps its code messages private. Describe the codes of
/// transport and redirect outcomes without formatting document or host details.
fn client_message(cause: &Diagnostic) -> Message {
    use crate::diagnostics::{Code, DiagnosticReason, LimitKind};
    if let Some(DiagnosticReason::Limit {
        kind,
        maximum,
        actual,
    }) = cause.reason()
    {
        return match kind {
            LimitKind::BodyBytes => Message::from("a body of at least ")
                .value(actual)
                .fixed(" bytes exceeds the limit of ")
                .value(maximum)
                .fixed(" bytes"),
            LimitKind::Redirects => Message::from("at least ")
                .value(actual)
                .fixed(" redirects exceed the limit of ")
                .value(maximum),
            _ => Message::from("at least ")
                .value(actual)
                .fixed(" exceeds the ")
                .fixed(client_limit(cause).unwrap_or("configured resource"))
                .fixed(" limit of ")
                .value(maximum),
        };
    }
    if matches!(
        cause.reason(),
        Some(DiagnosticReason::Host(
            crate::diagnostics::HostRefusal::Configuration
        ))
    ) {
        return "native client construction failed. Check the additional TLS trust certificates and host TLS availability".into();
    }
    match cause.code() {
        Code::HostCapability => "the HTTP host cannot faithfully send this request",
        Code::InvalidHostEvidence => {
            "the HTTP host returned invalid or contradictory response metadata"
        }
        Code::IncompleteBody => "the response body is incomplete",
        Code::IncompleteHeaders => "the response headers are incomplete",
        Code::OpaqueRedirect => "the HTTP host returned an uninspectable redirect",
        Code::TransportFailure => "the HTTP transport failed",
        Code::CredentialOrigin => "the credential is not authorized for this destination origin",
        Code::InvalidDestination => "the request target is not an admitted HTTP(S) destination",
        Code::Limit => {
            "a configured resource limit was exceeded, with no resource dimension reported"
        }
        Code::EmptyBody => "the response body is empty",
        Code::Cancelled => {
            "the local operation was cancelled. Submit the invocation input again in a new attempt"
        }
        _ => "the client could not complete the request",
    }
    .into()
}

/// The client reports the dimension even when it supplies no setting hint.
pub(crate) fn client_limit(error: &Diagnostic) -> Option<&'static str> {
    use crate::diagnostics::{DiagnosticReason, LimitKind::*};
    let DiagnosticReason::Limit { kind, .. } = error.reason()? else {
        return None;
    };
    Some(match kind {
        GraphResources => "graph_limits.resources",
        GraphOriginalBytes => "graph_limits.original_bytes",
        GraphRetainedBytes => "graph_limits.retained_bytes",
        GraphNodes => "graph_limits.nodes",
        GraphReferenceEdges => "graph_limits.reference_edges",
        GraphIdentities => "graph_limits.identities",
        GraphLayouts => "graph_limits.layout_roots",
        GraphMetadataBytes => "graph_limits.metadata_bytes",
        SchemaFactWork => "limits.schema_fact_work",
        SchemaFactDepth => "limits.schema_fact_depth",
        ReferenceDepth | AliasSteps | InputCount => "limits.reference_steps",
        DocumentBytes | NormalizedBytes | DescriptorBytes | InputBytes => "limits.document_bytes",
        DescriptorNodes | Nodes => "limits.nodes",
        DescriptorWork => "limits.descriptor_work",
        Depth => "limits.depth",
        TargetBytes => "limits.target_bytes",
        HeaderCount => "limits.headers",
        BodyBytes => "limits.body_bytes",
        FormFields => "limits.form_fields",
        FormParts => "limits.form_parts",
        FormMetadataBytes => "limits.form_metadata_bytes",
        FormWork => "limits.form_work",
        BoundaryAttempts => "limits.boundary_attempts",
        NumberCharacters => "limits.number_conversion_chars",
        Redirects => "limits.redirects",
        _ => return None,
    })
}

/// The declaration, caller election or client capability identified by a preparation error.
pub(crate) fn preparation_remedy(cause: &Diagnostic) -> Remedy {
    use crate::diagnostics::{Code, DiagnosticReason, SelectionKind};
    use dynamic_openapi_client::form::FormReason;
    if let Some(setting) = client_limit(cause) {
        return Remedy::implementation_limit(setting);
    }
    let description = || {
        Remedy::description(
            cause
                .location()
                .map_or_else(String::new, |at| at.pointer.clone()),
        )
    };
    let selected = match cause.context() {
        Some(crate::diagnostics::DiagnosticContext::Selection { kind, .. }) => Some(*kind),
        _ => match cause.reason() {
            Some(DiagnosticReason::Selection(kind)) => Some(*kind),
            _ => None,
        },
    };
    if let Some(kind) = selected {
        return match kind {
            SelectionKind::Server => Remedy::context("/server/url"),
            SelectionKind::ServerVariable => {
                let member = match cause.context() {
                    Some(crate::diagnostics::DiagnosticContext::Selection {
                        key: Some(key),
                        ..
                    }) => Some(key.as_str()),
                    _ => cause
                        .setting()
                        .and_then(|setting| setting.strip_prefix("server.variables.")),
                };
                member.map_or_else(
                    || Remedy::context("/server/variables"),
                    |key| {
                        Remedy::context(format!(
                            "/server/variables/{}",
                            crate::request::pointer_token(key)
                        ))
                    },
                )
            }
            SelectionKind::Media => Remedy::binding_data("/media"),
            SelectionKind::Security => Remedy::context("/security"),
            SelectionKind::BaseUrl => Remedy::context("/server/baseUrl"),
        };
    }
    match cause.reason() {
        Some(DiagnosticReason::Form(reason)) => {
            return match reason {
                FormReason::PartMediaRequired | FormReason::PartMediaMismatch => {
                    Remedy::binding_data("/partMedia")
                }
                FormReason::UnknownField
                | FormReason::DuplicateField
                | FormReason::EmptyMultipart
                | FormReason::InvalidMetadata
                | FormReason::ValueShape => Remedy::input("/body"),
                FormReason::UnresolvedShape => description(),
                FormReason::UnsupportedStyle => Remedy::implementation("the declared form style"),
                FormReason::UnsupportedCoding => {
                    Remedy::implementation("the declared form content coding")
                }
                FormReason::StructuredMultipart => {
                    Remedy::implementation("nested or positional multipart")
                }
                FormReason::UnsupportedHeader
                | FormReason::FramingConflict
                | FormReason::DuplicateMetadata => {
                    Remedy::implementation("the declared multipart metadata")
                }
                _ => Remedy::implementation("the reported form serialization"),
            };
        }
        Some(
            DiagnosticReason::UnsupportedStyleCombination
            | DiagnosticReason::MissingParameterValueDescription
            | DiagnosticReason::UndefinedSecurityScheme
            | DiagnosticReason::UnsupportedReferencePosition
            | DiagnosticReason::IdentityCollision { .. },
        ) => return description(),
        Some(
            DiagnosticReason::UnsupportedStyleValue
            | DiagnosticReason::AmbiguousStyleDelimiter
            | DiagnosticReason::UnknownParameter
            | DiagnosticReason::DuplicateParameter,
        ) => {
            return Remedy::input("");
        }
        _ => {}
    }
    match cause.code() {
        Code::UnsupportedSchema => Remedy::implementation("the selected schema dialect"),
        Code::UnsupportedParameter => {
            Remedy::implementation("the declared parameter serialization")
        }
        Code::UnsupportedMedia => Remedy::implementation("the selected request media"),
        Code::UnsupportedSecurity => Remedy::implementation("the declared security scheme"),
        Code::HostCapability => Remedy::implementation("faithful HTTP request dispatch"),
        Code::MissingBase => Remedy::context("/server/baseUrl"),
        Code::InvalidDestination => Remedy::context("/server"),
        Code::CredentialOrigin | Code::MissingCredential | Code::InvalidCredential => {
            Remedy::context("/credentials")
        }
        Code::CredentialCollision => Remedy::context("/security"),
        Code::MissingInput | Code::UnsupportedValue => Remedy::input(""),
        Code::InvalidQuery => Remedy::input("/query"),
        Code::MissingBody => Remedy::input("/body"),
        Code::InvalidHeader => Remedy::input("/header"),
        Code::InvalidSelection | Code::AmbiguousSelection => Remedy::binding_data(""),
        Code::MissingOperation | Code::AmbiguousOperation => Remedy::binding_data("/path"),
        Code::Limit => {
            Remedy::implementation("preparation diagnostics that identify the exhausted resource")
        }
        Code::Cancelled => Remedy::implementation("cooperative request cancellation"),
        Code::Serialization | Code::NumericConversion => Remedy::input(""),
        Code::ResourceUnavailable | Code::ExternalReference | Code::IncompleteDiscovery => cause
            .resource_need()
            .and_then(|need| need.requested_uri())
            .map_or_else(description, |uri| {
                Remedy::resource(crate::needs::without_userinfo(uri))
            }),
        Code::ResourceLayoutRequired => {
            Remedy::implementation("resource layouts for the referenced object kind")
        }
        Code::InvalidDeclaration
        | Code::InvalidMedia
        | Code::MissingReference
        | Code::InvalidReference
        | Code::WrongReferenceKind
        | Code::ReferenceCycle
        | Code::AmbiguousReference
        | Code::MissingResourceBase
        | Code::InvalidResourceUri
        | Code::IdentityCollision
        | Code::ReferencedEditionMismatch
        | Code::ConflictingObjectContext
        | Code::UnsupportedVersion
        | Code::InvalidPointer
        | Code::InvalidUtf8
        | Code::InvalidJson
        | Code::InvalidYaml
        | Code::UnsupportedYaml
        | Code::UnsupportedString
        | Code::DuplicateMember => description(),
        Code::SnapshotMismatch => {
            Remedy::implementation("request preparation from one description snapshot")
        }
        // This external enumeration can grow without an adapter release.
        _ => Remedy::implementation("diagnostics for the reported client failure"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::Code;

    #[test]
    fn transport_remedies_follow_dispatch_evidence() {
        for (code, dispatched, kind, target) in [
            (
                Code::TransportFailure,
                false,
                "service",
                "the connection to the destination",
            ),
            (
                Code::TransportFailure,
                true,
                "service",
                "whether the request took effect",
            ),
            (
                Code::Limit,
                false,
                "implementation",
                "transport diagnostics that identify the exhausted resource",
            ),
            (
                Code::EmptyBody,
                false,
                "implementation",
                "consistent dispatch and response evidence",
            ),
            (Code::CredentialOrigin, false, "context", "/credentials"),
        ] {
            let remedy = transport_remedy(&Diagnostic::new(code), dispatched);
            assert_eq!((remedy.kind(), remedy.target()), (kind, target));
        }
    }
}
