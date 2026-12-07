//! The native request: without `input` in the binding, the operation's input value is an
//! object with optional `path`, `query`, `header`, `cookie` and `body` members. A member
//! map in `input` names the top-level input member that supplies each slot instead, as the
//! bindings a pull proposes do for their natural inputs. No schema of the description is
//! evaluated: a value's own JSON type selects how it is written.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::{ExternalSchemas, JsonValue, ValueOutcome};
use openbindings_invocation::BindingInvoker;
use openbindings_json_schema_evaluator::DefaultEvaluator;
use openbindings_openapi::{KIND_30, KIND_31, OpenApi};
use serde_json_compat::{Value, json};
use std::{cell::RefCell, collections::BTreeSet, rc::Rc, sync::Arc};

const EDITIONS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];

fn description(version: &str) -> String {
    let empty = json!({"204": {"description": "empty"}});
    json!({
        "openapi": version,
        "info": {"title": "Requests", "version": "1"},
        "servers": [{"url": "https://requests.example.test"}],
        "paths": {
            "/items/{id}": {"put": {
                "parameters": [
                    {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}},
                    {"name": "limit", "in": "query", "schema": {"type": "integer"}},
                    {"name": "q", "in": "query", "required": true, "schema": {"type": "string"}},
                    {"name": "id", "in": "query", "schema": {"type": "boolean"}}
                ],
                "requestBody": {"required": true, "content": {"application/json": {}}},
                "responses": empty
            }},
            "/notes": {
                "get": {"responses": empty},
                "post": {"requestBody": {"content": {"application/json": {}}}, "responses": empty}
            }
        }
    })
    .to_string()
}
/// A source of `kind`: its label and its data's JSON text.
struct Source {
    kind: &'static str,
    data: String,
}
fn source(kind: &'static str, version: &str) -> Source {
    Source {
        kind,
        data: json!({"document": description(version)}).to_string(),
    }
}
#[derive(Debug, PartialEq)]
struct Wire {
    method: String,
    target: String,
    headers: Vec<(String, Vec<u8>)>,
    body: Option<Vec<u8>>,
}
type Seen = Rc<RefCell<Vec<Wire>>>;
fn host(
    seen: Seen,
) -> impl Fn(PreparedRequest, Cancellation) -> std::pin::Pin<Box<dyn Future<Output = Outcome>>> {
    move |request, cancellation| {
        let seen = seen.clone();
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        seen.borrow_mut().push(Wire {
                            method: wire.method().as_str().to_owned(),
                            target: wire.target().to_owned(),
                            headers: wire
                                .headers()
                                .iter()
                                .map(|h| (h.name().to_ascii_lowercase(), h.value().to_vec()))
                                .collect(),
                            body: wire.body().map(|b| b.to_vec()),
                        });
                        let mut response = ResponseInput::new(
                            204,
                            vec![],
                            Arc::from([]),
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
    source: &Source,
    path: &str,
    method: &str,
    input: &str,
) -> Result<(), openbindings_invocation::InvocationError> {
    call_with(provider, source, path, method, &[input]).await
}
async fn call_with<P: BindingInvoker>(
    provider: P,
    source: &Source,
    path: &str,
    method: &str,
    inputs: &[&str],
) -> Result<(), openbindings_invocation::InvocationError> {
    let binding = json!({"path": path, "method": method});
    bound(provider, source, &binding, inputs).await
}
/// Invoke the binding with data `binding` once with each of `inputs`, then close input.
async fn bound<P: BindingInvoker>(
    provider: P,
    source: &Source,
    binding: &Value,
    inputs: &[&str],
) -> Result<(), openbindings_invocation::InvocationError> {
    let request = sdk::request(source.kind, &source.data, binding, None);
    let values = sdk::values(&provider, request, inputs).await?;
    assert!(values.is_empty(), "an empty response emits no value");
    Ok(())
}
fn query_pairs(target: &str) -> BTreeSet<&str> {
    target
        .split_once('?')
        .map_or("", |(_, q)| q)
        .split('&')
        .collect()
}

#[tokio::test]
async fn request_members_reach_their_locations_and_the_body() {
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        // Member order is immaterial, and one name may be declared in two locations.
        for input in [
            r#"{"path":{"id":"a b"},"query":{"q":"x","limit":10,"id":true},"body":{"n":9007199254740993}}"#,
            r#"{"body":{"n":9007199254740993},"query":{"id":true,"limit":10,"q":"x"},"path":{"id":"a b"}}"#,
        ] {
            call(&provider, &src, "/items/{id}", "put", input)
                .await
                .unwrap();
        }
        let seen = seen.borrow();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], seen[1]);
        assert_eq!(seen[0].method, "PUT");
        assert!(
            seen[0]
                .target
                .starts_with("https://requests.example.test/items/a%20b?")
        );
        assert_eq!(
            query_pairs(&seen[0].target),
            BTreeSet::from(["id=true", "limit=10", "q=x"])
        );
        assert_eq!(
            seen[0].body.as_deref(),
            Some(br#"{"n":9007199254740993}"#.as_slice())
        );
    }
}

