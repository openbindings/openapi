//! A binding's `responseRecords` under OpenAPI 3.0 and 3.1 (OA31-137): a stream that never ends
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
const EDITIONS: [(&str, &str); 2] = [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")];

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

/// A GET of `/feed` whose 200 is `content`.
fn api(version: &str, content: Value) -> Value {
    json!({"openapi":version,"info":{"title":"Feed","version":"1"},
        "servers":[{"url":"https://feed.example.test"}],
        "paths":{"/feed":{"get":{"operationId":"feed",
            "responses":{"200":{"description":"ok","content":content}}}}}})
}

/// Read `request` through `provider`, cancelling after `stop` values. The number of values,
/// the terminal's code and the limit its reason names.
async fn read(
    provider: &OpenApi<Feed>,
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
async fn a_stream_that_never_ends_stops_when_asked_and_at_the_size_bound() {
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

            // Unstopped, it ends as an exchange failure at the bound on the whole content,
            // after every value before it.
            let mut options = Options::default();
            options.limits.body_bytes = feed.chunk.len() * 10;
            feed.sent.set(0);
            let provider = OpenApi::new(options).unwrap().with_transport(feed.clone());
            let (values, end, limit) = read(&provider, request(), usize::MAX).await;
            assert_eq!(values, 20, "{version}");
            assert_eq!(end, Err("ERR_EXECUTION_FAILED".into()));
            assert_eq!(limit.as_deref(), Some("limits.body_bytes"));
            assert_eq!(feed.sent.get(), 11);
        }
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

#[tokio::test]
async fn only_the_kinds_that_need_the_member_take_it() {
    let swagger = json!({"swagger":"2.0","info":{"title":"Feed","version":"1"},
        "host":"feed.example.test","schemes":["https"],"paths":{"/feed":{"get":{
            "produces":[NDJSON],"responses":{"200":{"description":"ok","schema":{}}}}}}});
    let asks = json!({"path":"/feed","method":"get","responseRecords":true});
    let content = json!({NDJSON:{}});
    for (kind, api) in [(KIND_20, swagger), (KIND_32, api("3.2.0", content.clone()))] {
        sdk::assert_refused(kind, &api, &asks, &json!({}), "binding-data-invalid").await;
    }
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
                "The response content \"text/event-stream\" is given as one value, and only once it is complete. To get one value for each event as it arrives, set \"responseMedia\" to \"text/event-stream\" and \"responseRecords\" to true in the binding's data, and make the operation's output describe one event, an object with the string \"data\" and any \"event\", \"id\" and \"retry\" it has. If the data is JSON text, also set \"output\" to \"$json(data)\" and describe that JSON value instead (OA31-137, OA31-143)."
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

        // A refresh changes neither the member nor the output the author settled, also when
        // it repairs the binding for another reason.
        for grown in [false, true] {
            let mut api = api.clone();
            if grown {
                api["paths"]["/feed"]["get"]["parameters"] =
                    json!([{"in":"query","name":"q","required":true,"schema":{"type":"string"}}]);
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
            }
        }
    }
    let data = sdk::source_data(&api("3.2.0", json!({NDJSON:{}})), None);
    let pulled = first_pull(KIND_32, &data).await;
    let result = sdk::result_json(&pulled.result);
    assert!(said(&result["report"]["added"][0]).is_empty());
}
