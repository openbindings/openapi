//! The steps of a first request, each its own export so the Worker can time it: copy
//! the saved document in, parse it, validate it, find the binding's source, analyze the
//! source, prepare the operation's schemas, and call. A reset drops every object, so the
//! same steps can run again on code that is already compiled.
use crate::{Mode, Scripted, context, finite, harness, mode};
use dynamic_openapi_client::{
    Cancellation, Outcome,
    transport::{HostCapabilities, PreparedRequest, ReplayPolicy},
};
use dynamic_openapi_client_fetch::{Client, Profile, advanced};
use openbindings::{ConformantDocument, Document, ExternalSchemas, JsonValue};
use openbindings_invocation::{
    BindingChoice, BindingInvokerExt, BindingRequest, CancellationToken, Context,
    DefaultOperationInvoker, PreparedOperation,
};
use openbindings_json_schema_evaluator::{DefaultEvaluator, DefaultValidator};
use openbindings_kind_description::{CheckSourceRequest, SourceChecker};
use openbindings_openapi::{OpenApi, Transport};
use std::{cell::Cell, cell::RefCell, future::Future, pin::Pin, rc::Rc};
use wasm_bindgen::prelude::*;

/// One provider for both lanes, so one source analysis serves each: every request is
/// answered by the fixed response, or sent with the Fetch companion under host-managed
/// replay, as the Worker selects before each call.
struct Switch {
    scripted: Rc<Scripted>,
    fetch: Client,
    use_fetch: Rc<Cell<bool>>,
}
impl Transport for Switch {
    type Execution<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;
    fn execute(&self, request: PreparedRequest, cancellation: Cancellation) -> Self::Execution<'_> {
        Box::pin(async move {
            if self.use_fetch.get() {
                advanced::execute(
                    &self.fetch,
                    &request,
                    cancellation,
                    ReplayPolicy::AllowHostManaged,
                )
                .await
            } else {
                let reply = self.scripted.clone();
                request
                    .invoke(
                        cancellation,
                        &HostCapabilities::programmable(),
                        move |_, _| async move { reply.result() },
                    )
                    .await
            }
        })
    }
}

type Provider = OpenApi<Switch>;

#[derive(Default)]
struct Steps {
    text: String,
    operation: String,
    binding: String,
    context: Option<Context>,
    input: Option<JsonValue>,
    use_fetch: Rc<Cell<bool>>,
    provider: Option<Rc<Provider>>,
    parsed: Option<Document>,
    document: Option<ConformantDocument>,
    check: Option<CheckSourceRequest>,
    prepared: Option<PreparedOperation<DefaultValidator>>,
}
thread_local! {
    static STEPS: RefCell<Steps> = RefCell::new(Steps::default());
}
fn with<R>(f: impl FnOnce(&mut Steps) -> Result<R, JsValue>) -> Result<R, JsValue> {
    STEPS.with(|steps| f(&mut steps.borrow_mut()))
}

/// Take the saved document's text and the call to make, and build the provider. Nothing
/// is parsed but the small context and input values.
#[wasm_bindgen]
pub fn cs_setup(
    document: String,
    operation: String,
    binding: String,
    context_text: &str,
    input: &str,
    scripted: &str,
) -> Result<(), JsValue> {
    let Mode::Scripted(reply) = mode(scripted)? else {
        return Err(harness("scripted response"));
    };
    let use_fetch = Rc::new(Cell::new(false));
    let fetch = Client::new(Profile::Worker).map_err(|_| harness("fetch client"))?;
    let provider = OpenApi::default().with_transport(Switch {
        scripted: reply,
        fetch,
        use_fetch: use_fetch.clone(),
    });
    let context = context(context_text)?;
    let input = JsonValue::parse(input).map_err(|_| harness("input JSON"))?;
    with(|steps| {
        *steps = Steps {
            text: document,
            operation,
            binding,
            context: Some(context),
            input: Some(input),
            use_fetch,
            provider: Some(Rc::new(provider)),
            ..Steps::default()
        };
        Ok(())
    })
}

/// The SDK parses the document.
#[wasm_bindgen]
pub fn cs_parse() -> Result<(), JsValue> {
    with(|steps| {
        steps.parsed = Some(Document::parse(&steps.text).map_err(|_| harness("document parse"))?);
        Ok(())
    })
}

