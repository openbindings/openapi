//! A Worker module that invokes OpenAPI bindings through the adapter, the SDK's checked
//! invokers and the client's Fetch transport on the Worker profile. Every JSON value
//! crosses the JavaScript boundary as text, so no number passes through a JavaScript
//! Number.
#![forbid(unsafe_code)]

use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ReplayPolicy,
        ResponseInput, TransportResult, UploadState,
    },
};
use dynamic_openapi_client_fetch::{Client, Profile, advanced};
use openbindings::{ConformantDocument, Document, ExternalSchemas, JsonValue};
use openbindings_invocation::{
    BindingChoice, BindingInvokerExt, BindingRequest, CancellationToken, Context,
    DefaultOperationInvoker, Invocation, InvocationError, OperationRequest, OutputEvent,
    PreparedOperation, ValidationFailure, WriteError,
};
use openbindings_json_schema_evaluator::{DefaultEvaluator, DefaultValidator};
use openbindings_openapi::{DirectLoopback, OpenApi, Options, Transport};
use openbindings_source_pull::{PullRequest, SourcePullerExt};
use serde_json::{Value, json};
use std::{cell::RefCell, future::Future, pin::Pin, rc::Rc, sync::Arc};
use wasm_bindgen::prelude::*;

mod coldstart;

/// A fixed response, delivered without any network through the client's strict
/// admission and a programmable declaration, which declares that nothing is resent.
struct Scripted {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}
impl Scripted {
    fn result(&self) -> TransportResult {
        let headers = self
            .headers
            .iter()
            .map(|(name, value)| Header::new(name, value))
            .collect();
        let mut response = ResponseInput::new(
            self.status,
            headers,
            Arc::from(self.body.as_bytes()),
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
}

/// How the host executes each request the adapter hands it.
enum Mode {
    /// The client's Fetch companion on the Worker profile, under a replay policy.
    Fetch(Client, ReplayPolicy),
    /// No network: a fixed response.
    Scripted(Rc<Scripted>),
}

/// The adapter's transport: one execution per request it sends, each redirect it follows
/// included, optionally recording what each request and its outcome showed.
struct Host {
    mode: Mode,
    hops: Option<Rc<RefCell<Vec<Value>>>>,
}
impl Transport for Host {
    type Execution<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;
    fn execute(&self, request: PreparedRequest, cancellation: Cancellation) -> Self::Execution<'_> {
        Box::pin(async move {
            let outcome = match &self.mode {
                Mode::Fetch(client, replay) => {
                    advanced::execute(client, &request, cancellation, *replay).await
                }
                Mode::Scripted(reply) => {
                    let reply = reply.clone();
                    request
                        .invoke(
                            cancellation,
                            &HostCapabilities::programmable(),
                            move |_, _| async move { reply.result() },
                        )
                        .await
                }
            };
            if let Some(hops) = &self.hops {
                hops.borrow_mut().push(hop(&request, &outcome));
            }
            outcome
        })
    }
}

/// What one request and its outcome showed: header names only, never their values.
fn hop(request: &PreparedRequest, outcome: &Outcome) -> Value {
    json!({
        "method": request.method().as_str(),
        "target": request.target(),
        "headerNames": request
            .headers()
            .iter()
            .map(|h| h.name().to_ascii_lowercase())
            .collect::<Vec<_>>(),
        "dispatch": format!("{:?}", outcome.dispatch()),
        "replayAssurance": outcome.replay_assurance().map(|r| format!("{r:?}")),
        "status": outcome.status(),
        "provenance": outcome.provenance().map(|p| format!("{p:?}")),
        "headerDelivery": outcome.header_delivery().map(|d| format!("{d:?}")),
        "error": outcome.error().map(|e| format!("{:?}", e.code())),
        "reason": outcome.error().and_then(|e| e.reason()).map(|r| format!("{r:?}")),
    })
}

fn harness(what: &str) -> JsValue {
    JsValue::from_str(&format!("harness: {what}"))
}

/// A host from its JSON description: `{"fetch":"strict"}`, `{"fetch":"host-managed"}`
/// or `{"scripted":{"status":401,"headers":[["name","value"]],"body":"text"}}`.
fn mode(text: &str) -> Result<Mode, JsValue> {
    let spec: Value = serde_json::from_str(text).map_err(|_| harness("host"))?;
    if let Some(policy) = spec.get("fetch").and_then(Value::as_str) {
        let replay = match policy {
            "strict" => ReplayPolicy::RequireNoReplay,
            "host-managed" => ReplayPolicy::AllowHostManaged,
            _ => return Err(harness("replay policy")),
        };
        let client = Client::new(Profile::Worker).map_err(|_| harness("fetch client"))?;
        return Ok(Mode::Fetch(client, replay));
    }
    let scripted = spec.get("scripted").ok_or_else(|| harness("host"))?;
    let status = scripted["status"]
        .as_u64()
        .and_then(|s| u16::try_from(s).ok())
        .ok_or_else(|| harness("status"))?;
    let headers =
        serde_json::from_value(scripted["headers"].clone()).map_err(|_| harness("headers"))?;
    let body = scripted["body"].as_str().unwrap_or_default().to_owned();
    Ok(Mode::Scripted(Rc::new(Scripted {
        status,
        headers,
        body,
    })))
}

fn conformant(text: &str) -> Result<ConformantDocument, JsValue> {
    Document::parse(text)
        .map_err(|_| harness("document parse"))?
        .validate()
        .map_err(|_| harness("document version"))?
        .conformant()
        .ok_or_else(|| harness("document not conformant"))
}

/// A document with one source of `kind` embedding `description` as a JSON object, spliced
/// in as text so its numbers stay exact, one operation `call` and its binding `call`.
fn binding_document(
    kind: &str,
    description: &str,
    binding: &str,
) -> Result<ConformantDocument, JsValue> {
    let kind = Value::String(kind.to_owned());
    conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{"call":{{}}}},"sources":{{"api":{{"kind":{kind},"data":{{"document":{description}}}}}}},"bindings":{{"call":{{"operation":"call","source":"api","data":{binding}}}}}}}"#
    ))
}

