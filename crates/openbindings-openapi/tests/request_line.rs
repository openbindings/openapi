//! What `PreparedSource::request_line` says of one binding, held against the request a call
//! sends, and the description that `PreparedSource::description` gives. Nothing leaves the
//! process.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_invocation::CancellationToken;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, RequestLine};
use serde_json_compat::{Value, json};
use wire::{Seen, host};

const KINDS: [(&str, &str); 4] = [
    (KIND_20, "2.0"),
    (KIND_30, "3.0.4"),
    (KIND_31, "3.1.2"),
    (KIND_32, "3.2.0"),
];

fn api(version: &str, paths: Value) -> Value {
    let info = json!({"title": "Orders", "version": "1"});
    if version == "2.0" {
        json!({"swagger": version, "info": info, "host": "api.example.test",
            "basePath": "/v1", "schemes": ["https"], "paths": paths})
    } else {
        json!({"openapi": version, "info": info,
            "servers": [{"url": "https://api.example.test/v1"}], "paths": paths})
    }
}

fn operation() -> Value {
    json!({"responses": {"204": {"description": "done"}}})
}

/// The answer for one binding of a source, each given as JSON text.
fn line(kind: &str, source: Option<&str>, binding: Option<&str>) -> Option<(String, String)> {
    let document = sdk::document(kind, source, binding);
    let source = document.source(sdk::SOURCE).unwrap();
    let prepared = OpenApi::default().prepare_source(source, &CancellationToken::new());
    assert_eq!(prepared.request_line("missing"), None);
    let RequestLine { method, path, .. } = prepared.request_line(sdk::BINDING)?;
    Some((method, path))
}

fn line_of(kind: &str, api: &Value, binding: &Value) -> Option<(String, String)> {
    let source = sdk::source_data(api, None);
    line(kind, Some(&source), Some(&binding.to_string()))
}

#[tokio::test]
async fn the_request_line_is_the_one_a_call_sends() {
    for (kind, version) in KINDS {
        let mut methods = vec!["get", "put", "post", "delete", "options", "head", "patch"];
        if kind != KIND_20 {
            methods.push("trace");
        }
        if kind == KIND_32 {
            methods.push("query");
        }
        let mut targets: Vec<(Value, Value)> = methods
            .into_iter()
            .map(|method| {
                (
                    json!({method: operation()}),
                    json!({"path": "/orders", "method": method}),
                )
            })
            .collect();
        if kind == KIND_32 {
            for method in ["PURGE", "Purge"] {
                targets.push((
                    json!({"additionalOperations": {method: operation()}}),
                    json!({"path": "/orders", "additionalMethod": method}),
                ));
            }
        }
        for (item, binding) in targets {
            let api = api(version, json!({"/orders": item}));
            let (method, path) = line_of(kind, &api, &binding).unwrap();
            assert_eq!(path, "/orders", "{kind} {binding}");
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let request = sdk::request(kind, &sdk::source_data(&api, None), &binding, None);
            let _ = sdk::drive(&provider, request, &[]).await;
            // The kinds refuse to send some methods, such as TRACE.
            if let Some(sent) = seen.borrow().first() {
                assert_eq!(sent.method, method, "{kind} {binding}");
                assert_eq!(sent.target, "https://api.example.test/v1/orders");
            } else {
                assert!(["TRACE", "QUERY"].contains(&&*method), "{kind} {binding}");
            }
        }
    }
}

#[test]
fn two_versions_differ_when_the_same_operation_sends_another_request() {
    let operations = json!({"get": operation(), "delete": operation()});
    for (kind, version) in KINDS {
        let api = api(
            version,
            json!({"/orders": operations, "/orders/{id}": operations}),
        );
        let at = |path: &str, method: &str| {
            line_of(kind, &api, &json!({"path": path, "method": method}))
        };
        assert_eq!(at("/orders", "get"), Some(("GET".into(), "/orders".into())));
        assert_ne!(at("/orders", "get"), at("/orders", "delete"));
        assert_ne!(at("/orders", "get"), at("/orders/{id}", "get"));
        // What else the binding says changes nothing here.
        let mapped = json!({"path": "/orders", "method": "get", "output": "$count($)"});
        assert_eq!(line_of(kind, &api, &mapped), at("/orders", "get"));
    }
}

