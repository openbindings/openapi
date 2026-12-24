//! A binding's `responseRecords` under every kind but 3.2 (OA31-137, OA20-014): a stream that never ends
//! stays stoppable and bounded, a pull says how to ask for it, and a refresh leaves the
//! author's answer alone. What each record or event becomes is held to the 3.2 kind's reading
//! in `incremental_sequences.rs` and `incremental_event_streams.rs`.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        StreamEvidence, TransportResult, UploadState,
    },
};
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvokerExt, BindingRequest, CancellationToken, OutputEvent};
use openbindings_openapi::{
    CODE_RESPONSE, KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Options, Outcome, Transport,
    TransportReport,
};
use serde_json_compat::{Value, json};
use std::{
    cell::{Cell, RefCell},
    future::Future,
    pin::Pin,
    rc::Rc,
};

const SSE: &str = "text/event-stream";
const NDJSON: &str = "application/x-ndjson";
const EDITIONS: [(&str, &str); 3] = [(KIND_20, "2.0"), (KIND_30, "3.0.4"), (KIND_31, "3.1.2")];

/// A server that sends `chunk` over and over, `times` at most, for as long as it is read.
#[derive(Clone)]
struct Feed {
    media: &'static str,
    chunk: &'static [u8],
    times: usize,
    sent: Rc<Cell<usize>>,
    accept: Rc<RefCell<Option<String>>>,
}
impl Feed {
    fn new(media: &'static str, chunk: &'static [u8], times: usize) -> Self {
        Self {
            media,
            chunk,
            times,
            sent: Rc::default(),
            accept: Rc::default(),
        }
    }
}
impl Transport for Feed {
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
        Box::pin(async move {
            let host = HostCapabilities::programmable();
            let send = move |wire: PreparedRequest, _| async move {
                *self.accept.borrow_mut() = (wire.headers().iter())
                    .find(|h| h.name().eq_ignore_ascii_case("accept"))
                    .map(|h| String::from_utf8(h.value().to_vec()).unwrap());
                let headers = vec![Header::new("content-type", self.media)];
                let prefix = report.retain_prefix(200, &headers);
                let prefix = prefix.expect("the binding asks for records");
                let (mut offered, mut state) = (0, BodyState::Complete);
                for _ in 0..self.times {
                    offered += self.chunk.len();
                    self.sent.set(self.sent.get() + 1);
                    if !report.chunk(200, &headers, self.chunk).await {
                        state = BodyState::Failed;
                        break;
                    }
                }
                let kept = self.chunk[..prefix.min(self.chunk.len())].to_vec();
                let mut response =
                    ResponseInput::new(200, headers, kept.into(), state, Provenance::Wire);
                response.stream = Some(StreamEvidence {
                    offered,
                    limit: None,
                });
                response.header_delivery = HeaderDelivery::Complete;
                TransportResult {
                    response: Some(response),
                    upload: UploadState::Complete,
                    error_detail: None,
                }
            };
            request.invoke(cancellation, &host, send).await
        })
    }
}

/// A GET of `/feed` whose 200 is `content`. Swagger 2.0 lists its types in `produces`, under
/// the first schema any of them gives.
fn api(version: &str, content: Value) -> Value {
    if version == "2.0" {
        let content = content.as_object().unwrap();
        let produces: Vec<_> = content.keys().collect();
        let schema = content.values().find_map(|media| media.get("schema"));
        let response = json!({"description":"ok","schema":schema.cloned().unwrap_or(json!({}))});
        return json!({"swagger":"2.0","info":{"title":"Feed","version":"1"},
            "host":"feed.example.test","schemes":["https"],
            "paths":{"/feed":{"get":{"operationId":"feed","produces":produces,
                "responses":{"200":response}}}}});
    }
    json!({"openapi":version,"info":{"title":"Feed","version":"1"},
        "servers":[{"url":"https://feed.example.test"}],
        "paths":{"/feed":{"get":{"operationId":"feed",
            "responses":{"200":{"description":"ok","content":content}}}}}})
}

