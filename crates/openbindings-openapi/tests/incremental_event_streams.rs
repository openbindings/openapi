//! The 3.2 kind reads a final 2xx `text/event-stream` with content event by event, and so do
//! the 3.0 and 3.1 kinds where the binding sets `responseRecords`: each
//! dispatched event becomes its own output, an event object, with the binding's `output` applied once to each. The outputs are the same whether the
//! host offers the content while receiving it or retains it whole, and when the content ends
//! early. Other statuses, and the earlier kinds unasked, read such a response as before. Pull offers it
//! as one event per value, which `itemSchema` constrains, and claims nothing that the whole stream's `schema` says.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        StreamEvidence, TransportResult, UploadState,
    },
};
use openbindings::{ConformantDocument, Document, Edit, ExternalSchemas, JsonValue, ValueOutcome};
use openbindings_invocation::{BindingInvokerExt, BindingRequest, CancellationToken, OutputEvent};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use openbindings_openapi::{
    CODE_RESPONSE, CODE_STATUS, KIND_30, KIND_31, KIND_32, OpenApi, Options, Outcome, Transport,
    TransportReport,
};
use serde_json_compat::{Value, json};
use std::{
    cell::{Cell, RefCell},
    future::{Future, poll_fn},
    pin::Pin,
    rc::Rc,
    task::{Poll, Waker},
    time::Duration,
};

const FAILED: &str = "ERR_EXECUTION_FAILED";
const CANCELLED: &str = "ERR_CANCELLED";
const SSE: &str = "text/event-stream";

/// Opened by the caller; a gated host waits for it before offering any chunk after the first.
#[derive(Clone, Default)]
struct Gate {
    open: Rc<Cell<bool>>,
    waker: Rc<RefCell<Option<Waker>>>,
}
impl Gate {
    fn open(&self) {
        self.open.set(true);
        if let Some(waker) = self.waker.borrow_mut().take() {
            waker.wake();
        }
    }
    async fn opened(&self) {
        poll_fn(|cx| {
            if self.open.get() {
                return Poll::Ready(());
            }
            *self.waker.borrow_mut() = Some(cx.waker().clone());
            Poll::Pending
        })
        .await;
    }
}

/// A host answering `status` with `chunks` as `text/event-stream`. When `observe` is set it
/// asks the report whether to offer them, and offers each in turn; otherwise it retains the
/// content whole.
#[derive(Clone)]
struct Host {
    status: u16,
    chunks: Vec<Vec<u8>>,
    observe: bool,
    end: BodyState,
    gate: Option<Gate>,
    /// Chunks offered, and whether the report asked to end the exchange.
    offers: Rc<Cell<usize>>,
    refused: Rc<Cell<bool>>,
    /// The cancellation the exchange was given, the requests that reached the wire, and the
    /// last one's `Accept`.
    token: Rc<RefCell<Option<Cancellation>>>,
    requests: Rc<Cell<usize>>,
    accept: Rc<RefCell<Option<String>>>,
}
impl Host {
    fn new(status: u16, chunks: &[&[u8]], observe: bool) -> Self {
        Self {
            status,
            chunks: chunks.iter().map(|chunk| chunk.to_vec()).collect(),
            observe,
            end: BodyState::Complete,
            gate: None,
            offers: Rc::default(),
            refused: Rc::default(),
            token: Rc::default(),
            requests: Rc::default(),
            accept: Rc::default(),
        }
    }
    fn ending(mut self, end: BodyState) -> Self {
        self.end = end;
        self
    }
    fn gated(mut self, gate: Gate) -> Self {
        self.gate = Some(gate);
        self
    }
}
impl Transport for Host {
    type Execution<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;
    fn execute(&self, request: PreparedRequest, cancellation: Cancellation) -> Self::Execution<'_> {
        self.execute_with_report(request, cancellation, TransportReport::default())
    }
    fn execute_with_report(
        &self,
        request: PreparedRequest,
        cancellation: Cancellation,
        mut report: TransportReport,
    ) -> Self::Execution<'_> {
        *self.token.borrow_mut() = Some(cancellation.clone());
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        self.requests.set(self.requests.get() + 1);
                        *self.accept.borrow_mut() = wire
                            .headers()
                            .iter()
                            .find(|h| h.name().eq_ignore_ascii_case("accept"))
                            .map(|h| String::from_utf8(h.value().to_vec()).unwrap());
                        let headers = vec![Header::new("content-type", SSE)];
                        let mut bytes = self.chunks.concat();
                        let mut state = self.end;
                        let retained = self
                            .observe
                            .then(|| report.retain_prefix(self.status, &headers))
                            .flatten();
                        let mut stream = None;
                        if let Some(prefix) = retained {
                            let mut offered = 0;
                            for (index, chunk) in self.chunks.iter().enumerate() {
                                if index > 0
                                    && let Some(gate) = &self.gate
                                {
                                    gate.opened().await;
                                }
                                offered += chunk.len();
                                self.offers.set(self.offers.get() + 1);
                                if !report.chunk(self.status, &headers, chunk).await {
                                    self.refused.set(true);
                                    state = BodyState::Failed;
                                    break;
                                }
                            }
                            bytes.truncate(prefix.min(offered));
                            stream = Some(StreamEvidence {
                                offered,
                                limit: None,
                            });
                        }
                        let mut response = ResponseInput::new(
                            self.status,
                            headers,
                            bytes.into(),
                            state,
                            Provenance::Wire,
                        );
                        response.stream = stream;
                        response.header_delivery = HeaderDelivery::Complete;
                        TransportResult {
                            response: Some(response),
                            upload: UploadState::Complete,
                            error_detail: None,
                        }
                    },
                )
                .await
        })
    }
}