#[test]
fn a_path_is_given_as_the_description_writes_it() {
    let long = format!("/{}", "x".repeat(100_000));
    for path in [
        "/a\u{1b}[31m\n\"b\"/\u{202e}c",
        "/käse/{id}",
        "/a%2Fb~c",
        &long,
    ] {
        for (kind, version) in KINDS {
            let api = api(version, json!({path: {"get": operation()}}));
            let given = line_of(kind, &api, &json!({"path": path, "method": "get"}));
            assert_eq!(given, Some(("GET".into(), path.into())), "{kind}");
        }
    }
}

#[test]
fn what_cannot_be_read_gives_no_answer() {
    for (kind, version) in KINDS {
        let api = api(version, json!({"/orders": {"get": operation()}}));
        let source = sdk::source_data(&api, None);
        let good = json!({"path": "/orders", "method": "get"}).to_string();
        assert!(line(kind, Some(&source), Some(&good)).is_some());
        for binding in [
            None,
            Some("null"),
            Some("[]"),
            Some("{}"),
            Some(r#"{"path":"/orders"}"#),
            Some(r#"{"path":"/orders","method":"delete"}"#),
            Some(r#"{"path":"/other","method":"get"}"#),
            Some(r#"{"path":"/orders","method":"GET"}"#),
            Some(r#"{"path":"/orders","method":7}"#),
            Some(r#"{"path":"/orders","method":"get","unknown":1}"#),
        ] {
            assert_eq!(
                line(kind, Some(&source), binding),
                None,
                "{kind} {binding:?}"
            );
        }
        for source in [
            None,
            Some("null"),
            Some("{}"),
            Some(r#"{"document":7}"#),
            Some(r#"{"document":{"openapi":"9.9.9","paths":{}}}"#),
            Some(r#"{"document":"{\"paths\":"}"#),
        ] {
            assert_eq!(line(kind, source, Some(&good)), None, "{kind} {source:?}");
        }
        // A document nested past the limits ends with no answer, not with a failure.
        let deep = format!("{}{}", "[".repeat(5_000), "]".repeat(5_000));
        let deep = json!({ "document": deep }).to_string();
        assert_eq!(line(kind, Some(&deep), Some(&good)), None, "{kind}");
    }
    assert_eq!(line("example.other", Some("{}"), Some("{}")), None);
}

#[test]
fn the_description_is_the_one_that_calls_use_or_the_error_says_why_there_is_none() {
    for (kind, version) in KINDS {
        let api = api(version, json!({"/orders": {"get": operation()}}));
        let field = if version == "2.0" {
            "swagger"
        } else {
            "openapi"
        };
        let yaml = format!(
            "{field}: \"{version}\"\ninfo: {{title: Orders, version: \"1\"}}\npaths:\n  /orders:\n    get:\n      responses:\n        \"204\": {{description: done}}\n"
        );
        for document in [api.clone(), json!(api.to_string()), json!(yaml)] {
            let document = sdk::document(kind, Some(&sdk::source_data(&document, None)), None);
            let source = document.source(sdk::SOURCE).unwrap();
            let prepared = OpenApi::default().prepare_source(source, &CancellationToken::new());
            assert!(prepared.error().is_none(), "{kind}");
            let read = prepared.description().unwrap();
            let summary = read
                .root()
                .pointer("/paths/~1orders/get/responses/204/description");
            assert_eq!(summary.unwrap().as_str(), Some("done"), "{kind}");
        }
        for unread in ["paths: [", "openapi: 9.9.9"] {
            let data = sdk::source_data(&json!(unread), None);
            let document = sdk::document(kind, Some(&data), None);
            let source = document.source(sdk::SOURCE).unwrap();
            let prepared = OpenApi::default().prepare_source(source, &CancellationToken::new());
            assert!(prepared.description().is_none(), "{kind}");
            assert!(prepared.error().is_some(), "{kind}");
        }
    }
}