/// Read `request` through `provider`, cancelling after `stop` values. The number of values,
/// the terminal's code and the limit its reason names.
async fn read<T: Transport>(
    provider: &OpenApi<T>,
    request: BindingRequest,
    stop: usize,
) -> (usize, Result<(), String>, Option<String>) {
    let token = CancellationToken::new();
    let call = provider.invoke(request, token.clone()).unwrap();
    let control = call.control();
    let (mut input, mut output) = call.split();
    input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
    input.close();
    let mut values = 0;
    let end = loop {
        match output.next().await {
            Some(OutputEvent::Output(_)) => {
                values += 1;
                if values == stop {
                    token.cancel();
                }
            }
            Some(OutputEvent::Complete) => break Ok(()),
            Some(OutputEvent::Error(error)) => break Err(error.code().to_owned()),
            Some(_) => {}
            None => panic!("no terminal"),
        }
    };
    let why = control.diagnostic();
    let limit = why.and_then(|why| sdk::openapi(&why).limit().map(str::to_owned));
    (values, end, limit)
}

fn feeds() -> [Feed; 2] {
    [
        Feed::new(NDJSON, b"{\"n\":1}\n\n{\"n\":2}\n", usize::MAX),
        Feed::new(SSE, b"data: 1\n\n: idle\n\ndata: 2\n\n", usize::MAX),
    ]
}

#[tokio::test]
async fn a_stream_that_never_ends_stops_when_asked_and_at_a_total_the_host_sets() {
    for (kind, version) in EDITIONS {
        for feed in feeds() {
            let data = sdk::source_data(&api(version, json!({(feed.media):{}})), None);
            let binding = json!({"path":"/feed","method":"get","responseRecords":true});
            let request = || sdk::request(kind, &data, &binding, None);
            let provider = OpenApi::default().with_transport(feed.clone());
            let (values, end, _) = read(&provider, request(), 5).await;
            assert_eq!((values, end), (5, Err("ERR_CANCELLED".into())), "{version}");
            // Two values a chunk: the server is not read ahead of the caller.
            assert!(feed.sent.get() <= 4, "{version} {}", feed.sent.get());
            assert_eq!(feed.accept.borrow().as_deref(), Some(feed.media));

            // Unstopped, it ends as an exchange failure at the total the host set, after every
            // value before it.
            let mut options = Options::default();
            options.limits.stream_bytes = feed.chunk.len() * 10;
            feed.sent.set(0);
            let provider = OpenApi::new(options).unwrap().with_transport(feed.clone());
            let (values, end, limit) = read(&provider, request(), usize::MAX).await;
            assert_eq!(values, 20, "{version}");
            assert_eq!(end, Err("ERR_EXECUTION_FAILED".into()));
            assert_eq!(limit.as_deref(), Some("limits.stream_bytes"));
            assert_eq!(feed.sent.get(), 11);
        }
    }
}

const SEQ: &str = "application/json-seq";

/// `text` for the rest of the test's process, as a [`Feed`] takes it.
fn kept(text: String) -> &'static [u8] {
    Box::leak(text.into_boxed_str()).as_bytes()
}

/// A call of `kind` that reads records or events of `media`.
fn asking(kind: &str, version: &str, media: &str) -> BindingRequest {
    let data = sdk::source_data(&api(version, json!({(media):{}})), None);
    let mut binding = json!({"path":"/feed","method":"get"});
    if kind != KIND_32 {
        binding["responseRecords"] = json!(true);
    }
    sdk::request(kind, &data, &binding, None)
}

/// With the limits unchanged, a stream goes on past every size that bounds one value: 4 MiB,
/// 500,000 JSON values, and for JSON text 32 MiB.
#[tokio::test]
async fn a_stream_goes_on_past_every_limit_on_one_value() {
    let long = "x".repeat(1 << 20);
    for (media, chunk, times) in [
        (SSE, format!("data: {long}\n\n"), 6),
        (NDJSON, format!("[1{}]\n", ",1".repeat(99_999)), 6),
        (SEQ, format!("\x1e\"{long}\"\n"), 33),
    ] {
        let feed = Feed::new(media, kept(chunk), times);
        let provider = OpenApi::default().with_transport(feed.clone());
        let request = asking(KIND_31, "3.1.2", media);
        let (values, end, _) = read(&provider, request, usize::MAX).await;
        assert_eq!((values, end), (times, Ok(())), "{media}");
    }
}

