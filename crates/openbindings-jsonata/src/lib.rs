//! JSONata evaluation with fixed limits.
//!
//! [`check`] says whether a text is a JSONata expression. [`evaluate`] runs one over an
//! optional root value and named variables. Both run a WebAssembly module that this crate
//! holds, in an interpreter, with a new instance for each call, so nothing passes from one
//! call to another and an expression reaches nothing but the values it is given.
#![warn(missing_docs)]

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

mod module;
mod wire;

use openbindings::JsonValue;
use std::fmt;

/// Why an expression gave no result. It holds no part of the expression or its values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The text is not a JSONata expression.
    Syntax,
    /// The evaluation failed, or its result is not a JSON value.
    Failed,
    /// The call reached a limit this crate keeps.
    Limit(Limit),
    /// The evaluator declines an expression it cannot evaluate as the kinds require, such
    /// as one where it cannot tell whether a number is copied or computed. The text is a
    /// fixed clause that says why, such as "this host gives it no clock".
    Declined(&'static str),
}

/// A limit this crate keeps on each call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Limit {
    /// The steps an evaluation may take.
    Work,
    /// The nesting of the expression, its calls, the values given and the result.
    Depth,
    /// The memory for the values given, the evaluation and the result.
    Memory,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Syntax => "the text is not a JSONata expression",
            Self::Failed => "the expression failed",
            Self::Limit(Limit::Work) => "the expression takes too many steps",
            Self::Limit(Limit::Depth) => "the expression or a value is nested too deeply",
            Self::Limit(Limit::Memory) => "the expression needs too much memory",
            Self::Declined(why) => why,
        })
    }
}
impl std::error::Error for Error {}

/// Check that `expression` is a JSONata expression, without evaluating it.
pub fn check(expression: &str) -> Result<(), Error> {
    let response = module::call(&wire::check(expression)?, None)?;
    wire::checked(response)
}

/// Evaluate `expression` over `root`, which it sees as `$`, with each of `variables` under
/// its name. Without a `root`, `$` is undefined. `Ok(None)` is an undefined result, and JSON
/// `null` is a value.
///
/// Numbers are binary64, as in jsonata-js, and a number the expression copies keeps its
/// exact JSON value. An integer that binary64 cannot hold exactly fails the evaluation where
/// arithmetic, a comparison or a cast reaches it, and is never rounded. It binds the
/// variable names `status` and `headers` only, and declines any other.
///
/// On `wasm32-unknown-unknown` there is no clock, so a call of `$now` or `$millis` is
/// declined.
pub fn evaluate(
    expression: &str,
    root: Option<&JsonValue>,
    variables: &[(&str, &JsonValue)],
) -> Result<Option<JsonValue>, Error> {
    let request = wire::evaluation(expression, root, variables, false)?;
    wire::result(module::call(&request, now())?)
}

/// [`evaluate`] for an expression that can also call `$json(text)`, which gives the JSON value
/// that `text` reads as.
///
/// Text that is not JSON fails the evaluation, as `$number` fails for text that is no number.
/// No text gives no value, and JSON `null` is a value. A leading byte order mark is ignored,
/// the last of two members of one name counts, and the numbers read are as exact as those of
/// `root`.
pub fn evaluate_with_json(
    expression: &str,
    root: Option<&JsonValue>,
    variables: &[(&str, &JsonValue)],
) -> Result<Option<JsonValue>, Error> {
    let request = wire::evaluation(expression, root, variables, true)?;
    wire::result(module::call(&request, now())?)
}

/// Unix time in milliseconds, where the target has a clock.
fn now() -> Option<i64> {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    return None;
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_millis()).ok())
}
