//! A host-side reason for a refusal: `OpenApi::pre_request` runs every step a call takes
//! before its first request and says what the call would do, sending nothing. A call
//! refused before any request still completes with the portable record alone,
//! `ERR_REFUSED` and no data; the reason is this implementation's static code.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvokerExt, BindingRequest, CancellationToken};
use openbindings_openapi::{KIND_31, OpenApi, Options, PreRequest};
use serde_json_compat::{Value, json};
use wire::{Seen, host};

const ORIGIN: &str = "https://pre.example.test";

fn document() -> Value {
    let empty = json!({"204": {"description": "empty"}});
    json!({
        "openapi": "3.1.2",
        "info": {"title": "Pre-request", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}},
        "paths": {
            "/items/{id}": {"get": {
                "parameters": [
                    {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}},
                    {"name": "q", "in": "query", "required": true, "schema": {"type": "string"}}
                ],
                "responses": empty
            }},
            "/items/mine": {"get": {"responses": empty}},
            "/text": {"post": {
                "requestBody": {"content": {"text/plain": {}}},
                "responses": empty
            }},
            "/secured": {"get": {
                "security": [{"Token": []}],
                "parameters": [{"name": "q", "in": "query", "required": true, "schema": {"type": "string"}}],
                "responses": empty
            }}
        }
    })
}

fn request(binding: Value, context: Option<Value>, kind: &str) -> BindingRequest {
    let data = sdk::source_data(&document(), None);
    sdk::request(kind, &data, &binding, context.as_ref())
}

/// What a case names, its binding data, context and input, and the reason it refuses for.
type Case = (
    &'static str,
    Value,
    Option<Value>,
    Option<&'static str>,
    &'static str,
);

fn input(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}

