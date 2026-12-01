//! Binding data: an exact Paths key and a lowercase method, closed but for members
//! beginning `x-`. The JSONata forms of `input`, `output` and `failure` are refused before
//! any request, since no evaluator is adopted; the member map and `failure` keys are not
//! expressions and are acted on.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::{BindingInvoker, BindingRequest, OperationRequest};
use openbindings_openapi::{KIND_30, KIND_31, OpenApi};
use serde_json_compat::{Value, json};
use std::{cell::Cell, rc::Rc, sync::Arc};

fn description(version: &str) -> String {
    json!({
        "openapi": version,
        "info": {"title": "Bindings", "version": "1"},
        "servers": [{"url": "https://bindings.example.test"}],
        "paths": {"/tasks/{id}": {"get": {
            "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
            "responses": {"200": {"description": "JSON", "content": {"application/json": {}}}}
        }}}
    })
    .to_string()
}
/// The source data embedding the description as JSON text.
fn source(version: &str) -> String {
    json!({"document": description(version)}).to_string()
}
fn host(
    calls: Rc<Cell<usize>>,
) -> impl Fn(PreparedRequest, Cancellation) -> std::pin::Pin<Box<dyn Future<Output = Outcome>>> {
    move |request, cancellation| {
        let calls = calls.clone();
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |_, _| async move {
                        calls.set(calls.get() + 1);
                        let mut response = ResponseInput::new(
                            200,
                            vec![Header::new("content-type", "application/json")],
                            Arc::from(&br#"{"task_id":"t-1"}"#[..]),
                            BodyState::Complete,
                            Provenance::Wire,
                        );
                        response.header_delivery = HeaderDelivery::Complete;
                        TransportResult {
                            upload: UploadState::Complete,
                            response: Some(response),
                            error_detail: None,
                        }
                    },
                )
                .await
        })
    }
}
async fn call<P: BindingInvoker>(
    provider: P,
    kind: &str,
    source: &str,
    data: &Value,
    input: &str,
) -> Result<Vec<String>, openbindings_invocation::InvocationError> {
    sdk::values(&provider, sdk::request(kind, source, data, None), &[input]).await
}

#[tokio::test]
async fn expressions_are_refused_before_any_request() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let src = source(version);
        let calls = Rc::new(Cell::new(0));
        let provider = OpenApi::default().with_transport(host(calls.clone()));
        let target = json!({"path": "/tasks/{id}", "method": "get"});
        assert_eq!(
            call(&provider, kind, &src, &target, r#"{"path":{"id":"t-1"}}"#)
                .await
                .unwrap(),
            [r#"{"task_id":"t-1"}"#]
        );
        assert_eq!(calls.get(), 1);
        // Extension members carry no meaning.
        let mut extended = target.clone();
        extended["x-generated-by"] = json!({"tool": "fixture"});
        assert_eq!(
            call(&provider, kind, &src, &extended, r#"{"path":{"id":"t-1"}}"#)
                .await
                .unwrap(),
            [r#"{"task_id":"t-1"}"#]
        );
        assert_eq!(calls.get(), 2);
        for (member, expression, input) in [
            ("input", r#"{"path": {"id": id}}"#, r#"{"id":"t-1"}"#),
            // Each is refused even when the input is the native request it would not need.
            ("input", "$", r#"{"path":{"id":"t-1"}}"#),
            ("output", r#"{"id": task_id}"#, r#"{"path":{"id":"t-1"}}"#),
            (
                "failure",
                r#"$status = 404 ? {"missing": true}"#,
                r#"{"path":{"id":"t-1"}}"#,
            ),
        ] {
            let mut data = target.clone();
            data[member] = json!(expression);
            let error = call(&provider, kind, &src, &data, input).await.unwrap_err();
            assert_eq!(error.code(), "ERR_REFUSED", "{member}");
            assert!(error.data().is_none());
        }
        let mut all = target.clone();
        all["input"] = json!("$");
        all["output"] = json!("$");
        all["failure"] = json!("$");
        assert_eq!(
            call(&provider, kind, &src, &all, r#"{"path":{"id":"t-1"}}"#)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        assert_eq!(calls.get(), 2, "no expression reaches the host");

        // The same refusal through a manually authored document and the operation invoker.
        let mut adapted = target.clone();
        adapted["output"] = json!(r#"{"id": task_id}"#);
        for (binding, accepted) in [(&target, true), (&adapted, false)] {
            let saved = json!({
                "openbindings": "0.2.0",
                "operations": {"getTask": {}},
                "sources": {"api": {"kind": kind, "data": {"document": description(version)}}},
                "bindings": {"getTask": {"operation": "getTask", "source": "api", "data": binding}}
            })
            .to_string();
            let invoker = sdk::operations(&provider);
            let before = calls.get();
            let request = OperationRequest::operation(sdk::conformant(&saved), "getTask");
            let (values, outcome) =
                sdk::operate(&invoker, request, &[r#"{"path":{"id":"t-1"}}"#]).await;
            if accepted {
                assert_eq!(values, [r#"{"task_id":"t-1"}"#]);
                outcome.unwrap();
                assert_eq!(calls.get(), before + 1);
            } else {
                assert!(values.is_empty());
                assert_eq!(outcome.unwrap_err().code(), "ERR_REFUSED");
                assert_eq!(calls.get(), before);
            }
        }
    }
}

#[tokio::test]
async fn data_names_an_exact_path_and_a_lowercase_method() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let src = source(version);
        let calls = Rc::new(Cell::new(0));
        let provider = OpenApi::default().with_transport(host(calls.clone()));
        for data in [
            json!(null),
            json!("/tasks/{id} get"),
            json!({}),
            json!({"path": "/tasks/{id}"}),
            json!({"method": "get"}),
            json!({"path": "/tasks/{id}", "method": "GET"}),
            json!({"path": "/tasks/{taskId}", "method": "get"}),
            json!({"path": "/tasks/t-1", "method": "get"}),
            json!({"path": "/tasks/{id}", "method": "post"}),
            json!({"path": "/tasks/{id}", "method": ["get"]}),
            json!({"path": "/tasks/{id}", "method": "get", "operationId": "getTask"}),
            json!({"path": "/tasks/{id}", "method": "get", "parameters": {}}),
            // A misspelled member makes the data not valid, rather than being ignored.
            json!({"path": "/tasks/{id}", "method": "get", "faliure": ["404"]}),
            // `media` names a concrete type a declared key matches; this target has none.
            json!({"path": "/tasks/{id}", "method": "get", "media": "application/json"}),
        ] {
            assert_eq!(
                call(&provider, kind, &src, &data, r#"{"path":{"id":"t-1"}}"#)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{data}"
            );
        }
        // Absent binding data names no target either.
        let absent = BindingRequest::new(sdk::document(kind, Some(&src), None), sdk::BINDING);
        assert_eq!(
            sdk::values(&provider, absent, &[r#"{"path":{"id":"t-1"}}"#])
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        // Binding data that repeats a member name makes no conformant document, so no
        // request can carry it (OpenBindings OBI-01).
        let duplicate = format!(
            r#"{{"openbindings":"0.2.0","operations":{{"t":{{}}}},"sources":{{"api":{{"kind":"{kind}","data":{src}}}}},"bindings":{{"t":{{"operation":"t","source":"api","data":{{"path":"/tasks/{{id}}","method":"get","method":"get"}}}}}}}}"#
        );
        let checked = openbindings::Document::parse(&duplicate)
            .map(|document| document.validate().map(|v| v.conformant().is_some()));
        assert!(!matches!(checked, Ok(Ok(true))));
        assert_eq!(calls.get(), 0);
    }
}
