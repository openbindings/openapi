//! Two bindings of one OpenAPI target and source on one provider, with different JSONata
//! input and output expressions, in flight together. The host answers neither request until
//! both have arrived, then answers each by its exact body. Each call sends its own body and
//! emits its own value. JSONata evaluation is synchronous, and nothing here runs two
//! evaluations at once.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::BindingInvoker;
use openbindings_openapi::{KIND_31, OpenApi};
use serde_json_compat::json;
use std::{
    cell::RefCell,
    future::poll_fn,
    rc::Rc,
    sync::Arc,
    task::{Poll, Waker},
    time::Duration,
};

/// What one call is given, sends, is answered and emits.
struct Exchange {
    input: &'static str,
    /// The binding's input expression.
    send: &'static str,
    /// The request body `send` makes from `input`.
    sent: &'static str,
    /// The reply to `sent` alone.
    reply: &'static str,
    /// The binding's output expression.
    read: &'static str,
    /// What `read` makes from `reply`.
    emitted: &'static str,
}

static CALLS: [Exchange; 2] = [
    Exchange {
        input: r#"{"n":1}"#,
        send: r#"{"body": {"a": n}}"#,
        sent: r#"{"a":1}"#,
        reply: r#"{"r":10}"#,
        read: r#"{"a": r}"#,
        emitted: r#"{"a":10}"#,
    },
    Exchange {
        input: r#"{"n":2}"#,
        send: r#"{"body": {"b": n}}"#,
        sent: r#"{"b":2}"#,
        reply: r#"{"r":20}"#,
        read: r#"{"b": r}"#,
        emitted: r#"{"b":20}"#,
    },
];

/// One JSON target that answers 200.
fn source() -> String {
    let body = json!({"application/json": {}});
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "JSONata concurrency", "version": "1"},
        "servers": [{"url": "https://concurrency.example.test"}],
        "paths": {"/items": {"post": {
            "requestBody": {"required": true, "content": body},
            "responses": {"200": {"description": "ok", "content": body}}
        }}}
    });
    sdk::source_data(&document, None)
}

/// A 200 JSON response with `body`.
fn answer(body: &str) -> TransportResult {
    let headers = vec![Header::new("Content-Type", b"application/json".as_slice())];
    let body = Arc::from(body.as_bytes());
    let mut response =
        ResponseInput::new(200, headers, body, BodyState::Complete, Provenance::Wire);
    response.header_delivery = HeaderDelivery::Complete;
    TransportResult {
        response: Some(response),
        upload: UploadState::Complete,
        error_detail: None,
    }
}

/// Request bodies as they arrive, and the wakers of requests held until every call's has.
#[derive(Default)]
struct Hold {
    bodies: Vec<String>,
    held: Vec<Waker>,
}

/// Invoke `call`'s binding of the shared target and check that it emits only its own value.
async fn check<P: BindingInvoker>(provider: &P, call: &Exchange) {
    let binding = json!({
        "path": "/items", "method": "post", "input": call.send, "output": call.read
    });
    let request = sdk::request(KIND_31, &source(), &binding, None);
    let (values, why) = sdk::diagnosed(provider, request, &[call.input]).await;
    assert!(why.is_none(), "{}: {why:?}", call.sent);
    assert_eq!(values.unwrap(), [call.emitted], "{}", call.sent);
}

#[tokio::test]
async fn bindings_of_one_target_in_flight_together_keep_their_own_expressions() {
    let hold = Rc::new(RefCell::new(Hold::default()));
    let host = hold.clone();
    let transport = move |request: PreparedRequest, cancellation: Cancellation| {
        let hold = host.clone();
        async move {
            let capabilities = HostCapabilities::programmable();
            request
                .invoke(cancellation, &capabilities, move |wire, _| async move {
                    let body = wire.body().map(|b| b.to_vec()).unwrap_or_default();
                    let body = String::from_utf8(body).unwrap();
                    hold.borrow_mut().bodies.push(body.clone());
                    // No reply until every call's request is here. The last to arrive wakes
                    // the requests held before it.
                    poll_fn(|cx| {
                        let mut hold = hold.borrow_mut();
                        if hold.bodies.len() < CALLS.len() {
                            hold.held.push(cx.waker().clone());
                            return Poll::Pending;
                        }
                        hold.held.drain(..).for_each(Waker::wake);
                        Poll::Ready(())
                    })
                    .await;
                    let call = CALLS.iter().find(|call| call.sent == body);
                    answer(call.unwrap_or_else(|| panic!("no call sent {body}")).reply)
                })
                .await
        }
    };
    let provider = OpenApi::default().with_transport(transport);
    let both = async { tokio::join!(check(&provider, &CALLS[0]), check(&provider, &CALLS[1])) };
    // The deadline is polled first, so its own wake cannot finish a stalled call.
    tokio::select! {
        biased;
        () = tokio::time::sleep(Duration::from_secs(10)) => {
            panic!("stalled with {:?} sent", hold.borrow().bodies)
        }
        _ = both => {}
    }
    // Each call sent its own body once.
    let mut bodies = hold.take().bodies;
    bodies.sort();
    assert_eq!(bodies, [CALLS[0].sent, CALLS[1].sent]);
}
