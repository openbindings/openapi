//! How a call ends before its first request when it sends none.
//!
//! A call this implementation refuses before any request completes with the portable
//! record `ERR_REFUSED` and no data (ruling K5). Inside the adapter the refusal carries a
//! static reason code and a message naming what failed, the rule and what to change, which
//! [`crate::OpenApi::pre_request`] gives a host outside that record. Every other early
//! completion, a context challenge, cancellation or an absent binding, is its portable
//! error as it is.
use openbindings_invocation::InvocationError;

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
    message: Option<String>,
}
impl Refusal {
    /// The stable reason code, outside the portable record.
    pub fn code(&self) -> &'static str {
        self.code
    }
    /// The sentence naming what failed, the rule that applies and what to change. Every
    /// refusal carries one; the `Option` keeps the signature hosts already call.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
    /// The message, or the code when there is none.
    pub(crate) fn sentence(&self) -> String {
        self.message.clone().unwrap_or_else(|| self.code.to_owned())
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
