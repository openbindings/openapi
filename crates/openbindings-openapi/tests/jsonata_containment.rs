//! A hostile expression in a binding's `input`, `output` or `failure` ends its own call with
//! the reason the evaluator gave, and a call cancelled while its expression runs ends as
//! cancelled. The next call on the same provider answers with exact numbers after either.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::{BindingInvokerExt, CancellationToken, InvocationError};
use openbindings_jsonata::{Error, evaluate};
use openbindings_openapi::{KIND_31, OpenApi, Transport};
use serde_json_compat::{Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

/// Each member that takes an expression, with the status that reaches it.
const MEMBERS: [(&str, u16); 3] = [("input", 200), ("output", 200), ("failure", 429)];
/// What each expression reads, and what an ordinary one makes of it.
const VALUE: &str = r#"{"id":9007199254740993,"rate":0.1234567890123456789}"#;
/// Runs until a limit stops it.
const ENDLESS: &str = "($f := function($n){$f($n + 1)}; $f(0))";

fn source() -> String {
    let content = json!({"application/json": {}});
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Containment", "version": "1"},
        "servers": [{"url": "https://containment.example.test"}],
        "paths": {"/items": {"post": {
            "requestBody": {"content": content},
            "responses": {"200": {"description": "ok", "content": content}}
        }}}
    });
    sdk::source_data(&document, None)
}

/// The binding whose `member` is `expression`.
fn binding(member: &str, expression: &str) -> Value {
    let mut data = json!({"path": "/items", "method": "post"});
    data[member] = json!(expression);
    data
}

type Answering = Box<dyn FnOnce()>;

/// A host that keeps each request body and answers [`VALUE`] with the status set.
#[derive(Clone, Default)]
struct Host {
    status: Rc<Cell<u16>>,
    sent: Rc<RefCell<Vec<String>>>,
    /// What to do as the answer leaves.
    answering: Rc<RefCell<Option<Answering>>>,
}
impl Host {
    fn provider(&self) -> OpenApi<impl Transport + use<>> {
        let host = self.clone();
        OpenApi::default().with_transport(move |request: PreparedRequest, cancel: Cancellation| {
            let host = host.clone();
            async move {
                let capabilities = HostCapabilities::programmable();
                request
                    .invoke(cancel, &capabilities, move |wire, _| async move {
                        let body = wire.body().map(|b| b.to_vec()).unwrap_or_default();
                        host.sent
                            .borrow_mut()
                            .push(String::from_utf8(body).unwrap());
                        let headers = vec![Header::new("Content-Type", "application/json")];
                        let mut response = ResponseInput::new(
                            host.status.get(),
                            headers,
                            VALUE.as_bytes().into(),
                            BodyState::Complete,
                            Provenance::Wire,
                        );
                        response.header_delivery = HeaderDelivery::Complete;
                        if let Some(answering) = host.answering.take() {
                            answering();
                        }
                        TransportResult {
                            response: Some(response),
                            upload: UploadState::Complete,
                            error_detail: None,
                        }
                    })
                    .await
            }
        })
    }
}

/// What a call emitted, its terminal, its reason code, and the bodies it sent.
struct Called {
    values: Vec<String>,
    terminal: Result<(), InvocationError>,
    reason: Option<String>,
    sent: Vec<String>,
}

async fn call<T: Transport>(
    provider: &OpenApi<T>,
    host: &Host,
    (member, status): (&str, u16),
    expression: &str,
    token: CancellationToken,
) -> Called {
    host.status.set(status);
    let request = sdk::request(KIND_31, &source(), &binding(member, expression), None);
    // Only an `input` expression reads the input. Without one the native request is empty.
    let input = if member == "input" { VALUE } else { "{}" };
    let call = provider.invoke(request, token).unwrap();
    let control = call.control();
    let (values, terminal) = sdk::run(call, &[input]).await;
    let why = control.diagnostic();
    let reason = why.as_ref().map(sdk::openapi).and_then(|why| {
        let refused = why.refusal().map(|refusal| refusal.code());
        refused.or_else(|| why.response_reason().map(|reason| reason.code()))
    });
    Called {
        values,
        terminal,
        reason: reason.map(str::to_owned),
        sent: host.sent.take(),
    }
}

