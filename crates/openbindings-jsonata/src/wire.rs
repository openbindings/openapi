//! The JSON the module takes and returns.
use crate::{Error, Limit, module::REQUEST_BYTES};
use openbindings::{JsonRef, JsonValue};

/// The variable names the module binds.
const VARIABLES: [&str; 2] = ["status", "headers"];

/// A request to compile `expression` and stop before its first step.
pub(crate) fn check(expression: &str) -> Result<Vec<u8>, Error> {
    request(expression, &[(r#","limits":"#, r#"{"steps":0}"#)])
}

/// A request to evaluate `expression`. The values keep their own JSON text, so no number is
/// read and written again.
pub(crate) fn evaluation(
    expression: &str,
    root: Option<&JsonValue>,
    variables: &[(&str, &JsonValue)],
) -> Result<Vec<u8>, Error> {
    let mut bindings = String::from("{");
    for (name, value) in variables {
        if !VARIABLES.contains(name) {
            return Err(Error::Declined(
                "it binds no variables but status and headers",
            ));
        }
        if bindings.len() > 1 {
            bindings.push(',');
        }
        bindings.extend(["\"", name, "\":", value.text()]);
    }
    bindings.push('}');
    let mut members = vec![(r#","bindings":"#, bindings.as_str())];
    members.extend(root.map(|root| (r#","input":"#, root.text())));
    request(expression, &members)
}

fn request(expression: &str, members: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
    let too_large = Error::Limit(Limit::Memory);
    let expression = JsonValue::string(expression).map_err(|_| too_large)?;
    let length = expression.text().len()
        + members
            .iter()
            .map(|(a, b)| a.len() + b.len())
            .sum::<usize>()
        + r#"{"expr":}"#.len();
    if length > REQUEST_BYTES {
        return Err(too_large);
    }
    let mut request = String::with_capacity(length);
    request.extend([r#"{"expr":"#, expression.text()]);
    for (name, value) in members {
        request.extend([*name, *value]);
    }
    request.push('}');
    Ok(request.into_bytes())
}

/// What the module says of a checked expression: it stops at the first step of a valid one.
pub(crate) fn checked(response: Vec<u8>) -> Result<(), Error> {
    let response = parse(response)?;
    let error = response.get("error").ok_or(Error::Failed)?;
    match error.get("code").and_then(|code| code.as_str()) {
        Some("U1006") => Ok(()),
        Some(code) if code.starts_with('S') => Err(Error::Syntax),
        _ => Err(failure(error)),
    }
}

/// The value the module gives, or `None` for an undefined one.
pub(crate) fn result(response: Vec<u8>) -> Result<Option<JsonValue>, Error> {
    let response = parse(response)?;
    if let Some(error) = response.get("error") {
        return Err(failure(error));
    }
    if response.get("undefined").is_some() {
        return Ok(None);
    }
    let value = response.get("ok").ok_or(Error::Failed)?;
    Ok(Some(value.to_owned()))
}

fn parse(response: Vec<u8>) -> Result<JsonValue, Error> {
    JsonValue::parse(response).map_err(|error| match error.kind() {
        openbindings::InputErrorKind::Limit => Error::Limit(Limit::Memory),
        _ => Error::Failed,
    })
}

/// The module's own codes begin with G. The others are its JSONata library's.
fn failure(error: JsonRef<'_>) -> Error {
    let text = |name| error.get(name).and_then(|v| v.as_str()).unwrap_or("");
    let message = text("message");
    Error::Declined(match text("code") {
        "U1006" => return Error::Limit(Limit::Work),
        "G0003" | "G0007" | "D1011" => return Error::Limit(Limit::Depth),
        // The library gives this code to its limits and to other errors.
        "U1001"
            if message.starts_with("The expression is nested too deeply")
                || message.starts_with("A value is nested more than") =>
        {
            return Error::Limit(Limit::Depth);
        }
        "U1001"
            if message.contains("would exceed the size limit")
                || message.starts_with("The result would exceed") =>
        {
            return Error::Limit(Limit::Memory);
        }
        "G0008" => "this host gives it no clock",
        "G0010" => "a date lies outside the years 1 to 9999",
        "G0851" => "a number it reads has more digits than it can be sure to keep",
        "G0852" => "a regular expression has a flag other than i and m, or repeats one",
        "G0853" => "a regular expression would match half of a surrogate pair",
        "G0854" => "two named groups of a regular expression have the same name",
        "G0855" => "it cannot safely read a regular expression or a text given to $eval",
        "G0856" => "the expression holds the reserved text $__obRegex",
        "G0857" => "a regular expression has inline modifiers, which ECMAScript 2020 lacks",
        "G0858" => "a string literal holds half of a surrogate pair",
        "G0859" => "a regular expression has a Unicode escape that begins with a plus sign",
        _ => return Error::Failed,
    })
}
