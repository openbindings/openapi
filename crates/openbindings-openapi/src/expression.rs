//! The binding's JSONata expressions: a string `input`, `output` or `failure`.
//!
//! An expression is checked before a call reads its input, and sees only the input value or
//! the response view (OA31-048). What stopped one is said by member and cause, never with
//! the text or a value.
use crate::{
    Message, Remedy,
    binding::{Expressions, Unacted},
    request,
    response::{self, ResponseReason, Unread},
    stop::{Stop, refused_because},
};
use dynamic_openapi_client::{Header, Limits};
use openbindings::{JsonRef, JsonValue};
use openbindings_invocation::{CancellationToken, InvocationError};
use openbindings_jsonata::{Error, Limit};
use std::{borrow::Cow, collections::BTreeSet};

/// Check the syntax of each expression.
pub(crate) fn check(
    expressions: &Expressions<'_>,
    control: &CancellationToken,
) -> Result<(), Stop> {
    for (at, text) in expressions.each() {
        run(control, || openbindings_jsonata::check(text))?.map_err(|error| refusal(at, error))?;
    }
    Ok(())
}

/// The native request a string `input` makes of the input value, `None` for an undefined
/// result, which is the request with nothing in it (OA31-041). A repeated member name in the
/// input refuses, as it does without an expression.
pub(crate) fn input(
    text: &str,
    value: Option<&JsonValue>,
    limits: &Limits,
    control: &CancellationToken,
) -> Result<Option<JsonValue>, Stop> {
    if let Some(value) = value.filter(|value| value.has_duplicate_names()) {
        return Err(request::duplicate_name(value.view(), limits, false));
    }
    run(control, || openbindings_jsonata::evaluate(text, value, &[]))?
        .map_err(|error| refusal("/input", error))
}

/// The value the expression at `at` makes of a final response, `None` for an undefined one.
/// `body` is what its content reads as. For an `event` the expression can call `$json`
/// (OA31-143).
pub(crate) fn response(
    (at, text): (&'static str, &str),
    body: Option<&JsonValue>,
    event: bool,
    status: u16,
    headers: &[Header],
    control: &CancellationToken,
) -> Result<Option<JsonValue>, Unread> {
    let json = |text: Result<String, _>| {
        text.ok()
            .and_then(|text| JsonValue::parse(text).ok())
            .ok_or_else(InvocationError::execution_failed)
    };
    let status = json(serde_json_compat::to_string(&status))?;
    let headers = json(serde_json_compat::to_string(&response::view(headers)))?;
    run(control, || {
        let variables = [("status", &status), ("headers", &headers)];
        if event {
            openbindings_jsonata::evaluate_with_json(text, body, &variables)
        } else {
            openbindings_jsonata::evaluate(text, body, &variables)
        }
    })?
    .map_err(|error| {
        let reason = match error {
            Error::Limit(_) => ResponseReason::ExpressionLimit,
            Error::Declined(_) => ResponseReason::ExpressionDeclined,
            _ => ResponseReason::ExpressionFailed,
        };
        Unread::Content(
            reason,
            stopped(at, error),
            Remedy::binding_data(at).stated(),
        )
    })
}

/// Run one check or evaluation, which nothing interrupts, unless the call is cancelled
/// before it or by the time it ends.
fn run<T>(control: &CancellationToken, work: impl FnOnce() -> T) -> Result<T, InvocationError> {
    if control.is_cancelled() {
        return Err(InvocationError::cancelled());
    }
    let done = work();
    if control.is_cancelled() {
        return Err(InvocationError::cancelled());
    }
    Ok(done)
}

fn refusal(at: &'static str, error: Error) -> Stop {
    let said = || message!("The call cannot be sent because {}.", stopped(at, error));
    let remedy = Remedy::binding_data(at).stated();
    match error {
        Error::Syntax => crate::invocation::unacted_refusal(Unacted::invalid(
            match at {
                "/input" => "input is not a JSONata expression",
                "/output" => "output is not a JSONata expression",
                _ => "failure is not a JSONata expression",
            },
            at,
        )),
        Error::Limit(_) => refused_because("expression-limit", said(), remedy),
        Error::Declined(_) => refused_because("expression-declined", said(), remedy),
        _ => refused_because("expression-failed", said(), remedy),
    }
}

/// What stopped the expression at `at` and what to do, to follow "because".
fn stopped(at: &'static str, error: Error) -> Message {
    let (member, at) = (Message::from(&at[1..]), Message::from(at));
    match error {
        Error::Limit(limit) => message!(
            "the binding's {} expression {} than this implementation allows (OA31-052). Make the expression at {} do less, or give it less to read",
            member,
            Message::from(match limit {
                Limit::Work => "takes more steps",
                Limit::Depth => "needs deeper nesting",
                _ => "needs more memory",
            }),
            at
        ),
        Error::Declined(why) => message!(
            "this implementation declines the binding's {} expression: {} (OA31-052). Change the expression at {}",
            member,
            Message::from(why),
            at
        ),
        _ => message!(
            "the binding's {} expression failed (OA31-052). Correct the expression at {}, or the value it reads",
            member,
            at
        ),
    }
}

/// A refusal of the request `made` by the `input` expression, said of the expression where
/// it asks for another input. Every name of the made request is masked, wherever it shows:
/// its spelling does not tell where the expression took it from.
pub(crate) fn made(mut stop: Stop, made: Option<&JsonValue>) -> Stop {
    let Stop::Refused(refusal) = &mut stop else {
        return stop;
    };
    let found = names(made);
    let names: BTreeSet<&str> = found.iter().map(|name| &**name).collect();
    refusal.of_expression(|shown| request::spells(shown, &names));
    stop
}

/// Every member name in a value.
fn names(value: Option<&JsonValue>) -> BTreeSet<Cow<'_, str>> {
    let mut names = BTreeSet::new();
    let mut pending: Vec<JsonRef<'_>> = value.map(JsonValue::view).into_iter().collect();
    while let Some(value) = pending.pop() {
        for member in value.members().into_iter().flatten() {
            names.extend(member.name.as_str().filter(|name| !name.is_empty()));
            pending.push(member.value);
        }
        pending.extend(value.elements().into_iter().flatten());
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_call_ends_before_its_evaluation_and_after_it() {
        let control = CancellationToken::new();
        assert_eq!(run(&control, || 1).unwrap(), 1);
        let ended = run(&control, || control.cancel()).unwrap_err();
        assert_eq!(ended.code(), InvocationError::cancelled().code());
        let mut ran = false;
        assert!(run(&control, || ran = true).is_err());
        assert!(!ran);
    }
}
