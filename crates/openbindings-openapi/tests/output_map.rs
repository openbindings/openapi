//! The output member map: `output` as an object of the response view's shape, each value
//! naming the output member that holds it. A complete final 2xx becomes an object: the
//! `body` member holds the value its content becomes, omitted without content, or `"*"`
//! places the members of an object value in it; each `header` member holds that field's
//! value in the response view, omitted when the field is absent. The status is never
//! available, and nothing is evaluated. A value that is not an object under `"*"`, or a
//! spread member sharing a header member's name, completes with the kind's response code.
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
use openbindings_openapi::{CODE_RESPONSE, CODE_STATUS, KIND_30, KIND_31, OpenApi};
use serde_json_compat::{Value, json};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];

fn source(version: &str) -> String {
    let document = json!({
        "openapi": version,
        "info": {"title": "Output maps", "version": "1"},
        "servers": [{"url": "https://output.example.test"}],
        "paths": {"/tasks": {"get": {"responses": {
            "200": {"description": "ok", "content": {"application/json": {}}},
            "404": {"description": "missing", "content": {"application/json": {}}}
        }}}}
    });
    json!({"document": document.to_string()}).to_string()
}

/// Invoke `GET /tasks` with `output`, answered with `status`, `headers` and `body`; the
/// values emitted as exact JSON, or the terminal code.
async fn respond(
    kind: &str,
    version: &str,
    binding: Value,
    status: u16,
    headers: &[(&str, &str)],
    body: &str,
) -> Result<Vec<JsonValue>, String> {
    let headers: Vec<Header> = headers
        .iter()
        .map(|(name, value)| Header::new(*name, value.as_bytes()))
        .collect();
    let body = body.as_bytes().to_vec();
    let provider = OpenApi::default().with_transport(
        move |request: PreparedRequest, cancellation: Cancellation| {
            let (headers, body) = (headers.clone(), body.clone());
            async move {
                request
                    .invoke(
                        cancellation,
                        &HostCapabilities::programmable(),
                        move |_, _| async move {
                            let mut response = ResponseInput::new(
                                status,
                                headers,
                                body.into(),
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
    let request = sdk::request(kind, &source(version), &binding, None);
    let (values, terminal) = sdk::drive(&provider, request, &[]).await;
    match terminal {
        Ok(()) => Ok(values
            .iter()
            .map(|v| JsonValue::parse(v).unwrap())
            .collect()),
        Err(error) => {
            assert!(values.is_empty());
            assert!(error.data().is_none());
            Err(error.code().to_owned())
        }
    }
}

fn one(expected: &str) -> Result<Vec<JsonValue>, String> {
    Ok(vec![JsonValue::parse(expected).unwrap()])
}
fn same(a: &Result<Vec<JsonValue>, String>, b: &Result<Vec<JsonValue>, String>) -> bool {
    match (a, b) {
        (Ok(a), Ok(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.semantic_eq(b) == Some(true))
        }
        (Err(a), Err(b)) => a == b,
        _ => false,
    }
}

#[tokio::test]
async fn a_2xx_becomes_an_object_of_its_content_and_header_fields() {
    let binding = |output: Value| json!({"path": "/tasks", "method": "get", "output": output});
    let json = ("Content-Type", "application/json");
    for (kind, version) in KINDS {
        for (output, status, headers, body, expected) in [
            // The content's value under a member, and a field beside it, named ignoring case.
            (
                json!({"body": "task", "header": {"ETag": "etag"}}),
                200,
                vec![json, ("etag", "\"v3\"")],
                r#"{"id":"t-1","n":9007199254740993}"#,
                one(r#"{"etag":"\"v3\"","task":{"id":"t-1","n":9007199254740993}}"#),
            ),
            // `"*"` places an object's members, and a field joins them.
            (
                json!({"body": "*", "header": {"location": "location"}}),
                201,
                vec![json, ("Location", "/tasks/t-9")],
                r#"{"id":"t-9","done":false}"#,
                one(r#"{"done":false,"id":"t-9","location":"/tasks/t-9"}"#),
            ),
            // Without content or the field, the object is empty.
            (
                json!({"body": "task", "header": {"etag": "etag"}}),
                204,
                vec![],
                "",
                one("{}"),
            ),
            // Repeated field lines join with `, ` in the order received.
            (
                json!({"header": {"x-tag": "tags"}}),
                200,
                vec![json, ("X-Tag", "a"), ("x-tag", "b")],
                "1",
                one(r#"{"tags":"a, b"}"#),
            ),
            // Fields hosts differ in exposing are absent: framing, cookies and the fields
            // `Connection` nominates.
            (
                json!({"header": {
                    "content-length": "length",
                    "set-cookie": "cookie",
                    "x-hop": "hop",
                    "content-type": "type"
                }}),
                200,
                vec![
                    json,
                    ("Content-Length", "1"),
                    ("Set-Cookie", "a=b"),
                    ("Connection", "X-Hop"),
                    ("X-Hop", "1"),
                ],
                "1",
                one(r#"{"type":"application/json"}"#),
            ),
            // A value that is not an object cannot be spread.
            (
                json!({"body": "*"}),
                200,
                vec![json],
                "[1,2]",
                Err(CODE_RESPONSE.to_owned()),
            ),
            // A spread member sharing a header member's name cannot become a value, whether
            // or not that field is present in the response (R3-2).
            (
                json!({"body": "*", "header": {"etag": "etag"}}),
                200,
                vec![json, ("ETag", "\"v3\"")],
                r#"{"etag":"body"}"#,
                Err(CODE_RESPONSE.to_owned()),
            ),
            (
                json!({"body": "*", "header": {"etag": "etag"}}),
                200,
                vec![json],
                r#"{"etag":"body"}"#,
                Err(CODE_RESPONSE.to_owned()),
            ),
            // The map shapes only a 2xx: an unmapped non-2xx keeps its code.
            (
                json!({"body": "task"}),
                404,
                vec![json],
                "{}",
                Err(CODE_STATUS.to_owned()),
            ),
        ] {
            let result = respond(
                kind,
                version,
                binding(output.clone()),
                status,
                &headers,
                body,
            )
            .await;
            assert!(
                same(&result, &expected),
                "{version} {output} {status}: {:?}",
                result.map(|v| v.iter().map(|v| v.text().into_owned()).collect::<Vec<_>>())
            );
        }
    }
}

#[tokio::test]
async fn a_failure_key_maps_a_non_2xx_to_its_content_value_unshaped() {
    for (kind, version) in KINDS {
        let binding = json!({"path": "/tasks", "method": "get", "output": {"body": "task"}, "failure": ["404"]});
        let result = respond(
            kind,
            version,
            binding,
            404,
            &[("Content-Type", "application/json")],
            r#"{"missing":true}"#,
        )
        .await;
        assert!(same(&result, &one(r#"{"missing":true}"#)), "{version}");
    }
}

#[test]
fn validation_names_only_headers_the_response_view_always_omits() {
    let fields = [
        "Set-Cookie",
        "Connection",
        "Keep-Alive",
        "Transfer-Encoding",
        "TE",
        "Trailer",
        "Upgrade",
        "Content-Length",
        "Content-Encoding",
    ];
    let headers: serde_json_compat::Map<_, _> = fields
        .into_iter()
        .chain(["X-Trace"])
        .map(|field| (field.to_owned(), serde_json_compat::json!(field)))
        .collect();
    let data = openbindings::JsonValue::parse(
        serde_json_compat::json!({"output":{"body":"*","header":headers}}).to_string(),
    )
    .unwrap();
    let warned: std::collections::BTreeSet<_> =
        openbindings_openapi::unexposed_output_headers(data.view())
            .map(|(name, _)| name)
            .collect();
    assert_eq!(warned, fields.into_iter().collect());
}
