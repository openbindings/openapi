//! External consumer: pull, save/reload and finite invocation with exact JSON.
use dynamic_openapi_client::{
    Header,
    transport::{
        BodyState, HeaderDelivery, Provenance, ResponseInput, TransportResult, UploadState,
    },
};
use openbindings::{ConformantDocument, Document, ExternalSchemas, JsonValue};
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, Context,
    DefaultOperationInvoker, Invocation, InvocationError, InvocationOutput, OperationRequest,
    OutputEvent, ValidationFailure, WriteError,
};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use openbindings_openapi::OpenApi;
use openbindings_source_pull::{PullRequest, PullResult, SourcePullerExt};
use std::{
    collections::BTreeMap,
    future::{Future, poll_fn},
    pin::pin,
    sync::Arc,
    task::Poll,
};

/// A source of one kind: its label, its exact data and any extension members of its
/// entry.
#[derive(Clone)]
pub struct Source {
    pub kind: String,
    pub data: JsonValue,
    pub extensions: BTreeMap<String, JsonValue>,
}
impl Source {
    /// The source entry as a document carries it.
    pub fn entry(&self) -> JsonValue {
        let mut entry = BTreeMap::from([
            ("kind".to_owned(), JsonValue::string(&self.kind).unwrap()),
            ("data".to_owned(), self.data.clone()),
        ]);
        entry.extend(self.extensions.clone());
        JsonValue::from_serializable(&entry).unwrap()
    }
    /// A conformant document holding this source alone under `key`, for a pull.
    pub fn alone(&self, key: &str) -> ConformantDocument {
        let sources = BTreeMap::from([(key, self.entry())]);
        conformant(&format!(
            r#"{{"openbindings":"0.2.0","operations":{{}},"sources":{}}}"#,
            JsonValue::from_serializable(&sources).unwrap().text()
        ))
    }
    /// A conformant document with this source under `api`, one operation `call` and one
    /// binding `call` whose data is `binding`.
    pub fn document(&self, binding: &JsonValue) -> ConformantDocument {
        conformant(&format!(
            r#"{{"openbindings":"0.2.0","operations":{{"call":{{}}}},"sources":{{"api":{}}},"bindings":{{"call":{{"operation":"call","source":"api","data":{}}}}}}}"#,
            self.entry().text(),
            binding.text()
        ))
    }
    /// The request for [`Self::document`]'s binding.
    pub fn request(&self, binding: &JsonValue) -> BindingRequest {
        BindingRequest::new(self.document(binding), "call")
    }
}
/// A conformant document from its JSON text.
pub fn conformant(text: &str) -> ConformantDocument {
    Document::parse(text)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .expect("conformant document")
}
/// An admitted context from exact JSON; the SDK refuses one that repeats a member name.
pub fn context(value: &JsonValue) -> Context {
    Context::try_from(value.clone()).expect("admitted context")
}