/// A description of a GET of `/events` under `version`, with `responses` when given.
fn described(version: &str, responses: Option<Value>) -> Value {
    let mut get = json!({});
    if let Some(responses) = responses {
        get["responses"] = responses;
    }
    json!({
        "openapi": version,
        "info": {"title": "Events", "version": "1"},
        "servers": [{"url": "https://events.example.test"}],
        "paths": {"/events": {"get": get}}
    })
}
/// A GET of `/events`, shaped as vector S32-008's, with the binding's `output` when given.
fn request(output: Option<Value>) -> BindingRequest {
    bound(KIND_32, &described("3.2.1", None), output)
}
/// The binding of `kind` to the GET of `document`, with the binding's `output` when given.
fn bound(kind: &str, document: &Value, output: Option<Value>) -> BindingRequest {
    let data = json!({"document": document.to_string()}).to_string();
    let mut binding = json!({"path": "/events", "method": "get"});
    if let Some(output) = output {
        binding["output"] = output;
    }
    sdk::request(kind, &data, &binding, None)
}

fn provider(host: &Host, stream_bytes: Option<usize>) -> OpenApi<Host> {
    let mut options = Options::default();
    if let Some(stream_bytes) = stream_bytes {
        options.limits.stream_bytes = stream_bytes;
    }
    OpenApi::new(options).unwrap().with_transport(host.clone())
}

/// The outputs of `request` through `host` with the default options, and the terminal's code.
async fn call_with(host: &Host, request: BindingRequest) -> (Vec<String>, Result<(), String>) {
    let provider = OpenApi::default().with_transport(host.clone());
    let (values, terminal) = sdk::drive(&provider, request, &["{}"]).await;
    (values, terminal.map_err(|error| error.code().to_owned()))
}
/// The outputs of the 3.2 GET through `host`, and the terminal's code. The earlier kinds,
/// asked for events, must give the same and read the host as far.
async fn call(host: &Host, output: Option<Value>) -> (Vec<String>, Result<(), String>) {
    let mut earlier = vec![];
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let host = Host {
            offers: Rc::default(),
            refused: Rc::default(),
            token: Rc::default(),
            requests: Rc::default(),
            accept: Rc::default(),
            ..host.clone()
        };
        let responses = json!({"200": {"description": "events"}});
        let mut binding = json!({"path": "/events", "method": "get", "responseRecords": true});
        if let Some(output) = &output {
            binding["output"] = output.clone();
        }
        let document = described(version, Some(responses));
        let data = json!({"document": document.to_string()}).to_string();
        let request = sdk::request(kind, &data, &binding, None);
        let ended = call_with(&host, request).await;
        earlier.push((version, ended, host.offers.get(), host.refused.get()));
    }
    let (offers, refused_before) = (host.offers.get(), host.refused.get());
    let ended = call_with(host, request(output)).await;
    for (version, same, offered, refused) in earlier {
        assert_eq!(same, ended, "{version}");
        assert_eq!(offered, host.offers.get() - offers, "{version}");
        // The host's flag stays set from an earlier call through it.
        assert!(refused_before || refused == host.refused.get(), "{version}");
    }
    ended
}

fn texts(values: &[&str]) -> Vec<String> {
    values.iter().map(|&v| v.to_owned()).collect()
}

/// Chunk boundaries split the byte order mark, a CRLF, a field name and a UTF-8 sequence.
const STREAM: [&[u8]; 8] = [
    b"\xEF\xBB",
    b"\xBF: comment\r",
    b"\ndata: {\"n\":1}\r",
    b"\ndata:two\n",
    b"\nevent: tick\nid: 7\nid: x\0y\nretry: 0010\nfoo: bar\nda",
    b"ta\n\ndata: caf\xC3",
    b"\xA9\n\nevent: only\nid: 9\n\n",
    b"data: after\n\ndata: never",
];

/// The events of [`STREAM`]: its block without data dispatches nothing, its last event has
/// no `id` of an earlier block's, and its unfinished event is discarded.
fn dispatched() -> Vec<String> {
    texts(&[
        r#"{"data":"{\"n\":1}\ntwo"}"#,
        r#"{"data":"","event":"tick","id":"7","retry":10}"#,
        "{\"data\":\"caf\u{e9}\"}",
        r#"{"data":"after"}"#,
    ])
}

