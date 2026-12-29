//! How a call ends before its first request when it sends none.
//!
//! A call this implementation refuses before any request completes with the portable
//! record `ERR_REFUSED` and no data (ruling K5). Inside the adapter the refusal carries a
//! static reason code and a message naming what failed, the rule and what to change, which
//! [`crate::OpenApiDiagnostic`] gives a host outside that record. Every other early
//! completion, a context challenge, cancellation or an absent binding, is its portable
//! error as it is.
use crate::{Message, Remedy};
use openbindings_invocation::{CancellationToken, InvocationError};

/// A host-side refusal class used by the adapter.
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
    /// The class name used by the conformance corpus.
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
    pub(crate) class: Option<RefusalClass>,
    message: Option<Message>,
    remedy: Box<Remedy>,
    pub(crate) limit: Option<&'static str>,
}
impl Refusal {
    pub(crate) fn mask_values(&mut self, sensitive: impl Fn(&str) -> bool) {
        if let Some(message) = &mut self.message {
            message.mask_values(&sensitive);
        }
        // Fixed rule and feature labels do not come from the supplied values.
        if !self.remedy.fixed_label() {
            self.remedy.mask_target(sensitive);
        }
    }

    /// Make this refusal, of a request the binding's `input` expression made, one of the
    /// expression: what asks for another input asks for another expression, and the values
    /// `hidden` names are masked.
    pub(crate) fn of_expression(&mut self, hidden: impl Fn(&str) -> bool) {
        let input = self.remedy.kind() == "input";
        if input {
            let cause = self.cause().len();
            let message = self.message.take().unwrap_or_default();
            self.message = Some(
                Message::from(
                    "The binding's input expression makes a request that cannot be sent. ",
                )
                .part(&message.until(cause))
                .fixed(" Correct the expression at /input, or the value it reads."),
            );
        }
        // A name made by the expression can also occur in fixed advice.
        self.mask_values(hidden);
        if input {
            *self.remedy = Remedy::binding_data("/input").stated();
        }
    }

    /// The stable reason code, outside the portable record.
    pub fn code(&self) -> &'static str {
        self.code
    }
    /// The refusal class, where the adapter can determine it from the cause.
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
        let known = crate::reason::of(reason);
        Self {
            code: reason,
            class: known.class,
            message: Some(remedy.render(message)),
            limit: remedy.limit_setting().or(known.limit),
            remedy: Box::new(remedy),
        }
    }
}

/// The stop of a call that a source admission or description budget denied with `error`:
/// the error's refusal, or cancellation once the call is cancelled or when the error is one.
pub(crate) fn denied(error: &crate::Error, control: &CancellationToken) -> Stop {
    match error.refusal() {
        Some(refusal) if !control.is_cancelled() => Stop::Refused(refusal),
        _ => InvocationError::cancelled().into(),
    }
}

/// Record a class for a reason shared by refusals with different causes.
pub(crate) fn classified(
    reason: &'static str,
    message: Message,
    class: impl Into<Option<RefusalClass>>,
    remedy: Remedy,
) -> Stop {
    let class = class.into();
    Stop::Refused(Refusal {
        class,
        ..Refusal::new(reason, message, remedy)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixed_rule_is_not_an_address_derived_from_input() {
        for (remedy, target) in [
            (Remedy::ruled_limit("OA32-030"), "OA32-030"),
            (Remedy::ruled_limit(String::from("OA32-030")), ""),
            (
                Remedy::context("/credentials/origin/OA32"),
                "/credentials/origin",
            ),
            (Remedy::context("/OA32/origin"), ""),
        ] {
            let mut refusal = Refusal::new("credential-unsendable", "Cannot send.".into(), remedy);
            refusal.mask_values(|shown| shown.contains("OA32"));
            assert_eq!(refusal.remedy().target(), target);
        }
    }

    #[test]
    fn a_protected_member_and_its_group_can_have_the_same_visible_pointer() {
        for group in ["/credentials/origin", "/credentials", ""] {
            let exact = Remedy::context(group);
            let mut protected = Refusal::new(
                "credential-unsendable",
                "Cannot send.".into(),
                Remedy::context(format!("{group}/private")),
            );
            protected.mask_values(|text| text.contains("private"));
            let mut copied = protected.clone();
            copied.mask_values(|_| false);
            assert_eq!(copied.remedy().target(), exact.target());
            assert!(!exact.target_was_shortened());
            assert!(copied.remedy().target_was_shortened());
            assert!(!format!("{copied:?}").contains("private"));
        }
        let mut root = Remedy::context("");
        root.mask_target(|_| true);
        assert!(!root.target_was_shortened());
    }

    #[test]
    fn a_denied_source_refuses_only_a_live_call() {
        use crate::diagnostics::Code;
        // A budget error of the kind `bound()` passes on, and the error `ReadOnly::target`
        // makes of a client limit.
        let control = CancellationToken::new();
        let cancelled = InvocationError::cancelled();
        let limited = [
            crate::Error::over_results("result-limit"),
            crate::analysis::stopped(&crate::Diagnostic::new(Code::Limit), "description-limit")
                .expect("the client limit stops the analysis"),
        ];
        for (error, code) in limited.iter().zip(["result-limit", "description-limit"]) {
            let Stop::Refused(refusal) = denied(error, &control) else {
                panic!("a live call is refused");
            };
            assert_eq!(refusal.code(), code);
        }
        let Stop::Ended(error) = denied(&crate::Error::cancelled(), &control) else {
            panic!("a cancelled analysis refuses nothing");
        };
        assert_eq!(error.code(), cancelled.code());
        control.cancel();
        for error in &limited {
            let Stop::Ended(error) = denied(error, &control) else {
                panic!("a cancelled call refuses nothing");
            };
            assert_eq!(error.code(), cancelled.code());
        }
    }
}