/// The SDK validates the parsed document and proves it conformant.
#[wasm_bindgen]
pub fn cs_validate() -> Result<(), JsValue> {
    with(|steps| {
        let parsed = steps
            .parsed
            .take()
            .ok_or_else(|| harness("nothing parsed"))?;
        steps.document = Some(
            parsed
                .validate()
                .map_err(|_| harness("document version"))?
                .conformant()
                .ok_or_else(|| harness("document not conformant"))?,
        );
        Ok(())
    })
}

/// Find the binding's source in the document and propose it for checking.
#[wasm_bindgen]
pub fn cs_source() -> Result<(), JsValue> {
    with(|steps| {
        let document = steps
            .document
            .as_ref()
            .ok_or_else(|| harness("nothing validated"))?;
        let source = document
            .binding(&steps.binding)
            .ok_or_else(|| harness("binding"))?
            .source();
        steps.check = Some(
            CheckSourceRequest::new(source.kind(), source.data(), None)
                .map_err(|_| harness("check request"))?,
        );
        Ok(())
    })
}

/// Propose a source from its kind and data text alone, with no validated document: what
/// a warm-up can analyze where validation cannot run.
#[wasm_bindgen]
pub fn cs_source_unchecked(kind: &str, data: &str) -> Result<(), JsValue> {
    let data = JsonValue::parse(data).map_err(|_| harness("source data JSON"))?;
    let check =
        CheckSourceRequest::new(kind, Some(data), None).map_err(|_| harness("check request"))?;
    with(|steps| {
        steps.check = Some(check);
        Ok(())
    })
}

/// The adapter analyzes the source and caches the analysis in the provider: the check
/// stands behind the source exactly as an invocation's preparation does.
#[wasm_bindgen]
pub async fn cs_analyze() -> Result<(), JsValue> {
    let (provider, check) = with(|steps| {
        Ok((
            steps
                .provider
                .clone()
                .ok_or_else(|| harness("no provider"))?,
            steps.check.take().ok_or_else(|| harness("no source"))?,
        ))
    })?;
    provider
        .handle_check_source(check, CancellationToken::new())
        .await
        .map_err(|_| harness("source check"))?
        .into_checked()
        .map(|_| ())
        .ok_or_else(|| harness("source check did not accept the entry"))
}

/// The SDK's operation invoker prepares the operation's input and output schemas with
/// the default evaluator.
#[wasm_bindgen]
pub fn cs_prepare() -> Result<(), JsValue> {
    with(|steps| {
        let provider = steps
            .provider
            .clone()
            .ok_or_else(|| harness("no provider"))?;
        let document = steps
            .document
            .clone()
            .ok_or_else(|| harness("nothing validated"))?;
        let invoker = DefaultOperationInvoker::new(
            provider,
            DefaultEvaluator::new(),
            ExternalSchemas::default(),
        );
        steps.prepared = Some(
            invoker
                .prepare(document, &steps.operation, &CancellationToken::new())
                .map_err(|_| harness("operation preparation"))?,
        );
        Ok(())
    })
}

/// One call on `lane` ("scripted" or "fetch") by `path`: "prepared" through the prepared
/// operation, which validates input and output values, or "binding" through the checked
/// binding invoker. Returns "ok" for a success with one value, else the code.
#[wasm_bindgen]
pub async fn cs_call(path: String, lane: String) -> Result<String, JsValue> {
    let (provider, document, prepared, binding, context, input) = with(|steps| {
        steps.use_fetch.set(match lane.as_str() {
            "fetch" => true,
            "scripted" => false,
            _ => return Err(harness("lane")),
        });
        Ok((
            steps
                .provider
                .clone()
                .ok_or_else(|| harness("no provider"))?,
            steps
                .document
                .clone()
                .ok_or_else(|| harness("nothing validated"))?,
            steps.prepared.clone(),
            steps.binding.clone(),
            steps.context.clone(),
            steps.input.clone(),
        ))
    })?;
    let token = CancellationToken::new();
    let (values, result) = match path.as_str() {
        "prepared" => {
            let prepared = prepared.ok_or_else(|| harness("nothing prepared"))?;
            let call = prepared
                .invoke(provider.as_ref(), BindingChoice::Sole, context, token)
                .map_err(|_| harness("request admission"))?;
            finite(call, input).await
        }
        "binding" => {
            let mut request = BindingRequest::new(document, binding);
            if let Some(context) = context {
                request = request.with_context(context);
            }
            let call = provider
                .invoke(request, token)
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

/// Drop every object, the provider and its cached analysis included.
#[wasm_bindgen]
pub fn cs_reset() {
    STEPS.with(|steps| *steps.borrow_mut() = Steps::default());
}
