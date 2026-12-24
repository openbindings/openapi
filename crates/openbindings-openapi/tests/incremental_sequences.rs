//! A final 2xx in a JSON sequence media type delivers each record as its own output under the
//! 3.2 kind, and under the 3.0 and 3.1 kinds where the binding sets `responseRecords`, with
//! the binding's `output` applied once to each, whether the
//! host offers the content while receiving it or retains it whole, and when the content is
//! cut off. An ordinary `application/json` array stays one output.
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
    CODE_RESPONSE, KIND_30, KIND_31, KIND_32, OpenApi, Options, Outcome, Transport, TransportReport,
};
use serde_json_compat::{Value, json};
use std::{
    cell::{Cell, RefCell},
    future::{Future, poll_fn},
    pin::{Pin, pin},
    rc::Rc,
    task::{Poll, Waker},
};

const FAILED: &str = "ERR_EXECUTION_FAILED";
const CANCELLED: &str = "ERR_CANCELLED";
const JSONL: &str = "application/jsonl";
const NDJSON: &str = "application/x-ndjson";
const JSON_SEQ: &str = "application/json-seq";
const JSON: &str = "application/json";

/// A host answering 200 with `chunks` in `media`. When `observe` is set it asks the report
/// whether to offer them, and offers each in turn as the CLI's forwarder does; otherwise it
/// retains the content whole.
#[derive(Clone)]
struct Host {
    status: u16,
    media: &'static str,
    chunks: Vec<&'static str>,
    observe: bool,
    end: BodyState,
    /// The provenance of content that arrived under `Content-Encoding: gzip`.
    gzip: Option<Provenance>,
    /// How many chunks an observing host offers before its exchange ends, and whether its
    /// outcome then says so. One that does not retains the content whole as well.
    offering: (usize, bool),
    /// Requests received.
    requests: Rc<Cell<usize>>,
    /// Chunks offered, and whether the report asked to end the exchange.
    offers: Rc<Cell<usize>>,
    refused: Rc<Cell<bool>>,
}
impl Host {
    fn new(media: &'static str, chunks: &[&'static str], observe: bool) -> Self {
        Self {
            status: 200,
            media,
            chunks: chunks.to_vec(),
            observe,
            end: BodyState::Complete,
            gzip: None,
            offering: (usize::MAX, true),
            requests: Rc::default(),
            offers: Rc::default(),
            refused: Rc::default(),
        }
    }
    fn ending(mut self, end: BodyState) -> Self {
        self.end = end;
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
        self.requests.set(self.requests.get() + 1);
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |_, _| async move {
                        let mut headers = vec![Header::new("content-type", self.media)];
                        if self.gzip.is_some() {
                            headers.push(Header::new("content-encoding", "gzip"));
                        }
                        let (offering, evidence) = self.offering;
                        let mut bytes = self.chunks.concat().into_bytes();
                        let mut state = self.end;
                        let retained = self
                            .observe
                            .then(|| report.retain_prefix(self.status, &headers))
                            .flatten();
                        let mut stream = None;
                        if let Some(prefix) = retained {
                            let mut offered = 0;
                            for chunk in self.chunks.iter().take(offering) {
                                offered += chunk.len();
                                self.offers.set(self.offers.get() + 1);
                                let chunk = chunk.as_bytes();
                                if !report.chunk(self.status, &headers, chunk).await {
                                    self.refused.set(true);
                                    state = BodyState::Failed;
                                    break;
                                }
                            }
                            if evidence {
                                bytes.truncate(prefix.min(offered));
                                stream = Some(StreamEvidence {
                                    offered,
                                    limit: None,
                                });
                            }
                        }
                        let provenance = self.gzip.unwrap_or(Provenance::Wire);
                        let mut response = ResponseInput::new(
                            self.status,
                            headers,
                            bytes.into(),
                            state,
                            provenance,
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

/// A GET of `/records` under OpenAPI 3.2, with the binding's `output` when given. Its 200 is
/// one array of objects for [`JSON`], and otherwise records of objects in either sequence
/// media type.
fn request(media: &str, output: Option<Value>) -> BindingRequest {
    asked(KIND_32, "3.2.1", media, output)
}
/// The same request under `kind`, which asks for records where the kind needs that.
fn asked(kind: &str, version: &str, media: &str, output: Option<Value>) -> BindingRequest {
    let content = if media == JSON {
        json!({"application/json": {"schema": {"type": "array", "items": {"type": "object"}}}})
    } else {
        json!({
            "application/jsonl": {"itemSchema": {"type": "object"}},
            "application/json-seq": {"itemSchema": {"type": "object"}}
        })
    };
    let document = json!({
        "openapi": version,
        "info": {"title": "Records", "version": "1"},
        "servers": [{"url": "https://records.example.test"}],
        "paths": {"/records": {"get": {"responses": {"200": {"description": "records",
            "content": content}}}}}
    });
    let data = json!({"document": document.to_string()}).to_string();
    let mut binding = json!({"path": "/records", "method": "get"});
    if kind != KIND_32 {
        binding["responseRecords"] = json!(true);
    }
    if let Some(output) = output {
        binding["output"] = output;
    }
    sdk::request(kind, &data, &binding, None)
}

/// The outputs of [`request`] for the host's media through `host`, and the terminal's code.
/// The earlier kinds, asked for records, must give the same and read the host as far.
async fn call(host: &Host, output: Option<Value>) -> (Vec<String>, Result<(), String>) {
    let mut earlier = vec![];
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let host = Host {
            requests: Rc::default(),
            offers: Rc::default(),
            refused: Rc::default(),
            ..host.clone()
        };
        let request = asked(kind, version, host.media, output.clone());
        let provider = OpenApi::default().with_transport(host.clone());
        let (values, terminal) = sdk::drive(&provider, request, &["{}"]).await;
        let ended = (values, terminal.map_err(|error| error.code().to_owned()));
        earlier.push((version, ended, host.offers.get(), host.refused.get()));
    }
    let (offers, refused_before) = (host.offers.get(), host.refused.get());
    let provider = OpenApi::default().with_transport(host.clone());
    let (values, terminal) = sdk::drive(&provider, request(host.media, output), &["{}"]).await;
    let ended = (values, terminal.map_err(|error| error.code().to_owned()));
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

#[tokio::test]
async fn each_record_becomes_one_output_mapped_once() {
    // Chunk boundaries split records and separators alike.
    let media: [(&'static str, &[&'static str]); 2] = [
        (JSONL, &[r#"{"n":2}"#, "\n{\"n\"", ":5}\n"]),
        (
            "application/json-seq",
            &["\x1e{\"n\":2}\n\x1e", "{\"n\":5}", "\n"],
        ),
    ];
    let records = (texts(&[r#"{"n":2}"#, r#"{"n":5}"#]), Ok(()));
    for (media, chunks) in media {
        for observe in [false, true] {
            let host = Host::new(media, chunks, observe);
            let sums = call(&host, Some(json!("$sum(n)"))).await;
            assert_eq!(sums, (texts(&["2", "5"]), Ok(())), "{media} {observe}");
            assert_eq!(call(&host, None).await, records);
            assert_eq!(call(&host, Some(json!("$"))).await, records);
            assert_eq!(host.offers.get() > 0, observe, "{media}");
            // The members of each record, as an object spreads them.
            assert_eq!(call(&host, Some(json!({"body": "*"}))).await, records);
            // A member map shapes each record as it shapes a JSON body holding that record alone.
            let map = json!({"body": "item"});
            let mut expected = vec![];
            for record in [r#"{"n":2}"#, r#"{"n":5}"#] {
                let alone = Host::new(JSON, &[record], false);
                let (values, terminal) = call(&alone, Some(map.clone())).await;
                assert_eq!(terminal, Ok(()));
                expected.extend(values);
            }
            assert_eq!(expected[0], r#"{"item":{"n":2}}"#);
            assert_eq!(call(&host, Some(map)).await, (expected, Ok(())));
        }
    }
    // An ordinary JSON array of the same records is one whole output, and its report admits
    // nothing.
    let host = Host::new(JSON, &[r#"[{"n":2},"#, r#"{"n":5}]"#], true);
    let sum = call(&host, Some(json!("$sum(n)"))).await;
    assert_eq!(sum, (texts(&["7"]), Ok(())));
    let whole = call(&host, None).await;
    assert_eq!(whole, (texts(&[r#"[{"n":2},{"n":5}]"#]), Ok(())));
    assert_eq!(host.offers.get(), 0);
}

#[tokio::test]
async fn a_record_of_any_type_is_the_value_itself() {
    // A record that is an array stays that array, empty or nested, and is never wrapped.
    const ANY: [&str; 6] = ["[]", "[[2]]", "null", "false", r#""a""#, r#"{"a":[1]}"#];
    for observe in [false, true] {
        let host = Host::new(
            JSONL,
            &["[]\n[[2]]\nnull\n", "false\n\"a\"\n{\"a\":[1]}\n"],
            observe,
        );
        let values = (texts(&ANY), Ok(()));
        assert_eq!(call(&host, None).await, values, "{observe}");
        assert_eq!(call(&host, Some(json!("$"))).await, values, "{observe}");
        // `"*"` spreads members, which only an object has, so the first record that is no
        // object fails and the records before it stay delivered.
        let host = Host::new(JSONL, &["{\"n\":2}\n[{\"n\":5}]\n{\"n\":7}\n"], observe);
        assert_eq!(
            call(&host, Some(json!({"body": "*"}))).await,
            (texts(&[r#"{"n":2}"#]), Err(CODE_RESPONSE.into())),
            "{observe}"
        );
    }
}

#[tokio::test]
async fn an_empty_sequence_delivers_no_output() {
    for observe in [false, true] {
        let host = Host::new(JSONL, &[], observe);
        for output in [None, Some(json!("$sum(n)")), Some(json!({"body": "items"}))] {
            let result = call(&host, output).await;
            assert_eq!(result, (vec![], Ok(())), "{observe}");
        }
    }
    // An empty JSON array is still one whole output.
    let host = Host::new(JSON, &["[]"], true);
    assert_eq!(call(&host, None).await, (texts(&["[]"]), Ok(())));
    assert_eq!(host.offers.get(), 0);
}

#[tokio::test]
async fn a_late_failure_keeps_delivered_outputs_and_ends_honestly() {
    let first = texts(&[r#"{"n":2}"#]);
    for observe in [false, true] {
        // A malformed record after a delivered one.
        let host = Host::new(JSONL, &["{\"n\":2}\n", "nope\n", "{\"n\":3}\n"], observe);
        let result = call(&host, None).await;
        assert_eq!(
            result,
            (first.clone(), Err(CODE_RESPONSE.into())),
            "{observe}"
        );
        // The report asks an observing host to stop, and is offered nothing after.
        assert_eq!(host.refused.get(), observe);
        assert_eq!(host.offers.get(), if observe { 2 } else { 0 });

        // A mapping that fails on the second record.
        let host = Host::new(JSONL, &["{\"n\":2}\n", "{\"n\":5}\n"], observe);
        let failing = json!("n = 5 ? $error('five') : n");
        let result = call(&host, Some(failing)).await;
        assert_eq!(
            result,
            (texts(&["2"]), Err(CODE_RESPONSE.into())),
            "{observe}"
        );

        // A record left incomplete at the end of a complete body.
        let host = Host::new(JSONL, &["{\"n\":2}\n{\"n\":"], observe);
        let result = call(&host, None).await;
        assert_eq!(
            result,
            (first.clone(), Err(CODE_RESPONSE.into())),
            "{observe}"
        );
    }
    // A body that fails after its first record was offered: that record stays delivered,
    // the incomplete one never becomes an output, and nothing is read again.
    let host = Host::new(JSONL, &["{\"n\":2}\n{\"n\":"], true).ending(BodyState::Failed);
    let result = call(&host, Some(json!("$sum(n)"))).await;
    assert_eq!(result, (texts(&["2"]), Err(FAILED.into())));
}

/// The outputs of `request` through `host`, the terminal's code, and the status the
/// failure's diagnostic names.
async fn call_with(host: &Host, request: BindingRequest) -> (Vec<String>, Ended, Option<u16>) {
    let provider = OpenApi::default().with_transport(host.clone());
    let call = provider.invoke(request, CancellationToken::new()).unwrap();
    let control = call.control();
    let (values, terminal) = sdk::run(call, &["{}"]).await;
    let status = control
        .diagnostic()
        .and_then(|why| Some(sdk::openapi(&why).response()?.status()));
    (values, terminal.map_err(|e| e.code().to_owned()), status)
}
type Ended = Result<(), String>;

#[tokio::test]
async fn content_cut_off_delivers_the_same_ended_records_offered_or_retained() {
    let failing = || Some(json!("$sum($) = 2 ? $error('two') : $sum($)"));
    type Case = (
        &'static str,
        &'static [&'static str],
        Option<Value>,
        &'static [&'static str],
        &'static str,
    );
    let cases: [Case; 16] = [
        // Vector S32-061. The last line has no line feed, so the content was cut off in it,
        // though its octets are JSON.
        (JSONL, &["1\n2", "\n3"], None, &["1", "2"], FAILED),
        // A mapping applies to each ended record, once.
        (
            JSONL,
            &["1\n2\n3"],
            Some(json!("$sum($)")),
            &["1", "2"],
            FAILED,
        ),
        // Content cut off just after a record ended loses none, and is still a failure.
        (JSONL, &["1\n2\n"], None, &["1", "2"], FAILED),
        // An NDJSON record ends with its line feed, not with the carriage return before it.
        (NDJSON, &["1\r\n2\n3\r"], None, &["1", "2"], FAILED),
        // Vectors S153 and S32-075. A record already malformed has not ended.
        (NDJSON, &["1\n2\r", "3"], None, &["1"], FAILED),
        (JSON_SEQ, &["1", "\n"], None, &[], FAILED),
        // An RFC 7464 record ends at the next RS. Whitespace after it does not end it.
        (
            JSON_SEQ,
            &["\x1e1\n\x1e", "2\n\x1e3\n"],
            None,
            &["1", "2"],
            FAILED,
        ),
        (JSON_SEQ, &["\x1e{}\x1e[2]"], None, &["{}"], FAILED),
        (
            "application/geo+json-seq",
            &["\x1e1\n\x1e2\n"],
            None,
            &["1"],
            FAILED,
        ),
        // No record ended, or the host handed over no content at all.
        (JSONL, &["1"], None, &[], FAILED),
        (JSON_SEQ, &["\x1e1\n"], None, &[], FAILED),
        (JSONL, &[], None, &[], FAILED),
        // A record that cannot be read, or a mapping that fails, before the content is cut
        // off ends the call there, for its own reason.
        (JSONL, &["1\n", "nope\n3\n4"], None, &["1"], CODE_RESPONSE),
        (
            JSON_SEQ,
            &["\x1e1\n\x1e2\x1e3\n"],
            None,
            &["1"],
            CODE_RESPONSE,
        ),
        (JSONL, &["1\n2\n3\n4"], failing(), &["1"], CODE_RESPONSE),
        // The kind frames no parts of a mixed body.
        (
            "multipart/mixed; boundary=b",
            &["--b\r\ncontent-type: application/json\r\n\r\n1\r\n--b\r\n\r\n2"],
            None,
            &[],
            FAILED,
        ),
    ];
    for (media, chunks, output, values, code) in cases {
        for end in [BodyState::Truncated, BodyState::Failed] {
            for observe in [false, true] {
                let host = Host::new(media, chunks, observe).ending(end);
                let label = format!("{media} {chunks:?} {end:?} {observe}");
                let request = request(media, output.clone());
                let (outputs, terminal, status) = call_with(&host, request).await;
                assert_eq!(outputs, texts(values), "{label}");
                assert_eq!(terminal, Err(code.into()), "{label}");
                // A failure after records names the status they came under.
                assert!(outputs.is_empty() || status == Some(200), "{label}");
                assert_eq!(host.requests.get(), 1, "{label}");
            }
        }
    }
}

#[tokio::test]
async fn content_cut_off_delivers_nothing_outside_a_readable_final_2xx_sequence() {
    let nothing = || (vec![], Err(FAILED.to_owned()));
    let cut = |observe| Host::new(JSONL, &["1\n2\n3"], observe).ending(BodyState::Truncated);
    for observe in [false, true] {
        // A non-2xx sequence has one value, which needs all of its records.
        let mut host = cut(observe);
        host.status = 500;
        assert_eq!(call(&host, None).await, nothing(), "{observe}");
        assert_eq!(host.requests.get(), 1);
        // The earlier kinds read every response whole.
        for (kind, version) in [(KIND_31, "3.1.1"), (KIND_30, "3.0.4")] {
            let document = json!({
                "openapi": version,
                "info": {"title": "Records", "version": "1"},
                "servers": [{"url": "https://records.example.test"}],
                "paths": {"/records": {"get": {"responses": {"200": {"description": "records"}}}}}
            });
            let binding = json!({"path": "/records", "method": "get"});
            let data = sdk::source_data(&document, None);
            let host = cut(observe);
            let (values, terminal, _) =
                call_with(&host, sdk::request(kind, &data, &binding, None)).await;
            assert_eq!((values, terminal), nothing(), "{version} {observe}");
            assert_eq!((host.requests.get(), host.offers.get()), (1, 0));
        }
    }
    // Retained content still in its coding holds no records. With the coding removed it does.
    for (provenance, values) in [
        (Provenance::Wire, texts(&[])),
        (Provenance::Decoded, texts(&["1", "2"])),
    ] {
        let mut host = cut(false);
        host.gzip = Some(provenance);
        assert_eq!(call(&host, None).await, (values, Err(FAILED.into())));
    }
}

#[tokio::test]
async fn records_offered_before_the_content_is_cut_off_are_not_delivered_again() {
    // The host offers one of its chunks, then its exchange fails. Its outcome reports the
    // offer, or wrongly retains the whole content as if it had offered none.
    for evidence in [true, false] {
        let mut host = Host::new(JSONL, &["1\n2", "\n3\n4"], true).ending(BodyState::Failed);
        host.offering = (1, evidence);
        let result = call(&host, None).await;
        assert_eq!(result, (texts(&["1"]), Err(FAILED.into())), "{evidence}");
        assert_eq!((host.requests.get(), host.offers.get()), (1, 1));
    }
}

#[tokio::test]
async fn a_body_past_its_limit_delivers_the_records_within_it() {
    for observe in [false, true] {
        let host = Host::new(JSONL, &["1\n2\n", "3\n"], observe);
        let mut options = Options::default();
        options.limits.body_bytes = 5;
        let read = async |options| {
            let provider = OpenApi::new(options).unwrap().with_transport(host.clone());
            let (values, end) = sdk::drive(&provider, request(JSONL, None), &["{}"]).await;
            (values, end.map_err(|error| error.code().to_owned()))
        };
        // Content held whole stays within that limit. Content offered as it arrives has no
        // total unless the host sets one, and each record is within the limit.
        let within = (texts(&["1", "2"]), Err(FAILED.into()));
        let all = (texts(&["1", "2", "3"]), Ok(()));
        let expected = if observe { &all } else { &within };
        assert_eq!(&read(options.clone()).await, expected, "{observe}");
        options.limits.stream_bytes = 5;
        assert_eq!(read(options).await, within, "{observe}");
    }
}

#[tokio::test]
async fn cancelling_among_the_records_of_cut_off_content_ends_the_call() {
    let host = Host::new(JSONL, &["1\n2\n3"], false).ending(BodyState::Truncated);
    let provider = OpenApi::default().with_transport(host.clone());
    let token = CancellationToken::new();
    let (mut input, mut output) = provider
        .invoke(request(JSONL, None), token.clone())
        .unwrap()
        .split();
    input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
    input.close();
    let mut values = vec![];
    let terminal = loop {
        match output.next().await {
            Some(OutputEvent::Output(value)) => {
                values.push(value.text().into_owned());
                token.cancel();
            }
            Some(OutputEvent::Complete) => break Ok(()),
            Some(OutputEvent::Error(error)) => break Err(error.code().to_owned()),
            Some(_) => continue,
            None => panic!("no terminal"),
        }
    };
    // Cancelled, not the exchange failure that would have followed the second record.
    assert_eq!((values, terminal), (texts(&["1"]), Err(CANCELLED.into())));
    assert_eq!(host.requests.get(), 1);
}

/// Three records the [`Deadline`] host offers as one chunk.
const RECORDS: &str = "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n";

/// A host with a response deadline that only polling observes. It offers [`RECORDS`] as one
/// chunk and waits for their delivery until [`Self::expire`], which wakes it as a timer
/// would. Its next poll then stops waiting and ends the exchange with a failed body.
#[derive(Clone, Default)]
struct Deadline {
    expired: Rc<Cell<bool>>,
    waker: Rc<RefCell<Option<Waker>>>,
    /// Whether every record of the chunk was delivered before the host saw its deadline.
    drained: Rc<Cell<bool>>,
}
impl Deadline {
    fn expire(&self) {
        self.expired.set(true);
        if let Some(waker) = self.waker.borrow_mut().take() {
            waker.wake();
        }
    }
}
impl Transport for Deadline {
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
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |_, _| async move {
                        let headers = vec![Header::new("content-type", JSONL)];
                        let prefix = report.retain_prefix(200, &headers).expect("observed");
                        {
                            let chunk = report.chunk(200, &headers, RECORDS.as_bytes());
                            let mut offered = pin!(chunk);
                            let mut drained = false;
                            poll_fn(|cx| {
                                if !drained && offered.as_mut().poll(cx).is_ready() {
                                    drained = true;
                                    self.drained.set(true);
                                }
                                if self.expired.get() {
                                    return Poll::Ready(());
                                }
                                *self.waker.borrow_mut() = Some(cx.waker().clone());
                                Poll::Pending
                            })
                            .await;
                        }
                        let mut bytes = RECORDS.as_bytes().to_vec();
                        bytes.truncate(prefix);
                        let mut response = ResponseInput::new(
                            200,
                            headers,
                            bytes.into(),
                            BodyState::Failed,
                            Provenance::Wire,
                        );
                        response.stream = Some(StreamEvidence {
                            offered: RECORDS.len(),
                            limit: None,
                        });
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

#[tokio::test]
async fn a_host_deadline_while_records_wait_for_the_caller_ends_the_sequence() {
    let host = Deadline::default();
    let provider = OpenApi::default().with_transport(host.clone());
    let call = provider
        .invoke(request(JSONL, None), CancellationToken::new())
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
                // The deadline passes while the caller holds the first record, with two
                // more of the offered chunk still owed to it.
                if values.len() == 1 {
                    host.expire();
                }
            }
            Some(OutputEvent::Complete) => break Ok(()),
            Some(OutputEvent::Error(error)) => break Err(error.code().to_owned()),
            Some(_) => continue,
            None => panic!("no terminal"),
        }
    };
    // The host saw its deadline before the chunk was drained, and its failure ends the call:
    // the record already delivered stays, and no record of the chunk follows it.
    assert!(
        !host.drained.get(),
        "the host was not polled until the chunk drained"
    );
    assert_eq!(
        (values, terminal),
        (texts(&[r#"{"n":1}"#]), Err(FAILED.into()))
    );
    // The failure is the host's own, reported with the status the records came under, not an
    // outcome that disagrees with what was offered.
    let why = control.diagnostic().expect("the late failure's diagnostic");
    assert!(
        !why.to_string()
            .contains("does not match the response content"),
        "{why}"
    );
    assert_eq!(sdk::openapi(&why).response().unwrap().status(), 200);
}
