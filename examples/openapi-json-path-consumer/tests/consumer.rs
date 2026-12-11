use dynamic_openapi_client::{
    Cancellation,
    transport::{HostCapabilities, PreparedRequest},
};
use openapi_json_path_consumer::*;
use openbindings_invocation::{CancellationToken, OutputEvent};
use openbindings_openapi::OpenApi;
use std::{cell::Cell, rc::Rc, sync::Mutex};

// Serialize this binary's tests because owner counters are process-global.
static OWNER_COUNTER_LOCK: Mutex<()> = Mutex::new(());

fn editions() -> [(&'static str, &'static str); 2] {
    [
        (openbindings_openapi::KIND_31, DESCRIPTION),
        (openbindings_openapi::KIND_30, DESCRIPTION_30),
    ]
}
async fn package_consumer_exact_roundtrip_and_owners() {
    async fn once(kind: &str, description: &str) {
        let saved = author(kind, description).await;
        let count = Rc::new(Cell::new(0));
        let recorded = count.clone();
        let provider = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancel: Cancellation| {
                let recorded = recorded.clone();
                async move {
                    request
                        .invoke(
                            cancel,
                            &HostCapabilities::programmable(),
                            move |_, _| async move {
                                recorded.set(recorded.get() + 1);
                                reply(OUTPUT)
                            },
                        )
                        .await
                }
            },
        );
        let facade = invoker(&saved, provider);
        let name = facade.interface.operations().remove(0).key().to_owned();
        assert_eq!(
            call(&facade, facade.operation(&name), INPUT)
                .await
                .unwrap()
                .as_deref(),
            Some(OUTPUT)
        );
        assert_eq!(count.get(), 1);
        assert_eq!(
            call(&facade, facade.operation("missing"), INPUT)
                .await
                .unwrap_err()
                .code(),
            "ERR_OPERATION_NOT_FOUND"
        );
    }
    for (kind, description) in editions() {
        once(kind, description).await;
    }
    let before = owners();
    for _ in 0..1000 {
        for (kind, description) in editions() {
            once(kind, description).await;
        }
    }
    assert_eq!(owners(), before);
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Each test owns its Tokio runtime."
)]
async fn lifecycle_mix_owners_return_to_baseline() {
    let _guard = OWNER_COUNTER_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    package_consumer_exact_roundtrip_and_owners().await;
    use std::task::Poll;
    struct Guard(Rc<Cell<usize>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.set(self.0.get() - 1);
        }
    }
    async fn once(kind: &str, description: &str) {
        let saved = author(kind, description).await;
        let name = conformant(&saved).operations().remove(0).key().to_owned();
        for malformed in [false, true] {
            let text = if malformed { "{" } else { OUTPUT };
            let provider = OpenApi::default().with_transport(
                move |request: PreparedRequest, cancel: Cancellation| async move {
                    request
                        .invoke(
                            cancel,
                            &HostCapabilities::programmable(),
                            move |_, _| async move { reply(text) },
                        )
                        .await
                },
            );
            let facade = invoker(&saved, provider);
            assert_eq!(
                call(&facade, facade.operation(&name), INPUT).await.is_err(),
                malformed
            );
        }
        let choices = description.replace(
            r#"{"url":"https://consumer.invalid"}"#,
            r#"{"url":"https://consumer.invalid"},{"url":"https://other.invalid"}"#,
        );
        let choice_saved = author(kind, &choices).await;
        let provider = OpenApi::default().with_transport(|_: PreparedRequest, _: Cancellation| {
            std::future::pending::<dynamic_openapi_client::Outcome>()
        });
        let facade = invoker(&choice_saved, provider);
        assert_eq!(
            call(&facade, facade.operation(&name), INPUT)
                .await
                .unwrap_err()
                .code(),
            "CONTEXT_REQUIRED"
        );
        for abandon in [false, true] {
            let live = Rc::new(Cell::new(0));
            let register = live.clone();
            let provider =
                OpenApi::default().with_transport(move |_: PreparedRequest, _: Cancellation| {
                    let register = register.clone();
                    async move {
                        register.set(register.get() + 1);
                        let _guard = Guard(register);
                        std::future::pending::<dynamic_openapi_client::Outcome>().await
                    }
                });
            let facade = invoker(&saved, provider);
            let control = CancellationToken::new();
            let job = facade
                .operations
                .invoke(facade.operation(&name), control.clone())
                .unwrap();
            let (mut input, mut output) = job.split();
            input
                .send(openbindings::JsonValue::parse(INPUT).unwrap())
                .await
                .unwrap();
            input.close();
            {
                let mut next = std::pin::pin!(event(&mut output));
                std::future::poll_fn(|cx| {
                    assert!(next.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
            }
            assert_eq!(live.get(), 1);
            if !abandon {
                control.cancel();
                let Some(OutputEvent::Error(error)) = event(&mut output).await else {
                    panic!("cancellation ends the attempt");
                };
                assert_eq!(error.code(), "ERR_CANCELLED");
            }
            drop(output);
            drop(input);
            assert_eq!(live.get(), 0);
        }
    }
    for (kind, description) in editions() {
        once(kind, description).await;
    }
    let before = owners();
    for _ in 0..1000 {
        for (kind, description) in editions() {
            once(kind, description).await;
        }
    }
    assert_eq!(owners(), before);
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Each test owns its Tokio runtime."
)]
async fn authenticated_consumers_and_lifetimes() {
    let _guard = OWNER_COUNTER_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    auth_acceptance::suite(false).await;
    auth_acceptance::suite(true).await;
    auth::additional_admission(false).await;
    auth::additional_admission(true).await;
    auth::bounds(false).await;
    auth::bounds(true).await;
    auth::suite(false).await;
    auth::suite(true).await;
    auth::cycle(false).await;
    auth::cycle(true).await;
    let before = owners();
    for _ in 0..1000 {
        auth::cycle(false).await;
        auth::cycle(true).await;
    }
    assert_eq!(owners(), before);
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Each test owns its Tokio runtime."
)]
async fn a_value_the_call_does_not_accept_ends_the_call_unsent() {
    let _guard = OWNER_COUNTER_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    use openbindings_invocation::{BindingInvokerExt, InvocationLimits};
    // An operation whose inputs are all optional: an empty native request is a valid call.
    let description = r#"{"openapi":"3.1.2","info":{"title":"Optional","version":"1"},"servers":[{"url":"https://consumer.invalid"}],"paths":{"/items":{"get":{"parameters":[{"name":"q","in":"query","schema":{"type":"string"}}],"responses":{"204":{"description":"empty"}}}}}}"#;
    let source = source(openbindings_openapi::KIND_31, description);
    let binding = openbindings::JsonValue::parse(r#"{"path":"/items","method":"get"}"#).unwrap();
    let entered = Rc::new(Cell::new(0));
    let count = entered.clone();
    let provider =
        OpenApi::default().with_transport(move |request: PreparedRequest, cancel: Cancellation| {
            let count = count.clone();
            async move {
                request
                    .invoke(
                        cancel,
                        &HostCapabilities::programmable(),
                        move |_, _| async move {
                            count.set(count.get() + 1);
                            reply("{}")
                        },
                    )
                    .await
            }
        });
    let mut limits = InvocationLimits::default();
    limits.max_value_bytes = Some(16);
    let oversized =
        openbindings::JsonValue::parse(r#"{"query":{"q":"a value longer than sixteen bytes"}}"#)
            .unwrap();
    // The caller's value is refused by the call's own limit: the call ends unsent rather
    // than going on without it.
    let call = provider
        .invoke_with_limits(source.request(&binding), CancellationToken::new(), limits)
        .unwrap();
    assert_eq!(
        finite(call, oversized.clone()).await.unwrap_err().code(),
        "ERR_REFUSED"
    );
    let call = provider
        .invoke_with_limits(source.request(&binding), CancellationToken::new(), limits)
        .unwrap();
    let (values, terminal) = drive(call, vec![oversized]).await;
    assert!(values.is_empty());
    assert_eq!(terminal.unwrap_err().code(), "ERR_REFUSED");
    assert_eq!(entered.get(), 0);
    // A value within the limit is sent as usual.
    let call = provider
        .invoke_with_limits(source.request(&binding), CancellationToken::new(), limits)
        .unwrap();
    let fits = openbindings::JsonValue::parse(r#"{}"#).unwrap();
    assert!(finite(call, fits).await.is_ok());
    assert_eq!(entered.get(), 1);
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Each test owns its Tokio runtime."
)]
async fn an_output_that_fails_its_schema_ends_the_call_with_the_checks_code() {
    let _guard = OWNER_COUNTER_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // The description promises a string, and the service answers with an object.
    let (request, response) = DESCRIPTION.split_once(r#""responses""#).unwrap();
    let response = response.replace(r#""schema":true"#, r#""schema":{"type":"string"}"#);
    let description = format!(r#"{request}"responses"{response}"#);
    let saved = author(openbindings_openapi::KIND_31, &description).await;
    let provider = OpenApi::default().with_transport(
        |request: PreparedRequest, cancel: Cancellation| async move {
            request
                .invoke(
                    cancel,
                    &HostCapabilities::programmable(),
                    |_, _| async move { reply(OUTPUT) },
                )
                .await
        },
    );
    let facade = invoker(&saved, provider);
    let name = facade.interface.operations().remove(0).key().to_owned();
    let error = call(&facade, facade.operation(&name), INPUT)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "ERR_OPERATION_VALIDATION_FAILED");
    let job = facade
        .operations
        .invoke(facade.operation(&name), CancellationToken::new())
        .unwrap();
    let input = openbindings::JsonValue::parse(INPUT).unwrap();
    let (values, terminal) = drive(job, vec![input]).await;
    assert!(values.is_empty());
    assert_eq!(
        terminal.unwrap_err().code(),
        "ERR_OPERATION_VALIDATION_FAILED"
    );
}
