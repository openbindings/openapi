//! How a call ends before its first request when it sends none.
//!
//! A call this implementation refuses before any request completes with the portable
//! record `ERR_REFUSED` and no data (ruling K5). Inside the adapter the refusal carries a
//! static reason code, and for some reasons a message naming what failed, which
//! [`crate::OpenApi::pre_request`] gives a host outside that record. Every other early
//! completion, a context challenge, cancellation or an absent binding, is its portable
//! error as it is.
use openbindings_invocation::InvocationError;

/// Why a call is refused before any request: a static reason code, such as
/// `parameter-required-absent`, and for some reasons a message naming what failed.
///
/// A message names only what the document declares (names, `in`, `enum` values, media
/// types) and numbers (bounds, counts), and a JSON Pointer into the input value; it never
/// repeats a value the caller supplied as input, context or credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    code: &'static str,
    message: Option<String>,
}
impl Refusal {
    /// The stable reason code, outside the portable record.
    pub fn code(&self) -> &'static str {
        self.code
    }
    /// The sentence naming what failed, for the reasons that carry one:
    /// `server-variables-unadmitted`, `body-unsendable`, `parameter-limit`,
    /// `parameter-value-unsendable`, `parameter-required-absent`, `path-segment-empty`,
    /// `path-concrete-collision`, `target-absent`, `adaptation-unimplemented`,
    /// `credential-unsendable`, `credential-form-invalid`, `credentials-origin-invalid`,
    /// `security-unusable` and `security-header-unusable`.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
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
/// A refusal before any request, for `reason`.
pub(crate) fn refused(reason: &'static str) -> Stop {
    Stop::Refused(Refusal {
        code: reason,
        message: None,
    })
}
/// A refusal before any request, for `reason`, with a message naming what failed.
pub(crate) fn refused_because(reason: &'static str, message: String) -> Stop {
    Stop::Refused(Refusal {
        code: reason,
        message: Some(message),
    })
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
impl From<Stop> for InvocationError {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Refused(_) => InvocationError::refused(),
            Stop::Ended(error) => error,
        }
    }
}
