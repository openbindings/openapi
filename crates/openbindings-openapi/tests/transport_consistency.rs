//! A custom transport that contradicts itself: under the 3.2 kind it admits a 200 JSON
//! sequence through its `TransportReport`, perhaps offers records, and then completes with
//! an outcome that disagrees: a redirect, a 401, no dispatch, or no response.
//!
//! Such a transport breaks its contract ("honest client outcome evidence", `Transport`), so
//! the kinds promise nothing for it. These tests record what the adapter does with the
//! evidence it holds anyway: admission follows a 2xx's complete header section, so it is
//! proof that a request was sent and answered, whether or not any output followed. The call
//! must not send it again, ask for credentials, or claim that nothing was sent.
//!
//! Positive controls show that only an outcome contradicting an admitted response is
//! stopped. An outcome under the admitted status, with or without content taken and
//! complete or failed, keeps the outcome it had, as do a redirect the report was asked
//! about but did not admit and a kind whose report admits nothing. Every host here is
//! synthetic; nothing touches the network.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvokerExt, BindingRequest, CancellationToken, OutputEvent};
use openbindings_openapi::{
    Cancellation, Header, KIND_30, KIND_31, KIND_32, OpenApi, Outcome, Transport, TransportReport,
    diagnostics,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        StreamEvidence, TransportResult, UploadState,
    },
};
use serde_json_compat::{Value, json};
use std::{
    cell::RefCell,
    collections::VecDeque,
    pin::{Pin, pin},
    rc::Rc,
    sync::Arc,
    task::{Context, Poll, Waker},
};

const ORIGIN: &str = "https://records.example.test";
const JSONL: &str = "application/jsonl";
const FAILED: &str = "ERR_EXECUTION_FAILED";
const REFUSED: &str = "ERR_REFUSED";
const CHALLENGE: &str = "CONTEXT_REQUIRED";
/// The record a contradicting host offers before its outcome, and the output it becomes.
const FIRST: &str = "{\"n\":1}\n";
const DELIVERED: &str = r#"[{"n":1}]"#;
const RECORDS: &str = "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n";
const MISMATCH: &str = "does not match the response content it offered";

fn jsonl() -> Vec<Header> {
    vec![Header::new("content-type", JSONL)]
}

/// How a scripted request ends.
enum End {
    /// A response with its content retained whole, complete or failed as `state` says.
    Response {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: &'static str,
        state: BodyState,
    },
    /// `Outcome::not_dispatched`, the host's claim that nothing was sent.
    NotDispatched,
    /// A dispatched request with no response: the connection closed before one arrived.
    NoResponse,
}
fn records(body: &'static str) -> End {
    End::Response {
        status: 200,
        headers: vec![("content-type", JSONL)],
        body,
        state: BodyState::Complete,
    }
}
fn redirect(status: u16) -> End {
    End::Response {
        status,
        headers: vec![("location", "/records")],
        body: "",
        state: BodyState::Complete,
    }
}
fn unauthorized() -> End {
    End::Response {
        status: 401,
        headers: vec![("www-authenticate", "Bearer")],
        body: "",
        state: BodyState::Complete,
    }
}

/// One request's script: the status and headers the report is asked to admit, if it is
/// asked at all, the chunks then offered under them, and the end.
struct Step {
    admit: Option<(u16, Vec<(&'static str, &'static str)>)>,
    offer: &'static [&'static str],
    end: End,
}
fn plain(end: End) -> Step {
    Step {
        admit: None,
        offer: &[],
        end,
    }
}
/// Ask for a 200 JSON sequence to be admitted and offer it `offer`, whatever `end` says.
fn after(offer: &'static [&'static str], end: End) -> Step {
    Step {
        admit: Some((200, vec![("content-type", JSONL)])),
        offer,
        end,
    }
}
fn after_record(end: End) -> Step {
    after(&[FIRST], end)
}