fn context(text: &str) -> Result<Context, JsValue> {
    let value = JsonValue::parse(text).map_err(|_| harness("context JSON"))?;
    Context::try_from(value).map_err(|_| harness("context admission"))
}

/// The end of a call whose output did not pass its schema. This program takes only
/// validated values; another could use the one it was given.
fn unvalidated(failure: &ValidationFailure) -> InvocationError {
    InvocationError::new(failure.code(), None).expect("a code without data")
}

/// One finite call: send the one input value, if any, close input and drain every value
/// and the terminal. A value the call does not accept ends it unsent.
async fn finite<F: Future<Output = Result<(), InvocationError>>>(
    call: Invocation<F>,
    input: Option<JsonValue>,
) -> (Vec<JsonValue>, Result<(), InvocationError>) {
    let control = call.control();
    let (mut sender, mut output) = call.split();
    if let Some(value) = input {
        match sender.send(value).await {
            Ok(()) | Err(WriteError::Closed) => {}
            Err(_) => {
                control.cancel();
                return (vec![], Err(InvocationError::refused()));
            }
        }
    }
    sender.close();
    let mut values = vec![];
    loop {
        match output.next().await {
            Some(OutputEvent::InputClosed) => continue,
            Some(OutputEvent::Output(value)) => values.push(value),
            Some(OutputEvent::Unvalidated { failure, .. }) => {
                return (values, Err(unvalidated(&failure)));
            }
            Some(OutputEvent::Complete) => return (values, Ok(())),
            Some(OutputEvent::Error(error)) => return (values, Err(error)),
            _ => return (values, Err(InvocationError::transport_closed())),
        }
    }
}

/// Invoke the binding of `description` that `binding` names, through the SDK's checked
/// binding invoker, with the host `host` describes. Returns the values as exact JSON text,
/// the terminal code and data, and what each request and its outcome showed.
#[wasm_bindgen]
pub async fn invoke_binding(
    kind: String,
    description: String,
    binding: String,
    context_text: String,
    input: String,
    host: String,
    direct_loopback_origin: Option<String>,
) -> Result<String, JsValue> {
    let mut request = BindingRequest::new(binding_document(&kind, &description, &binding)?, "call");
    if !context_text.is_empty() {
        request = request.with_context(context(&context_text)?);
    }
    let input = match input.as_str() {
        "" => None,
        text => Some(JsonValue::parse(text).map_err(|_| harness("input JSON"))?),
    };
    let hops = Rc::new(RefCell::new(vec![]));
    let mut options = Options::default();
    if let Some(origin) = direct_loopback_origin {
        options.direct_loopback = DirectLoopback::Origins([origin].into());
    }
    let provider = OpenApi::new(options)
        .map_err(|_| harness("options"))?
        .with_transport(Host {
            mode: mode(&host)?,
            hops: Some(hops.clone()),
        });
    let call = provider
        .invoke(request, CancellationToken::new())
        .map_err(|_| harness("request admission"))?;
    let (values, result) = finite(call, input).await;
    let (code, data) = match &result {
        Ok(()) => (None, None),
        Err(error) => (
            Some(error.code().to_owned()),
            error.data().map(|data| data.text().to_owned()),
        ),
    };
    let hops = hops.borrow().clone();
    Ok(json!({
        "outputs": values.iter().map(JsonValue::text).collect::<Vec<_>>(),
        "code": code,
        "data": data,
        "hops": hops,
    })
    .to_string())
}

