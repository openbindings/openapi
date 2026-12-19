//! Swagger 2.0 invocation over real HTTP/1.1: the dispatch evidence `swagger_invocation.rs`
//! records, sent instead through the reqwest transport to a loopback listener that is the
//! provider's only direct-loopback origin. The synthetic description names no host and no
//! security, so the caller's base URL is the whole context. A GET is pulled and sent through
//! its pulled binding; a PATCH whose `consumes` names two patch algorithms is omitted by the
//! pull, refused without a choice, and sent only under an authored binding's `media`.
//! Every attempt runs beside a watcher that accepts whatever reaches the listener until the
//! attempt ends, answering only the first request it expects and closing any other, so each
//! attempt is bounded and what it sent, nothing included, is counted at the socket.
#[path = "support/listener.rs"]
mod listener;
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{Cancellation, transport::PreparedRequest};
use openbindings_invocation::{BindingInvoker, BindingRequest, InvocationError};
use openbindings_openapi::{DirectLoopback, KIND_20, OpenApi, Options, Preflight};
use openbindings_source_pull::SourcePuller;
use serde_json_compat::{Value, json};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const PATH: &str = "/notes/{id}";
const RESOURCE: &str = "/notes/n1";
const MERGE: &str = "application/merge-patch+json";
const JSON_PATCH: &str = "application/json-patch+json";
const PAYLOAD: &str = r#"{"title":"renamed","tags":null}"#;
const NOTE: &str = r#"{"id":"n1","title":"first","tags":["a"]}"#;
const PATCHED: &str = r#"{"id":"n1","title":"renamed"}"#;
/// The longest any socket read or write waits.
const IO: Duration = Duration::from_secs(5);
/// The longest any attempt runs; its watcher stops at most [`IO`] later.
const LIMIT: Duration = Duration::from_secs(15);
/// The longest request head or entity any connection is read for.
const BOUND: usize = 65536;
/// The most connections of one attempt that are read; any later one is closed unread.
const CONNECTIONS: usize = 8;

/// One path with a GET and a PATCH, no host and no security definitions.
fn description() -> Value {
    let note = json!({"$ref": "#/definitions/Note"});
    json!({
        "swagger": "2.0",
        "info": {"title": "Notes", "version": "1"},
        "definitions": {"Note": {"type": "object", "properties": {
            "id": {"type": "string"},
            "title": {"type": "string"},
            "tags": {"type": "array", "items": {"type": "string"}}
        }}},
        "paths": {PATH: {
            "parameters": [{"name": "id", "in": "path", "required": true, "type": "string"}],
            "get": {
                "operationId": "readNote",
                "produces": ["application/json"],
                "parameters": [{"name": "view", "in": "query", "type": "string"}],
                "responses": {"200": {"description": "OK", "schema": note}}
            },
            "patch": {
                "operationId": "patchNote",
                "consumes": [MERGE, JSON_PATCH],
                "produces": ["application/json"],
                "parameters": [
                    {"name": "body", "in": "body", "required": true, "schema": {"type": "object"}}
                ],
                "responses": {"200": {"description": "OK", "schema": note}}
            }
        }}
    })
}

/// Source data embedding the description as JSON text.
fn source() -> String {
    json!({"document": description().to_string()}).to_string()
}

/// The caller's origin as the base URL.
fn server(origin: &str) -> Value {
    json!({"server": {"baseUrl": origin}})
}

/// A nonblocking loopback listener, its address and its origin.
fn bind() -> (TcpListener, String, String) {
    let listener = listener::bind();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let origin = format!("http://{address}");
    (listener, address, origin)
}

/// Options admitting `origin` alone for direct loopback.
fn options(origin: &str) -> Options {
    let mut options = Options::default();
    options.direct_loopback = DirectLoopback::Origins([origin.to_owned()].into());
    options
}

/// One request as it arrived: its request line, each header field as a lowercased name
/// and trimmed value, and the entity its `Content-Length` frames.
struct Arrived {
    line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}