#[tokio::test]
async fn empty_header_and_cookie_members_contribute_nothing() {
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        for input in [
            "{}",
            r#"{"header":{}}"#,
            r#"{"cookie":{}}"#,
            r#"{"path":{},"query":{},"header":{},"cookie":{}}"#,
        ] {
            call(&provider, &src, "/notes", "get", input).await.unwrap();
        }
        let seen = seen.borrow();
        assert_eq!(seen.len(), 4);
        assert!(seen.iter().all(|wire| *wire == seen[0]));
        assert_eq!(seen[0].target, "https://requests.example.test/notes");
        assert!(
            seen[0]
                .headers
                .iter()
                .all(|(name, _)| name != "cookie" && !name.starts_with("x-"))
        );
    }
}

#[tokio::test]
async fn header_and_cookie_members_name_no_declared_parameter() {
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        for input in [
            r#"{"header":{"X-Trace":"1"}}"#,
            r#"{"header":{"Accept":"application/json"}}"#,
            r#"{"cookie":{"session":"a"}}"#,
            r#"{"header":"X-Trace: 1"}"#,
            r#"{"header":null}"#,
            r#"{"cookie":[]}"#,
        ] {
            assert_eq!(
                call(&provider, &src, "/notes", "get", input)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{input}"
            );
        }
        assert!(seen.borrow().is_empty());
    }
}

