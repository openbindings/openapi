//! How a call ends before its first request when it sends none.
//!
//! A call this implementation refuses before any request completes with the portable
//! record `ERR_REFUSED` and no data (ruling K5). Inside the adapter the refusal carries a
//! static reason code, which [`crate::OpenApi::pre_request`] gives a host outside that
//! record. Every other early completion, a context challenge, cancellation or an absent
//! binding, is its portable error as it is.
use openbindings_invocation::InvocationError;

/// How a call ends before its first request when it sends none.
#[derive(Debug)]
pub(crate) enum Stop {
    /// Refused before any request, for this static reason.
    Refused(&'static str),
    /// Another portable completion: a context challenge, cancellation or an absent
    /// binding. Never `ERR_REFUSED`, whose reason a refusal keeps.
    Ended(InvocationError),
}
/// A refusal before any request, for `reason`.
pub(crate) fn refused(reason: &'static str) -> Stop {
    Stop::Refused(reason)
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
