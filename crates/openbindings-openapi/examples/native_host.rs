//! A native host: the client's reqwest companion behind a destination check, a record of
//! what each request of one call showed and of the diagnostics of a response no `failure`
//! maps, and a call that answers the credential challenge it meets. It serves itself on a
//! loopback port:
//! `cargo run -p openbindings-openapi --example native_host`.
#[path = "../tests/support/listener.rs"]
mod listener;
use openbindings::{ConformantDocument, Document, JsonValue};
use openbindings_invocation::{
    BindingInvokerExt, BindingRequest, CancellationToken, Context, InvocationError, OutputEvent,
};
use openbindings_openapi::{
    CODE_STATUS, Cancellation, Diagnostic, DirectLoopback, OpenApi, OpenApiDiagnostic, Options,
    Outcome, ResponseDiagnostics, Transport, diagnostics::Code, kind_for,
    transport::PreparedRequest,
};
use serde_json_compat::{Value, json};
use std::{cell::RefCell, future::Future, io::prelude::*, pin::Pin, rc::Rc};

/// What each request of one call showed: its target and the status that answered it; and
/// a line of the diagnostics of the final response, when the call ended with the kind's
/// code.
#[derive(Debug, Default)]
struct Calls {
    sent: Vec<(String, Option<u16>)>,
    diagnosed: Option<String>,
}
type Record = Rc<RefCell<Calls>>;
/// The most content this host keeps from a response's diagnostics (OA31-112).
const CONTENT_BOUND: usize = 256;

/// Sends only to `origin`, through the reqwest companion, recording each request it sends.
#[derive(Clone)]
struct Host {
    http: dynamic_openapi_client_reqwest::Client,
    origin: String,
    record: Record,
}
impl Transport for Host {
    type Execution<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;
    fn execute(&self, request: PreparedRequest, cancel: Cancellation) -> Self::Execution<'_> {
        Box::pin(async move {
            // Every hop reaches the transport, a followed redirect included: check each.
            let target = url::Url::parse(request.target()).map(|u| u.origin());
            if target.map(|o| o.ascii_serialization()).ok().as_ref() != Some(&self.origin) {
                let refused = Diagnostic::new(Code::HostCapability);
                return Outcome::not_dispatched(refused, cancel.is_cancelled(), None);
            }
            let http = &self.http;
            let outcome = dynamic_openapi_client_reqwest::advanced::execute(http, &request, cancel);
            let outcome = outcome.await;
            let sent = (request.target().to_owned(), outcome.status());
            self.record.borrow_mut().sent.push(sent);
            outcome
        })
    }
}
/// This example's server sends a fixed public maintenance message.
fn response_line(response: &ResponseDiagnostics) -> String {
    let kept = String::from_utf8_lossy(response.content().unwrap_or_default());
    let retry = response.retry_after().map(|r| format!(", retry after {r}"));
    format!(
        "{} answered {}{}: {kept}",
        response.origin(),
        response.status(),
        retry.unwrap_or_default()
    )
}