/// An ordinary call at `member` copies both numbers exactly.
async fn answers<T: Transport>(provider: &OpenApi<T>, host: &Host, at: (&str, u16), after: &str) {
    let copy = r#"{"id": id, "rate": rate}"#;
    let expression = if at.0 == "input" {
        format!(r#"{{"body": {copy}}}"#)
    } else {
        copy.to_owned()
    };
    let called = call(provider, host, at, &expression, CancellationToken::new()).await;
    assert!(called.terminal.is_ok(), "{at:?} after {after}");
    assert_eq!(called.values, [VALUE], "{at:?} after {after}");
    let sent = if at.0 == "input" { VALUE } else { "" };
    assert_eq!(called.sent, [sent], "{at:?} after {after}");
}

#[tokio::test]
async fn a_hostile_expression_ends_its_own_call_with_the_evaluators_reason() {
    let host = Host::default();
    let provider = host.provider();
    let value = openbindings::JsonValue::parse(VALUE).unwrap();
    for expression in [
        ENDLESS,
        "($f := function($n){1 + $f($n + 1)}; $f(0))",
        "($d := function($s){$d($s & $s)}; $d('a'))",
        "($d := function($a){$d($append($a, $a))}; $d([1]))",
        "$contains($pad('', 40, 'a') & '!', /^(a+)+$/)",
        "$error('stop')",
        "id + 1",
    ] {
        // What the guest itself says of the same expression over the same value.
        let reason = match evaluate(expression, Some(&value), &[]) {
            Err(Error::Limit(_)) => "expression-limit",
            Err(Error::Failed) => "expression-failed",
            other => panic!("{expression}: {other:?}"),
        };
        for at in MEMBERS {
            let called = call(&provider, &host, at, expression, CancellationToken::new()).await;
            let said = format!("{expression} at {}", at.0);
            assert_eq!(called.reason.as_deref(), Some(reason), "{said}");
            assert!(called.values.is_empty(), "{said}");
            let input = at.0 == "input";
            assert_eq!(called.sent.len(), usize::from(!input), "{said}");
            let code = called.terminal.unwrap_err().code().to_owned();
            assert_eq!(code == "ERR_REFUSED", input, "{said}: {code}");
            assert_ne!(code, InvocationError::cancelled().code(), "{said}");
            answers(&provider, &host, at, expression).await;
        }
    }
}

/// Runs `expression` at `member`, cancelling `delay` after the call can begin to evaluate it:
/// as the input is given, or as the answer leaves the host. Gives the time from there to the
/// call's end.
async fn cancelled_after<T: Transport>(
    provider: &OpenApi<T>,
    host: &Host,
    at: (&str, u16),
    expression: &str,
    delay: Option<Duration>,
) -> (Called, Duration) {
    let token = CancellationToken::new();
    let began = Rc::new(Cell::new(Instant::now()));
    let start = {
        let (token, began) = (token.clone(), began.clone());
        move || {
            began.set(Instant::now());
            if let Some(delay) = delay {
                thread::spawn(move || {
                    thread::sleep(delay);
                    token.cancel();
                });
            }
        }
    };
    if at.0 == "input" {
        start();
    } else {
        *host.answering.borrow_mut() = Some(Box::new(start));
    }
    let called = call(provider, host, at, expression, token).await;
    (called, began.get().elapsed())
}

#[tokio::test]
async fn cancelling_while_an_expression_runs_ends_the_call_as_cancelled() {
    let host = Host::default();
    let provider = host.provider();
    // The process's first evaluation also starts the evaluator, which no later call does.
    cancelled_after(&provider, &host, MEMBERS[0], "1", None).await;
    for at in MEMBERS {
        // Everything but the evaluation, then the whole of one that runs to its limit.
        let (_, around) = cancelled_after(&provider, &host, at, "1", None).await;
        let (limited, whole) = cancelled_after(&provider, &host, at, ENDLESS, None).await;
        assert_eq!(limited.reason.as_deref(), Some("expression-limit"));
        // The evaluation is running by this delay, and is not over: a call whose evaluation
        // had ended would give its limit, as above.
        let delay = whole / 4;
        assert!(around < delay, "{at:?}: {around:?} of {whole:?}");
        let (called, ended) = cancelled_after(&provider, &host, at, ENDLESS, Some(delay)).await;
        assert!(ended >= delay, "{at:?}: {ended:?} of {delay:?}");
        println!(
            "{}: cancelled at {delay:.0?}, ended {:.0?} later",
            at.0,
            ended - delay
        );
        let code = called.terminal.unwrap_err().code().to_owned();
        assert_eq!(code, InvocationError::cancelled().code(), "{at:?}");
        assert_eq!(called.reason, None, "{at:?}");
        assert!(called.values.is_empty(), "{at:?}");
        assert_eq!(called.sent.len(), usize::from(at.0 != "input"), "{at:?}");
        answers(&provider, &host, at, "cancellation").await;
    }
}