/// A host that answers each request from its script and records what it saw: every entry
/// into the transport, whether each `retain_prefix` admitted, each `chunk` answer, and a
/// clone of every report it was handed. When it completes with the status its report
/// admitted, it reports the chunks it offered as stream evidence, as an honest host would.
#[derive(Clone, Default)]
struct Host {
    script: Rc<RefCell<VecDeque<Step>>>,
    entered: Rc<RefCell<Vec<String>>>,
    admitted: Rc<RefCell<Vec<bool>>>,
    acknowledged: Rc<RefCell<Vec<bool>>>,
    kept: Rc<RefCell<Vec<TransportReport>>>,
}
impl Host {
    fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        let host = Self::default();
        host.script.borrow_mut().extend(steps);
        host
    }
    /// Ask the report to admit `admit` and offer it `chunks`. The admitted status and the
    /// bytes offered, if the report admitted.
    async fn offer(
        &self,
        report: &mut TransportReport,
        admit: Option<(u16, Vec<(&'static str, &'static str)>)>,
        chunks: &[&str],
    ) -> Option<(u16, usize)> {
        let (status, headers) = admit?;
        let headers: Vec<Header> = headers.iter().map(|(n, v)| Header::new(*n, *v)).collect();
        let admitted = report.retain_prefix(status, &headers).is_some();
        self.admitted.borrow_mut().push(admitted);
        let mut offered = 0;
        for chunk in chunks {
            offered += chunk.len();
            let acknowledged = report.chunk(status, &headers, chunk.as_bytes()).await;
            self.acknowledged.borrow_mut().push(acknowledged);
        }
        admitted.then_some((status, offered))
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
        self.entered.borrow_mut().push(request.target().to_owned());
        self.kept.borrow_mut().push(report.clone());
        let Step { admit, offer, end } = self
            .script
            .borrow_mut()
            .pop_front()
            .expect("a scripted step for every request");
        Box::pin(async move {
            match end {
                End::NotDispatched => {
                    self.offer(&mut report, admit, offer).await;
                    Outcome::not_dispatched(
                        diagnostics::HostRefusal::Unavailable.into(),
                        false,
                        None,
                    )
                }
                End::NoResponse => {
                    request
                        .invoke(
                            cancellation,
                            &HostCapabilities::programmable(),
                            move |_, _| async move {
                                self.offer(&mut report, admit, offer).await;
                                TransportResult {
                                    response: None,
                                    upload: UploadState::Complete,
                                    error_detail: Some(
                                        "connection closed before a response was received".into(),
                                    ),
                                }
                            },
                        )
                        .await
                }
                End::Response {
                    status,
                    headers,
                    body,
                    state,
                } => {
                    request
                        .invoke(
                            cancellation,
                            &HostCapabilities::programmable(),
                            move |_, _| async move {
                                let taken = self.offer(&mut report, admit, offer).await;
                                let headers =
                                    headers.iter().map(|(n, v)| Header::new(*n, *v)).collect();
                                let mut response = ResponseInput::new(
                                    status,
                                    headers,
                                    Arc::from(body.as_bytes()),
                                    state,
                                    Provenance::Wire,
                                );
                                response.header_delivery = HeaderDelivery::Complete;
                                if let Some((admitted, offered)) = taken
                                    && admitted == status
                                    && !offer.is_empty()
                                {
                                    response.stream = Some(StreamEvidence {
                                        offered,
                                        limit: None,
                                    });
                                }
                                TransportResult {
                                    response: Some(response),
                                    upload: UploadState::Complete,
                                    error_detail: None,
                                }
                            },
                        )
                        .await
                }
            }
        })
    }
}