/// What a server sends that gives no value: what holds nothing goes on until the host's total
/// or the caller ends it, and what would have to be held ends at the limit on one value.
#[tokio::test]
async fn a_server_that_gives_no_value_is_bounded_in_what_is_held() {
    const PIECE: usize = 1 << 16;
    let many = |text: &str| kept(text.repeat(PIECE / text.len()));
    let quiet = [
        (SSE, many(": idle\n")),
        (SSE, many("\n")),
        (SSE, many("id: 1\n\n")),
        (NDJSON, many("\n")),
        (SEQ, many("\x1e")),
    ];
    let heavy = [
        // One line, one comment, and one block of many lines.
        (SSE, many("data")),
        (SSE, many(":")),
        (SSE, many("data: x\n")),
        (NDJSON, many("1")),
        (NDJSON, many(" ")),
        (SEQ, many("1")),
    ];
    for (media, chunk) in quiet {
        let feed = Feed::new(media, chunk, usize::MAX);
        let mut options = Options::default();
        // Twice what one value may have.
        let total = options.limits.body_bytes * 2;
        options.limits.stream_bytes = total;
        let provider = OpenApi::new(options).unwrap().with_transport(feed.clone());
        let request = asking(KIND_31, "3.1.2", media);
        let (values, end, limit) = read(&provider, request, usize::MAX).await;
        assert_eq!((values, end), (0, Err("ERR_EXECUTION_FAILED".into())));
        assert_eq!(limit.as_deref(), Some("limits.stream_bytes"), "{media}");
        assert_eq!(feed.sent.get(), total / chunk.len() + 1, "{media}");

        // The caller can end it at any time, though no value ever comes.
        feed.sent.set(0);
        let provider = OpenApi::default().with_transport(feed.clone());
        let token = CancellationToken::new();
        let call = provider.invoke(asking(KIND_31, "3.1.2", media), token.clone());
        let (mut input, mut output) = call.unwrap().split();
        input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
        input.close();
        let stop = async {
            while feed.sent.get() < 3 {
                tokio::task::yield_now().await;
            }
            token.cancel();
        };
        let end = async {
            loop {
                match output.next().await {
                    Some(OutputEvent::Error(error)) => break error.code().to_owned(),
                    Some(OutputEvent::Output(_) | OutputEvent::Complete) | None => panic!(),
                    Some(_) => {}
                }
            }
        };
        let (end, ()) = tokio::join!(end, stop);
        assert_eq!(end, "ERR_CANCELLED", "{media}");
    }
    for (media, chunk) in heavy {
        for (kind, version) in [(KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
            let feed = Feed::new(media, chunk, usize::MAX);
            let provider = OpenApi::default().with_transport(feed.clone());
            let request = asking(kind, version, media);
            let (values, end, limit) = read(&provider, request, usize::MAX).await;
            assert_eq!((values, end), (0, Err("ERR_EXECUTION_FAILED".into())));
            assert_eq!(limit.as_deref(), Some("limits.body_bytes"), "{media}");
            // A block keeps two of the eight octets of each of its lines.
            let most = Options::default().limits.body_bytes * 4 / PIECE + 1;
            assert!(feed.sent.get() <= most, "{media} {}", feed.sent.get());
        }
    }
}

/// A host whose octets are always ready, in pieces of any size, still lets go of the thread
/// while no value comes, so a deadline beside the call can end it.
#[tokio::test]
async fn small_pieces_that_are_always_ready_let_go_of_the_thread() {
    for (media, piece) in [
        (SSE, ": idle\n".to_owned()),
        (SSE, String::new()),
        (NDJSON, "\n".into()),
        (NDJSON, "\n".repeat(512)),
        (SSE, ": idle\n".repeat(150)),
    ] {
        let feed = Feed::new(media, kept(piece), 20_000);
        let provider = OpenApi::default().with_transport(feed.clone());
        let mut call = std::pin::pin!(read(&provider, asking(KIND_31, "3.1.2", media), usize::MAX));
        let (mut before, mut most) = (0, 0);
        let (values, end, _) = std::future::poll_fn(|cx| {
            let polled = call.as_mut().poll(cx);
            let sent = feed.sent.get();
            most = most.max(sent - std::mem::replace(&mut before, sent));
            polled
        })
        .await;
        assert_eq!((values, end), (0, Ok(())), "{media}");
        assert_eq!(feed.sent.get(), 20_000);
        // At most one run of octets a poll, begun and ended within a piece, and no empty piece
        // with another.
        let run = 8192_usize.checked_div(feed.chunk.len()).unwrap_or(0);
        // The first poll of this test polls the call twice, for its input and its output.
        assert!(most <= 2 * (run + 2), "{media} {} {most}", feed.chunk.len());
    }
}

/// A record that nests too deep or holds too many values cannot be read, though it was taken in
/// whole. Only one past a size ends as an exchange failure (OA32-034, OA31-117).
#[tokio::test]
async fn a_record_past_a_bound_that_is_no_size_cannot_be_read() {
    let deep = format!("{}{}", "[".repeat(40), "]".repeat(40));
    let many = format!("[1{}]", ",1".repeat(2000));
    let long = format!("\"{}\"", "x".repeat(1 << 16));
    for (record, limit, code) in [
        (deep, "limits.depth", CODE_RESPONSE),
        (many, "limits.nodes", CODE_RESPONSE),
        (long, "limits.body_bytes", "ERR_EXECUTION_FAILED"),
    ] {
        for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
            let feed = Feed::new(NDJSON, kept(format!("1\n{record}\n")), 3);
            let mut options = Options::default();
            options.limits.depth = 32;
            options.limits.nodes = 1000;
            options.limits.body_bytes = 1 << 15;
            let provider = OpenApi::new(options).unwrap().with_transport(feed);
            let end = read(&provider, asking(kind, version, NDJSON), usize::MAX).await;
            let expected = (1, Err(code.to_owned()), Some(limit.to_owned()));
            assert_eq!(end, expected, "{version}");
        }
    }
}

