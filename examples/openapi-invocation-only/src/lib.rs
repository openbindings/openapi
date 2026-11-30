//! Compile-only consumer: a host has already supplied the adapter and a request naming
//! one binding of a conformant document. The input is the operation's native request, an
//! object with optional `path`, `query`, `header`, `cookie` and `body` members, and a
//! successful call emits zero or one value.
//! No value-schema evaluator, reqwest, TypeScript runtime, or executor is required.
use openbindings::JsonValue;
use openbindings_invocation::{
    BindingInvokerExt, BindingRequest, BoundaryFailure, CancellationToken, InvocationError,
    OutputEvent,
};
use openbindings_openapi::{OpenApi, Transport};

/// Why a call gave no result.
#[derive(Debug)]
pub enum CallError {
    /// The SDK refused the request locally, before any provider work; its kind says why.
    Admission(BoundaryFailure),
    /// The call completed unsuccessfully with this terminal error.
    Terminal(InvocationError),
}
impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Admission(_) => f.write_str("the binding request was not admitted"),
            Self::Terminal(_) => f.write_str("the binding call completed unsuccessfully"),
        }
    }
}
impl std::error::Error for CallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Admission(error) => Some(error),
            Self::Terminal(error) => Some(error),
        }
    }
}

pub async fn invoke<T: Transport>(
    provider: &OpenApi<T>,
    request: BindingRequest,
    value: JsonValue,
) -> Result<Option<JsonValue>, CallError> {
    let call = provider
        .invoke(request, CancellationToken::new())
        .map_err(CallError::Admission)?;
    let (mut input, mut output) = call.split();
    // One value fits the default input queue before output is polled. A refused send
    // means the call has ended; its terminal says how.
    let _ = input.send(value).await;
    input.close();
    let mut result = None;
    while let Some(event) = output.next().await {
        match event {
            OutputEvent::Output(next) => {
                if result.replace(next).is_some() {
                    return Err(CallError::Terminal(InvocationError::execution_failed()));
                }
            }
            OutputEvent::Complete => return Ok(result),
            OutputEvent::Error(error) => return Err(CallError::Terminal(error)),
            _ => {}
        }
    }
    Err(CallError::Terminal(InvocationError::transport_closed()))
}