#[tokio::test]
async fn values_outside_the_native_request_are_refused_before_any_request() {
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let accepted = r#"{"path":{"id":"a"},"query":{"q":"x"},"body":{}}"#;
        call(&provider, &src, "/items/{id}", "put", accepted)
            .await
            .unwrap();
        for input in [
            "null",
            "[]",
            r#""path""#,
            // The earlier `parameters` wrapper is a member this request does not have.
            r#"{"parameters":{"path":{"id":"a"},"query":{"q":"x"}},"body":{}}"#,
            r#"{"path":{"id":"a"},"query":{"q":"x"},"body":{},"extra":1}"#,
            r#"{"path":{"id":"a"},"query":{"q":"x"},"body":{},"headers":{}}"#,
            r#"{"path":"a","query":{"q":"x"},"body":{}}"#,
            r#"{"path":{"id":"a"},"query":[],"body":{}}"#,
            r#"{"path":{"id":"a"},"query":{"q":"x","other":"y"},"body":{}}"#,
            r#"{"path":{"id":"a","limit":1},"query":{"q":"x"},"body":{}}"#,
            // An empty path segment names another resource.
            r#"{"path":{"id":""},"query":{"q":"x"},"body":{}}"#,
            // An item or member value that is an array, an object or null under a style.
            r#"{"path":{"id":"a"},"query":{"q":[["x"]]},"body":{}}"#,
            r#"{"path":{"id":"a"},"query":{"q":[null,"x"]},"body":{}}"#,
            r#"{"path":{"id":"a"},"query":{"q":{"x":{"y":1}}},"body":{}}"#,
            // An undefined value for a path parameter, which is required, cannot be sent.
            r#"{"path":{"id":null},"query":{"q":"x"},"body":{}}"#,
            r#"{"path":{"id":[]},"query":{"q":"x"},"body":{}}"#,
            r#"{"path":{"id":{}},"query":{"q":"x"},"body":{}}"#,
            // Duplicate names stay refused.
            r#"{"path":{"id":"a"},"query":{"q":"x","q":"y"},"body":{}}"#,
            r#"{"path":{"id":"a"},"path":{"id":"a"},"query":{"q":"x"},"body":{}}"#,
            r#"{"path":{"id":"a"},"query":{"q":"x"},"body":{"n":1,"n":2}}"#,
            r#"{"path":{"id":"a"},"query":{"q":"x"},"body":{},"body":{}}"#,
        ] {
            assert_eq!(
                call(&provider, &src, "/items/{id}", "put", input)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{input}"
            );
        }
        assert_eq!(seen.borrow().len(), 1);
        // Arrays and objects of scalars are sent: numbers as their canonical numerals, and
        // object members in ascending order of their names.
        for (query, sent) in [
            (r#"{"q":[1e2,true,"a b"]}"#, "q=100&q=true&q=a%20b"),
            (r#"{"q":{"b":1.50,"a":"x"}}"#, "a=x&b=1.5"),
        ] {
            let input = format!(r#"{{"path":{{"id":"a"}},"query":{query},"body":{{}}}}"#);
            call(&provider, &src, "/items/{id}", "put", &input)
                .await
                .unwrap();
            let target = seen.borrow().last().unwrap().target.clone();
            assert_eq!(target.split_once('?').unwrap().1, sent, "{version} {query}");
        }
    }
}

#[tokio::test]
async fn an_undefined_optional_parameter_contributes_nothing() {
    // `null`, `[]` and `{}` are undefined values (RFC 6570 section 2.3): no query pair. The
    // empty string is not undefined and is sent as written.
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        for (limit, target) in [
            ("null", "https://requests.example.test/items/a?q=x"),
            ("[]", "https://requests.example.test/items/a?q=x"),
            ("{}", "https://requests.example.test/items/a?q=x"),
            (r#""""#, "https://requests.example.test/items/a?limit=&q=x"),
        ] {
            let input = format!(
                r#"{{"path":{{"id":"a"}},"query":{{"q":"x","limit":{limit}}},"body":{{}}}}"#
            );
            call(&provider, &src, "/items/{id}", "put", &input)
                .await
                .unwrap();
            assert_eq!(
                seen.borrow().last().unwrap().target,
                target,
                "{version} {limit}"
            );
        }
    }
}

#[tokio::test]
async fn values_are_written_by_their_own_json_type_whatever_the_schema_declares() {
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        // `id` is declared a string in the path and a boolean in the query, `limit` an
        // integer and `q` a string; nothing is validated or coerced against them.
        let input = r#"{"path":{"id":7},"query":{"q":true,"limit":"ten","id":"yes"},"body":{}}"#;
        call(&provider, &src, "/items/{id}", "put", input)
            .await
            .unwrap();
        call(
            &provider,
            &src,
            "/items/{id}",
            "put",
            r#"{"path":{"id":"a"},"query":{"q":"x","limit":1.5},"body":{}}"#,
        )
        .await
        .unwrap();
        let seen = seen.borrow();
        assert!(
            seen[0]
                .target
                .starts_with("https://requests.example.test/items/7?")
        );
        assert_eq!(
            query_pairs(&seen[0].target),
            BTreeSet::from(["id=yes", "limit=ten", "q=true"])
        );
        assert_eq!(
            query_pairs(&seen[1].target),
            BTreeSet::from(["limit=1.5", "q=x"])
        );
    }
}

#[tokio::test]
async fn a_member_map_fills_each_slot_from_the_input_member_it_names() {
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let map = json!({
            "path": "/items/{id}",
            "method": "put",
            "input": {
                "path": {"id": "itemId"},
                "query": {"q": "term", "limit": "limit", "id": {"const": true}},
                "body": "item"
            }
        });
        bound(
            &provider,
            &src,
            &map,
            &[r#"{"itemId":"a b","term":"x","limit":10,"item":{"n":9007199254740993},"secret":"never sent"}"#],
        )
        .await
        .unwrap();
        // An absent member omits its slot, and a member present as null supplies null.
        bound(
            &provider,
            &src,
            &map,
            &[r#"{"itemId":"a","term":"x","item":null}"#],
        )
        .await
        .unwrap();
        let seen = seen.borrow();
        assert_eq!(seen.len(), 2);
        assert!(
            seen[0]
                .target
                .starts_with("https://requests.example.test/items/a%20b?")
        );
        assert_eq!(
            query_pairs(&seen[0].target),
            BTreeSet::from(["id=true", "limit=10", "q=x"])
        );
        assert_eq!(
            seen[0].body.as_deref(),
            Some(br#"{"n":9007199254740993}"#.as_slice())
        );
        // Members the map does not name never reach the request.
        let text = format!("{seen:?}");
        assert!(!text.contains("never sent"), "{text}");
        assert_eq!(
            query_pairs(&seen[1].target),
            BTreeSet::from(["id=true", "q=x"])
        );
        assert_eq!(seen[1].body.as_deref(), Some(b"null".as_slice()));
    }
}

#[tokio::test]
async fn a_rest_body_carries_the_input_members_no_other_slot_names() {
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let map = json!({
            "path": "/items/{id}",
            "method": "put",
            "input": {"path": {"id": "id"}, "query": {"q": {"const": "fixed"}}, "body": "*"}
        });
        bound(
            &provider,
            &src,
            &map,
            &[r#"{"id":"a","title":"雪","n":1e2}"#],
        )
        .await
        .unwrap();
        bound(&provider, &src, &map, &[r#"{"id":"a"}"#])
            .await
            .unwrap();
        let seen = seen.borrow();
        assert_eq!(
            seen[0].target,
            "https://requests.example.test/items/a?q=fixed"
        );
        assert_eq!(
            seen[0].body.as_deref(),
            Some(r#"{"title":"雪","n":1e2}"#.as_bytes())
        );
        assert_eq!(seen[1].body.as_deref(), Some(b"{}".as_slice()));
    }
}

#[tokio::test]
async fn a_member_map_the_target_cannot_use_is_refused_before_any_request() {
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let input = r#"{"id":"a","q":"x","payload":{}}"#;
        for map in [
            // A slot naming a parameter the target does not declare in that location.
            json!({"path": {"id": "id", "q": "q"}, "body": "payload"}),
            json!({"path": {"id": "id"}, "query": {"q": "q", "other": "q"}, "body": "payload"}),
            json!({"path": {"id": "id"}, "query": {"q": "q"}, "header": {"X-Trace": "q"}, "body": "payload"}),
            json!({"path": {"id": "id"}, "query": {"q": "q"}, "cookie": {"session": "q"}, "body": "payload"}),
        ] {
            let binding = json!({"path": "/items/{id}", "method": "put", "input": map});
            assert_eq!(
                bound(&provider, &src, &binding, &[input])
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{map}"
            );
        }
        // A body slot for a target without a request body.
        let binding = json!({"path": "/notes", "method": "get", "input": {"body": "payload"}});
        assert_eq!(
            bound(&provider, &src, &binding, &[input])
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        // A required parameter or body whose member is absent cannot be sent.
        let binding = json!({"path": "/items/{id}", "method": "put",
            "input": {"path": {"id": "id"}, "query": {"q": "q"}, "body": "payload"}});
        for input in [r#"{"id":"a","payload":{}}"#, r#"{"id":"a","q":"x"}"#, "[]"] {
            assert_eq!(
                bound(&provider, &src, &binding, &[input])
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{input}"
            );
        }
        assert!(seen.borrow().is_empty());
    }
}

#[tokio::test]
async fn input_that_closes_without_a_value_makes_the_request_with_nothing_in_it() {
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        call_with(&provider, &src, "/notes", "get", &[])
            .await
            .unwrap();
        // An optional request body is simply absent.
        call_with(&provider, &src, "/notes", "post", &[])
            .await
            .unwrap();
        // The usual checks apply: required parameters and a required body stay required.
        assert_eq!(
            call_with(&provider, &src, "/items/{id}", "put", &[])
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        // A second value is refused before any request.
        assert_eq!(
            call_with(&provider, &src, "/notes", "get", &["{}", "{}"])
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        {
            let seen = seen.borrow();
            assert_eq!(seen.len(), 2);
            for (wire, method) in seen.iter().zip(["GET", "POST"]) {
                assert_eq!(wire.method, method);
                assert_eq!(wire.target, "https://requests.example.test/notes");
                assert_eq!(wire.body, None);
                assert!(wire.headers.iter().all(|(name, _)| name != "content-type"));
            }
        }
        // No value and an empty value make the same request.
        call(&provider, &src, "/notes", "post", "{}").await.unwrap();
        let seen = seen.borrow();
        assert_eq!(seen[2], seen[1]);
    }
}

#[tokio::test]
async fn an_absent_body_sends_no_content_and_a_null_body_sends_json_null() {
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        call(&provider, &src, "/notes", "post", "{}").await.unwrap();
        call(&provider, &src, "/notes", "post", r#"{"body":null}"#)
            .await
            .unwrap();
        // No request body is declared for this GET, so `body` names nothing it can carry.
        assert_eq!(
            call(&provider, &src, "/notes", "get", r#"{"body":null}"#)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        let seen = seen.borrow();
        assert_eq!(seen.len(), 2);
        let media = |wire: &Wire| {
            wire.headers
                .iter()
                .filter(|(name, _)| name == "content-type")
                .map(|(_, value)| value.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(seen[0].body, None);
        assert!(media(&seen[0]).is_empty());
        assert_eq!(seen[1].body.as_deref(), Some(b"null".as_slice()));
        assert_eq!(media(&seen[1]), [b"application/json".to_vec()]);
    }
}

#[tokio::test]
async fn a_pulled_operation_takes_natural_input_that_its_member_map_sends() {
    let expected = [
        (
            "/items/{id}",
            "put",
            json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "limit": {"type": "integer"},
                    "q": {"type": "string"},
                    "query_id": {"type": "boolean"},
                    "payload": {}
                },
                "required": ["id", "q", "payload"],
                "additionalProperties": false
            }),
            json!({"path": {"id": "id"}, "query": {"limit": "limit", "q": "q", "id": "query_id"}, "body": "payload"}),
        ),
        (
            "/notes",
            "post",
            json!({"type": "object", "properties": {"payload": {}}, "additionalProperties": false}),
            json!({"body": "payload"}),
        ),
        (
            "/notes",
            "get",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
            json!({}),
        ),
    ];
    for (kind, version) in EDITIONS {
        let src = source(kind, version);
        let (_, document) = sdk::pull(
            &OpenApi::default(),
            sdk::empty(kind, &src.data),
            sdk::SOURCE,
        )
        .await
        .ok()
        .unwrap();
        let binding = |path: &str, method: &str| {
            document
                .bindings()
                .unwrap()
                .into_iter()
                .find(|b| {
                    let data = b.data().unwrap();
                    data.get("path").unwrap().as_str() == Some(path)
                        && data.get("method").unwrap().as_str() == Some(method)
                })
                .unwrap()
        };
        for (path, method, schema, map) in &expected {
            let binding = binding(path, method);
            let operation = document.operation(binding.operation_key()).unwrap();
            let actual: Value =
                serde_json_compat::from_str(operation.input().unwrap().json().text()).unwrap();
            assert_eq!(&actual, schema, "{version} {method} {path}");
            let data: Value = serde_json_compat::from_str(binding.data().unwrap().text()).unwrap();
            assert_eq!(&data["input"], map, "{version} {method} {path}");
        }
        // The contract's verdicts agree with what the member map sends.
        let put = binding("/items/{id}", "put");
        let contract = document
            .operation(put.operation_key())
            .unwrap()
            .input()
            .unwrap()
            .prepare(&DefaultEvaluator::new(), &ExternalSchemas::default())
            .unwrap();
        for (input, satisfies) in [
            (r#"{"id":"a","q":"x","payload":{}}"#, true),
            (
                r#"{"id":"a","q":"x","limit":2,"query_id":false,"payload":null}"#,
                true,
            ),
            (r#"{"id":"a","payload":{}}"#, false),
            (r#"{"q":"x","payload":{}}"#, false),
            (r#"{"id":"a","q":"x"}"#, false),
            (r#"{"id":"a","q":"x","payload":{},"other":"y"}"#, false),
            // The native request is not the operation's input.
            (r#"{"path":{"id":"a"},"query":{"q":"x"},"body":{}}"#, false),
        ] {
            let outcome = contract.evaluate(&JsonValue::parse(input).unwrap());
            assert_eq!(
                matches!(outcome, ValueOutcome::Satisfies),
                satisfies,
                "{version} {input}"
            );
        }
        // The pulled binding sends natural input with no evaluator.
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let request = openbindings_invocation::BindingRequest::new(document.clone(), put.key());
        let values = sdk::values(
            &provider,
            request,
            &[r#"{"id":"a b","q":"x","limit":2,"query_id":true,"payload":{"n":1}}"#],
        )
        .await
        .unwrap();
        assert!(values.is_empty());
        let seen = seen.borrow();
        assert_eq!(seen[0].method, "PUT");
        assert_eq!(
            seen[0].target,
            "https://requests.example.test/items/a%20b?limit=2&q=x&id=true"
        );
        assert_eq!(seen[0].body.as_deref(), Some(br#"{"n":1}"#.as_slice()));
    }
}
