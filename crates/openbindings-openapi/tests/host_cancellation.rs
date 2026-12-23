//! A host may cancel an exchange itself, at a deadline it keeps for example, while it holds
//! the complete response. The call ends on that response and sends nothing more. Every
//! other exchange a host cancelled, and every call its caller cancelled, ends with
//! `ERR_CANCELLED`. The host here is synthetic; nothing touches the network.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings_invocation::CancellationToken;
use openbindings_openapi::{
    Cancellation, Header, KIND_31, KIND_32, OpenApi, Outcome, Transport, TransportReport,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        StreamEvidence, TransportResult, UploadState,
    },
};
use serde_json_compat::json;
use std::{cell::Cell, pin::Pin, rc::Rc, sync::Arc};

const ORIGIN: &str = "https://host.example.test";
const CANCELLED: &str = "ERR_CANCELLED";
const STATUS: &str = "openbindings.openapi.status";
const EVENT: &str = "data: a\n\n";

/// Who cancels while the host holds its response.
#[derive(Clone, Copy, Debug, PartialEq)]
enum By {
    Nobody,
    Host,
    Caller,
}
/// The first response. Any later request gets a 200.
#[derive(Clone, Copy)]
struct Answer {
    status: u16,
    header: (&'static str, &'static str),
    body: &'static str,
    state: BodyState,
}
fn answer(status: u16, header: (&'static str, &'static str), body: &'static str) -> Answer {
    Answer {
        status,
        header,
        body,
        state: BodyState::Complete,
    }
}
const JSON: (&str, &str) = ("content-type", "application/json");
const EVENTS: (&str, &str) = ("content-type", "text/event-stream");

struct Host {
    answer: Answer,
    by: By,
    caller: CancellationToken,
    sent: Rc<Cell<usize>>,
}
impl Transport for Host {
    type Execution<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;
    fn execute(&self, request: PreparedRequest, token: Cancellation) -> Self::Execution<'_> {
        self.execute_with_report(request, token, TransportReport::default())
    }
    fn execute_with_report(
        &self,
        request: PreparedRequest,
        token: Cancellation,
        mut report: TransportReport,
    ) -> Self::Execution<'_> {
        Box::pin(async move {
            let host = HostCapabilities::programmable();
            let respond = |_, token: Cancellation| async move {
                self.sent.set(self.sent.get() + 1);
                let answer = match self.sent.get() {
                    1 => self.answer,
                    _ => answer(200, JSON, "\"second\""),
                };
                let headers = vec![Header::new(answer.header.0, answer.header.1)];
                let mut stream = None;
                if report.retain_prefix(answer.status, &headers).is_some() {
                    let bytes = answer.body.as_bytes();
                    assert!(report.chunk(answer.status, &headers, bytes).await);
                    stream = Some(StreamEvidence {
                        offered: bytes.len(),
                        limit: None,
                    });
                }
                match self.by {
                    By::Nobody => {}
                    By::Host => token.cancel(),
                    By::Caller => self.caller.cancel(),
                }
                let mut response = ResponseInput::new(
                    answer.status,
                    headers,
                    Arc::from(answer.body.as_bytes()),
                    answer.state,
                    Provenance::Wire,
                );
                response.header_delivery = HeaderDelivery::Complete;
                response.stream = stream;
                TransportResult {
                    response: Some(response),
                    upload: UploadState::Incomplete,
                    error_detail: None,
                }
            };
            request.invoke(token, &host, respond).await
        })
    }
}