/// Every response that is not read one value at a time keeps `limits.body_bytes` as its total:
/// ordinary JSON, an error's content, a stream given as one value, and one its host holds whole.
/// Past it the exchange fails, but an error's content that `failure` does not ask for is not
/// read, so that error keeps its status (OA31-117).
#[tokio::test]
async fn a_response_that_is_held_whole_ends_at_its_size() {
    let events = "data: 1\n\n".repeat(8);
    let json = format!("[1{}]", ",1".repeat(40));
    let (none, listed, text) = (json!(null), json!(["500"]), json!("$"));
    for (status, media, body, records, asks, failure) in [
        (200, "application/json", &json, true, true, &none),
        (200, "application/json", &json, false, true, &none),
        (500, "application/json", &json, true, true, &none),
        (500, "application/json", &json, false, true, &none),
        (500, "application/json", &json, true, true, &listed),
        (500, "application/json", &json, true, true, &text),
        (500, SSE, &events, true, true, &none),
        (500, SSE, &events, true, true, &listed),
        (200, SSE, &events, false, true, &none),
        (200, SSE, &events, true, false, &none),
    ] {
        for (kind, version) in EDITIONS {
            let content = json!({"application/json":{},SSE:{}});
            let data = sdk::source_data(&api(version, content), None);
            let mut binding = json!({"path":"/feed","method":"get"});
            if records {
                binding["responseRecords"] = json!(true);
            }
            if !failure.is_null() {
                binding["failure"] = failure.clone();
            }
            let request = sdk::request(kind, &data, &binding, None);
            let host = Whole {
                status,
                media,
                body: body.clone(),
                asks,
                offered: Rc::default(),
            };
            let mut options = Options::default();
            options.limits.body_bytes = 64;
            let provider = OpenApi::new(options).unwrap().with_transport(host.clone());
            let label = format!("{version} {status} {media} {records} {asks} {failure}");
            let (values, end, limit) = read(&provider, request, usize::MAX).await;
            assert!(!host.offered.get(), "{label}");
            // A stream asked for gives the events within the limit, also from held content.
            let within = if records && !asks { 7 } else { 0 };
            let (code, bound) = if status == 500 && failure.is_null() {
                (openbindings_openapi::CODE_STATUS, None)
            } else {
                ("ERR_EXECUTION_FAILED", Some("limits.body_bytes"))
            };
            assert_eq!((values, end), (within, Err(code.into())), "{label}");
            assert_eq!(limit.as_deref(), bound, "{label}");
        }
    }
}