/// One call of the binding `item` through a copy of `host` with its own record, bound for
/// this call alone over the shared analysis: its value or error, and that record.
async fn call(
    shared: &OpenApi,
    host: &Host,
    document: &ConformantDocument,
    context: Option<&Value>,
    input: &str,
) -> (Result<Option<String>, InvocationError>, Record) {
    let record = Record::default();
    let provider = shared.share(Host {
        record: record.clone(),
        ..host.clone()
    });
    let mut request = BindingRequest::new(document.clone(), "item");
    if let Some(context) = context {
        let context = Context::try_from(JsonValue::parse(context.to_string()).unwrap());
        request = request.with_context(context.expect("a context object"));
    }
    let invocation = provider.invoke(request, CancellationToken::new());
    let (mut sender, mut output) = invocation.expect("an admitted request").split();
    let _ = sender.send(JsonValue::parse(input).unwrap()).await;
    sender.close();
    let (mut value, mut end) = (None, Err(InvocationError::transport_closed()));
    while let Some(event) = output.next().await {
        match event {
            OutputEvent::Output(next) => value = Some(next.text().into_owned()),
            OutputEvent::Complete => end = Ok(value.take()),
            OutputEvent::Error(error) => end = Err(error),
            _ => {}
        }
    }
    if let Some(diagnostic) = output.control().diagnostic()
        && let Some(why) = diagnostic.downcast_ref::<OpenApiDiagnostic>()
        && let Some(response) = why.response()
    {
        record.borrow_mut().diagnosed = Some(response_line(response));
    }
    (end, record)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let (origin, server) = serve();
    let api = json!({"openapi": "3.1.2", "info": {"title": "Items", "version": "1"},
        "servers": [{"url": origin}], "security": [{"Token": []}],
        "components": {"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}},
        "paths": {"/items/{id}": {"get": {
            "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
            "responses": {"200": {"description": "the item", "content": {"application/json": {}}}}
        }}}})
    .to_string();
    let saved = json!({"openbindings": "0.2.0", "operations": {"item": {}},
        "sources": {"api": {"kind": kind_for(&api).expect("OpenAPI 3.x"), "data": {"document": api}}},
        "bindings": {"item": {"operation": "item", "source": "api",
            "data": {"path": "/items/{id}", "method": "get", "input": {"path": {"id": "id"}}}}}});
    let document = Document::parse(saved.to_string()).unwrap().validate();
    let document = document
        .unwrap()
        .conformant()
        .expect("a conformant document");
    let http = dynamic_openapi_client_reqwest::Client::new().unwrap();
    let host = Host {
        http,
        origin,
        record: Record::default(),
    };
    // One provider for the source, whose analysis every call's transport shares.
    let mut options = Options::default();
    // This host checks each hop against its literal loopback origin and uses no proxy.
    options.direct_loopback = DirectLoopback::Origins([host.origin.clone()].into());
    options.diagnostic_content_bytes = CONTENT_BOUND;
    let shared = OpenApi::new(options).unwrap();
    // Without credentials the call asks for them, and sends nothing.
    let (end, sent) = call(&shared, &host, &document, None, r#"{"id":"7"}"#).await;
    let error = end.unwrap_err();
    assert_eq!(
        (error.code(), sent.borrow().sent.len()),
        ("CONTEXT_REQUIRED", 0)
    );
    // The challenge's schema is the whole next context: the scheme set to select and the
    // credentials it needs, keyed by the destination's canonical origin.
    let challenge: Value = serde_json_compat::from_str(&error.data().unwrap().text()).unwrap();
    let wanted = challenge["schema"]["properties"]["credentials"]["properties"].as_object();
    let (key, names) = wanted.and_then(|w| w.iter().next()).expect("one origin");
    let scheme = names["required"][0].as_str().unwrap();
    let context = json!({"security": [scheme], "credentials": {key: {scheme: "example-token"}}});
    let (end, sent) = call(&shared, &host, &document, Some(&context), r#"{"id":"7"}"#).await;
    println!(
        "item 7: {} after {:?}",
        end.unwrap().unwrap(),
        sent.borrow().sent
    );
    // A status no `failure` maps ends with the kind's code alone. The record has the
    // status, and the host was given the response's diagnostics.
    let (end, sent) = call(&shared, &host, &document, Some(&context), r#"{"id":"0"}"#).await;
    assert_eq!(end.unwrap_err().code(), CODE_STATUS);
    let diagnosed = sent
        .borrow()
        .diagnosed
        .clone()
        .expect("the 503's diagnostics");
    println!(
        "item 0: {CODE_STATUS} after {:?}; {diagnosed}",
        sent.borrow().sent
    );
    // A caller's base URL replaces the document's servers; the destination check refuses it
    // before any I/O, so the call is refused.
    let away = "https://192.0.2.1";
    let elsewhere = json!({"server": {"baseUrl": away}, "security": [scheme],
        "credentials": {away: {scheme: "example-token"}}});
    let (end, sent) = call(&shared, &host, &document, Some(&elsewhere), r#"{"id":"7"}"#).await;
    assert_eq!(
        (end.unwrap_err().code(), sent.borrow().sent.len()),
        ("ERR_REFUSED", 0)
    );
    server.join().unwrap();
}

/// A loopback origin answering two requests: the item, then a 503 asking for a retry.
fn serve() -> (String, std::thread::JoinHandle<()>) {
    let listener = listener::bind();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let replies = [
        ("200 OK", "", r#"{"id":"7"}"#),
        (
            "503 Service Unavailable",
            "Retry-After: 30\r\n",
            r#"{"title":"Down for maintenance"}"#,
        ),
    ];
    let server = std::thread::spawn(move || {
        for (status, fields, body) in replies {
            let (mut socket, _) = listener.accept().unwrap();
            let (mut head, mut byte) = (Vec::new(), [0]);
            while !head.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            let length = body.len();
            write!(socket, "HTTP/1.1 {status}\r\n{fields}Content-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}").unwrap();
        }
    });
    (origin, server)
}