/// The outputs, the terminal's code and the number of requests sent.
async fn call(answer: Answer, by: By) -> (Vec<String>, Result<(), String>, usize) {
    let events = answer.header == EVENTS;
    let (kind, version, media) = if events {
        (KIND_32, "3.2.1", EVENTS.1)
    } else {
        (KIND_31, "3.1.2", JSON.1)
    };
    let document = json!({
        "openapi": version,
        "info": {"title": "Host cancellation", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}},
        "paths": {"/": {"get": {"security": [{"Token": []}],
            "responses": {"200": {"description": "ok", "content": {media: {}}}}}}}
    });
    let context = json!({"credentials": {ORIGIN: {"Token": "fixture-token"}}});
    let request = sdk::request(
        kind,
        &json!({"document": document.to_string()}).to_string(),
        &json!({"path": "/", "method": "get"}),
        Some(&context),
    );
    let caller = CancellationToken::new();
    let sent = Rc::new(Cell::new(0));
    let provider = OpenApi::default().with_transport(Host {
        answer,
        by,
        caller: caller.clone(),
        sent: sent.clone(),
    });
    let (values, terminal) = sdk::drive_with(&provider, request, &["{}"], caller).await;
    let terminal = terminal.map_err(|error| error.code().to_owned());
    (values, terminal, sent.get())
}

#[tokio::test]
async fn a_complete_response_ends_the_call_its_host_cancelled() {
    for (status, body, values, terminal) in [
        (200, "\"kept\"", vec!["\"kept\""], Ok(())),
        (404, "\"none\"", vec![], Err(STATUS)),
        (503, "\"busy\"", vec![], Err(STATUS)),
    ] {
        for by in [By::Nobody, By::Host] {
            let seen = call(answer(status, JSON, body), by).await;
            let values: Vec<String> = values.iter().map(ToString::to_string).collect();
            let expected = (values, terminal.map_err(str::to_owned), 1);
            assert_eq!(seen, expected, "{status} {by:?}");
        }
    }
}

#[tokio::test]
async fn a_whole_event_stream_ends_the_call_its_host_cancelled() {
    let control = call(answer(200, EVENTS, EVENT), By::Nobody).await;
    assert_eq!((control.0.len(), &control.1, control.2), (1, &Ok(()), 1));
    assert_eq!(call(answer(200, EVENTS, EVENT), By::Host).await, control);
}

#[tokio::test]
async fn a_call_its_host_cancelled_sends_nothing_more() {
    // Control: each response leads to another request, or asks the caller for one.
    let redirect = answer(307, ("location", "/"), "");
    let control = call(redirect, By::Nobody).await;
    assert_eq!(control, (vec!["\"second\"".to_owned()], Ok(()), 2));
    let challenge = answer(401, ("www-authenticate", "Bearer"), "");
    let control = call(challenge, By::Nobody).await;
    assert_eq!(control, (vec![], Err("CONTEXT_REQUIRED".into()), 1));

    for answer in [redirect, challenge] {
        let seen = call(answer, By::Host).await;
        assert_eq!(seen, (vec![], Err(CANCELLED.into()), 1));
    }
}

#[tokio::test]
async fn a_response_cut_short_by_its_host_is_a_cancelled_call() {
    for state in [BodyState::Failed, BodyState::Truncated] {
        for (header, body, delivered) in [(JSON, "\"kept\"", 0), (EVENTS, EVENT, 1)] {
            let cut = Answer {
                state,
                ..answer(200, header, body)
            };
            let (values, terminal, sent) = call(cut, By::Host).await;
            // An event the call already delivered stays delivered.
            assert_eq!(values.len(), delivered, "{state:?} {}", header.1);
            assert_eq!((terminal, sent), (Err(CANCELLED.into()), 1));
        }
    }
}

#[tokio::test]
async fn the_callers_cancellation_outranks_a_complete_response() {
    for header in [JSON, EVENTS] {
        let body = if header == EVENTS { EVENT } else { "\"kept\"" };
        let (_, terminal, sent) = call(answer(200, header, body), By::Caller).await;
        assert_eq!((terminal, sent), (Err(CANCELLED.into()), 1), "{}", header.1);
    }
    let (values, ..) = call(answer(200, JSON, "\"kept\""), By::Caller).await;
    assert!(values.is_empty());
}