/// A host that offers `body` when the report asks for it, unless it never `asks`, and
/// otherwise delivers it whole.
#[derive(Clone)]
struct Whole {
    status: u16,
    media: &'static str,
    body: String,
    asks: bool,
    offered: Rc<Cell<bool>>,
}
impl Transport for Whole {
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
        Box::pin(async move {
            let host = HostCapabilities::programmable();
            let send = move |_, _| async move {
                let headers = vec![Header::new("content-type", self.media)];
                let mut bytes = self.body.as_bytes();
                let mut stream = None;
                if self.asks
                    && let Some(prefix) = report.retain_prefix(self.status, &headers)
                {
                    self.offered.set(true);
                    assert!(report.chunk(self.status, &headers, bytes).await);
                    stream = Some(StreamEvidence {
                        offered: bytes.len(),
                        limit: None,
                    });
                    bytes = &bytes[..prefix.min(bytes.len())];
                }
                let mut response = ResponseInput::new(
                    self.status,
                    headers,
                    bytes.into(),
                    BodyState::Complete,
                    Provenance::Wire,
                );
                response.stream = stream;
                response.header_delivery = HeaderDelivery::Complete;
                TransportResult {
                    response: Some(response),
                    upload: UploadState::Complete,
                    error_detail: None,
                }
            };
            request.invoke(cancellation, &host, send).await
        })
    }
}

#[tokio::test]
async fn an_unreadable_record_names_its_own_kinds_rule() {
    for (kind, version, rule) in [
        (KIND_30, "3.0.4", "OA31-138"),
        (KIND_31, "3.1.2", "OA31-138"),
        (KIND_32, "3.2.0", "OA32-021"),
    ] {
        let feed = Feed::new(NDJSON, b"1\nnope\n", 1);
        let data = sdk::source_data(&api(version, json!({NDJSON:{}})), None);
        let mut binding = json!({"path":"/feed","method":"get"});
        if kind != KIND_32 {
            binding["responseRecords"] = json!(true);
        }
        let provider = OpenApi::default().with_transport(feed);
        let request = sdk::request(kind, &data, &binding, None);
        let (result, why) = sdk::diagnosed(&provider, request, &["{}"]).await;
        assert_eq!(result.unwrap_err().code(), "openbindings.openapi.response");
        let why = why.expect("a reason").to_string();
        assert!(why.contains(rule), "{version}: {why}");
    }
}

/// A response's media is decided before any of its content, so a binding that asks for
/// events and gets other media fails as a mismatch, also when the content is cut off (OA31-117).
#[tokio::test]
async fn a_media_mismatch_comes_before_a_cut() {
    for (kind, version) in EDITIONS {
        let data = sdk::source_data(&api(version, json!({SSE:{},"application/json":{}})), None);
        for (asked, received, body, code) in [
            (true, Some("application/json"), "{\"a", CODE_RESPONSE),
            (true, Some("text/html"), "", CODE_RESPONSE),
            // Content that no field types is octets, and a cut before any octet shows none.
            (true, None, "{", CODE_RESPONSE),
            (true, None, "", "ERR_EXECUTION_FAILED"),
            // The media asked for is no mismatch.
            (true, Some(SSE), "data: 1", "ERR_EXECUTION_FAILED"),
            // Without the member, the cut decides as for any other response.
            (
                false,
                Some("application/json"),
                "{\"a",
                "ERR_EXECUTION_FAILED",
            ),
        ] {
            let mut binding = json!({"path":"/feed","method":"get","responseMedia":SSE});
            if asked {
                binding["responseRecords"] = json!(true);
            }
            for state in [BodyState::Truncated, BodyState::Failed] {
                let respond = move |_, _| async move {
                    let headers = received.map(|media| Header::new("content-type", media));
                    let mut response = ResponseInput::new(
                        200,
                        headers.into_iter().collect(),
                        body.as_bytes().into(),
                        state,
                        Provenance::Wire,
                    );
                    response.header_delivery = HeaderDelivery::Complete;
                    TransportResult {
                        response: Some(response),
                        upload: UploadState::Complete,
                        error_detail: None,
                    }
                };
                let provider = OpenApi::default().with_transport(
                    move |request: PreparedRequest, cancellation: Cancellation| async move {
                        let host = HostCapabilities::programmable();
                        request.invoke(cancellation, &host, respond).await
                    },
                );
                let request = sdk::request(kind, &data, &binding, None);
                let (values, end) = sdk::drive(&provider, request, &["{}"]).await;
                assert_eq!(values, Vec::<String>::new());
                let end = end.unwrap_err();
                assert_eq!(end.code(), code, "{version} {received:?} {state:?}");
            }
        }
    }
}