#[tokio::test]
async fn a_refusal_has_a_static_reason_outside_the_portable_record() {
    let items = json!({"path": "/items/{id}", "method": "get"});
    let secured = json!({"path": "/secured", "method": "get"});
    let token = |value: &str| json!({"credentials": {ORIGIN: {"Token": value}}});
    let cases: Vec<Case> = vec![
        (
            "a missing required parameter",
            items.clone(),
            None,
            Some(r#"{"path":{"id":"a"}}"#),
            "parameter-required-absent",
        ),
        (
            "an undeclared parameter",
            items.clone(),
            None,
            Some(r#"{"path":{"id":"a"},"query":{"q":"x","nope":1}}"#),
            "parameter-undeclared",
        ),
        (
            "a path expanding to a concrete key",
            items.clone(),
            None,
            Some(r#"{"path":{"id":"mine"},"query":{"q":"x"}}"#),
            "path-concrete-collision",
        ),
        (
            "a body of a JSON type its media cannot carry",
            json!({"path": "/text", "method": "post"}),
            None,
            Some(r#"{"body":7}"#),
            "body-unsendable",
        ),
        (
            "a misspelled binding member",
            json!({"path": "/items/{id}", "method": "get", "faliure": ["404"]}),
            None,
            None,
            "binding-data-invalid",
        ),
        (
            "an expression",
            json!({"path": "/items/{id}", "method": "get", "input": "{\"path\": {\"id\": id}}"}),
            None,
            None,
            "adaptation-unimplemented",
        ),
        (
            "a member map naming an undeclared parameter",
            json!({"path": "/items/{id}", "method": "get", "input": {"query": {"nope": "n"}}}),
            None,
            None,
            "member-map-unusable",
        ),
        (
            "a target the source does not enumerate",
            json!({"path": "/missing", "method": "get"}),
            None,
            None,
            "target-absent",
        ),
        (
            "a credentials key that is not a canonical origin",
            secured.clone(),
            Some(json!({"credentials": {format!("{ORIGIN}/"): {"Token": "abc"}}})),
            Some(r#"{"query":{"q":"x"}}"#),
            "credentials-origin-invalid",
        ),
        (
            "a bearer token that is not a b64token",
            secured.clone(),
            Some(token("not a token")),
            Some(r#"{"query":{"q":"x"}}"#),
            "credential-unsendable",
        ),
        (
            "a missing parameter on a secured target, before its challenge",
            secured.clone(),
            None,
            Some(r#"{}"#),
            "parameter-required-absent",
        ),
    ];
    for (case, binding, context, value, reason) in cases {
        let request = request(binding, context, KIND_31);
        let value = value.map(input);
        assert!(
            matches!(
                OpenApi::default().pre_request(&request, value.as_ref()),
                Ok(PreRequest::Refused(r)) if r == reason
            ),
            "{case}: {:?}",
            OpenApi::default().pre_request(&request, value.as_ref())
        );
        // The call itself completes with the portable record alone, and sends nothing.
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let inputs: Vec<&str> = value.as_ref().map(|v| v.text()).into_iter().collect();
        let (_, terminal) = sdk::drive(&provider, request, &inputs).await;
        let error = terminal.unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED", "{case}");
        assert!(error.data().is_none(), "{case}");
        assert!(seen.borrow().is_empty(), "{case}");
    }
}

#[test]
fn a_ready_call_a_challenge_and_other_endings_are_told_apart() {
    let provider = OpenApi::default();
    let items = json!({"path": "/items/{id}", "method": "get"});
    let secured = json!({"path": "/secured", "method": "get"});
    let ready = input(r#"{"path":{"id":"a"},"query":{"q":"x"}}"#);
    assert!(matches!(
        provider.pre_request(&request(items.clone(), None, KIND_31), Some(&ready)),
        Ok(PreRequest::Ready)
    ));
    let q = input(r#"{"query":{"q":"x"}}"#);
    let Ok(PreRequest::Challenge(challenge)) =
        provider.pre_request(&request(secured.clone(), None, KIND_31), Some(&q))
    else {
        panic!("a secured target without credentials is challenged");
    };
    assert!(challenge.value().value().get("schema").is_some());
    let context = json!({"credentials": {ORIGIN: {"Token": "abc"}}});
    assert!(matches!(
        provider.pre_request(&request(secured, Some(context), KIND_31), Some(&q)),
        Ok(PreRequest::Ready)
    ));
    // A retired label is an unknown kind, refused before anything else.
    assert!(matches!(
        provider.pre_request(&request(items.clone(), None, "local.openapi-3.1.r2"), None),
        Ok(PreRequest::Refused("unsupported-kind"))
    ));
    // A source the adapter cannot prepare gives its source check code.
    let mut options = Options::default();
    options.source_bytes = 16;
    assert!(matches!(
        OpenApi::new(options)
            .unwrap()
            .pre_request(&request(items.clone(), None, KIND_31), Some(&ready)),
        Ok(PreRequest::Refused("source-limit"))
    ));
    // An absent binding is its own portable error, not a refusal.
    let absent = BindingRequest::new(request(items, None, KIND_31).interface, "absent");
    assert_eq!(
        provider.pre_request(&absent, None).unwrap_err().code(),
        "ERR_BINDING_NOT_FOUND"
    );
}

#[tokio::test]
async fn preflight_predicts_from_the_binding_and_context_alone() {
    // A preflight reads no input and sends nothing: it returns the server or credential
    // challenge a call would meet, nothing when the call needs neither, and `ERR_REFUSED`
    // when every call of the binding with this context is refused.
    let provider = OpenApi::default().with_transport(
        |_: dynamic_openapi_client::transport::PreparedRequest, _| async {
            unreachable!("a preflight sends nothing") as dynamic_openapi_client::Outcome
        },
    );
    let preflight = |binding: Value, context: Option<Value>| {
        let request = request(binding, context, KIND_31);
        let provider = &provider;
        async move {
            provider
                .preflight(request, CancellationToken::new())
                .unwrap()
                .await
        }
    };
    let items = json!({"path": "/items/{id}", "method": "get"});
    let secured = json!({"path": "/secured", "method": "get"});
    assert!(preflight(items.clone(), None).await.unwrap().is_none());
    // The credential a call would ask for, whatever its input.
    let challenge = preflight(secured.clone(), None).await.unwrap().unwrap();
    let schema: Value =
        serde_json_compat::from_str(challenge.value().value().get("schema").unwrap().text())
            .unwrap();
    assert_eq!(sdk::credential_origin(&schema).as_deref(), Some(ORIGIN));
    let token = json!({"credentials": {ORIGIN: {"Token": "abc"}}});
    assert!(
        preflight(secured.clone(), Some(token))
            .await
            .unwrap()
            .is_none()
    );
    // Refusals that hold whatever the input.
    for (binding, context) in [
        (
            secured.clone(),
            Some(json!({"credentials": {format!("{ORIGIN}/"): {"Token": "abc"}}})),
        ),
        (
            secured,
            Some(json!({"credentials": {ORIGIN: {"Token": "not a token"}}})),
        ),
        (json!({"path": "/missing", "method": "get"}), None),
        (
            json!({"path": "/items/{id}", "method": "get", "faliure": ["404"]}),
            None,
        ),
    ] {
        assert_eq!(
            preflight(binding.clone(), context.clone())
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED",
            "{binding} {context:?}"
        );
    }
}

#[tokio::test]
async fn preflight_asks_for_a_server_among_several() {
    let mut document = document();
    document["servers"] = json!([{"url": ORIGIN}, {"url": "https://other.example.test"}]);
    let data = sdk::source_data(&document, None);
    let request = sdk::request(
        KIND_31,
        &data,
        &json!({"path": "/items/{id}", "method": "get"}),
        None,
    );
    let challenge = OpenApi::default()
        .with_transport(
            |_: dynamic_openapi_client::transport::PreparedRequest, _| async {
                unreachable!("a preflight sends nothing") as dynamic_openapi_client::Outcome
            },
        )
        .preflight(request, CancellationToken::new())
        .unwrap()
        .await
        .unwrap()
        .unwrap();
    let challenge = json!({"schema": serde_json_compat::from_str::<Value>(
        challenge.value().value().get("schema").unwrap().text()
    ).unwrap()});
    assert_eq!(
        sdk::server_choices(&challenge),
        ["https://other.example.test", ORIGIN]
    );
}
