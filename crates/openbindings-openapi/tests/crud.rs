//! Finite success correspondence, independently specified at the public interface seam.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::JsonValue;
use openbindings_invocation::CancellationToken;
use openbindings_openapi::{CODE_RESPONSE, CODE_STATUS, KIND_30, KIND_31, OpenApi};
use serde_json_compat::{Value, json};
use std::{cell::Cell, rc::Rc, sync::Arc};

/// A source of `kind`: its label and its data's JSON text.
struct Source {
    kind: &'static str,
    data: String,
}
fn source(v30: bool, method: &str, responses: Value, body: bool) -> Source {
    let mut op = json!({"responses":responses});
    if body {
        op["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{}}}});
    }
    let doc = json!({"openapi":if v30 {"3.0.4"} else {"3.1.2"},"info":{"title":"CRUD boundaries","version":"1"},"servers":[{"url":"https://crud.example.test"}],"paths":{"/records":{method:op}},"components":{"responses":{"Empty":{"description":"no representation"}}}});
    Source {
        kind: if v30 { KIND_30 } else { KIND_31 },
        data: json!({"document":doc.to_string()}).to_string(),
    }
}
fn json_response() -> Value {
    json!({"description":"JSON","content":{"application/json":{}}})
}
fn empty_response() -> Value {
    json!({"description":"no representation"})
}
struct Delivery {
    status: u16,
    body: &'static str,
    state: BodyState,
    headers: HeaderDelivery,
}
async fn invoke(
    src: &Source,
    method: &str,
    input: &str,
    delivery: Delivery,
    cancelled: bool,
) -> (Result<Vec<String>, String>, usize) {
    let count = Rc::new(Cell::new(0));
    let recorded = count.clone();
    let expected_body = JsonValue::parse(input)
        .unwrap()
        .get("body")
        .map(|v| v.text().as_bytes().to_vec());
    let provider =
        OpenApi::default().with_transport(move |request: PreparedRequest, cancel: Cancellation| {
            let recorded = recorded.clone();
            let expected_body = expected_body.clone();
            async move {
                request
                    .invoke(
                        cancel,
                        &HostCapabilities::programmable(),
                        move |wire, _| async move {
                            recorded.set(recorded.get() + 1);
                            assert_eq!(wire.body().map(AsRef::as_ref), expected_body.as_deref());
                            let mut response = ResponseInput::new(
                                delivery.status,
                                vec![Header::new("content-type", "application/json")],
                                Arc::from(delivery.body.as_bytes()),
                                delivery.state,
                                Provenance::Wire,
                            );
                            response.header_delivery = delivery.headers;
                            TransportResult {
                                response: Some(response),
                                upload: UploadState::Complete,
                                error_detail: None,
                            }
                        },
                    )
                    .await
            }
        });
    let binding = json!({"path":"/records","method":method});
    let control = CancellationToken::new();
    if cancelled {
        control.cancel();
    }
    let request = sdk::request(src.kind, &src.data, &binding, None);
    let (output, outcome) = sdk::drive_with(&provider, request, &[input], control).await;
    match outcome {
        Ok(()) => (Ok(output), count.get()),
        Err(e) => {
            assert!(output.is_empty());
            (Err(e.code().into()), count.get())
        }
    }
}
async fn run(
    src: &Source,
    method: &str,
    input: &str,
    status: u16,
    body: &'static str,
) -> (Result<Vec<String>, String>, usize) {
    invoke(
        src,
        method,
        input,
        Delivery {
            status,
            body,
            state: BodyState::Complete,
            headers: HeaderDelivery::Complete,
        },
        false,
    )
    .await
}

#[tokio::test]
async fn crud_methods_preserve_required_absent_and_null_bodies() {
    for v30 in [true, false] {
        for method in ["put", "patch"] {
            let src = source(v30, method, json!({"200":json_response()}), true);
            assert_eq!(
                run(&src, method, r#"{"body":null}"#, 200, "null").await,
                (Ok(vec!["null".into()]), 1)
            );
            assert_eq!(
                run(&src, method, "{}", 200, "null").await,
                (Err("ERR_REFUSED".into()), 0)
            );
        }
        let src = source(v30, "delete", json!({"204":empty_response()}), true);
        // The upstream editions deliberately differ on DELETE requestBody.
        for body in [false, true] {
            let result = run(
                &src,
                "delete",
                if body { r#"{"body":null}"# } else { "{}" },
                204,
                "",
            )
            .await;
            assert_eq!(
                result,
                if body != v30 {
                    (Ok(vec![]), 1)
                } else {
                    (Err("ERR_REFUSED".into()), 0)
                }
            );
        }
    }
}

// The received response decides: exact, range and `default` declarations, and their
// content or its absence, change nothing about how a 2xx is read. A typed empty JSON
// representation fails to decode. A 204 carries no content and content on a 205 fails.
#[tokio::test]
async fn declarations_never_change_how_a_response_is_read() {
    for v30 in [true, false] {
        for (responses, status, bytes, expected) in [
            (json!({"202":empty_response()}), 202, "", Err(CODE_RESPONSE)),
            (
                json!({"202":empty_response()}),
                202,
                "null",
                Ok(vec!["null".into()]),
            ),
            (json!({"200":json_response()}), 200, "", Err(CODE_RESPONSE)),
            (
                json!({"200":json_response()}),
                200,
                "null",
                Ok(vec!["null".into()]),
            ),
            (json!({"200":json_response()}), 200, "{", Err(CODE_RESPONSE)),
            (
                json!({"201":empty_response(),"2XX":json_response(),"default":empty_response()}),
                201,
                "",
                Err(CODE_RESPONSE),
            ),
            (
                json!({"201":empty_response(),"2XX":json_response(),"default":empty_response()}),
                202,
                "",
                Err(CODE_RESPONSE),
            ),
            (
                json!({"200":json_response(),"2XX":empty_response()}),
                200,
                "null",
                Ok(vec!["null".into()]),
            ),
            (
                json!({"200":json_response(),"2XX":empty_response()}),
                202,
                "",
                Err(CODE_RESPONSE),
            ),
            (
                json!({"default":empty_response()}),
                202,
                "",
                Err(CODE_RESPONSE),
            ),
            (
                json!({"default":empty_response()}),
                202,
                "null",
                Ok(vec!["null".into()]),
            ),
            (
                json!({"202":{"$ref":"#/components/responses/Empty"}}),
                202,
                "",
                Err(CODE_RESPONSE),
            ),
            (
                json!({"200":json_response()}),
                201,
                "null",
                Ok(vec!["null".into()]),
            ),
            (json!({"200":json_response()}), 201, "", Err(CODE_RESPONSE)),
            (json!({"204":empty_response()}), 204, "", Ok(vec![])),
            // HTTP framing gives a 204 no content: delivered bytes are no complete answer.
            (
                json!({"204":empty_response()}),
                204,
                "null",
                Err("ERR_EXECUTION_FAILED"),
            ),
            (json!({"205":empty_response()}), 205, "", Ok(vec![])),
            (
                json!({"205":empty_response()}),
                205,
                "null",
                Err(CODE_RESPONSE),
            ),
            (
                json!({"2XX":json_response()}),
                205,
                "null",
                Err(CODE_RESPONSE),
            ),
        ] {
            let src = source(v30, "put", responses, false);
            let (result, calls) = run(&src, "put", "{}", status, bytes).await;
            assert_eq!(calls, 1);
            assert_eq!(
                result,
                expected.map_err(str::to_owned),
                "v30={v30}, status={status}, bytes={bytes}"
            );
        }
        let src = source(v30, "delete", json!({"default":empty_response()}), false);
        assert_eq!(
            run(&src, "delete", "{}", 409, "").await,
            (Err(CODE_STATUS.into()), 1)
        );
    }
}

#[tokio::test]
async fn empty_delivery_still_requires_complete_evidence_and_obeys_cancellation() {
    for v30 in [true, false] {
        let src = source(v30, "delete", json!({"202":empty_response()}), false);
        for (state, headers, cancelled, error, calls) in [
            (
                BodyState::Truncated,
                HeaderDelivery::Complete,
                false,
                "ERR_EXECUTION_FAILED",
                1,
            ),
            (
                BodyState::Complete,
                HeaderDelivery::Unspecified,
                false,
                "ERR_EXECUTION_FAILED",
                1,
            ),
            (
                BodyState::Complete,
                HeaderDelivery::Complete,
                true,
                "ERR_CANCELLED",
                0,
            ),
        ] {
            assert_eq!(
                invoke(
                    &src,
                    "delete",
                    "{}",
                    Delivery {
                        status: 202,
                        body: "",
                        state,
                        headers
                    },
                    cancelled
                )
                .await,
                (Err(error.into()), calls)
            );
        }
    }
}

#[tokio::test]
async fn bodyless_methods_are_offered_and_response_media_do_not_exclude() {
    for v30 in [true, false] {
        for method in ["head", "options", "trace"] {
            let src = source(v30, method, json!({"202":empty_response()}), false);
            let result = sdk::pulled(&OpenApi::default(), src.kind, &src.data).await;
            assert_eq!(sdk::added(&result).len(), 1, "{method}");
            let expected = if method == "head" {
                Ok(vec![])
            } else {
                Err(CODE_RESPONSE.to_owned())
            };
            assert_eq!(run(&src, method, "{}", 202, "").await, (expected, 1));
            assert_eq!(run(&src, method, "{}", 204, "").await, (Ok(vec![]), 1));
        }
        // A declared non-JSON success media no longer excludes the operation: the
        // received response decides, and this one is JSON.
        let src = source(
            v30,
            "patch",
            json!({"200":{"description":"text","content":{"text/plain":{}}}}),
            true,
        );
        assert_eq!(
            run(&src, "patch", r#"{"body":{}}"#, 200, "{}").await,
            (Ok(vec!["{}".into()]), 1)
        );
    }
}

#[tokio::test]
async fn usable_crud_targets_survive_unsupported_neighbors_and_analysis_limits_hold() {
    for v30 in [true, false] {
        let mut src = source(v30, "put", json!({"200":json_response()}), false);
        let data: Value = serde_json_compat::from_str(&src.data).unwrap();
        let mut document: Value =
            serde_json_compat::from_str(data["document"].as_str().unwrap()).unwrap();
        document["paths"]["/unimplemented"] = json!({"trace":{"parameters":[{"in":"cookie","name":"sid","required":true,"schema":{"type":"string"}}],"responses":{"200":empty_response()}}});
        src.data = json!({"document":document.to_string()}).to_string();
        let result = sdk::pulled(&OpenApi::default(), src.kind, &src.data).await;
        assert_eq!(sdk::added(&result).len(), 1);
        let omitted = sdk::omissions(&result);
        assert_eq!(omitted.len(), 1);
        // A TRACE target requiring a cookie cannot be sent (OA31-109): a kind rule leaves
        // it out, which does not keep the pull from being complete.
        assert_eq!(omitted[0].1, "excluded");
        assert!(result.report().is_complete());
        assert_eq!(
            run(&src, "put", "{}", 200, "null").await,
            (Ok(vec!["null".into()]), 1)
        );
        let mut options = openbindings_openapi::Options::default();
        options.result_bytes = 1;
        let provider = OpenApi::new(options).unwrap();
        assert!(
            sdk::pull(&provider, sdk::empty(src.kind, &src.data), sdk::SOURCE)
                .await
                .is_err()
        );
    }
}