/// A response Swagger 2.0 declares as a file stays one value, whether its host offers the
/// content as it arrives or holds it, and a pull offers no records of it (OA20-042). Another
/// status of the same operation still gives each record.
#[tokio::test]
async fn a_declared_file_stays_one_value() {
    let mut api = api("2.0", json!({NDJSON:{}}));
    let get = &mut api["paths"]["/feed"]["get"];
    get["responses"]["200"]["schema"] = json!({"type":"file"});
    let data = sdk::source_data(&api, None);
    let pulled = first_pull(KIND_20, &data).await;
    let result = sdk::result_json(&pulled.result);
    assert_eq!(said(&result["report"]["added"][0]), Vec::<&str>::new());

    api["paths"]["/feed"]["get"]["responses"]["202"] = json!({"description":"ok","schema":{}});
    let data = sdk::source_data(&api, None);
    let binding = json!({"path":"/feed","method":"get","responseRecords":true});
    for asks in [false, true] {
        for (status, expected) in [(200, vec!["\"MQoyCg==\""]), (202, vec!["1", "2"])] {
            let host = Whole {
                status,
                media: NDJSON,
                body: "1\n2\n".into(),
                asks,
                offered: Rc::default(),
            };
            let provider = OpenApi::default().with_transport(host.clone());
            let request = sdk::request(KIND_20, &data, &binding, None);
            let (values, end) = sdk::drive(&provider, request, &["{}"]).await;
            assert_eq!(values, expected, "{status} {asks}");
            assert!(end.is_ok(), "{status} {asks}: {end:?}");
            assert_eq!(host.offered.get(), asks && status == 202);
        }
    }
}

#[tokio::test]
async fn only_the_kinds_that_need_the_member_take_it() {
    let asks = json!({"path":"/feed","method":"get","responseRecords":true});
    let content = json!({NDJSON:{}});
    let latest = api("3.2.0", content.clone());
    sdk::assert_refused(KIND_32, &latest, &asks, &json!({}), "binding-data-invalid").await;
    // Leaving the member out is the only way to say no.
    let not = json!({"path":"/feed","method":"get","responseRecords":false});
    for (kind, version) in EDITIONS {
        let api = api(version, content.clone());
        sdk::assert_refused(kind, &api, &not, &json!({}), "binding-data-invalid").await;
    }
}

const WHOLE: &str = "openbindings.openapi.response-given-whole";

async fn first_pull(kind: &str, data: &str) -> sdk::Pulled {
    let pulled = sdk::pull_new(&OpenApi::default(), kind, data).await;
    pulled.unwrap_or_else(|_| panic!("the pull completes"))
}

