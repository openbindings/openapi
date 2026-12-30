//! A host in memory: the adapter that callers use makes each request, these addresses read
//! it, and a stated result goes back the same way. Nothing leaves the process.
#![allow(dead_code)]
use dynamic_openapi_client::transport::ReplayPolicy;
use http::{Method, Request, Response, StatusCode};
use openbindings::{ConformantDocument, Document, JsonLimits, JsonValue};
use openbindings_invocation::{
    BindingInvokerExt, BindingRequest, CancellationToken, Context, OutputEvent,
};
use openbindings_openapi::{
    Cancellation, Header, OpenApi, OpenApiDiagnostic, Outcome, Transport,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_openapi_exposure::{
    Address, Described, Exposures, Found, Loss, Mounts, Place, Unfit,
};
use serde_json::{Value, json};
use std::{
    pin::Pin,
    sync::{Arc, Mutex},
};

pub const MOUNT: &str = "/shop";

pub fn conformant(document: &Value) -> ConformantDocument {
    let read = Document::parse(document.to_string())
        .unwrap()
        .validate()
        .unwrap();
    read.conformant()
        .unwrap_or_else(|| panic!("{:?}", read.report().findings))
}
/// A document with these operations.
pub fn document(operations: Value) -> ConformantDocument {
    conformant(&json!({"openbindings": "0.2.0", "name": "Shop", "operations": operations}))
}
/// An object schema, closed, with these properties.
pub fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}
pub fn address() -> Address {
    Address {
        server: format!("https://shop.example{MOUNT}"),
        ..Address::default()
    }
}
pub fn set(
    document: &ConformantDocument,
    places: Vec<(&str, Place)>,
) -> Result<Exposures, Vec<Unfit>> {
    Exposures::new(document, places, &[])
}
/// Every reason, as an author reads them.
pub fn reasons<T>(result: Result<T, Vec<Unfit>>) -> String {
    let found = result.err().expect("refused");
    found
        .iter()
        .map(|why| why.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A failure as a host words it.
pub fn failing(status: u16, media: &str, body: &[u8]) -> Response<Vec<u8>> {
    let answer = Response::builder().status(status);
    let answer = match media {
        "" => answer,
        media => answer.header(http::header::CONTENT_TYPE, media),
    };
    answer.body(body.to_vec()).unwrap()
}
/// This failure in JSON or without content, whichever `take` accepts.
fn declared<E>(
    status: u16,
    take: impl Fn(Response<Vec<u8>>) -> Result<Response<Vec<u8>>, E>,
) -> Result<Response<Vec<u8>>, E> {
    let json = failing(status, "application/json", br#"{"error":"down"}"#);
    take(json).or_else(|_| take(failing(status, "", b"")))
}

/// What the operation gives.
#[derive(Clone)]
pub enum Gives {
    One(Option<Value>),
    Outcome(u16, Value),
    Fails(u16),
    Many(Vec<Value>, bool),
}

/// An operation and the input it got, for each call.
pub type Reached = Arc<Mutex<Vec<(String, Option<JsonValue>)>>>;

/// The host, and what reached its operations.
#[derive(Clone)]
pub struct Host {
    pub exposures: Arc<Exposures>,
    /// Existing bindings, which then answer in place of the exposures.
    pub mounts: Option<Arc<Mounts>>,
    pub gives: Gives,
    pub reached: Reached,
    pub sent: Arc<Mutex<Vec<String>>>,
    /// The whole head of each request.
    pub heads: Arc<Mutex<Vec<http::request::Parts>>>,
    /// The caller's HTTP cannot promise that it sends each request once.
    pub resends: bool,
}
impl Host {
    pub fn new(exposures: &Exposures, gives: Gives) -> Self {
        Self {
            exposures: Arc::new(exposures.clone()),
            mounts: None,
            gives,
            reached: Arc::default(),
            sent: Arc::default(),
            heads: Arc::default(),
            resends: false,
        }
    }
    /// A host whose addresses come from existing bindings.
    pub fn mounted(mounts: Mounts, gives: Gives) -> Self {
        let none = set(&document(json!({})), vec![]).unwrap();
        Self {
            mounts: Some(Arc::new(mounts)),
            ..Self::new(&none, gives)
        }
    }
    fn serve_mounted(&self, mounts: &Mounts, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
        let (parts, body) = request.into_parts();
        self.heads.lock().unwrap().push(parts.clone());
        let path = parts.uri.path().strip_prefix(MOUNT).unwrap();
        let status = |status: u16| Response::builder().status(status).body(vec![]).unwrap();
        let one = match mounts.find(&parts.method, path) {
            Found::One(one) => one,
            Found::Method(_) => return status(405),
            Found::Nothing => return status(404),
        };
        let reply = match one.choose(&parts) {
            Ok(reply) => reply,
            Err(why) => return one.refuse(&why).unwrap(),
        };
        let input = match one.decode(&parts, path, &body, JsonLimits::default()) {
            Ok(input) => input,
            Err(why) => return one.refuse(&why).unwrap(),
        };
        let mut reached = self.reached.lock().unwrap();
        reached.push((one.operation().to_owned(), input));
        let value = |value: &Value| JsonValue::parse(value.to_string()).unwrap();
        match &self.gives {
            Gives::One(given) => reply.answer(given.as_ref().map(value).as_ref()),
            Gives::Outcome(status, given) => {
                let status = StatusCode::from_u16(*status).unwrap();
                one.outcome(status, Some(&value(given)))
            }
            Gives::Fails(status) => declared(*status, |it| one.failure(it)),
            Gives::Many(..) => panic!("no existing binding gives several values here"),
        }
        .unwrap()
    }
    /// The answer, and whether it is whole.
    pub fn serve(&self, request: Request<Vec<u8>>) -> (Response<Vec<u8>>, bool) {
        if let Some(mounts) = &self.mounts {
            let target = request.uri().path_and_query().unwrap().to_string();
            self.sent.lock().unwrap().push(target);
            return (self.serve_mounted(mounts, request), true);
        }
        let (parts, body) = request.into_parts();
        self.heads.lock().unwrap().push(parts.clone());
        self.sent
            .lock()
            .unwrap()
            .push(parts.uri.path_and_query().unwrap().to_string());
        let status = |status: u16| Response::builder().status(status).body(vec![]).unwrap();
        let Some(path) = parts.uri.path().strip_prefix(MOUNT) else {
            return (status(404), true);
        };
        let one = match self.exposures.find(&parts.method, path) {
            Found::One(one) => one,
            Found::Method(_) => return (status(405), true),
            Found::Nothing => return (status(404), true),
        };
        let reply = match one.choose(&parts) {
            Ok(reply) => reply,
            Err(why) => return (one.refuse(&why).unwrap(), true),
        };
        let input = match one.decode(&parts, path, &body, JsonLimits::default()) {
            Ok(input) => input,
            Err(why) => return (one.refuse(&why).unwrap(), true),
        };
        self.reached
            .lock()
            .unwrap()
            .push((one.operation().to_owned(), input));
        let value = |value: &Value| JsonValue::parse(value.to_string()).unwrap();
        let answer = match &self.gives {
            Gives::One(given) => reply.answer(given.as_ref().map(value).as_ref()),
            Gives::Outcome(status, given) => {
                one.outcome(StatusCode::from_u16(*status).unwrap(), &value(given))
            }
            // The next status where the crate lets no failure have this one.
            Gives::Fails(status) => {
                let fails = |status: u16| declared(status, |it| one.failure(it));
                fails(*status).or_else(|_| fails(status + 1))
            }
            // One value at most fits here, and only the end of the call says how many come.
            Gives::Many(values, whole) if !reply.several() => {
                let one_value = match &values[..] {
                    [one] if *whole => Some(value(one)),
                    _ => None,
                };
                let answer = reply.answer(one_value.as_ref());
                answer.or_else(|_| declared(500, |it| one.failure(it)))
            }
            Gives::Many(values, whole) => {
                let start = reply.start().unwrap();
                return (
                    start.map(|()| {
                        values
                            .iter()
                            .flat_map(|it| reply.item(&value(it)).unwrap())
                            .collect()
                    }),
                    *whole,
                );
            }
        };
        (answer.unwrap(), true)
    }
}
impl Transport for Host {
    type Execution<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;
    fn execute(&self, request: PreparedRequest, cancel: Cancellation) -> Self::Execution<'_> {
        Box::pin(async move {
            let serve = |request: PreparedRequest, _| async move {
                let mut made = Request::builder()
                    .method(request.method().as_str())
                    .uri(request.target());
                for field in request.headers() {
                    made = made.header(field.name(), field.value());
                }
                let body = request.body().map_or(vec![], |body| body.to_vec());
                let (answer, whole) = self.serve(made.body(body).unwrap());
                let headers = answer
                    .headers()
                    .iter()
                    .map(|(name, value)| Header::new(name.as_str(), value.as_bytes()));
                let end = if whole {
                    BodyState::Complete
                } else {
                    BodyState::Truncated
                };
                let mut response = ResponseInput::new(
                    answer.status().as_u16(),
                    headers.collect(),
                    Arc::from(answer.body().as_slice()),
                    end,
                    Provenance::Wire,
                );
                response.header_delivery = HeaderDelivery::Complete;
                TransportResult {
                    upload: UploadState::Complete,
                    response: Some(response),
                    error_detail: None,
                }
            };
            let host = HostCapabilities {
                no_retries: !self.resends,
                ..HostCapabilities::programmable()
            };
            request
                .invoke_with_replay(cancel, &host, ReplayPolicy::AllowHostManaged, serve)
                .await
        })
    }
}

/// What a caller sees.
#[derive(Debug, PartialEq)]
pub struct Seen {
    pub values: Vec<String>,
    /// The code of an unsuccessful end, with that of a refusal before sending.
    pub error: Option<String>,
}

/// One call by a caller that has the generated OBI and nothing else.
pub async fn call(
    host: &Host,
    described: &Described,
    operation: &str,
    input: Option<&str>,
) -> Seen {
    call_with(
        host,
        &described.document,
        &format!("{operation}.http"),
        input,
        None,
    )
    .await
}
pub async fn call_with(
    host: &Host,
    document: &ConformantDocument,
    binding: &str,
    input: Option<&str>,
    context: Option<Context>,
) -> Seen {
    let provider = OpenApi::default().with_transport(host.clone());
    let mut request = BindingRequest::new(document.clone(), binding);
    if let Some(context) = context {
        request = request.with_context(context);
    }
    let (mut sender, mut output) = match provider.invoke(request, CancellationToken::new()) {
        Ok(call) => call.split(),
        Err(why) => {
            return Seen {
                values: vec![],
                error: Some(format!("{why:?}")),
            };
        }
    };
    if let Some(input) = input {
        let _ = sender.send(JsonValue::parse(input).unwrap()).await;
    }
    sender.close();
    let mut seen = Seen {
        values: vec![],
        error: None,
    };
    while let Some(event) = output.next().await {
        match event {
            OutputEvent::Output(value) => seen.values.push(value.text().into_owned()),
            OutputEvent::Error(error) => {
                let found = output.control().diagnostic();
                let found = found
                    .as_ref()
                    .and_then(|found| found.downcast_ref::<OpenApiDiagnostic>());
                let refusal = found
                    .and_then(|found| found.refusal())
                    .map(|why| why.code().to_owned());
                seen.error = Some(refusal.unwrap_or(error.code().to_owned()));
            }
            _ => {}
        }
    }
    seen
}

/// Describes, calls, and gives what the operation received.
pub async fn travels(
    exposures: &Exposures,
    operation: &str,
    input: Option<&str>,
) -> Result<Option<String>, String> {
    let described = exposures.describe(&address()).unwrap();
    let host = Host::new(exposures, Gives::One(None));
    let seen = call(&host, &described, operation, input).await;
    let reached = host.reached.lock().unwrap().pop();
    match reached {
        Some((name, input)) if name == operation => {
            Ok(input.map(|input| input.text().into_owned()))
        }
        Some((name, _)) => Err(format!("REACHED {name}")),
        None => Err(seen.error.unwrap_or_default()),
    }
}

pub fn get(method: Method, target: &str) -> http::request::Parts {
    Request::builder()
        .method(method)
        .uri(target)
        .body(())
        .unwrap()
        .into_parts()
        .0
}
pub const ALL: [Loss; 5] = [
    Loss::NoInput,
    Loss::Blank,
    Loss::Escapes,
    Loss::Members,
    Loss::Parameters,
];
