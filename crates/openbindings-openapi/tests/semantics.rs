//! How the adapter composes with the checked binding and operation invokers: closure
//! and cardinality before effects, terminal outcomes, cancellation, and the operation
//! layer's own selection and contracts.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::{ConformantDocument, Document, Edit, JsonValue};
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CancellationToken, InvocationError, InvocationOutput,
    OperationRequest, OutputEvent,
};
use openbindings_openapi::{CODE_RESPONSE, CODE_STATUS, OpenApi};
use serde_json_compat::Value;
use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};
fn json(t: &str) -> JsonValue {
    JsonValue::parse(t).unwrap()
}
const PARCELS: &str = include_str!("fixtures/parcels/parcels.obi.json");
fn document() -> ConformantDocument {
    sdk::conformant(PARCELS)
}
/// The parcels document with one edit applied.
fn edited(path: &[&str], value: JsonValue) -> ConformantDocument {
    Document::parse(PARCELS)
        .unwrap()
        .edit(&[Edit::set(path, value)])
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .expect("conformant edited document")
}
/// The next terminal event, passing over the provider's input closure.
async fn terminal<F: Future<Output = Result<(), InvocationError>>>(
    output: &mut InvocationOutput<F>,
) -> Option<OutputEvent> {
    loop {
        match output.next().await {
            Some(OutputEvent::InputClosed) => continue,
            other => return other,
        }
    }
}
fn outcome_input(status: u16, body: &str, state: BodyState) -> TransportResult {
    let mut response = ResponseInput::new(
        status,
        if status == 204 {
            vec![]
        } else {
            vec![Header::new("content-type", "application/json")]
        },
        Arc::from(body.as_bytes()),
        state,
        Provenance::Wire,
    );
    response.header_delivery = HeaderDelivery::Complete;
    TransportResult {
        upload: UploadState::Complete,
        response: Some(response),
        error_detail: None,
    }
}
fn host(
    count: Rc<Cell<usize>>,
    status: u16,
    body: &'static str,
    state: BodyState,
) -> impl Fn(PreparedRequest, Cancellation) -> std::pin::Pin<Box<dyn Future<Output = Outcome>>> {
    move |request: PreparedRequest, cancellation: Cancellation| {
        let count = count.clone();
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |_, _| async move {
                        count.set(count.get() + 1);
                        outcome_input(status, body, state)
                    },
                )
                .await
        })
    }
}
async fn invoke<P: BindingInvoker>(
    provider: P,
    input: &[&str],
    context: Option<&Value>,
) -> Result<Vec<String>, InvocationError> {
    let mut request = BindingRequest::new(document(), "healthBinding");
    if let Some(context) = context {
        request = request.with_context(sdk::context(context));
    }
    let (values, outcome) = sdk::drive(&provider, request, input).await;
    if outcome.is_err() {
        assert!(values.is_empty(), "error must precede every output");
    }
    outcome.map(|()| values)
}
#[tokio::test]
async fn caller_close_and_cardinality_precede_effects() {
    let count = Rc::new(Cell::new(0));
    let provider =
        OpenApi::default().with_transport(host(count.clone(), 204, "", BodyState::Complete));
    let invoker = sdk::operations(&provider);
    let call = invoker
        .invoke(
            OperationRequest::operation(document(), "health"),
            CancellationToken::new(),
        )
        .unwrap();
    let (mut input, mut output) = call.split();
    input.send(json("{}")).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(5), terminal(&mut output))
            .await
            .is_err()
    );
    assert_eq!(count.get(), 0);
    input.close();
    assert!(matches!(
        terminal(&mut output).await,
        Some(OutputEvent::Complete)
    ));
    assert_eq!(count.get(), 1);
    // Input that closes without a value still makes the one request, carrying nothing.
    assert!(invoke(&provider, &[], None).await.unwrap().is_empty());
    assert_eq!(count.get(), 2);
    for inputs in [&["{}", "{}"][..], &["null"], &[r#"{"query":{"typo":"x"}}"#]] {
        assert_eq!(
            invoke(&provider, inputs, None).await.unwrap_err().code(),
            "ERR_REFUSED"
        );
        assert_eq!(count.get(), 2);
    }
}
#[tokio::test]
async fn pending_input_wakes_on_write_close_refusal_and_cancellation() {
    use futures_core::Stream;
    use std::{
        pin::Pin,
        sync::atomic::{AtomicUsize, Ordering},
        task::{Context, Poll, Wake, Waker},
    };

    #[derive(Default)]
    struct Wakes(AtomicUsize);
    impl Wake for Wakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    /// Poll until an event other than input closure, or pending.
    fn event<S: Stream<Item = OutputEvent> + Unpin>(
        output: &mut S,
        cx: &mut Context<'_>,
    ) -> Poll<Option<OutputEvent>> {
        loop {
            match Pin::new(&mut *output).poll_next(cx) {
                Poll::Ready(Some(OutputEvent::InputClosed)) => continue,
                other => return other,
            }
        }
    }

    for first_value in [false, true] {
        for finish in ["close", "cancel", "drop", "second-value"] {
            if finish == "second-value" && !first_value {
                continue;
            }
            let count = Rc::new(Cell::new(0));
            let provider = OpenApi::default().with_transport(host(
                count.clone(),
                204,
                "",
                BodyState::Complete,
            ));
            let invoker = sdk::operations(provider);
            let call = invoker
                .invoke(
                    OperationRequest::operation(document(), "health"),
                    CancellationToken::new(),
                )
                .unwrap();
            let control = call.control();
            let (mut input, mut output) = call.split();
            let wakes = Arc::new(Wakes::default());
            let waker = Waker::from(wakes.clone());
            let mut cx = Context::from_waker(&waker);
            assert!(event(&mut output, &mut cx).is_pending());
            if first_value {
                wakes.0.store(0, Ordering::SeqCst);
                input.send(json("{}")).await.unwrap();
                assert!(wakes.0.load(Ordering::SeqCst) > 0);
                assert!(event(&mut output, &mut cx).is_pending());
            }
            assert_eq!(count.get(), 0);
            assert!(!input.is_closed());
            wakes.0.store(0, Ordering::SeqCst);
            match finish {
                "close" => input.close(),
                "cancel" => control.cancel(),
                "second-value" => input.send(json("{}")).await.unwrap(),
                "drop" => {
                    drop(output);
                    assert!(input.is_closed());
                    assert_eq!(
                        control.outcome().unwrap().unwrap_err().code(),
                        "ERR_CANCELLED"
                    );
                    assert_eq!(count.get(), 0);
                    continue;
                }
                _ => unreachable!(),
            }
            assert!(wakes.0.load(Ordering::SeqCst) > 0);
            let result = event(&mut output, &mut cx);
            // Closing makes the request, from the value or from none.
            if finish == "close" {
                assert!(matches!(result, Poll::Ready(Some(OutputEvent::Complete))));
                assert!(control.outcome().unwrap().is_ok());
                assert_eq!(count.get(), 1);
            } else {
                let Poll::Ready(Some(OutputEvent::Error(error))) = result else {
                    panic!("expected terminal error, got {result:?}");
                };
                assert_eq!(
                    error.code(),
                    if finish == "cancel" {
                        "ERR_CANCELLED"
                    } else {
                        "ERR_REFUSED"
                    }
                );
                assert_eq!(count.get(), 0);
            }
            assert!(matches!(event(&mut output, &mut cx), Poll::Ready(None)));
            assert!(input.is_closed());
        }
    }
}

