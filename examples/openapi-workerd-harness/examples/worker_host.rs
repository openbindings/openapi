//! A Worker host: the client's Fetch companion on the Worker profile. Workers Fetch may
//! send a request again on its own, which no Worker can declare it never does, so strict
//! replay admission refuses every request there; the companion runs under
//! `ReplayPolicy::AllowHostManaged`. Then a 401 to a method that is not safe completes with
//! `openbindings.openapi.status`, since a resend may have answered it, while a GET's asks for
//! credentials. One provider lives for the isolate; each request binds its own transport.
//!
//! Build: `cargo build --release --target wasm32-unknown-unknown --example worker_host`,
//! then `wasm-bindgen --target web`, and call `call` from the Worker's `fetch` handler.
use dynamic_openapi_client_fetch::{Client, Profile, advanced};
use openbindings::{Document, JsonValue};
use openbindings_invocation::{
    BindingInvokerExt, BindingRequest, CancellationToken, Context, InvocationError, OutputEvent,
};
use openbindings_openapi::{
    Cancellation, OpenApi, Outcome, Transport,
    transport::{PreparedRequest, ReplayPolicy},
};
use std::{cell::RefCell, future::Future, pin::Pin, rc::Rc};
use wasm_bindgen::prelude::*;

/// Fetch on the Worker profile, recording the status of each request it sends.
struct Fetch {
    client: Client,
    statuses: Rc<RefCell<Vec<u16>>>,
}
impl Transport for Fetch {
    type Execution<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;
    fn execute(&self, request: PreparedRequest, cancel: Cancellation) -> Self::Execution<'_> {
        Box::pin(async move {
            // A destination policy belongs here, checked for every hop, as on a native host.
            let replay = ReplayPolicy::AllowHostManaged;
            let outcome = advanced::execute(&self.client, &request, cancel, replay).await;
            self.statuses.borrow_mut().extend(outcome.status());
            outcome
        })
    }
}

thread_local! {
    /// The provider whose cached analysis every request's transport shares.
    static SHARED: OpenApi = OpenApi::default();
}

/// Call `binding` of the saved OBI document `document` with one input value and optional
/// context, all JSON text, within the Worker's request handler. Returns the JSON text of
/// `{"value"?, "code"?, "data"?, "statuses"}`: the value, or the terminal error's code and
/// data, and each response status the call met.
#[wasm_bindgen]
pub async fn call(
    document: String,
    binding: String,
    context: String,
    input: String,
) -> Result<String, JsValue> {
    let fail = |what: &str| JsValue::from_str(what);
    let document = Document::parse(&document).map_err(|_| fail("document JSON"))?;
    let document = document.validate().map_err(|_| fail("document version"))?;
    let mut request = BindingRequest::new(document.conformant().ok_or(fail("document"))?, binding);
    if !context.is_empty() {
        let context = JsonValue::parse(&context).map_err(|_| fail("context JSON"))?;
        request = request.with_context(Context::try_from(context).map_err(|_| fail("context"))?);
    }
    let input = JsonValue::parse(&input).map_err(|_| fail("input JSON"))?;
    let statuses = Rc::default();
    let client = Client::new(Profile::Worker).map_err(|_| fail("Fetch is unavailable"))?;
    let transport = Fetch {
        client,
        statuses: Rc::clone(&statuses),
    };
    let provider = SHARED.with(|shared| shared.share(transport));
    let invocation = provider.invoke(request, CancellationToken::new());
    let (mut sender, mut output) = invocation.map_err(|_| fail("request"))?.split();
    let _ = sender.send(input).await;
    sender.close();
    let (mut value, mut end) = (None, Err(InvocationError::transport_closed()));
    while let Some(event) = output.next().await {
        match event {
            OutputEvent::Output(next) => value = Some(next),
            OutputEvent::Complete => end = Ok(()),
            OutputEvent::Error(error) => end = Err(error),
            _ => {}
        }
    }
    let (code, data) = match &end {
        Ok(()) => (None, None),
        Err(error) => (
            Some(error.code()),
            error.data().map(|d| d.text().to_owned()),
        ),
    };
    // The value is spliced in as its exact text, so no number passes through a float.
    let value = value.as_ref().map_or("null".into(), JsonValue::text);
    let code = serde_json::to_string(&code).map_err(|_| fail("code"))?;
    let data = serde_json::to_string(&data).map_err(|_| fail("data"))?;
    let statuses = serde_json::to_string(&*statuses.borrow()).map_err(|_| fail("statuses"))?;
    Ok(format!(
        r#"{{"value":{value},"code":{code},"data":{data},"statuses":{statuses}}}"#
    ))
}