fn said(entry: &Value) -> Vec<&str> {
    (entry["lossy"].as_array().into_iter().flatten())
        .filter(|note| note["reasonCode"] == WHOLE)
        .map(|note| note["message"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_pull_says_how_to_get_each_event_and_doing_so_works() {
    // The usual chat interface: JSON, or an event stream whose events hold JSON text.
    let content = json!({"application/json":{"schema":{"type":"object"}},SSE:{}});
    for (kind, version) in EDITIONS {
        let api = api(version, content.clone());
        let data = sdk::source_data(&api, None);
        let pulled = first_pull(kind, &data).await;
        let result = sdk::result_json(&pulled.result);
        assert_eq!(
            said(&result["report"]["added"][0]),
            [
                "The response content \"text/event-stream\" is given as one value, and only once it is complete. To get one value for each event as it arrives, set \"responseMedia\" to \"text/event-stream\" and \"responseRecords\" to true in the binding's data, and make the operation's output describe one event, an object with the string \"data\" and any \"event\", \"id\" and \"retry\" it has. If the data is JSON text, also set \"output\" to \"$json(data)\" and describe that JSON value instead. If the stream ends with [DONE], use \"data = '[DONE]' ? () : $json(data)\" (OA31-137, OA31-143)."
            ],
            "{version}: {result}"
        );
        let mut document: Value = serde_json_compat::from_str(&pulled.text()).unwrap();
        document["bindings"]["feed.api"]["data"]["responseMedia"] = json!(SSE);
        document["bindings"]["feed.api"]["data"]["responseRecords"] = json!(true);
        document["operations"]["feed"]["output"] = json!({"type":"object",
            "properties":{"data":{"type":"string"}},"required":["data"]});
        let feed = Feed::new(SSE, b"data: {\"n\":1}\n\n", 2);
        let provider = OpenApi::default().with_transport(feed.clone());
        let request = BindingRequest::new(sdk::conformant(&document.to_string()), "feed.api");
        let (values, end) = sdk::drive(&provider, request, &["{}"]).await;
        assert_eq!(values, [r#"{"data":"{\"n\":1}"}"#; 2]);
        assert!(end.is_ok(), "{end:?}");
        assert_eq!(feed.accept.borrow().as_deref(), Some(SSE));

        // The expression the note gives for a stream that ends with [DONE] does so too.
        let message = said(&result["report"]["added"][0])[0].to_owned();
        let expression = message.split("ends with [DONE], use \"").nth(1).unwrap();
        let mut mapped = document.clone();
        mapped["bindings"]["feed.api"]["data"]["output"] =
            json!(expression.split('"').next().unwrap());
        mapped["operations"]["feed"]["output"] = json!({"type":"object"});
        let feed = Feed::new(SSE, b"data: {\"n\":1}\n\ndata: [DONE]\n\n", 1);
        let provider = OpenApi::default().with_transport(feed);
        let request = BindingRequest::new(sdk::conformant(&mapped.to_string()), "feed.api");
        let (values, end) = sdk::drive(&provider, request, &["{}"]).await;
        assert_eq!(values, [r#"{"n":1}"#]);
        assert!(end.is_ok(), "{end:?}");

        // A refresh changes neither the member nor the output the author settled, also when
        // it repairs the binding for another reason.
        for grown in [false, true] {
            let mut api = api.clone();
            if grown {
                let mut parameter = json!({"in":"query","name":"q","required":true});
                match kind {
                    KIND_20 => parameter["type"] = json!("string"),
                    _ => parameter["schema"] = json!({"type":"string"}),
                }
                api["paths"]["/feed"]["get"]["parameters"] = json!([parameter]);
            }
            document["sources"][sdk::SOURCE]["data"] = json!({"document":api});
            let held = sdk::conformant(&document.to_string());
            let refreshed = sdk::pull_document(&OpenApi::default(), held, sdk::SOURCE).await;
            let refreshed = refreshed.unwrap_or_else(|_| panic!("the pull completes"));
            let result = sdk::result_json(&refreshed.result);
            let row = &result["report"]["existing"][0];
            assert!(row["proposal"].get("output").is_none(), "{version}: {row}");
            assert_eq!(row["proposal"].is_object(), grown, "{version}: {row}");
            if grown {
                let data = &row["proposal"]["data"];
                assert_eq!(data["responseRecords"], true, "{version}: {row}");
                assert_eq!(data["responseMedia"], SSE, "{version}: {row}");
            }
            assert!(row.to_string().contains("responseRecords"), "{row}");
            // The member is right as it stands, so nothing says to correct it.
            assert!(!row.to_string().contains("Correct"), "{row}");
        }
    }
}

#[tokio::test]
async fn a_pull_says_it_for_records_and_for_nothing_else() {
    for (kind, version) in EDITIONS {
        for (media, noted) in [
            (NDJSON, true),
            ("application/jsonl", true),
            ("application/geo+json-seq", true),
            ("application/json", false),
            ("text/plain", false),
        ] {
            let data = sdk::source_data(&api(version, json!({(media):{}})), None);
            let pulled = first_pull(kind, &data).await;
            let result = sdk::result_json(&pulled.result);
            let said = said(&result["report"]["added"][0]);
            assert_eq!(said.len(), usize::from(noted), "{version} {media}");
            for message in said {
                assert!(message.contains("describe one record"), "{message}");
                assert!(message.contains(media), "{message}");
                assert!(message.contains("one value, in Base64, and"), "{message}");
                // As the call then gives it: `1` and a line feed.
                let binding = json!({"path":"/feed","method":"get"});
                let request = sdk::request(kind, &data, &binding, None);
                let host = Whole {
                    status: 200,
                    media,
                    body: "1\n".into(),
                    asks: true,
                    offered: Rc::default(),
                };
                let provider = OpenApi::default().with_transport(host);
                let (values, end) = sdk::drive(&provider, request, &["{}"]).await;
                assert_eq!(values, [r#""MQo=""#], "{version} {media}");
                assert!(end.is_ok(), "{end:?}");
            }
        }
    }
    let data = sdk::source_data(&api("3.2.0", json!({NDJSON:{}})), None);
    let pulled = first_pull(KIND_32, &data).await;
    let result = sdk::result_json(&pulled.result);
    assert!(said(&result["report"]["added"][0]).is_empty());
}