#[tokio::test]
async fn each_dispatched_event_becomes_one_output_mapped_once() {
    for observe in [false, true] {
        let host = Host::new(200, &STREAM, observe);
        assert_eq!(call(&host, None).await, (dispatched(), Ok(())), "{observe}");
        assert_eq!(host.offers.get() > 0, observe);
        assert_eq!(call(&host, Some(json!("$"))).await, (dispatched(), Ok(())));
        // Each event is evaluated on its own, with the response's status.
        let ones = texts(&["1", "1", "1", "1"]);
        assert_eq!(call(&host, Some(json!("$count($)"))).await, (ones, Ok(())));
        let statuses = texts(&["200", "200", "200", "200"]);
        assert_eq!(
            call(&host, Some(json!("$status"))).await,
            (statuses, Ok(()))
        );
        // `"*"` places an event's members.
        let members = Some(json!({"body": "*"}));
        assert_eq!(call(&host, members).await, (dispatched(), Ok(())));
        // An event the mapping leaves undefined produces no output.
        assert_eq!(
            call(&host, Some(json!("event"))).await,
            (texts(&[r#""tick""#]), Ok(()))
        );
        // A member map shapes each event, with the response's header fields.
        let map = json!({"body": "events", "header": {"content-type": "type"}});
        let shaped: Vec<String> = dispatched()
            .iter()
            .map(|s| format!(r#"{{"events":{s},"type":"text/event-stream"}}"#))
            .collect();
        assert_eq!(call(&host, Some(map)).await, (shaped, Ok(())));
    }
}

#[tokio::test]
async fn vector_s32_008s_stream_delivers_its_two_events() {
    // The content of vector S32-008: two events, each its own output.
    for observe in [false, true] {
        let host = Host::new(200, &[b"data: one\n\ndata: two\n\n"], observe);
        assert_eq!(
            call(&host, None).await,
            (texts(&[r#"{"data":"one"}"#, r#"{"data":"two"}"#]), Ok(())),
            "{observe}"
        );
    }
}

#[tokio::test]
async fn an_output_reads_the_json_text_of_an_event_where_it_asks() {
    let chat = Some(json!("data != '[DONE]' ? $json(data)"));
    let stream: &[u8] = b"data: {\"id\":9007199254740993}\n\ndata: null\n\ndata: [1]\n\n\
        data: [DONE]\n\ndata: []\n\n";
    let broken: &[u8] = b"data: [1]\n\ndata: {broken\n\ndata: [2]\n\n";
    for observe in [false, true] {
        let host = Host::new(200, &[stream], observe);
        let read = texts(&[r#"{"id":9007199254740993}"#, "null", "[1]", "[]"]);
        assert_eq!(call(&host, chat.clone()).await, (read, Ok(())), "{observe}");
        // Text that is not JSON fails where it is read, after the outputs before it.
        let host = Host::new(200, &[broken], observe);
        assert_eq!(
            call(&host, chat.clone()).await,
            (
                texts(&["[1]"]),
                Err(openbindings_openapi::CODE_RESPONSE.into())
            ),
            "{observe}"
        );
        // An output that asks for the text alone gets it.
        let (values, end) = call(&host, Some(json!("data"))).await;
        assert_eq!((values.len(), end), (3, Ok(())));
    }
}

#[tokio::test]
async fn the_earlier_kinds_and_other_statuses_read_an_event_stream_as_before() {
    let whole = || (texts(&[r#""data: a\n\n""#]), Ok(()));
    for observe in [false, true] {
        // The 3.1 and 3.0 kinds still read the whole stream as one string (3.1 vector S010).
        let host = Host::new(200, &[b"data: a\n\n"], observe);
        let request = bound(KIND_31, &described("3.1.1", None), None);
        assert_eq!(call_with(&host, request).await, whole(), "{observe}");
        let responses = json!({"200": {"description": "events"}});
        let request = bound(KIND_30, &described("3.0.4", Some(responses)), None);
        assert_eq!(call_with(&host, request).await, whole(), "{observe}");
        assert_eq!(host.offers.get(), 0);
        // A non-2xx is never read event by event.
        let host = Host::new(500, &[b"data: a\n\n"], observe);
        assert_eq!(call(&host, None).await, (vec![], Err(CODE_STATUS.into())));
        assert_eq!(host.offers.get(), 0);
        // A 204 has no content to read (S32-010).
        let host = Host::new(204, &[], observe);
        assert_eq!(call(&host, None).await, (vec![], Ok(())));
        // An empty stream, or one without a dispatched event, delivers nothing.
        let empty: &[&[u8]] = &[];
        let quiet: &[&[u8]] = &[b": keepalive\n\nevent: e\n\n"];
        for chunks in [empty, quiet] {
            let host = Host::new(200, chunks, observe);
            assert_eq!(call(&host, None).await, (vec![], Ok(())));
        }
    }
}

/// The outputs of a call through `provider`, its terminal's code, the limit its diagnostic
/// names and the status of the response it reports. The caller opens `gate`, if any, at
/// each output.
async fn run(
    provider: &OpenApi<Host>,
    gate: Option<&Gate>,
) -> (Vec<String>, Result<(), String>, Option<String>, Option<u16>) {
    let call = provider
        .invoke(request(None), CancellationToken::new())
        .unwrap();
    let control = call.control();
    let (mut input, mut output) = call.split();
    input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
    input.close();
    let mut values = vec![];
    let terminal = loop {
        match output.next().await {
            Some(OutputEvent::Output(value)) => {
                values.push(value.text().into_owned());
                if let Some(gate) = gate {
                    gate.open();
                }
            }
            Some(OutputEvent::Complete) => break Ok(()),
            Some(OutputEvent::Error(error)) => break Err(error.code().to_owned()),
            Some(_) => continue,
            None => panic!("no terminal"),
        }
    };
    let why = control.diagnostic();
    let why = why.as_ref().map(sdk::openapi);
    let limit = why.and_then(|why| why.limit().map(str::to_owned));
    let status = why.and_then(|why| why.response()).map(|r| r.status());
    (values, terminal, limit, status)
}

#[tokio::test]
async fn an_event_is_delivered_at_its_blank_line_before_the_stream_continues() {
    // The host offers the second chunk only once the caller holds the first event, which a
    // CR alone dispatches, before the LF that may follow it.
    let gate = Gate::default();
    let host = Host::new(200, &[b"data: a\r\r", b"\ndata: b\n\n"], true).gated(gate.clone());
    let provider = provider(&host, None);
    let (values, terminal, ..) =
        tokio::time::timeout(Duration::from_secs(10), run(&provider, Some(&gate)))
            .await
            .expect("the first event is delivered before the second chunk is offered");
    assert_eq!(
        (values, terminal),
        (texts(&[r#"{"data":"a"}"#, r#"{"data":"b"}"#]), Ok(()))
    );
    assert_eq!(host.offers.get(), 2);
}

#[tokio::test]
async fn a_late_failure_keeps_delivered_events_and_ends_honestly() {
    let chunks: [&[u8]; 3] = [b"data: a\n\n", b"data: b\n\n", b"data: c\n\n"];
    for observe in [false, true] {
        // A mapping that fails on the second event.
        let host = Host::new(200, &chunks, observe);
        let failing = json!("data = 'b' ? $error('b') : data");
        assert_eq!(
            call(&host, Some(failing)).await,
            (texts(&[r#""a""#]), Err(CODE_RESPONSE.into())),
            "{observe}"
        );
        // The report asks an observing host to stop, and is offered nothing after.
        assert_eq!(host.refused.get(), observe);
        assert_eq!(host.offers.get(), if observe { 2 } else { 0 });
    }
    // A body that fails after its first event was offered: that event stays delivered, and
    // the unfinished one never becomes an output.
    let host = Host::new(200, &[b"data: a\n\nda", b"ta: b\n"], true).ending(BodyState::Failed);
    assert_eq!(
        call(&host, None).await,
        (texts(&[r#"{"data":"a"}"#]), Err(FAILED.into()))
    );
}

#[tokio::test]
async fn content_that_ends_early_delivers_the_same_events_offered_or_retained() {
    let one = || texts(&[r#"{"data":"one"}"#]);
    for end in [BodyState::Truncated, BodyState::Failed] {
        for observe in [false, true] {
            let label = format!("{end:?} {observe}");
            // The content of vector S32-011: one dispatched event, then the content ends.
            let host = Host::new(200, &[b"data: one\n\n"], observe).ending(end);
            let (values, terminal, _, status) = run(&provider(&host, None), None).await;
            assert_eq!((values, terminal), (one(), Err(FAILED.into())), "{label}");
            // The failure is reported with the status the events came under.
            assert_eq!(status, Some(200), "{label}");
            // An event the content ends inside is discarded, wherever the chunks divide it.
            let host = Host::new(200, &[b"data: one\n\nda", b"ta: tw"], observe).ending(end);
            assert_eq!(
                call(&host, None).await,
                (one(), Err(FAILED.into())),
                "{label}"
            );
            // A mapping still applies to each, once.
            let host = Host::new(200, &[b"data: one\n\n"], observe).ending(end);
            assert_eq!(
                call(&host, Some(json!("data"))).await,
                (texts(&[r#""one""#]), Err(FAILED.into())),
                "{label}"
            );
            // Content that ends before any event dispatches delivers nothing.
            let host = Host::new(200, &[b"data: one\n"], observe).ending(end);
            assert_eq!(
                call(&host, None).await,
                (vec![], Err(FAILED.into())),
                "{label}"
            );
            // A non-2xx that ends early, and the 3.1 kind's, deliver nothing, as before.
            let host = Host::new(500, &[b"data: one\n\n"], observe).ending(end);
            assert_eq!(
                call(&host, None).await,
                (vec![], Err(FAILED.into())),
                "{label}"
            );
            let host = Host::new(200, &[b"data: one\n\n"], observe).ending(end);
            let request = bound(KIND_31, &described("3.1.1", None), None);
            assert_eq!(
                call_with(&host, request).await,
                (vec![], Err(FAILED.into())),
                "{label}"
            );
        }
    }
}

#[tokio::test]
async fn a_limit_reached_after_an_event_keeps_it_and_names_the_limit() {
    // `limits.stream_bytes` counts every octet of the stream received so far.
    let host = Host::new(200, &[b"data: a\n\n", b"data: b\n\n"], true);
    let provider = provider(&host, Some(12));
    let (values, terminal, limit, _) = run(&provider, None).await;
    assert_eq!(values, texts(&[r#"{"data":"a"}"#]));
    assert_eq!(terminal, Err(FAILED.into()));
    assert_eq!(limit.as_deref(), Some("limits.stream_bytes"));
    assert!(host.refused.get());
}

/// The outputs of the 3.2 GET through `host` until the first, when the caller cancels, and
/// the terminal that follows.
async fn cancelled_after_the_first(host: &Host) -> (Vec<String>, Result<(), String>) {
    let provider = OpenApi::default().with_transport(host.clone());
    let control = CancellationToken::new();
    let (mut input, mut output) = provider
        .invoke(request(None), control.clone())
        .unwrap()
        .split();
    input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
    input.close();
    let mut values = vec![];
    let terminal = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match output.next().await {
                Some(OutputEvent::Output(value)) => {
                    values.push(value.text().into_owned());
                    control.cancel();
                }
                Some(OutputEvent::Complete) => break Ok(()),
                Some(OutputEvent::Error(error)) => break Err(error.code().to_owned()),
                Some(_) => continue,
                None => panic!("no terminal"),
            }
        }
    })
    .await
    .expect("cancellation ends the call while the host holds the stream open");
    (values, terminal)
}

#[tokio::test]
async fn the_closed_input_is_reported_before_the_first_event_and_no_event_is_read_ahead() {
    // The host has both events ready at once, offered as they arrive or retained whole.
    for observe in [true, false] {
        let host = Host::new(200, &[b"data: a\n\n", b"data: b\n\n"], observe);
        let provider = OpenApi::default().with_transport(host.clone());
        let (mut input, mut output) = provider
            .invoke(request(None), CancellationToken::new())
            .unwrap()
            .split();
        input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
        input.close();
        let first = output.next().await;
        assert!(
            matches!(first, Some(OutputEvent::InputClosed)),
            "{observe}: {first:?}"
        );
        let mut values = vec![];
        loop {
            match output.next().await {
                Some(OutputEvent::Output(value)) => {
                    values.push(value.text().into_owned());
                    if observe {
                        // The host offers an event only once the caller asks for it.
                        assert_eq!(host.offers.get(), values.len());
                    }
                }
                Some(OutputEvent::Complete) => break,
                other => panic!("{observe}: {other:?}"),
            }
        }
        assert_eq!(values, texts(&[r#"{"data":"a"}"#, r#"{"data":"b"}"#]));
    }
}

#[tokio::test]
async fn cancelling_while_events_arrive_ends_the_call() {
    // The host holds its second chunk until a gate that never opens: only cancellation ends
    // the call, and the host's exchange is cancelled with it.
    let host = Host::new(200, &[b"data: a\n\n", b"data: b\n\n"], true).gated(Gate::default());
    let (values, terminal) = cancelled_after_the_first(&host).await;
    assert_eq!(
        (values, terminal),
        (texts(&[r#"{"data":"a"}"#]), Err(CANCELLED.into()))
    );
    assert_eq!(host.offers.get(), 1);
    assert!(host.token.borrow().as_ref().unwrap().is_cancelled());

    // Retained content that ended early: cancelling after the first event delivers no other,
    // and the call ends cancelled, not with the exchange failure that would have followed.
    let host = Host::new(200, &[b"data: a\n\ndata: b\n\n"], false).ending(BodyState::Truncated);
    let (values, terminal) = cancelled_after_the_first(&host).await;
    assert_eq!(
        (values, terminal),
        (texts(&[r#"{"data":"a"}"#]), Err(CANCELLED.into()))
    );
}

#[tokio::test]
async fn accept_names_an_event_stream_under_any_status() {
    let stream = |description: &str| json!({"description": description, "content": {(SSE): {}}});
    let problem = json!({"description": "missing", "content": {"application/problem+json": {}}});
    let items = json!({"description": "items", "content": {"application/json": {}}});
    type Ended = (Vec<String>, Result<(), String>);
    let events = || -> Ended { (texts(&[r#"{"data":"a"}"#]), Ok(())) };
    let unmapped = || -> Ended { (vec![], Err(CODE_STATUS.into())) };
    let none: &[&[u8]] = &[];
    let one: &[&[u8]] = &[b"data: a\n\n"];
    // Each host answers with a status, and media, its description declares, and the call's
    // terminal is judged with the request's `Accept`: a call refused before any request
    // cannot pass as one sent without the field.
    for (kind, version, responses, status, accept, terminal) in [
        (
            KIND_32,
            "3.2.1",
            json!({"200": stream("events"), "404": problem.clone(), "500": stream("down")}),
            200,
            Some("application/problem+json, text/event-stream"),
            events(),
        ),
        (
            KIND_32,
            "3.2.1",
            json!({"2XX": stream("events")}),
            200,
            Some("text/event-stream"),
            events(),
        ),
        // `default` covers every 2xx no other key declares.
        (
            KIND_32,
            "3.2.1",
            json!({"default": stream("events")}),
            200,
            Some("text/event-stream"),
            events(),
        ),
        (
            KIND_32,
            "3.2.1",
            json!({"404": problem.clone(), "500": stream("down")}),
            500,
            Some("application/problem+json, text/event-stream"),
            unmapped(),
        ),
        // A 204 carries no content, but its key is a media range all the same (OA31-105).
        (
            KIND_32,
            "3.2.1",
            json!({"204": stream("none"), "404": problem.clone()}),
            204,
            Some("application/problem+json, text/event-stream"),
            (vec![], Ok(())),
        ),
        // Beside `2XX`, `default` describes no 2xx.
        (
            KIND_32,
            "3.2.1",
            json!({"2XX": items.clone(), "default": stream("down")}),
            500,
            Some("application/json, text/event-stream"),
            unmapped(),
        ),
        // With 2xx keys and no media range among them, `Accept` is omitted (OA31-105).
        (
            KIND_32,
            "3.2.1",
            json!({"200": {"description": "odd", "content": {"json": {}}}, "500": stream("down")}),
            500,
            None,
            unmapped(),
        ),
        // The 3.1 kind reads every event stream as text, so names it under any status too.
        (
            KIND_31,
            "3.1.1",
            json!({"404": problem.clone(), "500": stream("down")}),
            500,
            Some("application/problem+json, text/event-stream"),
            unmapped(),
        ),
    ] {
        let label = format!("{kind} {responses}");
        let host = Host::new(status, if status == 204 { none } else { one }, false);
        let request = bound(kind, &described(version, Some(responses)), None);
        assert_eq!(call_with(&host, request).await, terminal, "{label}");
        assert_eq!(host.requests.get(), 1, "{label}");
        assert_eq!(host.accept.borrow().as_deref(), accept, "{label}");
    }
}

/// A `failure` reads an error's event stream whole, as one array of its events (OA32-039).
#[tokio::test]
async fn failure_reads_an_event_stream_as_one_array() {
    let data = json!({"document": described("3.2.1", None).to_string()}).to_string();
    let end = |values: &[&str]| -> (Vec<String>, Result<(), String>) { (texts(values), Ok(())) };
    for observe in [false, true] {
        for (chunks, array, count) in [
            (
                &[
                    &b": wait\n\nevent: error\ndata: {\"n\":1}\n\nda"[..],
                    b"ta: b\n\ndata: cut",
                ][..],
                r#"[{"data":"{\"n\":1}","event":"error"},{"data":"b"}]"#,
                "2",
            ),
            (&[b": wait\n\n"], "[]", "0"),
        ] {
            for (failure, value) in [(json!(["503"]), array), (json!("$count($)"), count)] {
                let host = Host::new(503, chunks, observe);
                let binding = json!({"path": "/events", "method": "get", "failure": failure});
                let request = sdk::request(KIND_32, &data, &binding, None);
                assert_eq!(call_with(&host, request).await, end(&[value]), "{failure}");
                assert_eq!(host.offers.get(), 0, "read whole");
            }
        }
        // An event the limits do not admit leaves the content unread.
        let host = Host::new(503, &[b"data: abcdef\n\n"], observe);
        let binding = json!({"path": "/events", "method": "get", "failure": ["503"]});
        let request = sdk::request(KIND_32, &data, &binding, None);
        let mut options = Options::default();
        options.limits.body_bytes = 4;
        let provider = OpenApi::new(options).unwrap().with_transport(host.clone());
        let (values, end) = sdk::drive(&provider, request, &["{}"]).await;
        assert!(values.is_empty() && end.is_err());
    }
}

/// With `responseMedia`, `Accept` adds the ranges of the statuses an array `failure` lists
/// (OA31-105), an event stream among them.
#[tokio::test]
async fn accept_names_the_event_stream_a_listed_failure_declares() {
    let stream = json!({"description": "down", "content": {(SSE): {}, "text/plain": {}}});
    let responses = json!({"200": {"description": "items", "content": {"application/json": {}}},
        "404": {"description": "missing", "content": {"application/problem+json": {}}},
        "5XX": stream});
    for (failure, accept) in [
        (
            Some(json!(["503"])),
            "application/json, text/event-stream, text/plain",
        ),
        (
            Some(json!(["404"])),
            "application/json, application/problem+json",
        ),
        (Some(json!("$status")), "application/json"),
        (None, "application/json"),
    ] {
        let host = Host::new(200, &[], false);
        let mut binding =
            json!({"path": "/events", "method": "get", "responseMedia": "application/json"});
        if let Some(failure) = &failure {
            binding["failure"] = failure.clone();
        }
        let document = described("3.2.1", Some(responses.clone()));
        let data = json!({"document": document.to_string()}).to_string();
        let request = sdk::request(KIND_32, &data, &binding, None);
        let _ = call_with(&host, request).await;
        assert_eq!(host.accept.borrow().as_deref(), Some(accept), "{failure:?}");
    }
}

#[tokio::test]
async fn accept_names_a_success_event_stream_the_client_leaves_out() {
    let stream = || json!({"description": "events", "content": {(SSE): {}}});
    let malformed = json!({"description": "events", "content": {"json": {}, (SSE): {}}});
    let both = json!({"description": "events", "content": {"application/json": {}, (SSE): {}}});
    let items = json!({"description": "items", "content": {"application/json": {}}});
    let events = || (texts(&[r#"{"data":"a"}"#]), Ok(()));
    let whole = || (texts(&[r#""data: a\n\n""#]), Ok(()));
    for (kind, version, responses, status, accept, terminal) in [
        // An exact 200 whose only key is an event stream.
        (
            KIND_32,
            "3.2.1",
            json!({"200": stream()}),
            200,
            SSE,
            events(),
        ),
        // A malformed key beside it is passed over, as the client passes it over.
        (
            KIND_32,
            "3.2.1",
            json!({"2XX": malformed.clone()}),
            200,
            SSE,
            events(),
        ),
        (
            KIND_32,
            "3.2.1",
            json!({"200": both}),
            200,
            "application/json, text/event-stream",
            events(),
        ),
        // Beside an exact 200, `default` still describes 201.
        (
            KIND_32,
            "3.2.1",
            json!({"200": items, "default": stream()}),
            201,
            "application/json, text/event-stream",
            events(),
        ),
        // The earlier kinds leave the field to the client, which names the stream as text.
        (
            KIND_31,
            "3.1.1",
            json!({"200": stream()}),
            200,
            SSE,
            whole(),
        ),
        (
            KIND_31,
            "3.1.1",
            json!({"2XX": malformed.clone()}),
            200,
            SSE,
            whole(),
        ),
        (
            KIND_31,
            "3.1.1",
            json!({"default": malformed}),
            200,
            SSE,
            whole(),
        ),
        (
            KIND_30,
            "3.0.4",
            json!({"2XX": stream()}),
            200,
            SSE,
            whole(),
        ),
    ] {
        let label = format!("{kind} {responses}");
        let host = Host::new(status, &[b"data: a\n\n"], false);
        let request = bound(kind, &described(version, Some(responses)), None);
        assert_eq!(call_with(&host, request).await, terminal, "{label}");
        assert_eq!(host.requests.get(), 1, "{label}");
        assert_eq!(host.accept.borrow().as_deref(), Some(accept), "{label}");
    }
}

// Pull.

const SEQUENCE_LOSS: &str = "openbindings.openapi.sequence-constraints-not-projected";
const KEPT: &str = "openbindings.openapi.sequence-record-output-indeterminate";

/// A 3.2 description whose one operation answers 200 with `content`, with an `Event` schema.
fn api(content: Value) -> Value {
    json!({"openapi":"3.2.1","info":{"title":"Events","version":"1"},
        "servers":[{"url":"https://stream.example"}],
        "paths":{"/events":{"get":{"operationId":"events",
            "responses":{"200":{"description":"ok","content":content}}}}},
        "components":{"schemas":{"Event":{"type":"object",
            "properties":{"data":{"type":"string"},"event":{"type":"string"},
                "id":{"type":"string"},"retry":{"type":"integer","minimum":0}},
            "required":["data"]}}}})
}
/// An event stream whose events are `Event`s, beside a `schema` of the whole stream if given.
fn events(whole: Option<Value>) -> Value {
    let mut media = json!({"itemSchema":{"$ref":"#/components/schemas/Event"}});
    if let Some(whole) = whole {
        media["schema"] = whole;
    }
    api(json!({(SSE): media}))
}
async fn pulled(api: &Value) -> sdk::Pulled {
    let data = json!({"document": api.to_string()}).to_string();
    sdk::pull_new(&OpenApi::default(), KIND_32, &data)
        .await
        .ok()
        .unwrap()
}
/// The loss codes the added binding of the `events` operation discloses.
fn losses(result: &Value) -> Vec<String> {
    result["report"]["added"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["binding"] == "events.api")
        .and_then(|a| a["lossy"].as_array())
        .into_iter()
        .flatten()
        .map(|loss| loss["reasonCode"].as_str().unwrap().to_owned())
        .collect()
}
/// Whether a value satisfies the `events` operation's output. The check is the test's own.
fn satisfies(document: &ConformantDocument, text: &str) -> bool {
    let contract = document
        .operation("events")
        .unwrap()
        .output()
        .unwrap()
        .prepare(&DefaultEvaluator::new(), &ExternalSchemas::default())
        .unwrap();
    matches!(
        contract.evaluate(&JsonValue::parse(text).unwrap()),
        ValueOutcome::Satisfies
    )
}
#[tokio::test]
async fn pull_offers_each_event_as_its_item_schema() {
    let pulled = pulled(&events(None)).await;
    let result = sdk::result_json(&pulled.result);
    assert_eq!(
        result["additions"]["bindings"]["events.api"]["data"]["responseMedia"], SSE,
        "{result}"
    );
    assert_eq!(
        result["additions"]["operations"]["events"]["output"],
        json!({"$ref":"#/schemas/Event"}),
        "{result}"
    );
    assert!(
        !losses(&result).contains(&SEQUENCE_LOSS.to_owned()),
        "{result}"
    );
    for (text, expect) in [
        (r#"{"data":"x"}"#, true),
        (r#"{"data":"","event":"tick","id":"7","retry":10}"#, true),
        (r#"{"data":1}"#, false),
        (r#"{"event":"tick"}"#, false),
        ("[]", false),
        (r#"[{"data":"x"}]"#, false),
    ] {
        assert_eq!(satisfies(&pulled.document, text), expect, "{text}");
    }
}

#[tokio::test]
async fn pull_claims_nothing_from_the_whole_streams_schema() {
    // A count of the whole stream constrains no single event.
    let counted = pulled(&events(Some(json!({"type":"array","minItems":2})))).await;
    let result = sdk::result_json(&counted.result);
    assert_eq!(
        result["additions"]["operations"]["events"]["output"],
        json!({"$ref":"#/schemas/Event"}),
        "{result}"
    );
    assert!(
        losses(&result).contains(&SEQUENCE_LOSS.to_owned()),
        "{result}"
    );
    assert!(satisfies(&counted.document, r#"{"data":"x"}"#));

    // A stream's `schema` is no array of its events, so even its plain `items` is not
    // carried into one; a schema of the stream as text is not either.
    for whole in [
        json!({"type":"array","items":{"type":"integer"}}),
        json!({"type":"string","minLength":3}),
    ] {
        let pulled = pulled(&api(json!({(SSE): {"schema": whole.clone()}}))).await;
        let result = sdk::result_json(&pulled.result);
        assert_eq!(
            result["additions"]["operations"]["events"]["output"],
            json!({}),
            "{whole} {result}"
        );
        assert!(
            losses(&result).contains(&SEQUENCE_LOSS.to_owned()),
            "{whole}"
        );
        assert!(satisfies(&pulled.document, r#"{"data":"x"}"#), "{whole}");
    }

    // Without any schema each value is still one event, and nothing is lost.
    let bare = pulled(&api(json!({(SSE): {}}))).await;
    let result = sdk::result_json(&bare.result);
    assert_eq!(
        result["additions"]["operations"]["events"]["output"],
        json!({}),
        "{result}"
    );
    assert!(
        !losses(&result).contains(&SEQUENCE_LOSS.to_owned()),
        "{result}"
    );
}

#[tokio::test]
async fn pull_chooses_the_event_stream_over_text_and_reads_only_it() {
    let mut content =
        events(None)["paths"]["/events"]["get"]["responses"]["200"]["content"].clone();
    content["text/plain"] = json!({"schema":{"type":"string"}});
    let pulled = pulled(&api(content)).await;
    let result = sdk::result_json(&pulled.result);
    assert_eq!(
        result["additions"]["bindings"]["events.api"]["data"]["responseMedia"], SSE,
        "{result}"
    );
    assert_eq!(
        result["additions"]["operations"]["events"]["output"],
        json!({"$ref":"#/schemas/Event"}),
        "{result}"
    );
}

#[tokio::test]
async fn a_pulled_event_stream_binding_delivers_outputs_its_operation_admits() {
    let pulled = pulled(&events(None)).await;
    for observe in [false, true] {
        let host = Host::new(200, &STREAM, observe);
        let request = BindingRequest::new(pulled.document.clone(), "events.api");
        let (values, terminal) = call_with(&host, request).await;
        assert_eq!(
            (values.clone(), terminal),
            (dispatched(), Ok(())),
            "{observe}"
        );
        assert_eq!(host.accept.borrow().as_deref(), Some(SSE));
        for value in &values {
            assert!(satisfies(&pulled.document, value), "{value}");
        }
    }
}

#[tokio::test]
async fn pull_reports_an_authored_output_one_event_breaks_and_keeps_it() {
    let first = pulled(&events(None)).await.document;
    let held = json!({"type":"array","minItems":2});
    let document = Document::parse(&*first.value().text())
        .unwrap()
        .edit(&[Edit::set(
            &["operations", "events", "output"],
            JsonValue::parse(held.to_string()).unwrap(),
        )])
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
    let after = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    let result = sdk::result_json(&after.result);
    let entry = result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["binding"] == "events.api")
        .unwrap_or_else(|| panic!("{result}"));
    assert_eq!(entry["reasonCode"], KEPT, "{result}");
    let proposal = entry.get("proposal");
    assert!(
        proposal.is_none_or(|p| p.get("output").is_none() && p.get("remove").is_none()),
        "{entry}"
    );
    let output: Value = serde_json_compat::from_str(&after.document.value().text()).unwrap();
    assert_eq!(output["operations"]["events"]["output"], held);
}
