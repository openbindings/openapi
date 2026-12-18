//! Cancellation observed while a call is in flight: while its request is with the host,
//! whether or not the host answers before the adapter next looks, and once its value is
//! taken. The call ends with `ERR_CANCELLED` while its request is pending, cancels the token
//! the host was given, and never enters the transport again.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvokerExt, CancellationToken, OutputEvent};
use openbindings_openapi::{KIND_31, OpenApi};
use serde_json_compat::json;
use std::{
    cell::{Cell, RefCell},
    pin::Pin,
    rc::Rc,
    sync::Arc,
    task::{Context, Poll, Waker},
    time::Duration,
};

/// A gate a held request waits at until it is opened.
#[derive(Clone, Default)]
struct Gate(Rc<RefCell<(bool, Option<Waker>)>>);
impl Gate {
    fn open(&self) {
        let mut gate = self.0.borrow_mut();
        gate.0 = true;
        if let Some(waker) = gate.1.take() {
            waker.wake();
        }
    }
    fn passed(&self) -> GatePassed {
        GatePassed(self.clone())
    }
}
struct GatePassed(Gate);
impl Future for GatePassed {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut gate = (self.0).0.borrow_mut();
        if gate.0 {
            Poll::Ready(())
        } else {
            gate.1 = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

fn data() -> String {
    sdk::source_data(
        &json!({
            "openapi": "3.1.2",
            "info": {"title": "Flight", "version": "1"},
            "servers": [{"url": "https://flight.example.test"}],
            "paths": {"/value": {"get": {
                "responses": {"200": {"description": "x", "content": {"application/json": {}}}}
            }}}
        }),
        None,
    )
}

fn answer() -> TransportResult {
    let mut response = ResponseInput::new(
        200,
        vec![Header::new("content-type", "application/json")],
        Arc::from(&b"{\"v\":1}"[..]),
        BodyState::Complete,
        Provenance::Wire,
    );
    response.header_delivery = HeaderDelivery::Complete;
    TransportResult {
        upload: UploadState::Complete,
        response: Some(response),
        error_detail: None,
    }
}

/// A host that holds each request until `release` opens, then answers 200, keeping the
/// cancellation token it was given and counting the requests it entered.
struct Held {
    release: Gate,
    tokens: Rc<RefCell<Vec<Cancellation>>>,
    entered: Rc<Cell<usize>>,
}
impl openbindings_openapi::Transport for Held {
    type Execution<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;
    fn execute(&self, request: PreparedRequest, cancellation: Cancellation) -> Self::Execution<'_> {
        self.tokens.borrow_mut().push(cancellation.clone());
        self.entered.set(self.entered.get() + 1);
        let release = self.release.clone();
        Box::pin(async move {
            release.passed().await;
            request
                .invoke(
                    Cancellation::default(),
                    &HostCapabilities::programmable(),
                    |_, _| async { answer() },
                )
                .await
        })
    }
}

#[tokio::test]
async fn cancelling_while_the_host_holds_the_request_ends_the_call() {
    for release_first in [false, true] {
        let release = Gate::default();
        let tokens = Rc::new(RefCell::new(Vec::new()));
        let entered = Rc::new(Cell::new(0));
        let provider = OpenApi::default().with_transport(Held {
            release: release.clone(),
            tokens: tokens.clone(),
            entered: entered.clone(),
        });
        let request = sdk::request(
            KIND_31,
            &data(),
            &json!({"path": "/value", "method": "get"}),
            None,
        );
        let control = CancellationToken::new();
        let (mut input, mut output) = provider.invoke(request, control.clone()).unwrap().split();
        input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
        input.close();
        // The request is with the host: the call waits.
        let waiting = tokio::time::timeout(Duration::from_millis(5), async {
            loop {
                match output.next().await {
                    Some(OutputEvent::InputClosed) => continue,
                    other => return other,
                }
            }
        })
        .await;
        assert!(waiting.is_err(), "{waiting:?}");
        assert_eq!(entered.get(), 1);
        // The host may answer before the adapter next looks: cancellation still wins.
        if release_first {
            release.open();
        }
        control.cancel();
        let ended = loop {
            match output.next().await {
                Some(OutputEvent::InputClosed) => continue,
                other => break other,
            }
        };
        let Some(OutputEvent::Error(error)) = ended else {
            panic!("{ended:?}");
        };
        assert_eq!(error.code(), "ERR_CANCELLED");
        assert!(tokens.borrow()[0].is_cancelled());
        assert_eq!(entered.get(), 1);
    }
}

#[tokio::test]
async fn cancelling_once_the_value_is_taken_sends_nothing_more() {
    let release = Gate::default();
    release.open();
    let entered = Rc::new(Cell::new(0));
    let provider = OpenApi::default().with_transport(Held {
        release,
        tokens: Rc::default(),
        entered: entered.clone(),
    });
    let request = sdk::request(
        KIND_31,
        &data(),
        &json!({"path": "/value", "method": "get"}),
        None,
    );
    let control = CancellationToken::new();
    let (mut input, mut output) = provider.invoke(request, control.clone()).unwrap().split();
    input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
    input.close();
    // Take events until the value is offered, then cancel before taking anything more.
    let mut seen = Vec::new();
    loop {
        match output.next().await {
            Some(OutputEvent::InputClosed) => continue,
            Some(OutputEvent::Output(value)) => {
                seen.push(value.text().into_owned());
                control.cancel();
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(seen, [r#"{"v":1}"#]);
    let ended = loop {
        match output.next().await {
            Some(OutputEvent::InputClosed) => continue,
            other => break other,
        }
    };
    // The value was already taken; the call ends either complete or cancelled, and never
    // enters the transport again.
    assert!(
        matches!(&ended, Some(OutputEvent::Complete))
            || matches!(&ended, Some(OutputEvent::Error(e)) if e.code() == "ERR_CANCELLED"),
        "{ended:?}"
    );
    assert_eq!(entered.get(), 1);
}