/// A source carrying the description as JSON text: `document` is a string.
pub fn source(kind: &str, text: &str) -> Source {
    Source {
        kind: kind.into(),
        data: JsonValue::parse(serde_json::json!({"document":text}).to_string()).unwrap(),
        extensions: BTreeMap::new(),
    }
}
/// A source embedding the description as a JSON object. Its text is spliced in as
/// written rather than re-encoded, so its numbers keep their exact values; the adapter
/// hands the client that member's own text.
pub fn embedded(kind: &str, text: &str) -> Source {
    Source {
        kind: kind.into(),
        data: JsonValue::parse(format!(r#"{{"document":{text}}}"#)).unwrap(),
        extensions: BTreeMap::new(),
    }
}
pub const DESCRIPTION: &str = r#"{"openapi":"3.1.2","info":{"title":"Consumer","version":"1"},"servers":[{"url":"https://consumer.invalid"}],"paths":{"/items":{"post":{"requestBody":{"required":true,"content":{"application/json":{"schema":true}}},"responses":{"200":{"description":"echo","content":{"application/json":{"schema":true}}}}}}}}"#;
pub const DESCRIPTION_30: &str = r#"{"openapi":"3.0.4","info":{"title":"Consumer 3.0","version":"1"},"servers":[{"url":"https://consumer.invalid"}],"paths":{"/items":{"post":{"requestBody":{"required":true,"content":{"application/json":{"schema":{"type":"object","nullable":true}}}},"responses":{"200":{"description":"echo","content":{"application/json":{"schema":{"type":"object","nullable":true}}}}}}}}}"#;
pub const INPUT: &str = r#"{"payload":{"integer":9007199254740993,"label":"雪"}}"#;
pub const OUTPUT: &str = r#"{"integer":9007199254740993,"label":"雪"}"#;

/// A checked pull of `source` from `document` that must complete.
pub async fn pull(
    provider: &OpenApi,
    document: ConformantDocument,
    source: &str,
) -> (PullResult, ConformantDocument) {
    let pulled = provider
        .pull_source(PullRequest::new(document, source), CancellationToken::new())
        .await;
    match pulled {
        Ok(answer) => answer.into_pulled().expect("the pull needs no context"),
        Err(_) => panic!("the pull completes"),
    }
}
/// Pull a source embedding `text` into a document holding only it, and keep every
/// addition; the saved document carries that source unchanged.
pub async fn author(kind: &str, text: &str) -> String {
    let source = embedded(kind, text);
    let provider = OpenApi::default();
    let (result, document) = pull(&provider, source.alone("owned_api"), "owned_api").await;
    assert_eq!(result.report().added().len(), 1);
    assert!(result.report().is_complete());
    document.value().text().to_owned()
}

/// The default operation invoker, with the default evaluator, over one saved document.
pub struct Invoker<P> {
    pub interface: ConformantDocument,
    pub operations: DefaultOperationInvoker<P, DefaultEvaluator>,
}
impl<P> Invoker<P> {
    /// A request for the operation `name` of this document.
    pub fn operation(&self, name: &str) -> OperationRequest {
        OperationRequest::operation(self.interface.clone(), name)
    }
}
pub fn invoker<P: BindingInvoker>(saved: &str, provider: P) -> Invoker<P> {
    Invoker {
        interface: conformant(saved),
        operations: DefaultOperationInvoker::new(
            provider,
            DefaultEvaluator::new(),
            ExternalSchemas::default(),
        ),
    }
}
/// Caller policy for one call: send one input value, close input, and drain. A
/// successful call emits at most one value. Preserve the authoritative terminal after a
/// refused send; retain output until success.
pub async fn call<P: BindingInvoker + CanActOnKind>(
    invoker: &Invoker<P>,
    request: OperationRequest,
    input: &str,
) -> Result<Option<String>, InvocationError> {
    let call = invoker
        .operations
        .invoke(request, CancellationToken::new())
        .map_err(|_| InvocationError::refused())?;
    let input = JsonValue::parse(input).map_err(|_| InvocationError::refused())?;
    finite(call, input)
        .await
        .map(|value| value.map(|v| v.text().to_owned()))
}
/// The end of a call whose output did not pass its schema. This program takes only
/// validated values; another could use the one it was given.
fn unvalidated(failure: &ValidationFailure) -> InvocationError {
    InvocationError::new(failure.code(), None).expect("a code without data")
}

/// One finite call: send one value, which fits the default input queue, close input and
/// drain. At most one value succeeds. A value the call does not accept, such as one over
/// its `max_value_bytes`, ends the call unsent and refuses: it never runs without it.
pub async fn finite<F: Future<Output = Result<(), InvocationError>>>(
    call: Invocation<F>,
    input: JsonValue,
) -> Result<Option<JsonValue>, InvocationError> {
    let control = call.control();
    let (mut sender, mut output) = call.split();
    match sender.send(input).await {
        // A closed input means the call ended; its terminal says how.
        Ok(()) | Err(WriteError::Closed) => {}
        // The value was not accepted, and the call would go on without it.
        Err(_) => {
            control.cancel();
            return Err(InvocationError::refused());
        }
    }
    sender.close();
    let mut result = None;
    loop {
        match event(&mut output).await {
            Some(OutputEvent::Output(value)) => {
                if result.replace(value).is_some() {
                    return Err(InvocationError::execution_failed());
                }
            }
            Some(OutputEvent::Unvalidated { failure, .. }) => return Err(unvalidated(&failure)),
            Some(OutputEvent::Complete) => return Ok(result),
            Some(OutputEvent::Error(error)) => return Err(error),
            _ => return Err(InvocationError::transport_closed()),
        }
    }
}
/// The next event other than the provider's input closure.
pub async fn event<F: Future<Output = Result<(), InvocationError>>>(
    output: &mut InvocationOutput<F>,
) -> Option<OutputEvent> {
    loop {
        match output.next().await {
            Some(OutputEvent::InputClosed) => continue,
            other => return other,
        }
    }
}
/// Every value a call emits and its terminal. Inputs are sent while output drains, then
/// input closes; a send refused by an ended call stops sending. A value the call does not
/// accept, such as one over its `max_value_bytes`, ends the call, which refuses: it never
/// goes on without that value.
pub async fn drive<F: Future<Output = Result<(), InvocationError>>>(
    call: Invocation<F>,
    inputs: Vec<JsonValue>,
) -> (Vec<JsonValue>, Result<(), InvocationError>) {
    let control = call.control();
    let (mut input, mut output) = call.split();
    let sending = async move {
        for value in inputs {
            match input.send(value).await {
                Ok(()) => {}
                // The call ended; its terminal says how.
                Err(WriteError::Closed) => break,
                // Cancel before the input closes, so the call cannot run without it.
                Err(_) => {
                    control.cancel();
                    return false;
                }
            }
        }
        input.close();
        true
    };
    let receiving = async {
        let mut values = vec![];
        loop {
            match event(&mut output).await {
                Some(OutputEvent::Output(value)) => values.push(value),
                // Cancel, so a waiting send ends too.
                Some(OutputEvent::Unvalidated { failure, .. }) => {
                    output.control().cancel();
                    return (values, Err(unvalidated(&failure)));
                }
                Some(OutputEvent::Complete) => return (values, Ok(())),
                Some(OutputEvent::Error(error)) => return (values, Err(error)),
                _ => return (values, Err(InvocationError::transport_closed())),
            }
        }
    };
    match both(sending, receiving).await {
        (true, received) => received,
        (false, (values, _)) => (values, Err(InvocationError::refused())),
    }
}
/// Poll two futures together until both finish, without an executor.
async fn both<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let mut a = pin!(a);
    let mut b = pin!(b);
    let (mut first, mut second) = (None, None);
    poll_fn(move |cx| {
        if first.is_none()
            && let Poll::Ready(value) = a.as_mut().poll(cx)
        {
            first = Some(value);
        }
        if second.is_none()
            && let Poll::Ready(value) = b.as_mut().poll(cx)
        {
            second = Some(value);
        }
        if first.is_some() && second.is_some() {
            return Poll::Ready((first.take().unwrap(), second.take().unwrap()));
        }
        Poll::Pending
    })
    .await
}
pub fn reply(body: &str) -> TransportResult {
    let mut response = ResponseInput::new(
        200,
        vec![Header::new("content-type", "application/json")],
        Arc::from(body.as_bytes()),
        BodyState::Complete,
        Provenance::Wire,
    );
    response.header_delivery = HeaderDelivery::Complete;
    TransportResult {
        upload: UploadState::Complete,
        response: Some(response),
        error_detail: None,
    }
}
pub fn owners() -> (usize, usize) {
    (
        openbindings_internal_json::backend::live_arenas(),
        dynamic_openapi_client::qualification::live_owners(),
    )
}
#[cfg(all(target_arch = "wasm32", feature = "wasm-probe"))]
mod wasm;

pub use serde_json as wire_json;
pub mod auth;

pub mod auth_acceptance;
pub mod crud;
pub mod responses;
