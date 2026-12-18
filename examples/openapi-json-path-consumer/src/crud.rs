//! Public consumer with independently authored documents and literal exchanges.
use crate::{call, conformant, context, finite, invoker, pull, source};
use dynamic_openapi_client::{
    Cancellation, Header,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvokerExt, BindingRequest, CancellationToken};
use openbindings_openapi::{KIND_30, KIND_31, OpenApi};
use std::{cell::Cell, rc::Rc, sync::Arc};

pub async fn suite(v30: bool) {
    let (kind, description, manual) = if v30 {
        (
            KIND_30,
            include_str!("crud-fixtures/service-3.0.4.json"),
            include_str!("crud-fixtures/manual-3.0.4.obi.json"),
        )
    } else {
        (
            KIND_31,
            include_str!("crud-fixtures/service-3.1.2.json"),
            include_str!("crud-fixtures/manual-3.1.2.obi.json"),
        )
    };
    let src = source(kind, description);
    let provider = OpenApi::default();
    let (result, pulled) = pull(&provider, src.alone("recordsApi"), "recordsApi").await;
    // Every one of the six targets is offered, and the pull is complete.
    assert_eq!(result.report().added().len(), 6);
    assert!(
        result
            .report()
            .omitted()
            .is_none_or(|mut o| o.next().is_none())
    );
    assert!(result.report().is_complete());
    // The description's schemas are carried whole, so no addition discloses a loss.
    assert!(result.report().added().all(|a| a.lossy().is_none()));
    let saved = pulled.value().text().into_owned();
    drop((result, pulled));
    drop(provider);
    let exchanges: serde_json::Value =
        serde_json::from_str(include_str!("crud-fixtures/exchanges.json")).unwrap();
    // The manual bindings take the native request; the pulled ones take the natural input
    // their member maps place.
    for (saved, input) in [(manual, "input"), (&saved, "natural")] {
        let draft = conformant(saved);
        assert_eq!(
            draft
                .source("recordsApi")
                .unwrap()
                .data()
                .unwrap()
                .get("document")
                .and_then(|v| v.as_str())
                .as_deref(),
            Some(description)
        );
        assert_eq!(draft.source("recordsApi").unwrap().kind(), kind);
        // Both authoring routes start with a fresh provider and source cache.
        for exchange in exchanges.as_array().unwrap() {
            let text = |field| exchange[field].as_str().unwrap();
            let path = text("path");
            let method = text("method").to_ascii_lowercase();
            let binding = draft
                .bindings()
                .unwrap()
                .into_iter()
                .find(|b| {
                    let data = b.data().unwrap();
                    data.get("path").and_then(|v| v.as_str()).as_deref() == Some(path)
                        && data.get("method").and_then(|v| v.as_str()).as_deref() == Some(&method)
                })
                .unwrap();
            let context = context(
                &JsonValue::parse(
                    serde_json::json!({"credentials":{"https://crud.example.test":{"Token":"crud-token"}}})
                        .to_string(),
                )
                .unwrap(),
            );
            for operation_path in [false, true] {
                let calls = Rc::new(Cell::new(0));
                let recorded = calls.clone();
                let expected = exchange.clone();
                let provider = OpenApi::default().with_transport(
                    move |request: PreparedRequest, cancel: Cancellation| {
                        let recorded = recorded.clone();
                        let expected = expected.clone();
                        async move {
                            #[cfg(all(target_arch = "wasm32", feature = "wasm-probe"))]
                            wasm_bindgen_futures::JsFuture::from(js_sys::Promise::resolve(
                                &wasm_bindgen::JsValue::NULL,
                            ))
                            .await
                            .unwrap();
                            request
                                .invoke(
                                    cancel,
                                    &HostCapabilities::programmable(),
                                    move |wire, _| async move {
                                        recorded.set(recorded.get() + 1);
                                        assert_eq!(
                                            wire.method().as_str(),
                                            expected["method"].as_str().unwrap()
                                        );
                                        assert_eq!(
                                            wire.target(),
                                            expected["target"].as_str().unwrap()
                                        );
                                        assert_eq!(
                                            wire.body().map(AsRef::as_ref),
                                            expected["request"].as_str().map(str::as_bytes)
                                        );
                                        let auth: Vec<_> = wire
                                            .headers()
                                            .iter()
                                            .filter(|h| {
                                                h.name().eq_ignore_ascii_case("authorization")
                                            })
                                            .collect();
                                        if expected["method"] == "PATCH" {
                                            assert_eq!(auth.len(), 1);
                                            assert_eq!(auth[0].value(), b"Bearer crud-token");
                                        } else {
                                            assert!(auth.is_empty());
                                        }
                                        let body = expected["response"].as_str().unwrap();
                                        let mut response = ResponseInput::new(
                                            expected["status"].as_u64().unwrap() as u16,
                                            if body.is_empty() {
                                                vec![]
                                            } else {
                                                vec![Header::new(
                                                    "content-type",
                                                    "application/json",
                                                )]
                                            },
                                            Arc::from(body.as_bytes()),
                                            BodyState::Complete,
                                            Provenance::Wire,
                                        );
                                        response.header_delivery = HeaderDelivery::Complete;
                                        TransportResult {
                                            response: Some(response),
                                            upload: UploadState::Complete,
                                            error_detail: None,
                                        }
                                    },
                                )
                                .await
                        }
                    },
                );
                let output = if operation_path {
                    let invoker = invoker(saved, provider);
                    let operation_key = binding.operation_key();
                    call(
                        &invoker,
                        invoker
                            .operation(&operation_key)
                            .with_context(context.clone()),
                        text(input),
                    )
                    .await
                    .unwrap()
                } else {
                    let request = BindingRequest::new(draft.clone(), binding.key())
                        .with_context(context.clone());
                    let job = provider.invoke(request, CancellationToken::new()).unwrap();
                    finite(job, JsonValue::parse(text(input)).unwrap())
                        .await
                        .unwrap()
                        .map(|value| value.text().into_owned())
                };
                assert_eq!(output.as_deref(), exchange["output"].as_str());
                assert_eq!(calls.get(), 1);
            }
        }
    }
}