// Empty application/json fails before any operation output. An
// answer that cannot become a value, an unmapped status and an incomplete exchange each
// complete with their own code.
#[tokio::test]
async fn failed_or_incomplete_responses_never_emit_success() {
    for (status, body, state, expected) in [
        (200, "", BodyState::Complete, Err(CODE_RESPONSE)),
        (204, "", BodyState::Complete, Ok(0)),
        (200, "{", BodyState::Complete, Err(CODE_RESPONSE)),
        (
            200,
            "null",
            BodyState::Truncated,
            Err("ERR_EXECUTION_FAILED"),
        ),
        (
            204,
            "null",
            BodyState::Complete,
            Err("ERR_EXECUTION_FAILED"),
        ),
        (302, "", BodyState::Complete, Err(CODE_STATUS)),
        (404, "not json", BodyState::Complete, Err(CODE_STATUS)),
    ] {
        let count = Rc::new(Cell::new(0));
        let provider = OpenApi::default().with_transport(host(count.clone(), status, body, state));
        assert_eq!(
            invoke(provider, &["{}"], None)
                .await
                .map(|values| values.len())
                .map_err(|e| e.code().to_owned()),
            expected.map_err(str::to_owned),
            "{status} {body}"
        );
        assert_eq!(count.get(), 1);
    }
}