/// `/records` takes no credentials under GET and POST; `/secured` needs a bearer token.
/// Each 200 is a JSON sequence of objects.
fn document(version: &str) -> Value {
    let media = if version.starts_with("3.2") {
        json!({"itemSchema": {"type": "object"}})
    } else {
        json!({})
    };
    let operation = |security: Value| {
        json!({"security": security, "responses": {"200": {"description": "records",
            "content": {JSONL: media.clone()}}}})
    };
    json!({
        "openapi": version,
        "info": {"title": "Contradictions", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}},
        "paths": {
            "/records": {"get": operation(json!([])), "post": operation(json!([]))},
            "/secured": {"get": operation(json!([{"Token": []}]))}
        }
    })
}
fn request(kind: &str, path: &str, method: &str) -> BindingRequest {
    mapped(kind, path, method, None)
}
/// The same, with the binding's `output` when given.
fn mapped(kind: &str, path: &str, method: &str, output: Option<&str>) -> BindingRequest {
    let version = match kind {
        KIND_32 => "3.2.1",
        KIND_31 => "3.1.2",
        _ => "3.0.4",
    };
    let data = json!({"document": document(version).to_string()}).to_string();
    let mut binding = json!({"path": path, "method": method});
    if let Some(output) = output {
        binding["output"] = json!(output);
    }
    let context =
        (path == "/secured").then(|| json!({"credentials": {ORIGIN: {"Token": "fixture-token"}}}));
    sdk::request(kind, &data, &binding, context.as_ref())
}

/// What the caller and the host saw of one call.
struct Observed {
    values: Vec<String>,
    terminal: Result<(), String>,
    why: Option<sdk::Diagnostic>,
    entered: Vec<String>,
}
async fn call(host: &Host, request: BindingRequest) -> Observed {
    let before = host.entered.borrow().len();
    let provider = OpenApi::default().with_transport(host.clone());
    let call = provider
        .invoke(request, CancellationToken::new())
        .expect("admitted request");
    let control = call.control();
    let (values, terminal) = sdk::run(call, &["{}"]).await;
    Observed {
        values,
        terminal: terminal.map_err(|error| error.code().to_owned()),
        why: control.diagnostic(),
        entered: host.entered.borrow()[before..].to_vec(),
    }
}

#[tokio::test]
async fn a_401_after_a_delivered_record_fails_without_a_challenge_or_another_request() {
    // Control: the same 401 with nothing offered asks for credentials again.
    let host = Host::new([plain(unauthorized())]);
    let control = call(&host, request(KIND_32, "/secured", "get")).await;
    assert_eq!(control.terminal, Err(CHALLENGE.into()));
    assert!(control.values.is_empty());

    let host = Host::new([after_record(unauthorized())]);
    let seen = call(&host, request(KIND_32, "/secured", "get")).await;
    assert_eq!(*host.admitted.borrow(), [true]);
    assert_eq!(*host.acknowledged.borrow(), [true]);
    // The delivered record stays delivered, nothing is sent again, and the call fails
    // rather than asking for credentials it has already had answered.
    assert_eq!(seen.entered.len(), 1, "no replay: {:?}", seen.entered);
    assert_eq!(seen.values, [DELIVERED]);
    assert_eq!(seen.terminal, Err(FAILED.into()));
    // The evidence is kept: the mismatch is named, with the status the outcome claimed.
    let why = sdk::openapi(seen.why.as_ref().expect("a diagnostic"));
    assert!(why.to_string().contains(MISMATCH), "{why}");
    assert_eq!(why.response().expect("response facts").status(), 401);
}

