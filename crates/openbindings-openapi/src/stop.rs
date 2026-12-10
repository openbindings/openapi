//! How a call ends before its first request when it sends none.
//!
//! A call this implementation refuses before any request completes with the portable
//! record `ERR_REFUSED` and no data (ruling K5). Inside the adapter the refusal carries a
//! static reason code and a message naming what failed, the rule and what to change, which
//! [`crate::OpenApiDiagnostic`] gives a host outside that record. Every other early
//! completion, a context challenge, cancellation or an absent binding, is its portable
//! error as it is.
use crate::{Message, Remedy};
use openbindings_invocation::InvocationError;

/// A host-side refusal class from OA31-135.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RefusalClass {
    /// Source or binding data is outside the kind's valid shape.
    NotValid,
    /// The source, binding, or a declaration it relies on is unusable.
    Unusable,
    /// A rule explicitly excludes this request from the kind's domain.
    Excluded,
    /// A condition of this particular invocation prevents sending its request.
    CannotBeSent,
    /// The host or implementation declines a request that the kind could send.
    NotSupported,
}
impl RefusalClass {
    /// The class as named by OA31-135.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotValid => "notValid",
            Self::Unusable => "unusable",
            Self::Excluded => "excluded",
            Self::CannotBeSent => "cannotBeSent",
            Self::NotSupported => "notSupported",
        }
    }
}

/// Why a call is refused before any request: a static reason code, such as
/// `parameter-required-absent`, and a message naming what failed.
///
/// A message names only what the document or binding declares (names, `in`, `enum`
/// values, media types), the names of the native request's members, numbers (bounds,
/// counts) and a JSON Pointer into the input value; it never repeats a value the caller
/// supplied as input, context or credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    code: &'static str,
    class: Option<RefusalClass>,
    message: Option<Message>,
    remedy: Box<Remedy>,
    pub(crate) limit: Option<&'static str>,
}
impl Refusal {
    pub(crate) fn mask_values(&mut self, sensitive: impl Fn(&str) -> bool) {
        if let Some(message) = &mut self.message {
            message.mask_values(&sensitive);
        }
        self.remedy.mask_target(&sensitive);
    }

    /// The stable reason code, outside the portable record.
    pub fn code(&self) -> &'static str {
        self.code
    }
    /// The OA31-135 class, where the adapter can determine it from the cause.
    pub fn class(&self) -> Option<RefusalClass> {
        self.class
    }
    /// The sentence naming what failed, the rule that applies and what to change. Every
    /// refusal carries one; the `Option` keeps the signature hosts already call.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
    /// The fixed words and the value ranges in `message()`, in display order.
    pub fn message_spans(&self) -> Option<&[crate::MessageSpan]> {
        self.message.as_ref().map(Message::spans)
    }
    /// The action and its target, independent of the rendered message.
    pub fn remedy(&self) -> &Remedy {
        &self.remedy
    }
    /// The cause before a centrally rendered action was appended.
    pub(crate) fn cause(&self) -> &str {
        let message = self.message().unwrap_or(self.code);
        let action = self.remedy.render(Message::default());
        message.strip_suffix(&*action).unwrap_or(message).trim_end()
    }

    /// The message, or the code when there is none.
    pub(crate) fn sentence(&self) -> String {
        self.message().unwrap_or(self.code).to_owned()
    }
}
impl std::fmt::Display for Refusal {
    /// The code, followed by the message when there is one.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.message {
            Some(message) => write!(f, "{}: {message}", self.code),
            None => f.write_str(self.code),
        }
    }
}

/// How a call ends before its first request when it sends none.
#[derive(Debug)]
pub(crate) enum Stop {
    /// Refused before any request, for this reason.
    Refused(Refusal),
    /// Another portable completion: a context challenge, cancellation or an absent
    /// binding. Never `ERR_REFUSED`, whose reason a refusal keeps.
    Ended(InvocationError),
}
/// A refusal before any request, for `reason`, with a message naming what failed.
pub(crate) fn refused_because(reason: &'static str, message: Message, remedy: Remedy) -> Stop {
    Stop::Refused(Refusal::new(reason, message, remedy))
}

impl Refusal {
    pub(crate) fn new(reason: &'static str, message: Message, remedy: Remedy) -> Self {
        let class = default_class(reason);
        let limit = remedy.limit_setting().or(match reason {
            "source-limit" => Some("source_bytes"),
            "context-limit" => Some("context_bytes"),
            "challenge-limit" | "result-limit" => Some("result_bytes"),
            "parameter-limit" => Some("limits.reference_steps"),
            "target-limit" => Some("limits.target_bytes"),
            _ => None,
        });
        Self {
            code: reason,
            class,
            message: Some(remedy.render(message)),
            remedy: Box::new(remedy),
            limit,
        }
    }
    pub(crate) fn set_class(&mut self, class: RefusalClass) {
        self.class = Some(class);
    }
    pub(crate) fn with_class(mut self, class: Option<RefusalClass>) -> Stop {
        self.class = class;
        Stop::Refused(self)
    }
}