// A protocol outcome reaches the operation only through the binding's `failure`, and
// this binding has none: every final non-2xx completes with the kind's status code and
// no data, whatever its body says, including statuses and bodies the description declares.
// The redirect statuses here carry no `Location`, so they are final. This target declares
// no security, so a 401 asks for nothing.
#[tokio::test]
async fn non_2xx_responses_complete_unsuccessfully_without_data() {
    let problem = r#"{"problem":"no such parcel","status":404}"#;
    for status in [
        300, 301, 302, 303, 304, 307, 308, 400, 401, 403, 404, 409, 422, 429, 500, 503,
    ] {
        let body = if status == 304 { "" } else { problem };
        let count = Rc::new(Cell::new(0));
        let provider = OpenApi::default().with_transport(host(
            count.clone(),
            status,
            body,
            BodyState::Complete,
        ));
        let error = invoke(&provider, &["{}"], None).await.unwrap_err();
        assert_eq!(error.code(), CODE_STATUS, "{status}");
        assert!(error.data().is_none());
        assert!(error.context_required().is_none());
        assert!(!error.to_json().unwrap().text().contains("problem"));
        assert_eq!(count.get(), 1);
        // `lookup` declares a JSON 404 body; the declaration changes nothing.
        let invoker = sdk::operations(&provider);
        let request = OperationRequest::operation(document(), "lookup");
        let (values, outcome) =
            sdk::operate(&invoker, request, &[r#"{"path":{"parcelId":"missing"}}"#]).await;
        assert!(values.is_empty());
        let error = outcome.unwrap_err();
        assert_eq!(error.code(), CODE_STATUS);
        assert!(error.data().is_none());
        assert_eq!(count.get(), 2);
    }
}
#[tokio::test]
async fn destination_context_is_membership_and_new_attempt() {
    let doc = sdk::conformant(include_str!("fixtures/parcels/destinations.obi.json"));
    let count = Rc::new(Cell::new(0));
    let observed = Rc::new(std::cell::RefCell::new(Vec::new()));
    let host_observed = observed.clone();
    let calls = count.clone();
    let provider =
        OpenApi::default().with_transport(move |request: PreparedRequest, cancel: Cancellation| {
            let calls = calls.clone();
            let observed = host_observed.clone();
            async move {
                request
                    .invoke(
                        cancel,
                        &HostCapabilities::programmable(),
                        move |request, _| async move {
                            calls.set(calls.get() + 1);
                            observed.borrow_mut().push(request.target().to_owned());
                            outcome_input(204, "", BodyState::Complete)
                        },
                    )
                    .await
            }
        });
    let invoker = sdk::operations(provider);
    let health = |context: &Value| {
        OperationRequest::operation(doc.clone(), "health").with_context(sdk::context(context))
    };
    for (context, code) in [
        (serde_json_compat::json!({}), "CONTEXT_REQUIRED"),
        (serde_json_compat::json!({"server": 17}), "ERR_REFUSED"),
        (
            serde_json_compat::json!({"server": "https://beta.example.invalid/api"}),
            "ERR_REFUSED",
        ),
        // A `url` naming no declared server is asked for again among the declared ones.
        (
            serde_json_compat::json!({"server": {"url": "https://evil.invalid"}}),
            "CONTEXT_REQUIRED",
        ),
    ] {
        let (values, outcome) = sdk::operate(&invoker, health(&context), &["{}"]).await;
        assert!(values.is_empty());
        let err = outcome.unwrap_err();
        assert_eq!(err.code(), code);
        assert_eq!(err.context_required().is_some(), code == "CONTEXT_REQUIRED");
        assert_eq!(count.get(), 0);
    }
    let context = serde_json_compat::json!({"server": {"url": "https://beta.example.invalid/api"}});
    let (values, outcome) = sdk::operate(&invoker, health(&context), &["{}"]).await;
    assert!(values.is_empty());
    outcome.unwrap();
    assert_eq!(count.get(), 1);
    assert_eq!(
        observed.borrow()[0],
        "https://beta.example.invalid/api/health"
    );
}
#[tokio::test]
async fn pending_local_host_cancellation_and_drop_release_owners() {
    struct Pending(Rc<Cell<usize>>);
    impl Drop for Pending {
        fn drop(&mut self) {
            self.0.set(self.0.get() - 1);
        }
    }
    for abandon in [false, true] {
        let pending = Rc::new(Cell::new(0));
        let tokens = Rc::new(std::cell::RefCell::new(Vec::new()));
        let registrations = pending.clone();
        let recorded = tokens.clone();
        let provider = OpenApi::default().with_transport(
            move |_request: PreparedRequest, cancel: Cancellation| {
                let registrations = registrations.clone();
                recorded.borrow_mut().push(cancel.clone());
                async move {
                    registrations.set(registrations.get() + 1);
                    let _guard = Pending(registrations);
                    std::future::pending::<Outcome>().await
                }
            },
        );
        let invoker = sdk::operations(provider);
        let control = CancellationToken::new();
        let (mut input, mut output) = invoker
            .invoke(
                OperationRequest::operation(document(), "health"),
                control.clone(),
            )
            .unwrap()
            .split();
        input.send(json("{}")).await.unwrap();
        input.close();
        assert!(
            tokio::time::timeout(Duration::from_millis(5), terminal(&mut output))
                .await
                .is_err()
        );
        assert_eq!(pending.get(), 1);
        if !abandon {
            control.cancel();
            let Some(OutputEvent::Error(error)) = terminal(&mut output).await else {
                panic!("cancellation ends the attempt");
            };
            assert_eq!(error.code(), "ERR_CANCELLED");
        }
        drop(output);
        assert_eq!(pending.get(), 0);
        assert!(tokens.borrow()[0].is_cancelled());
    }
}

#[tokio::test]
async fn integer_contracts_are_the_operation_layers_and_the_binding_sends_the_value() {
    let data = serde_json_compat::json!({"document":r#"{"openapi":"3.1.2","info":{"title":"Numbers","version":"1"},"servers":[{"url":"https://numbers.invalid"}],"paths":{"/n":{"get":{"parameters":[{"name":"n","in":"query","schema":{"type":"integer"}}],"responses":{"204":{"description":"empty"}}}}}}"#}).to_string();
    let calls = Rc::new(Cell::new(0));
    let provider =
        OpenApi::default().with_transport(host(calls.clone(), 204, "", BodyState::Complete));
    let pulled = sdk::pull_new(&provider, openbindings_openapi::KIND_31, &data)
        .await
        .ok()
        .unwrap();
    let document = pulled.document;
    let binding = document.bindings().unwrap().remove(0);
    let name = binding.operation_key().to_owned();
    let key = binding.key().to_owned();
    let operations = sdk::operations(&provider);
    // The pulled operation's input schema declares an integer, which the operation invoker
    // checks. The binding evaluates no schema of the description: it sends the value as
    // the canonical numeral of its exact JSON number.
    for (token, integer) in [
        ("10e-1", true),
        ("10.0e-1", true),
        ("100.0e-2", true),
        ("100.00e-2", true),
        ("-100.0e-2", true),
        ("9007199254740993", true),
        ("100.1e-2", false),
        ("10.1e-1", false),
    ] {
        let input = format!(r#"{{"n":{token}}}"#);
        let before = calls.get();
        let direct = BindingRequest::new(document.clone(), &key);
        let (_, outcome) = sdk::drive(&provider, direct, &[&input]).await;
        assert!(outcome.is_ok(), "binding {token}");
        let request = OperationRequest::operation(document.clone(), &name);
        let (_, outcome) = sdk::operate(&operations, request, &[&input]).await;
        assert_eq!(outcome.is_ok(), integer, "operation {token}");
        assert_eq!(calls.get() - before, if integer { 2 } else { 1 });
    }
}

#[tokio::test]
async fn incomplete_headers_and_pre_cancel_are_not_success() {
    for delivery in [HeaderDelivery::Unspecified, HeaderDelivery::Incomplete] {
        let provider = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancel: Cancellation| async move {
                let outcome = request
                    .invoke(
                        cancel,
                        &HostCapabilities::programmable(),
                        move |_, _| async move {
                            let mut result = outcome_input(200, "null", BodyState::Complete);
                            result.response.as_mut().unwrap().header_delivery = delivery;
                            result
                        },
                    )
                    .await;
                if delivery == HeaderDelivery::Unspecified {
                    assert_eq!(outcome.received_2xx_json_exact().unwrap().raw(), "null");
                    assert_eq!(
                        outcome
                            .received_2xx_json::<serde_json_compat::Value>()
                            .unwrap(),
                        serde_json_compat::Value::Null
                    );
                } else {
                    assert_eq!(
                        outcome.received_2xx_json_exact().unwrap_err().code(),
                        dynamic_openapi_client::diagnostics::Code::IncompleteHeaders
                    );
                }
                outcome
            },
        );
        assert_eq!(
            invoke(provider, &["{}"], None).await.unwrap_err().code(),
            "ERR_EXECUTION_FAILED"
        );
    }
    let calls = Rc::new(Cell::new(0));
    let provider =
        OpenApi::default().with_transport(host(calls.clone(), 204, "", BodyState::Complete));
    let facade = sdk::operations(provider);
    let control = CancellationToken::new();
    control.cancel();
    let call = facade
        .invoke(OperationRequest::operation(document(), "health"), control)
        .unwrap();
    let (_, outcome) = sdk::run(call, &["{}"]).await;
    assert_eq!(outcome.unwrap_err().code(), "ERR_CANCELLED");
    assert_eq!(calls.get(), 0);
}

// An author contract whose reference the supplied resources cannot resolve establishes
// no verdict, naming the schema that holds the reference. Plain invocation checks on the
// first value, so an input is refused before the provider call. An output is delivered,
// marked. (A same-document reference that identifies no schema makes no conformant
// document under OpenBindings OBI-12.)
#[tokio::test]
async fn defective_author_references_refuse_an_input_and_mark_an_output() {
    use openbindings::{NoVerdictReason, ValueOutcome};
    use openbindings_invocation::ValidationEvidence;
    for direction in ["input", "output"] {
        let calls = Rc::new(Cell::new(0));
        let provider = OpenApi::default().with_transport(host(
            calls.clone(),
            201,
            "null",
            BodyState::Complete,
        ));
        let schema = json(r#"{"$ref":"https://contracts.invalid/missing"}"#);
        let interface = edited(&["operations", "create", direction], schema);
        let facade = sdk::operations(provider);
        let call = facade
            .invoke(
                OperationRequest::operation(interface, "create"),
                CancellationToken::new(),
            )
            .unwrap();
        let control = call.control();
        let (mut sender, mut output) = call.split();
        sender.send(json("{}")).await.unwrap();
        sender.close();
        let failure = match terminal(&mut output).await {
            Some(OutputEvent::Unvalidated { value, failure }) => {
                assert_eq!(value.text(), "null");
                assert!(matches!(
                    terminal(&mut output).await,
                    Some(OutputEvent::Complete)
                ));
                failure
            }
            Some(OutputEvent::Error(error)) => {
                assert_eq!(error.code(), "ERR_SCHEMA_UNRESOLVED");
                control.validation_failure().unwrap()
            }
            _ => panic!("neither a marked output nor a refused input"),
        };
        assert_eq!(calls.get(), usize::from(direction == "output"));
        assert_eq!(failure.code(), "ERR_SCHEMA_UNRESOLVED");
        assert_eq!(failure.direction().as_str(), direction);
        // The evaluator prepares lazily and reports the reference it could not resolve
        // at the slot that holds it, with no value verdict.
        let ValidationEvidence::Evaluation(ValueOutcome::NoVerdict { detail }) = failure.evidence()
        else {
            panic!("unresolved-reference evidence lost");
        };
        assert_eq!(detail.reason, NoVerdictReason::ResourceUnavailable);
        assert_eq!(
            detail
                .location
                .as_ref()
                .map(|o| o.pointer.as_str().unwrap()),
            Some(format!("/operations/create/{direction}/$ref").as_str())
        );
    }
}

#[tokio::test]
async fn generic_selection_and_author_contracts_remain_in_the_operation_layer() {
    let calls = Rc::new(Cell::new(0));
    let provider =
        OpenApi::default().with_transport(host(calls.clone(), 200, "null", BodyState::Complete));
    let health = document()
        .value()
        .at("/bindings/healthBinding")
        .unwrap()
        .to_owned();
    let interface = edited(&["bindings", "other_health"], health);
    let facade = sdk::operations(&provider);
    let request = OperationRequest::operation(interface.clone(), "health");
    let (_, outcome) = sdk::operate(&facade, request, &["{}"]).await;
    assert!(outcome.is_err());
    assert_eq!(calls.get(), 0);
    let request = OperationRequest::binding(interface, "other_health");
    let (_, outcome) = sdk::operate(&facade, request, &["{}"]).await;
    assert!(outcome.is_ok());
    assert_eq!(calls.get(), 1);
    for (side, expected_calls) in [("input", 1), ("output", 2)] {
        let interface = edited(&["operations", "health", side], json("false"));
        let request = OperationRequest::operation(interface, "health");
        let (values, outcome) = sdk::operate(&facade, request, &["{}"]).await;
        if side == "output" {
            assert!(outcome.is_ok());
            assert_eq!(values, ["ERR_OPERATION_VALIDATION_FAILED null"]);
        } else {
            assert!(outcome.is_err());
            assert!(values.is_empty());
        }
        assert_eq!(calls.get(), expected_calls);
    }
}

#[tokio::test]
async fn required_values_duplicates_media_and_body_budget_are_checked() {
    let count = Rc::new(Cell::new(0));
    let provider =
        OpenApi::default().with_transport(host(count.clone(), 204, "", BodyState::Complete));
    for (key, input) in [
        ("lookupBinding", "{}"),
        ("createBinding", r#"{"body":{"x":1,"x":2}}"#),
    ] {
        let request = BindingRequest::new(document(), key);
        let (_, outcome) = sdk::drive(&provider, request, &[input]).await;
        assert!(outcome.is_err());
    }
    assert_eq!(count.get(), 0);
    for (limit, accepted) in [(4, true), (3, false)] {
        let mut options = openbindings_openapi::Options::default();
        options.limits.body_bytes = limit;
        let provider = OpenApi::new(options).unwrap().with_transport(host(
            count.clone(),
            204,
            "",
            BodyState::Complete,
        ));
        let request = BindingRequest::new(document(), "createBinding");
        let (_, outcome) = sdk::drive(&provider, request, &[r#"{"body":null}"#]).await;
        assert_eq!(outcome.is_ok(), accepted);
    }
    assert_eq!(count.get(), 1);
    let provider = OpenApi::default().with_transport(
        |request: PreparedRequest, cancel: Cancellation| async move {
            request
                .invoke(
                    cancel,
                    &HostCapabilities::programmable(),
                    |_, _| async move {
                        let mut result = outcome_input(200, "null", BodyState::Complete);
                        result.response.as_mut().unwrap().headers =
                            vec![Header::new("content-type", "text/plain")];
                        result
                    },
                )
                .await
        },
    );
    // Text media become a string, whatever the body looks like.
    assert_eq!(
        invoke(provider, &["{}"], None).await.unwrap()[0],
        r#""null""#
    );
}

#[tokio::test]
async fn required_body_and_parameter_count_refuse_before_host_entry() {
    let text = r#"{"openapi":"3.1.2","info":{"title":"Required","version":"1"},"servers":[{"url":"https://required.invalid"}],"paths":{"/x":{"post":{"parameters":[{"name":"a","in":"query","schema":{"type":"string"}},{"name":"b","in":"query","schema":{"type":"string"}}],"requestBody":{"required":true,"content":{"application/json":{}}},"responses":{"204":{"description":"empty"}}}}}}"#;
    let data = serde_json_compat::json!({"document":text}).to_string();
    let target = serde_json_compat::json!({"path":"/x","method":"post"});
    let calls = Rc::new(Cell::new(0));
    let mut options = openbindings_openapi::Options::default();
    options.limits.reference_steps = 1;
    let provider = OpenApi::new(options).unwrap().with_transport(host(
        calls.clone(),
        204,
        "",
        BodyState::Complete,
    ));
    for (input, accepted) in [
        ("{}", false),
        (r#"{"body":null,"query":{"a":"one"}}"#, true),
        (r#"{"body":null,"query":{"a":"one","b":"two"}}"#, false),
    ] {
        let before = calls.get();
        let request = sdk::request(openbindings_openapi::KIND_31, &data, &target, None);
        let (_, outcome) = sdk::drive(&provider, request, &[input]).await;
        assert_eq!(outcome.is_ok(), accepted);
        assert_eq!(calls.get() - before, usize::from(accepted));
    }
}

#[test]
fn the_client_percent_encodes_literal_unicode_paths() {
    let text = r#"{"openapi":"3.1.2","info":{"title":"Unicode","version":"1"},"servers":[{"url":"https://unicode.invalid"}],"paths":{"/雪~s":{"get":{"responses":{"204":{"description":"empty"}}}}}}"#;
    let document =
        dynamic_openapi_client::Document::parse(text.as_bytes(), None, Default::default()).unwrap();
    let request = document
        .operations()
        .next()
        .unwrap()
        .request()
        .prepare()
        .unwrap();
    assert_eq!(request.target(), "https://unicode.invalid/%E9%9B%AA~s");
}

#[tokio::test]
async fn cancellation_keeps_adapter_priority_over_the_client_execution_diagnostic() {
    use dynamic_openapi_client::diagnostics::Code;
    let provider = OpenApi::default().with_transport(
        |request: PreparedRequest, cancel: Cancellation| async move {
            let outcome = request
                .invoke(
                    cancel,
                    &HostCapabilities::programmable(),
                    |_, cancel| async move {
                        cancel.cancel();
                        let mut result =
                            outcome_input(422, "{\"error\":\"rejected\"}", BodyState::Complete);
                        result.error_detail = Some(Arc::from("manufactured transport failure"));
                        result
                    },
                )
                .await;
            assert!(outcome.cancelled());
            assert_eq!(outcome.error().unwrap().code(), Code::TransportFailure);
            assert_eq!(
                outcome.received_2xx_json_exact().unwrap_err().code(),
                Code::TransportFailure
            );
            assert_eq!(
                outcome
                    .received_2xx_json::<serde_json_compat::Value>()
                    .unwrap_err()
                    .code(),
                Code::TransportFailure
            );
            // Body-only inspection survives both execution failure and non-2xx status.
            assert_eq!(
                outcome.body_json().unwrap().raw(),
                "{\"error\":\"rejected\"}"
            );
            outcome
        },
    );
    assert_eq!(
        invoke(provider, &["{}"], None).await.unwrap_err().code(),
        "ERR_CANCELLED"
    );
}