/// Pull the source embedding `description` into a document holding only it; returns the
/// saved document's exact text and how many operations the pull added.
#[wasm_bindgen]
pub async fn pull_source(kind: String, description: String) -> Result<String, JsValue> {
    let kind = Value::String(kind);
    let document = conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{}},"sources":{{"api":{{"kind":{kind},"data":{{"document":{description}}}}}}}}}"#
    ))?;
    let (result, pulled) = OpenApi::default()
        .pull_source(PullRequest::new(document, "api"), CancellationToken::new())
        .await
        .map_err(|_| harness("pull"))?
        .into_pulled()
        .ok_or_else(|| harness("pull needs context"))?;
    Ok(json!({
        "document": pulled.value().text(),
        "added": result.report().added().len(),
        "complete": result.report().is_complete(),
    })
    .to_string())
}

/// One host's providers: the binding path and the prepared operation share `provider`,
/// and the operation invoker owns another, so each keeps its own source analysis.
struct Lane {
    provider: OpenApi<Host>,
    operations: DefaultOperationInvoker<OpenApi<Host>, DefaultEvaluator>,
    prepared: RefCell<Option<PreparedOperation<DefaultValidator>>>,
}
impl Lane {
    fn new(make: impl Fn() -> Result<Mode, JsValue>) -> Result<Self, JsValue> {
        let host = || -> Result<Host, JsValue> {
            Ok(Host {
                mode: make()?,
                hops: None,
            })
        };
        Ok(Self {
            provider: OpenApi::default().with_transport(host()?),
            operations: DefaultOperationInvoker::new(
                OpenApi::default().with_transport(host()?),
                DefaultEvaluator::new(),
                ExternalSchemas::default(),
            ),
            prepared: RefCell::new(None),
        })
    }
}

/// A saved document and one call of it, kept for the isolate's life.
struct Loaded {
    document: ConformantDocument,
    operation: String,
    binding: String,
    context: Context,
    input: JsonValue,
    fetch: Lane,
    scripted: Lane,
}
thread_local! {
    static LOADED: RefCell<Option<Rc<Loaded>>> = const { RefCell::new(None) };
}

/// Admit a saved document and the call to repeat, and build a Fetch lane (host-managed
/// replay) and a scripted lane answering with `scripted`. No source analysis or schema
/// preparation happens here.
#[wasm_bindgen]
pub fn load(
    document: &str,
    operation: &str,
    binding: &str,
    context_text: &str,
    input: &str,
    scripted: &str,
) -> Result<(), JsValue> {
    let loaded = Loaded {
        document: conformant(document)?,
        operation: operation.to_owned(),
        binding: binding.to_owned(),
        context: context(context_text)?,
        input: JsonValue::parse(input).map_err(|_| harness("input JSON"))?,
        fetch: Lane::new(|| mode(r#"{"fetch":"host-managed"}"#))?,
        scripted: Lane::new(|| mode(scripted))?,
    };
    LOADED.with(|slot| *slot.borrow_mut() = Some(Rc::new(loaded)));
    Ok(())
}

/// One call of the loaded operation on `lane` ("fetch" or "scripted") by `path`:
/// "binding" through the checked binding invoker, "operation" through the operation
/// invoker, which prepares schemas per call, or "prepared" through an operation whose
/// schemas were prepared once. Returns "ok" for a success with one value, else the code.
#[wasm_bindgen]
pub async fn call(path: String, lane: String) -> Result<String, JsValue> {
    let loaded = LOADED
        .with(|slot| slot.borrow().clone())
        .ok_or_else(|| harness("nothing loaded"))?;
    let lane = match lane.as_str() {
        "fetch" => &loaded.fetch,
        "scripted" => &loaded.scripted,
        _ => return Err(harness("lane")),
    };
    let token = CancellationToken::new();
    let input = Some(loaded.input.clone());
    let (values, result) = match path.as_str() {
        "binding" => {
            let request = BindingRequest::new(loaded.document.clone(), loaded.binding.clone())
                .with_context(loaded.context.clone());
            let call = lane
                .provider
                .invoke(request, token)
                .map_err(|_| harness("request admission"))?;
            finite(call, input).await
        }
        "operation" => {
            let request = OperationRequest::operation(loaded.document.clone(), &loaded.operation)
                .with_context(loaded.context.clone());
            let call = lane
                .operations
                .invoke(request, token)
                .map_err(|_| harness("request admission"))?;
            finite(call, input).await
        }
        "prepared" => {
            let prepared = {
                let mut slot = lane.prepared.borrow_mut();
                if slot.is_none() {
                    *slot = Some(
                        lane.operations
                            .prepare(loaded.document.clone(), &loaded.operation, &token)
                            .map_err(|_| harness("operation preparation"))?,
                    );
                }
                slot.clone().expect("a prepared operation")
            };
            let call = prepared
                .invoke(
                    &lane.provider,
                    BindingChoice::Sole,
                    Some(loaded.context.clone()),
                    token,
                )
                .map_err(|_| harness("request admission"))?;
            finite(call, input).await
        }
        _ => return Err(harness("path")),
    };
    Ok(match result {
        Ok(()) if values.len() == 1 => "ok".to_owned(),
        Ok(()) => format!("values: {}", values.len()),
        Err(error) => error.code().to_owned(),
    })
}