/// The class for a reason whose cause is known without the request.
pub(crate) fn default_class(reason: &str) -> Option<RefusalClass> {
    use RefusalClass::*;
    match reason {
        "binding-data-invalid"
        | "missing-source-data"
        | "expected-object"
        | "document-invalid"
        | "duplicate-member"
        | "invalid-member-name"
        | "undefined-member"
        | "source-data-invalid"
        | "document-required"
        | "location-invalid"
        | "yaml-merge-key"
        | "document-admission" => Some(NotValid),
        "location-document-unusable"
        | crate::analysis::DECLARATION_UNUSABLE
        | crate::analysis::PARAMETER_REPEATED
        | crate::analysis::TEMPLATE_UNMATCHED
        | "ambiguous-path-item-merge"
        | "additional-operation-unusable"
        | "additional-method-reserved"
        | "path-key-unusable"
        | "path-dot-segment-unusable"
        | "operation-responses-absent"
        | "response-declaration-unusable"
        | "security-declaration-unusable"
        | crate::needs::PATH_ITEM_RESOURCE_MISSING
        | "response-media-key-unusable"
        | "security-alternative-unusable"
        | "security-scheme-excluded"
        | "target-absent"
        | "member-map-unusable"
        | "media-unmatched"
        | "part-media-unmatched"
        | "response-media-unmatched"
        | "security-unusable"
        | crate::pull::BODY_DIALECT
        | crate::server::URL_UNUSABLE => Some(Unusable),
        crate::analysis::QUERY_BODY_EXCLUDED
        | "additional-method-excluded"
        | "querystring-media-excluded"
        | "unqualified-description"
        | "parameter-style-unusable"
        | "server-scheme-excluded"
        | crate::pull::MEDIA_EXCLUDED => Some(Excluded),
        "transport-refused"
        | "result-limit"
        | "input-limit"
        | "target-limit"
        | "context-limit"
        | "parameter-limit"
        | "challenge-limit"
        | "caller-base-url-refused"
        | "adaptation-unimplemented"
        | "request-media-unimplemented"
        | "server-needs-base-url"
        | "unsupported-kind"
        | "document-retrieval-unimplemented"
        | "location-unsupported"
        | "source-limit"
        | "document-limit"
        | "poisoned-cache"
        | "unqualified-method"
        | "parameter-representation-unimplemented"
        | "security-unimplemented"
        | "description-limit" => Some(NotSupported),
        "array-format-unusable" | "request-media-unchosen" | "request-media-empty" => {
            Some(Unusable)
        }
        "second-input"
        | "cookie-parameter-unusable"
        | "parameter-name-unusable"
        | "parameter-unsendable"
        | crate::analysis::TRACE_UNSENDABLE
        | "array-format-required"
        | "input-member-unplaced"
        | "input-not-native"
        | "input-duplicate-name"
        | "parameter-required-absent"
        | "body-required-absent"
        | "body-undeclared"
        | "parameter-undeclared"
        | "header-parameter-repeated"
        | "path-segment-empty"
        | "path-dot-segment"
        | "path-concrete-collision"
        | "target-unserialized"
        | "context-security-invalid"
        | "context-credentials-invalid"
        | "credentials-origin-invalid"
        | "context-server-invalid"
        | "base-url-invalid"
        | "server-variables-unadmitted"
        | "server-url-unsendable"
        | "credential-collision"
        | "credential-form-invalid"
        | "credential-absent"
        | "credential-unsendable" => Some(CannotBeSent),
        // These and client diagnoses can summarize several different causes.
        _ => None,
    }
}
/// Record a class for a reason shared by refusals with different causes.
pub(crate) fn classified(
    reason: &'static str,
    message: Message,
    class: impl Into<Option<RefusalClass>>,
    remedy: Remedy,
) -> Stop {
    Refusal::new(reason, message, remedy).with_class(class.into())
}
impl Stop {
    pub(crate) fn with_limit(mut self, limit: Option<&'static str>) -> Self {
        if let Self::Refused(ref mut refusal) = self
            && limit.is_some()
        {
            refusal.limit = limit;
            refusal.class = Some(RefusalClass::NotSupported);
        }
        self
    }
}
/// Text the document chooses, quoted as a JSON string, so any character in it is visible.
pub(crate) fn quoted(text: &str) -> String {
    serde_json_compat::to_string(text).unwrap_or_default()
}
impl From<InvocationError> for Stop {
    fn from(error: InvocationError) -> Self {
        debug_assert_ne!(
            error.code(),
            "ERR_REFUSED",
            "a refusal before any request carries its reason"
        );
        Self::Ended(error)
    }
}
#[cfg(test)]
impl From<Stop> for InvocationError {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Refused(_) => InvocationError::refused(),
            Stop::Ended(error) => error,
        }
    }
}

#[cfg(test)]
#[path = "../tests/support/refusal_codes.rs"]
mod refusal_codes;