#[tokio::test]
async fn a_redirect_after_a_delivered_record_sends_nothing_again() {
    // Control: an uncontradicted redirect is followed, so this host can follow one.
    let host = Host::new([plain(redirect(302)), plain(records("{\"n\":2}\n"))]);
    let control = call(&host, request(KIND_32, "/records", "get")).await;
    assert_eq!(control.entered.len(), 2);
    assert_eq!(
        (control.values, control.terminal),
        (vec![r#"[{"n":2}]"#.to_owned()], Ok(()))
    );

    // Once a record of a 200 was delivered, a 3xx outcome cannot be the response that
    // record came from. Following it would send the request again, to the same target here,
    // and under 307 with the unsafe method.
    for (method, status) in [("get", 302), ("post", 307)] {
        let host = Host::new([
            after_record(redirect(status)),
            plain(records("{\"n\":2}\n")),
        ]);
        let seen = call(&host, request(KIND_32, "/records", method)).await;
        assert_eq!(*host.acknowledged.borrow(), [true], "{method} {status}");
        assert_eq!(
            seen.entered.len(),
            1,
            "no replay after an observed response prefix: {method} {status} entered {:?}, \
             outputs {:?}, terminal {:?}",
            seen.entered,
            seen.values,
            seen.terminal
        );
        assert_eq!(seen.values.first().map(String::as_str), Some(DELIVERED));
        assert!(
            matches!(&seen.terminal, Err(code) if code != REFUSED && code != CHALLENGE),
            "{method} {status}: {:?}",
            seen.terminal
        );
    }
}

#[tokio::test]
async fn a_claim_of_no_dispatch_after_a_delivered_record_is_no_refusal() {
    // Control: an uncontradicted claim before any response refuses the call.
    let host = Host::new([plain(End::NotDispatched)]);
    let control = call(&host, request(KIND_32, "/records", "get")).await;
    assert_eq!(control.terminal, Err(REFUSED.into()));
    assert!(control.values.is_empty());
    let why = sdk::openapi(control.why.as_ref().expect("a diagnostic"));
    assert_eq!(why.refusal().map(|r| r.code()), Some("transport-refused"));

    // A delivered record shows a request was sent and answered. `ERR_REFUSED` would tell
    // the caller that nothing was sent, which it already knows to be false.
    let host = Host::new([after_record(End::NotDispatched)]);
    let seen = call(&host, request(KIND_32, "/records", "get")).await;
    assert_eq!(*host.acknowledged.borrow(), [true]);
    assert_eq!(seen.entered.len(), 1, "no replay: {:?}", seen.entered);
    assert_eq!(seen.values, [DELIVERED]);
    assert_ne!(
        seen.terminal,
        Err(REFUSED.into()),
        "a refusal after a delivered output claims nothing was sent"
    );
    if let Some(why) = &seen.why {
        let why = sdk::openapi(why);
        assert!(
            why.refusal().is_none(),
            "a refusal diagnostic after a delivered output: {why}"
        );
    }
}

#[tokio::test]
async fn a_missing_response_after_delivered_records_is_no_advice_to_send_again() {
    // Control: the same failure before any response leaves a GET safe to send again.
    let host = Host::new([plain(End::NoResponse)]);
    let control = call(&host, request(KIND_32, "/records", "get")).await;
    assert_eq!(control.terminal, Err(FAILED.into()));
    assert!(control.values.is_empty());
    let why = sdk::openapi(control.why.as_ref().expect("a diagnostic")).to_string();
    assert!(why.contains("You may send the request again"), "{why}");

    // Delivered records came from a response, so "no response" cannot be the outcome.
    let host = Host::new([after(&[FIRST, "{\"n\":2}\n"], End::NoResponse)]);
    let seen = call(&host, request(KIND_32, "/records", "get")).await;
    assert_eq!(*host.acknowledged.borrow(), [true, true]);
    assert_eq!(seen.entered.len(), 1, "no replay: {:?}", seen.entered);
    assert_eq!(seen.values, [DELIVERED, r#"[{"n":2}]"#]);
    assert_eq!(seen.terminal, Err(FAILED.into()));
    let why = sdk::openapi(seen.why.as_ref().expect("a diagnostic")).to_string();
    assert!(why.contains(MISMATCH), "{why}");
    assert!(!why.contains("You may send"), "{why}");
    assert!(!why.contains("before a response was received"), "{why}");
}

#[tokio::test]
async fn an_admission_with_no_output_still_outranks_a_contradicting_outcome() {
    // Admission alone shows the request was answered: with no chunk offered, or with records
    // the binding's `output` leaves undefined, no output precedes the outcome, and each
    // contradiction fails the same way.
    let cases: [(&[&str], _); 2] = [(&[], None), (&[FIRST], Some("missing"))];
    for (offer, output) in cases {
        for (path, method, end) in [
            ("/records", "get", redirect(302)),
            ("/records", "post", redirect(307)),
            ("/secured", "get", unauthorized()),
            ("/records", "get", End::NotDispatched),
            ("/records", "get", End::NoResponse),
        ] {
            let case = format!("{method} {path}, {} offered, {output:?}", offer.len());
            let host = Host::new([after(offer, end), plain(records(RECORDS))]);
            let seen = call(&host, mapped(KIND_32, path, method, output)).await;
            assert_eq!(*host.admitted.borrow(), [true], "{case}");
            assert_eq!(seen.entered.len(), 1, "no replay: {case}");
            assert!(seen.values.is_empty(), "{case}");
            assert_eq!(seen.terminal, Err(FAILED.into()), "{case}");
            let why = sdk::openapi(seen.why.as_ref().expect("a diagnostic"));
            assert!(why.to_string().contains(MISMATCH), "{case}: {why}");
            assert!(why.refusal().is_none(), "{case}: {why}");
        }
    }
}

#[tokio::test]
async fn under_the_3_1_kind_the_report_admits_nothing_so_no_output_precedes_the_outcome() {
    // The report is armed only for a 3.2 call: here the offer is not admitted, its chunk is
    // acknowledged unread, and the 401 is the first request's only answer.
    let host = Host::new([after_record(unauthorized())]);
    let seen = call(&host, request(KIND_31, "/secured", "get")).await;
    assert_eq!(*host.admitted.borrow(), [false]);
    assert_eq!(*host.acknowledged.borrow(), [true]);
    assert!(seen.values.is_empty());
    assert_eq!(seen.terminal, Err(CHALLENGE.into()));
    assert_eq!(seen.entered.len(), 1);
}

#[tokio::test]
async fn an_admission_with_no_content_taken_reads_the_retained_response() {
    // Control: the host asks to observe, offers nothing, and retains the whole content.
    let host = Host::new([after(&[], records(RECORDS))]);
    let seen = call(&host, request(KIND_32, "/records", "get")).await;
    let expected: Vec<String> = (1..=3).map(|n| format!(r#"[{{"n":{n}}}]"#)).collect();
    assert_eq!((seen.values, seen.terminal), (expected, Ok(())));
    assert!(seen.why.is_none(), "{:?}", seen.why);
    assert_eq!(seen.entered.len(), 1);
}

#[tokio::test]
async fn a_late_failure_under_the_admitted_status_stays_an_exchange_failure() {
    // Control: after a record taken, or after the admission alone with nothing offered.
    let cases: [(&[&str], &str, &[&str]); 2] = [(&[FIRST], FIRST, &[DELIVERED]), (&[], "", &[])];
    for (offer, body, expected) in cases {
        let failed = End::Response {
            status: 200,
            headers: vec![("content-type", JSONL)],
            body,
            state: BodyState::Failed,
        };
        let host = Host::new([after(offer, failed)]);
        let seen = call(&host, request(KIND_32, "/records", "get")).await;
        assert_eq!(*host.acknowledged.borrow(), vec![true; offer.len()]);
        assert_eq!(seen.values, expected);
        assert_eq!(seen.terminal, Err(FAILED.into()));
        assert!(
            seen.why
                .as_ref()
                .is_none_or(|why| !sdk::openapi(why).to_string().contains(MISMATCH))
        );
        assert_eq!(seen.entered.len(), 1);
    }
}

#[tokio::test]
async fn a_redirect_the_report_did_not_admit_is_followed_under_every_kind() {
    // Control: the report is asked about the 3xx itself and offered its chunk. No kind admits
    // a 3xx, and an earlier kind's report admits nothing, so the chunk is acknowledged unread
    // and the 3xx is the first request's only answer.
    for kind in [KIND_32, KIND_31, KIND_30] {
        let host = Host::new([
            Step {
                admit: Some((302, vec![("location", "/records")])),
                offer: &[FIRST],
                end: redirect(302),
            },
            plain(End::Response {
                status: 204,
                headers: vec![],
                body: "",
                state: BodyState::Complete,
            }),
        ]);
        let seen = call(&host, request(kind, "/records", "get")).await;
        assert_eq!(*host.acknowledged.borrow(), [true], "{kind}");
        assert_eq!((seen.values, seen.terminal), (vec![], Ok(())), "{kind}");
        assert!(seen.why.is_none(), "{kind}: {:?}", seen.why);
        assert_eq!(seen.entered.len(), 2, "{kind}");
    }
}

#[tokio::test]
async fn a_kept_report_cannot_change_a_completed_call_or_the_next_one() {
    let host = Host::new([plain(records(RECORDS)), plain(records(RECORDS))]);
    let expected: Vec<String> = (1..=3).map(|n| format!(r#"[{{"n":{n}}}]"#)).collect();
    let first = call(&host, request(KIND_32, "/records", "get")).await;
    assert_eq!((&first.values, &first.terminal), (&expected, &Ok(())));
    {
        // Every claim a clone of the finished call's report can make, after its terminal.
        let mut stale = host.kept.borrow()[0].clone();
        stale.invalid_content_coding();
        let headers = jsonl();
        let _ = stale.retain_prefix(200, &headers);
        let late = pin!(stale.chunk(200, &headers, b"{\"n\":99}\n"));
        // The ended call reads nothing more, and says so at once rather than leaving a
        // host waiting.
        assert_eq!(
            late.poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(false)
        );
    }
    // Each request gets a fresh report: the stale claims reach no later call.
    let second = call(&host, request(KIND_32, "/records", "get")).await;
    assert_eq!((&second.values, &second.terminal), (&expected, &Ok(())));
    assert!(second.why.is_none());
    assert_eq!(host.entered.borrow().len(), 2);
}

#[tokio::test]
async fn a_kept_report_cannot_change_records_read_after_the_outcome() {
    // The host retains the content whole and completes; at the caller's first output, while
    // the remaining records are still read from the outcome, a kept clone claims an invalid
    // coding, asks to observe the response and offers a record of its own.
    let host = Host::new([plain(records(RECORDS))]);
    let provider = OpenApi::default().with_transport(host.clone());
    let (values, terminal, late) = {
        let call = provider
            .invoke(
                request(KIND_32, "/records", "get"),
                CancellationToken::new(),
            )
            .expect("admitted request");
        let (mut input, mut output) = call.split();
        input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
        input.close();
        let mut late: Option<Pin<Box<dyn Future<Output = bool>>>> = None;
        let mut values = vec![];
        let terminal = loop {
            match output.next().await {
                Some(OutputEvent::Output(value)) => {
                    values.push(value.text().into_owned());
                    if late.is_none() {
                        let mut stale = host.kept.borrow()[0].clone();
                        stale.invalid_content_coding();
                        let mut chunk = Box::pin(async move {
                            let headers = jsonl();
                            let _ = stale.retain_prefix(200, &headers);
                            stale.chunk(200, &headers, b"{\"n\":99}\n").await
                        });
                        let _ = chunk.as_mut().poll(&mut Context::from_waker(Waker::noop()));
                        late = Some(chunk);
                    }
                }
                Some(OutputEvent::Complete) => break Ok(()),
                Some(OutputEvent::Error(error)) => break Err(error.code().to_owned()),
                Some(_) => continue,
                None => panic!("no terminal"),
            }
        };
        (values, terminal, late.expect("a first output"))
    };
    let expected: Vec<String> = (1..=3).map(|n| format!(r#"[{{"n":{n}}}]"#)).collect();
    assert_eq!((values, terminal), (expected, Ok(())));
    assert_eq!(host.entered.borrow().len(), 1);
    // With the call dropped, the late offer is refused rather than left waiting.
    let mut late = late;
    assert_eq!(
        late.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(false)
    );
}
