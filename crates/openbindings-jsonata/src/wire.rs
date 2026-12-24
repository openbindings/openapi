//! The JSON the module takes and returns.
use crate::{Error, Limit, module::REQUEST_BYTES};
use openbindings::{JsonRef, JsonValue};
use std::io::Write;

/// The variable names the module binds.
const VARIABLES: [&str; 2] = ["status", "headers"];

/// A request to compile `expression` and stop before its first step.
pub(crate) fn check(expression: &str) -> Result<Vec<u8>, Error> {
    request(expression, &[Part::Text(r#","limits":{"steps":0}"#)])
}

/// A request to evaluate `expression`. The values keep their own JSON text, so no number is
/// read and written again. With `json` it can call `$json`.
pub(crate) fn evaluation(
    expression: &str,
    root: Option<&JsonValue>,
    variables: &[(&str, &JsonValue)],
    json: bool,
) -> Result<Vec<u8>, Error> {
    let mut members = vec![Part::Text(r#","bindings":{"#)];
    for (at, (name, value)) in variables.iter().enumerate() {
        if !VARIABLES.contains(name) {
            return Err(Error::Declined(
                "it binds no variables but status and headers",
            ));
        }
        // The names are fixed and need no escaping.
        members.extend([
            Part::Text(if at == 0 { "\"" } else { ",\"" }),
            Part::Text(name),
            Part::Text("\":"),
            Part::Value(value),
        ]);
    }
    members.push(Part::Text("}"));
    if json {
        members.push(Part::Text(r#","json":true"#));
    }
    if let Some(root) = root {
        members.extend([Part::Text(r#","input":"#), Part::Value(root)]);
    }
    request(expression, &members)
}

/// A piece of a request: fixed text, or a value as its own JSON text.
enum Part<'a> {
    Text(&'a str),
    Value(&'a JsonValue),
}

impl Part<'_> {
    /// The bytes it writes, known without writing them.
    fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Value(value) => value.encoded_len(),
        }
    }

    fn write(&self, request: &mut Request) -> Result<(), Error> {
        let written = match self {
            Self::Text(text) => request.write_all(text.as_bytes()),
            Self::Value(value) => value.write_json(request),
        };
        written.map_err(|_| Error::Failed)
    }
}

/// A request's bytes, which never grow past the length it was bounded to.
struct Request {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for Request {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > self.limit - self.bytes.len() {
            return Err(std::io::Error::other("request limit"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn request(expression: &str, members: &[Part<'_>]) -> Result<Vec<u8>, Error> {
    let too_large = Error::Limit(Limit::Memory);
    let (open, close) = (r#"{"expr":"#, "}");
    let fixed = members
        .iter()
        .fold(open.len() + close.len(), |length, part| {
            length.saturating_add(part.len())
        });
    // Quoting only lengthens the expression, so its own length and its quotes bound it
    // before it is quoted.
    if fixed.saturating_add(expression.len()).saturating_add(2) > REQUEST_BYTES {
        return Err(too_large);
    }
    let expression = JsonValue::string(expression).map_err(|_| too_large)?;
    let length = fixed.saturating_add(expression.encoded_len());
    if length > REQUEST_BYTES {
        return Err(too_large);
    }
    let mut request = Request {
        bytes: Vec::with_capacity(length),
        limit: length,
    };
    let parts = [Part::Text(open), Part::Value(&expression)];
    for part in parts.iter().chain(members).chain([&Part::Text(close)]) {
        part.write(&mut request)?;
    }
    // Each value writes the length it gave, so the request is the one that was bounded.
    if request.bytes.len() != length {
        return Err(Error::Failed);
    }
    Ok(request.bytes)
}

/// What the module says of a checked expression: it stops at the first step of a valid one.
pub(crate) fn checked(response: Vec<u8>) -> Result<(), Error> {
    let response = parse(response)?;
    let error = response.get("error").ok_or(Error::Failed)?;
    match error.get("code").and_then(|code| code.as_str()).as_deref() {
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
    let text = |name| error.get(name).and_then(|v| v.as_str()).unwrap_or_default();
    let message = text("message");
    Error::Declined(match &*text("code") {
        "U1006" => return Error::Limit(Limit::Work),
        "G0007" | "D1011" => return Error::Limit(Limit::Depth),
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
        "G0850" => "it reads Base64 text outside the Latin-1 range, or text that is not Base64",
        "G0869" => "the evaluator cannot guarantee the specified JSONata result",
        "G0851" => "it cannot tell whether a number it reads is copied or computed",
        _ => return Error::Failed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(text: &str) -> JsonValue {
        JsonValue::parse(text).unwrap()
    }

    #[test]
    fn a_request_writes_each_value_as_its_own_json_text() {
        let (status, headers) = (json("404"), json(r#"{"etag":"\"é\""}"#));
        let root = json(r#"{"n":9007199254740993,"f":1.10e+2}"#);
        let request = evaluation(
            r#"a."b""#,
            Some(&root),
            &[("status", &status), ("headers", &headers)],
            false,
        );
        assert_eq!(
            String::from_utf8(request.unwrap()).unwrap(),
            r#"{"expr":"a.\"b\"","bindings":{"status":404,"headers":{"etag":"\"é\""}},"input":{"n":9007199254740993,"f":1.10e+2}}"#
        );
        assert_eq!(
            evaluation("$", None, &[], false).unwrap(),
            br#"{"expr":"$","bindings":{}}"#
        );
        assert_eq!(
            evaluation("$", None, &[], true).unwrap(),
            br#"{"expr":"$","bindings":{},"json":true}"#
        );
        assert_eq!(check("$").unwrap(), br#"{"expr":"$","limits":{"steps":0}}"#);
        assert_eq!(
            evaluation("$", None, &[("other", &status)], false),
            Err(Error::Declined(
                "it binds no variables but status and headers"
            ))
        );
    }

    #[test]
    fn a_request_is_bounded_before_it_is_written() {
        let fixed = check("").unwrap().len();
        let longest = "a".repeat(REQUEST_BYTES - fixed);
        assert_eq!(check(&longest).map(|r| r.len()), Ok(REQUEST_BYTES));
        let over = Err(Error::Limit(Limit::Memory));
        assert_eq!(check(&format!("{longest}a")), over);
        // Quoting lengthens the expression past the bound its own length meets.
        assert_eq!(check(&format!("\"{}", &longest[1..])), over);
        let mut limits = openbindings::JsonLimits::default();
        limits.max_bytes = usize::MAX;
        let root = format!("\"{}\"", &longest[3..]);
        let root = JsonValue::parse_with_limits(root.as_str(), limits);
        assert_eq!(evaluation("", Some(&root.unwrap()), &[], false), over);
    }
}
