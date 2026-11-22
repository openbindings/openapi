//! Compile-only consumer: a host has already supplied the adapter and a request naming
//! one binding of a conformant document. The input is the operation's native request, an
//! object with optional `path`, `query`, `header`, `cookie` and `body` members, and a
//! successful call emits zero or one value.
//! No value-schema evaluator, reqwest, TypeScript runtime, or executor is required.
use openbindings::JsonValue;
use openbindings_invocation::{
    BindingInvokerExt, BindingRequest, CancellationToken, InvocationError, OutputEvent,
};
use openbindings_openapi::{OpenApi, Transport};
pub async fn invoke<T: Transport>(
    provider: &OpenApi<T>,
    request: BindingRequest,
    value: JsonValue,
) -> Result<Option<JsonValue>, InvocationError> {
    let call = provider
        .invoke(request, CancellationToken::new())
        .map_err(|_| InvocationError::refused())?;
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
                    return Err(InvocationError::execution_failed());
                }
            }
            OutputEvent::Complete => return Ok(result),
            OutputEvent::Error(error) => return Err(error),
            _ => {}
        }
    }
    Err(InvocationError::transport_closed())
}