impl Arrived {
    /// Every value of the header field `name`.
    fn header(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

/// Fill `buf` from `socket`, failing once `deadline` passes however slowly bytes arrive.
fn fill(socket: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        socket.set_read_timeout(Some(left))?;
        match socket.read(&mut buf[filled..]) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The entity length the `Content-Length` field frames, zero without one. A repeated field,
/// a list or anything but digits is ambiguous, and a length over [`BOUND`] is too long:
/// either fails before anything is allocated for the entity.
fn length(headers: &[(String, String)]) -> io::Result<usize> {
    let mut values = headers
        .iter()
        .filter(|(n, _)| n == "content-length")
        .map(|(_, v)| v.as_str());
    let Some(value) = values.next() else {
        return Ok(0);
    };
    if values.next().is_some() {
        return Err(io::Error::other("repeated Content-Length"));
    }
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(io::Error::other("malformed Content-Length"));
    }
    match value.parse() {
        Ok(length) if length <= BOUND => Ok(length),
        _ => Err(io::Error::other("Content-Length over the bound")),
    }
}

/// Read one request from `socket` by `deadline`, then answer it with a 200 carrying `reply`
/// as JSON, or close the connection unanswered.
fn exchange(mut socket: TcpStream, reply: Option<&str>, deadline: Instant) -> io::Result<Arrived> {
    socket.set_nonblocking(false)?;
    socket.set_write_timeout(Some(IO))?;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= BOUND {
            return Err(io::Error::other("request head too long"));
        }
        let mut b = [0];
        fill(&mut socket, &mut b, deadline)?;
        head.push(b[0]);
    }
    let head = String::from_utf8(head).map_err(io::Error::other)?;
    let mut lines = head.split("\r\n").filter(|l| !l.is_empty());
    let line = lines.next().unwrap_or_default().to_owned();
    let mut headers = Vec::new();
    for field in lines {
        let (name, value) = field
            .split_once(':')
            .ok_or_else(|| io::Error::other("malformed header field"))?;
        // A name with whitespace could hide a framing field from the checks below.
        if name.is_empty() || name.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(io::Error::other("malformed header field name"));
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
    let mut body = vec![0; length(&headers)?];
    fill(&mut socket, &mut body, deadline)?;
    if let Some(reply) = reply {
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )?;
        socket.flush()?;
    }
    Ok(Arrived {
        line,
        headers,
        body,
    })
}

/// Accept every connection to `listener` until `done` is set and none is queued. The
/// first is answered with `reply`, when there is one; any other is closed unanswered.
/// Each of the first [`CONNECTIONS`] gives the request it carried, or `None` when none
/// could be read by [`IO`] after it was accepted or by `deadline`. Past those, one `None`
/// stands for every later connection, each closed unread, so a replay is still counted
/// but nothing more is read or kept for it. Waiting past `deadline` panics.
fn watch(
    listener: &TcpListener,
    reply: Option<&str>,
    done: &AtomicBool,
    deadline: Instant,
) -> Vec<Option<Arrived>> {
    listener.set_nonblocking(true).unwrap();
    let mut arrived = Vec::new();
    loop {
        match listener.accept() {
            Ok((socket, _)) if arrived.len() >= CONNECTIONS => {
                drop(socket);
                if arrived.len() == CONNECTIONS {
                    arrived.push(None);
                }
            }
            Ok((socket, _)) => {
                let answer = if arrived.is_empty() { reply } else { None };
                let by = deadline.min(Instant::now() + IO);
                arrived.push(exchange(socket, answer, by).ok());
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if done.load(Ordering::Acquire) {
                    return arrived;
                }
                assert!(
                    Instant::now() < deadline,
                    "the attempt outlived its watcher"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(e) => panic!("{e}"),
        }
    }
}

/// Sets its flag when dropped, so the watcher stops however the attempt ends.
struct Done(Arc<AtomicBool>);
impl Drop for Done {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Run `work` for at most [`LIMIT`] while [`watch`] serves `listener`, and return its result
/// with every request that arrived. A connection is queued as it is made, so the watcher,
/// draining the queue after `work` ends, sees each one `work` opened.
async fn observe<T>(
    listener: &TcpListener,
    reply: Option<&'static str>,
    work: impl Future<Output = T>,
) -> (T, Vec<Option<Arrived>>) {
    let done = Done(Arc::new(AtomicBool::new(false)));
    let watcher = {
        let listener = listener.try_clone().unwrap();
        let done = done.0.clone();
        let deadline = Instant::now() + LIMIT + IO;
        std::thread::spawn(move || watch(&listener, reply, &done, deadline))
    };
    let result = tokio::time::timeout(LIMIT, work).await;
    drop(done);
    let result = result.expect("the attempt ends within its limit");
    (result, watcher.join().unwrap())
}

/// A checked pull of the description through `provider`, which sends nothing.
async fn pull<P: SourcePuller>(listener: &TcpListener, provider: &P) -> sdk::Pulled {
    let data = source();
    let (pulled, arrived) = observe(listener, None, sdk::pull_new(provider, KIND_20, &data)).await;
    assert!(
        arrived.is_empty(),
        "the pull sent {} request(s)",
        arrived.len()
    );
    pulled.unwrap_or_else(|_| panic!("the pull completes"))
}

/// What one invocation did: its values or terminal error, the refusal code when it was
/// refused, the adapter's reason, and every request that reached the listener.
struct Attempt {
    stage: String,
    result: Result<Vec<String>, InvocationError>,
    refusal: Option<String>,
    reason: Option<String>,
    arrived: Vec<Option<Arrived>>,
}
impl Attempt {
    /// The attempt for a failure message: its stage, terminal, reason and request lines.
    fn explain(&self) -> String {
        let terminal = match &self.result {
            Ok(values) => format!("completed with {values:?}"),
            Err(error) => format!("ended {}", error.code()),
        };
        let arrived: Vec<&str> = self
            .arrived
            .iter()
            .map(|a| {
                a.as_ref()
                    .map_or("an unreadable request", |a| a.line.as_str())
            })
            .collect();
        format!(
            "{}: {terminal}; reason: {}; arrived: {arrived:?}",
            self.stage,
            self.reason.as_deref().unwrap_or("none reported")
        )
    }
    /// The challenge of an attempt that sent nothing and asked for context.
    fn challenge(&self) -> Value {
        assert!(self.arrived.is_empty(), "{}", self.explain());
        match &self.result {
            Err(error) if error.code() == "CONTEXT_REQUIRED" => sdk::challenge(error),
            _ => panic!("expected CONTEXT_REQUIRED; {}", self.explain()),
        }
    }
    /// That the attempt sent nothing and was refused with `code`.
    fn refused(&self, code: &str) {
        let explain = self.explain();
        assert!(self.arrived.is_empty(), "{explain}");
        assert_eq!(self.refusal.as_deref(), Some(code), "{explain}");
        let error = self.result.as_ref().err().map(InvocationError::code);
        assert_eq!(error, Some("ERR_REFUSED"), "{explain}");
    }
    /// The one request of an attempt that completed with `output` as its only value.
    fn one(&self, output: &str) -> &Arrived {
        assert_eq!(self.refusal, None, "{}", self.explain());
        match (&self.result, self.arrived.as_slice()) {
            (Ok(values), [Some(request)]) if values == &[output] => request,
            _ => panic!(
                "expected one request and {output} as output; {}",
                self.explain()
            ),
        }
    }
}

/// Invoke `request` with `input` while the listener answers its first request with `reply`.
async fn attempt<P: BindingInvoker>(
    listener: &TcpListener,
    provider: &P,
    stage: String,
    request: BindingRequest,
    input: &str,
    reply: Option<&'static str>,
) -> Attempt {
    let inputs = [input];
    let call = sdk::diagnosed(provider, request, &inputs);
    let ((result, why), arrived) = observe(listener, reply, call).await;
    let why = why.as_ref().map(sdk::openapi);
    Attempt {
        stage,
        result,
        refusal: why
            .and_then(|why| why.refusal())
            .map(|refusal| refusal.code().to_string()),
        reason: why.map(ToString::to_string),
        arrived,
    }
}

#[tokio::test]
async fn a_pulled_swagger_get_is_sent_over_loopback_http() {
    let (listener, address, origin) = bind();
    let client = dynamic_openapi_client_reqwest::Client::new().unwrap();
    let provider = OpenApi::new(options(&origin)).unwrap().with_transport(
        move |request: PreparedRequest, cancel: Cancellation| {
            let client = client.clone();
            async move {
                dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancel).await
            }
        },
    );

    // Discovery and projection: the GET is offered; its binding chooses no request media
    // and its operation takes the parameters by name and no payload.
    let pulled = pull(&listener, &provider).await;
    assert_eq!(pulled.targets(), 2);
    assert_eq!(sdk::added(&pulled.result).len(), 1);
    let report = sdk::result_json(&pulled.result);
    let get = sdk::binding_for(&pulled.result, PATH, "get").expect("the GET target is offered");
    let binding = &report["additions"]["bindings"][get.as_str()];
    assert_eq!(binding["data"]["path"], PATH, "{binding}");
    assert_eq!(binding["data"]["method"], "get", "{binding}");
    assert!(binding["data"].get("media").is_none(), "{binding}");
    let operation = &report["additions"]["operations"][binding["operation"].as_str().unwrap()];
    let properties = &operation["input"]["properties"];
    for name in ["id", "view"] {
        assert!(properties.get(name).is_some(), "{name} {operation}");
    }
    assert!(properties.get("payload").is_none(), "{operation}");

    // Dispatch: nothing is sent before the caller's origin is chosen; then one request,
    // whose response is the one output.
    let read = || BindingRequest::new(pulled.document.clone(), get.clone());
    let input = r#"{"id":"n1","view":"full"}"#;
    let stage = |what: &str| format!("GET through binding {get:?} {what}");
    let before = attempt(
        &listener,
        &provider,
        stage("without context"),
        read(),
        input,
        None,
    )
    .await;
    assert!(sdk::base_url_offered(&before.challenge()));
    let done = attempt(
        &listener,
        &provider,
        stage("at the loopback origin"),
        read().with_context(sdk::context(&server(&origin))),
        input,
        Some(NOTE),
    )
    .await;
    let request = done.one(NOTE);
    let explain = done.explain();
    assert_eq!(
        request.line,
        format!("GET {RESOURCE}?view=full HTTP/1.1"),
        "{explain}"
    );
    assert_eq!(request.header("host"), [address.as_str()], "{explain}");
    assert!(request.header("authorization").is_empty(), "{explain}");
    assert!(request.header("content-type").is_empty(), "{explain}");
    assert!(request.header("transfer-encoding").is_empty(), "{explain}");
    assert!(request.body.is_empty(), "{explain}");
    if let Some(media) = binding["data"]["responseMedia"].as_str() {
        assert_eq!(media, "application/json", "{binding}");
        assert_eq!(request.header("accept"), [media], "{explain}");
    }
}

#[tokio::test]
async fn a_swagger_patch_is_sent_over_loopback_http_only_under_its_chosen_media() {
    let (listener, address, origin) = bind();
    let client = dynamic_openapi_client_reqwest::Client::new().unwrap();
    let provider = OpenApi::new(options(&origin)).unwrap().with_transport(
        move |request: PreparedRequest, cancel: Cancellation| {
            let client = client.clone();
            async move {
                dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancel).await
            }
        },
    );

    // Discovery: the PATCH is reported, but omitted until a binding names its media.
    let pulled = pull(&listener, &provider).await;
    let report = sdk::result_json(&pulled.result);
    let pointer = format!(
        "/paths/{}/patch",
        PATH.replace('~', "~0").replace('/', "~1")
    );
    let omitted = report["report"]["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["details"]["target"] == pointer.as_str())
        .expect("the PATCH target is reported omitted");
    assert_eq!(
        omitted["reasonCode"], "openbindings.openapi.request-media-unchosen",
        "{omitted}"
    );
    let note = omitted.to_string();
    assert!(
        note.contains("/media") && note.contains(MERGE) && note.contains(JSON_PATCH),
        "{note}"
    );
    assert!(sdk::binding_for(&pulled.result, PATH, "patch").is_none());

    // An authored PATCH binding: the request media is the binding's alone.
    let data = source();
    let authored = |media: Option<&str>, context: Option<&Value>| {
        let mut binding = json!({"path": PATH, "method": "patch",
            "responseMedia": "application/json",
            "input": {"body": "payload", "path": {"id": "id"}}});
        if let Some(media) = media {
            binding["media"] = json!(media);
        }
        sdk::request(KIND_20, &data, &binding, context)
    };
    let stage = |media: Option<&str>, context: Option<&Value>| {
        let context = if context.is_some() { "with" } else { "without" };
        format!("PATCH under media {media:?} {context} context")
    };
    let context = server(&origin);
    let input = format!(r#"{{"payload":{PAYLOAD},"id":"n1"}}"#);

    // Before any input, preflight refuses the call with no media and admits the chosen one.
    let unchosen = authored(None, Some(&context));
    let (unchosen, arrived) = observe(&listener, None, async {
        sdk::checked_preflight(&provider, &unchosen)
    })
    .await;
    assert!(arrived.is_empty(), "the unchosen preflight sent a request");
    let Preflight::Refused(why) = unchosen.unwrap() else {
        panic!("a PATCH without media must be refused before input")
    };
    assert_eq!(why.code(), "request-media-unchosen", "{why}");
    let merge = authored(Some(MERGE), Some(&context));
    let (merge, arrived) = observe(&listener, None, async {
        sdk::checked_preflight(&provider, &merge)
    })
    .await;
    assert!(arrived.is_empty(), "the merge preflight sent a request");
    assert!(
        matches!(merge.unwrap(), Preflight::Ready),
        "{}: not ready",
        stage(Some(MERGE), Some(&context))
    );

    // Without a choice the call is refused, with or without context, and nothing reaches
    // the listener: neither declared algorithm is picked for the caller.
    for context in [None, Some(&context)] {
        attempt(
            &listener,
            &provider,
            stage(None, context),
            authored(None, context),
            &input,
            None,
        )
        .await
        .refused("request-media-unchosen");
    }

    // Under the explicit merge-patch media, one request carries the payload's exact bytes
    // as that type, its response is the one output, and nothing is sent again.
    let done = attempt(
        &listener,
        &provider,
        stage(Some(MERGE), Some(&context)),
        authored(Some(MERGE), Some(&context)),
        &input,
        Some(PATCHED),
    )
    .await;
    let request = done.one(PATCHED);
    let explain = done.explain();
    assert_eq!(
        request.line,
        format!("PATCH {RESOURCE} HTTP/1.1"),
        "{explain}"
    );
    assert_eq!(request.header("host"), [address.as_str()], "{explain}");
    assert_eq!(request.header("content-type"), [MERGE], "{explain}");
    assert_eq!(request.header("accept"), ["application/json"], "{explain}");
    assert!(request.header("authorization").is_empty(), "{explain}");
    assert!(request.header("transfer-encoding").is_empty(), "{explain}");
    let length = PAYLOAD.len().to_string();
    assert_eq!(
        request.header("content-length"),
        [length.as_str()],
        "{explain}"
    );
    assert_eq!(request.body, PAYLOAD.as_bytes(), "{explain}");
}
