//! Host diagnostics of real binding invocations and input-independent preflight checks.
#[path = "support/sdk.rs"]
mod sdk;
use sdk::{Call, TestCall};
#[path = "support/wire.rs"]
mod wire;
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvokerExt, BindingRequest, CancellationToken};
use openbindings_openapi::{KIND_30, KIND_31, OpenApi, Options};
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

async fn assert_connect_diagnostic(detail: &'static str, sentence: &str) {
    use openbindings_openapi::{
        Cancellation,
        transport::{HostCapabilities, PreparedRequest, TransportResult, UploadState},
    };
    let provider = OpenApi::default().with_transport(
        move |request: PreparedRequest, cancellation: Cancellation| async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    |_, _| async move {
                        TransportResult {
                            upload: UploadState::Unknown,
                            response: None,
                            error_detail: Some(detail.into()),
                        }
                    },
                )
                .await
        },
    );
    let request = request(json!({"path":"/items/mine","method":"get"}), None, KIND_31);
    let (result, diagnostic) = sdk::diagnosed(&provider, request, &["{}"]).await;
    assert_eq!(result.unwrap_err().code(), "ERR_EXECUTION_FAILED");
    let diagnostic = diagnostic.unwrap();
    assert!(diagnostic.to_string().starts_with(sentence), "{diagnostic}");
    assert_eq!(sdk::openapi(&diagnostic).remedy().kind(), "service");
    assert!(sdk::openapi(&diagnostic).response().is_none());
}

#[tokio::test]
async fn dns_failure_names_resolution() {
    assert_connect_diagnostic(
        "DNS resolution failed",
        "DNS resolution failed before the transport sent the request.",
    )
    .await;
}

#[tokio::test]
async fn connection_refusal_names_the_connection() {
    assert_connect_diagnostic(
        "connection refused",
        "The connection was refused before the transport sent the request.",
    )
    .await;
}

#[tokio::test]
async fn tls_failure_names_session_establishment() {
    assert_connect_diagnostic(
        "TLS establishment failed",
        "The transport could not establish a TLS session before sending the request.",
    )
    .await;
}

#[tokio::test]
async fn an_unclassified_connect_failure_keeps_its_sentence() {
    assert_connect_diagnostic(
        "connection or TLS establishment failed",
        "The transport could not establish the connection or TLS session.",
    )
    .await;
}

#[tokio::test]
async fn a_style_parameter_explains_an_empty_object_or_names_a_nested_member() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        check_pageable(kind, version).await;
    }
}

#[tokio::test]
async fn a_nested_header_member_remedy_uses_the_declared_header_spelling() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let api = json!({"openapi":version,"info":{"title":"Headers","version":"1"},
            "servers":[{"url":ORIGIN}],"paths":{"/items":{"get":{"parameters":[
                {"name":"X-Filter","in":"header","schema":{"type":"object"}}],
                "responses":{"204":{"description":"ok"}}}}}});
        let data = sdk::source_data(&api, None);
        let binding =
            json!({"path":"/items","method":"get","input":{"header":{"x-filter":"filter"}}});
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let request = sdk::request(kind, &data, &binding, None);
        let (_, why) = sdk::diagnosed(&provider, request, &[r#"{"filter":{"sort":["a"]}}"#]).await;
        let message = why.unwrap().to_string();
        assert!(
            message.starts_with(r#"The header parameter "X-Filter""#),
            "{message}"
        );
        assert!(
            message.contains(r#"leave "sort" out of "X-Filter""#),
            "{message}"
        );
        assert!(seen.borrow().is_empty());
    }
}

async fn check_pageable(kind: &str, version: &str) {
    let document = json!({"openapi":version,"info":{"title":"Pets","version":"1"},
    "servers":[{"url":ORIGIN}],"paths":{"/json/pets":{"get":{
        "operationId":"listPets","parameters":[{"name":"pageable","in":"query",
            "required":true,"schema":{"type":"object","properties":{
                "page":{"type":"integer","minimum":0},
                "size":{"type":"integer","minimum":1},
                "sort":{"type":"array","items":{"type":"string"}}
            }}}],"responses":{"204":{"description":"empty"}}
    }}}});
    let data = sdk::source_data(&document, None);
    let binding =
        json!({"path":"/json/pets","method":"get","input":{"query":{"pageable":"pageable"}}});
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    for (value, code, sentence) in [
        (
            r#"{"pageable":{}}"#,
            "parameter-required-absent",
            "The query parameter \"pageable\" is required, and an empty object sends nothing under a style (OA31-055, OA31-061). Supply a nonempty object with a scalar member the parameter schema admits, such as {\"page\":0} when it declares a numeric page member.",
        ),
        (
            r#"{"pageable":{"page":0,"sort":["a,desc","b"]}}"#,
            "parameter-value-unsendable",
            "The query parameter \"pageable\" holds a value that cannot be sent: the object member \"sort\" has no serialization under a style because its value is an array, an object or null (OA31-059). If the operation's input allows it, leave \"sort\" out of \"pageable\" to send the remaining members.",
        ),
    ] {
        let request = sdk::request(kind, &data, &binding, None);
        let (result, why) = sdk::diagnosed(&provider, request, &[value]).await;
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        let why = why.unwrap();
        assert_eq!(sdk::openapi(&why).refusal().unwrap().code(), code);
        assert!(why.to_string().starts_with(sentence), "{why}");
    }
    let mut constant = binding.clone();
    constant["input"]["query"]["pageable"] = json!({"const":{}});
    let request = sdk::request(kind, &data, &constant, None);
    let openbindings_openapi::Preflight::Refused(why) =
        sdk::checked_preflight(&provider, &request).unwrap()
    else {
        panic!("expected a refusal of the empty constant");
    };
    assert_eq!(why.code(), "parameter-required-absent");
    assert_eq!(
        why.message(),
        Some(
            "The binding's member map gives the required query parameter \"pageable\" an empty object, which sends nothing under a style (OA31-055, OA31-061). Supply a nonempty object with a scalar member the parameter schema admits, such as {\"page\":0} when it declares a numeric page member."
        )
    );
    assert!(seen.borrow().is_empty());

    let request = sdk::request(kind, &data, &binding, None);
    let (result, why) =
        sdk::diagnosed(&provider, request, &[r#"{"pageable":{"page":0,"size":2}}"#]).await;
    assert!(result.is_ok());
    assert!(why.is_none());
    assert!(seen.borrow()[0].target.ends_with("?page=0&size=2"));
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
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let inputs: Vec<_> = value.into_iter().collect();
        let (result, reported) = sdk::diagnosed(&provider, request, &inputs).await;
        let error = result.unwrap_err();
        assert_eq!(
            error.to_json().unwrap().bytes(),
            br#"{"code":"ERR_REFUSED"}"#,
            "{case}"
        );
        let why = reported.expect(case);
        let refusal = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(refusal.code(), reason, "{case}");
        assert_eq!(Some(why.to_string().as_str()), refusal.message(), "{case}");
        assert!(!why.to_string().contains("not a token"));
        assert!(seen.borrow().is_empty(), "{case}");
    }
}

#[tokio::test]
async fn a_second_input_leaves_exactly_one_portable_error_frame() {
    use openbindings_invocation::OutputEvent;
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let request = request(json!({"path":"/items/mine","method":"get"}), None, KIND_31);
    let call = provider.invoke(request, CancellationToken::new()).unwrap();
    let control = call.control();
    let (mut sender, mut output) = call.split();
    let sending = async {
        for _ in 0..2 {
            sender.send(input("{}")).await.unwrap();
        }
        sender.close();
    };
    let reading = async {
        let frame = output.next_frame().await.unwrap();
        assert!(frame.binding.is_none());
        let OutputEvent::Error(error) = frame.event else {
            panic!("expected an error frame")
        };
        assert_eq!(
            error.to_json().unwrap().bytes(),
            br#"{"code":"ERR_REFUSED"}"#
        );
        assert!(output.next_frame().await.is_none());
    };
    tokio::join!(sending, reading);
    assert!(seen.borrow().is_empty());
    let why = control.diagnostic().unwrap();
    assert_eq!(
        sdk::openapi(&why).class(),
        Some(openbindings_openapi::RefusalClass::CannotBeSent)
    );
    assert!(why.to_string().contains("second input value"));
}

#[tokio::test]
async fn a_ready_call_a_challenge_and_other_endings_are_told_apart() {
    let provider = OpenApi::default();
    let items = json!({"path": "/items/{id}", "method": "get"});
    let secured = json!({"path": "/secured", "method": "get"});
    let ready = input(r#"{"path":{"id":"a"},"query":{"q":"x"}}"#);
    assert!(matches!(
        provider
            .call_result(&request(items.clone(), None, KIND_31), Some(&ready))
            .await,
        Ok(Call::Sent)
    ));
    let q = input(r#"{"query":{"q":"x"}}"#);
    let Ok(Call::Challenge(challenge)) = provider
        .call_result(&request(secured.clone(), None, KIND_31), Some(&q))
        .await
    else {
        panic!("a secured target without credentials is challenged");
    };
    assert!(challenge.value().value().get("schema").is_some());
    let context = json!({"credentials": {ORIGIN: {"Token": "abc"}}});
    assert!(matches!(
        provider
            .call_result(&request(secured, Some(context), KIND_31), Some(&q))
            .await,
        Ok(Call::Sent)
    ));
    // A retired label is an unknown kind, refused before anything else.
    assert!(matches!(
        provider.call_result(&request(items.clone(), None, "local.openapi-3.1.r2"), None).await,
        Ok(Call::Refused(ref refusal)) if refusal.code() == "unsupported-kind"
    ));
    // A source the adapter cannot prepare gives its source check code.
    let mut options = Options::default();
    options.source_bytes = 16;
    assert!(matches!(
        OpenApi::new(options)
            .unwrap()
            .call_result(&request(items.clone(), None, KIND_31), Some(&ready)).await,
        Ok(Call::Refused(ref refusal)) if refusal.code() == "source-limit"
    ));
    // An absent binding is its own portable error, not a refusal.
    let absent = BindingRequest::new(request(items, None, KIND_31).interface, "absent");
    assert_eq!(
        provider
            .call_result(&absent, None)
            .await
            .unwrap_err()
            .code(),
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
    let bad_destination = request(
        items.clone(),
        Some(json!({"server":{"baseUrl":"ftp://invalid.test"}})),
        KIND_31,
    );
    assert!(matches!(
        sdk::checked_preflight(&provider, &bad_destination),
        Ok(openbindings_openapi::Preflight::Refused(_))
    ));
    let bad_token = request(
        secured.clone(),
        Some(json!({"credentials":{ORIGIN:{"Token":"bad token"}}})),
        KIND_31,
    );
    assert!(matches!(sdk::checked_preflight(&provider, &bad_token),
        Ok(openbindings_openapi::Preflight::Refused(r)) if r.code() == "credential-unsendable"));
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
    // The declared servers, in document order.
    assert_eq!(
        sdk::server_choices(&challenge),
        [ORIGIN, "https://other.example.test"]
    );
}

/// The message a refusal carries, given that it refuses for `code`.
fn refusal_message(
    decided: Result<Call, openbindings_invocation::InvocationError>,
    code: &str,
) -> String {
    match decided {
        Ok(Call::Refused(ref refusal)) if refusal.code() == code => {
            let message = refusal.message().expect("a message").to_owned();
            assert_eq!(refusal.to_string(), format!("{code}: {message}"));
            message
        }
        other => panic!("{code}: {other:?}"),
    }
}

#[tokio::test]
async fn three_refusals_name_what_failed_and_never_a_supplied_value() {
    // A server variable outside its enum, an undeclared one or one that is not a string
    // (OA31-089); a body that cannot be sent under its media type (OA31-073, OA31-074); and
    // more parameters than this implementation takes in one request (OA31-006). Each message
    // names what the document or binding declares and the bounds, never what the caller
    // supplied.
    let empty = json!({"204": {"description": "empty"}});
    let stage = json!({"default": "stable", "enum": ["stable", "preview"]});
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Named", "version": "1"},
        "servers": [{"url": "https://{stage}.named.example.test", "variables": {"stage": stage}}],
        "paths": {
            "/plain": {"get": {"responses": empty}},
            "/multi": {"get": {
                "servers": [
                    {"url": "https://{stage}.one.example.test", "variables": {"stage": stage}},
                    {"url": "https://{region}.two.example.test", "variables": {"region": {"default": "eu", "enum": ["eu", "us"]}}}
                ],
                "responses": empty
            }},
            "/note": {"put": {
                "requestBody": {"required": true, "content": {"text/plain": {}}},
                "responses": empty
            }},
            "/table": {"put": {
                "requestBody": {"required": true, "content": {"text/csv": {}}},
                "responses": empty
            }},
            "/markdown": {"put":{"requestBody":{"required":true,"content":{"text/x-markdown":{}}},"responses":empty}},
            "/ascii-table": {"put": {
                "requestBody": {"required": true, "content": {"text/csv; charset=us-ascii": {}}},
                "responses": empty
            }},
            "/form": {"post": {
                "requestBody": {"required": true, "content": {"application/x-www-form-urlencoded": {
                    "schema": {"type": "object", "properties": {"file": {"type": "string"}}},
                    "encoding": {"file": {"contentType": "application/octet-stream"}}
                }}},
                "responses": empty
            }},
            "/search": {"get": {
                "parameters": [
                    {"name": "a", "in": "query", "schema": {"type": "string"}},
                    {"name": "b", "in": "query", "schema": {"type": "string"}},
                    {"name": "c", "in": "query", "schema": {"type": "string"}}
                ],
                "responses": empty
            }}
        }
    });
    let data = sdk::source_data(&document, None);
    let call =
        async |binding: Value, context: Option<Value>, value: Option<&str>, options: Options| {
            let request = sdk::request(KIND_31, &data, &binding, context.as_ref());
            let value = value.map(input);
            OpenApi::new(options)
                .unwrap()
                .call_result(&request, value.as_ref())
                .await
        };
    let plain = json!({"path": "/plain", "method": "get"});
    let variables = |v: Value| Some(json!({"server": {"variables": v}}));
    let unadmitted = "server-variables-unadmitted";
    // A value outside the enum names the variable and what the enum allows.
    let message = refusal_message(
        call(
            plain.clone(),
            variables(json!({"stage": "nightly"})),
            None,
            Options::default(),
        )
        .await,
        unadmitted,
    );
    assert_eq!(
        message,
        r#"Context gives the server variable "stage" of "https://{stage}.named.example.test" a value outside its enum, which allows "preview", "stable" (OA31-089). Set context at /server/variables."#
    );
    assert!(!message.contains("nightly"));
    // A name the server does not declare is never repeated; the declared ones are listed.
    let message = refusal_message(
        call(
            plain.clone(),
            variables(json!({"tenant-secret": "x"})),
            None,
            Options::default(),
        )
        .await,
        unadmitted,
    );
    assert_eq!(
        message,
        r#"Context gives a server variable the server "https://{stage}.named.example.test" does not declare; it declares "stage" (OA31-089). Set context at /server/variables."#
    );
    // Several servers, none admitting the values: each one's reason.
    let message = refusal_message(
        call(
            json!({"path": "/multi", "method": "get"}),
            variables(json!({"stage": "nightly"})),
            None,
            Options::default(),
        )
        .await,
        unadmitted,
    );
    assert_eq!(
        message,
        r#"No effective server admits the server variables context gives. Context gives the server variable "stage" of "https://{stage}.one.example.test" a value outside its enum, which allows "preview", "stable" (OA31-089). Context gives a server variable the server "https://{region}.two.example.test" does not declare; it declares "region" (OA31-089). Set context at /server/variables."#
    );
    // A text subtype other than text/plain carries no non-ASCII text without a charset;
    // bare text/plain sends it as UTF-8, labelled (OA31-074).
    let message = refusal_message(
        call(
            json!({"path": "/table", "method": "put"}),
            None,
            Some(r#"{"body":"café"}"#),
            Options::default(),
        )
        .await,
        "body-unsendable",
    );
    assert_eq!(
        message,
        "The body at /body cannot be sent as text/csv: it holds non-ASCII text, which needs charset=utf-8 in the media type (OA31-074). Set the binding's media to \"text/csv; charset=utf-8\" to send this text."
    );
    let csv_input = Some(r#"{"body":"café"}"#);
    let markdown = refusal_message(
        call(
            json!({"path":"/markdown","method":"put"}),
            None,
            csv_input,
            Options::default(),
        )
        .await,
        "body-unsendable",
    );
    assert!(
        markdown.contains(
            r#"Set the binding's media to "text/x-markdown; charset=utf-8" to send this text."#
        ),
        "{markdown}"
    );
    let explicit = json!({"path":"/table","method":"put","media":"text/csv; charset=utf-8"});
    assert!(matches!(
        call(explicit, None, csv_input, Options::default()).await,
        Ok(Call::Sent)
    ));
    let ascii = json!({"path":"/ascii-table","method":"put"});
    let message = refusal_message(
        call(ascii, None, csv_input, Options::default()).await,
        "body-unsendable",
    );
    assert!(message.contains("charset=us-ascii cannot carry"));
    assert!(!message.contains("Set the binding's media"));
    let note = json!({"path": "/note", "method": "put"});
    assert!(matches!(
        call(
            note.clone(),
            None,
            Some(r#"{"body":"café"}"#),
            Options::default()
        )
        .await,
        Ok(Call::Sent)
    ));
    let message = refusal_message(
        call(note, None, Some(r#"{"body":{"a":1}}"#), Options::default()).await,
        "body-unsendable",
    );
    assert!(
        message.contains("sends a string, and the body is not one (OA31-073)"),
        "{message}"
    );
    // A form body is an object (OA31-073).
    let form = json!({"path": "/form", "method": "post"});
    let message = refusal_message(
        call(
            form.clone(),
            None,
            Some(r#"{"body":"file=x"}"#),
            Options::default(),
        )
        .await,
        "body-unsendable",
    );
    assert_eq!(
        message,
        "The body at /body cannot be sent as application/x-www-form-urlencoded: a form body is an object, and the body is not one (OA31-073). Correct the invocation input at /body."
    );
    // A member names its input pointer, wherever a member map takes the body from.
    for (binding, at) in [
        (form.clone(), "/body/file"),
        (
            json!({"path": "/form", "method": "post", "input": {"body": "upload"}}),
            "/upload/file",
        ),
        (
            json!({"path": "/form", "method": "post", "input": {"body": "*"}}),
            "/file",
        ),
    ] {
        let value = match at {
            "/body/file" => r#"{"body":{"file":"not base64!"}}"#,
            "/upload/file" => r#"{"upload":{"file":"not base64!"}}"#,
            _ => r#"{"file":"not base64!"}"#,
        };
        let message = refusal_message(
            call(binding, None, Some(value), Options::default()).await,
            "body-unsendable",
        );
        assert_eq!(
            message,
            format!(
                "The body member at {at} cannot be sent as application/x-www-form-urlencoded: a URL-encoded binary field requires a canonical Base64 string (OA31-085, OA30-020). Correct the invocation input at {at}."
            )
        );
        assert!(!message.contains("not base64!"));
    }
    // The bound and the count, never the parameters.
    let mut options = Options::default();
    options.limits.reference_steps = 2;
    let message = refusal_message(
        call(
            json!({"path": "/search", "method": "get"}),
            None,
            Some(r#"{"query":{"a":"1","b":"2","c":"3"}}"#),
            options,
        )
        .await,
        "parameter-limit",
    );
    assert_eq!(
        message,
        "The request names 3 parameters, more than the 2 this implementation takes in one request (limits.reference_steps). Reduce the work or raise limits.reference_steps."
    );
}

/// A refusal's code, binding data, context and input, the message it carries, and a
/// supplied value it must not repeat.
type Named = (
    &'static str,
    Value,
    Option<Value>,
    Option<&'static str>,
    &'static str,
    &'static str,
);

#[tokio::test]
async fn every_other_refusal_names_what_failed_and_never_a_supplied_value() {
    // Each of these reasons names the parameter, path, scheme or member at fault and the
    // rule, as `body-unsendable` does; none repeats an input value, a context member or a
    // credential.
    let empty = json!({"204": {"description": "empty"}});
    let string = json!({"type": "string"});
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Named", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {
            "Token": {"type": "http", "scheme": "bearer"},
            "Login": {"type": "http", "scheme": "basic"}
        }},
        "paths": {
            "/search": {"get": {
                "parameters": [
                    {"name": "sort", "in": "query", "style": "spaceDelimited", "explode": false,
                        "schema": {"type": "array", "items": string}},
                    {"name": "pipes", "in": "query", "style": "pipeDelimited", "explode": false,
                        "schema": {"type": "array", "items": string}},
                    {"name": "commas", "in": "query", "style": "form", "explode": false,
                        "allowReserved": true, "schema": {"type": "array", "items": string}},
                    {"name": "q", "in": "query", "required": true, "schema": string},
                    {"name": "X-Tenant", "in": "header", "schema": {"type": "array"}}
                ],
                "responses": empty
            }},
            "/facets/{facets}": {"get": {
                "parameters": [{"name": "facets", "in": "path", "required": true, "schema": string}],
                "responses": empty
            }},
            "/labels/{tags}": {"get": {
                "parameters": [{"name": "tags", "in": "path", "required": true, "style": "label",
                    "explode": true, "schema": {"type": "array"}}],
                "responses": empty
            }},
            "/items/{id}": {"get": {
                "parameters": [{"name": "id", "in": "path", "required": true, "schema": string}],
                "responses": empty
            }},
            "/items/new": {"get": {"responses": empty}},
            "/secured": {"get": {"security": [{"Token": []}, {"Login": []}], "responses": empty}},
            "/plain": {"get": {
                "servers": [{"url": "http://plain.example.test"}],
                "security": [{"Token": []}],
                "responses": empty
            }}
        }
    });
    let data = sdk::source_data(&document, None);
    let call = async |binding: Value, context: Option<Value>, value: Option<&str>| {
        let request = sdk::request(KIND_31, &data, &binding, context.as_ref());
        let value = value.map(input);
        OpenApi::default()
            .call_result(&request, value.as_ref())
            .await
    };
    let at = |path: &str, method: &str| json!({"path": path, "method": method});
    let search = at("/search", "get");
    let cases: Vec<Named> = vec![
        (
            "parameter-value-unsendable",
            search.clone(),
            None,
            Some(r#"{"query":{"q":"x","sort":["secret one"]}}"#),
            "The query parameter \"sort\" holds a value that cannot be sent: the item at /query/sort/0 holds a space, which reads as a delimiter of spaceDelimited (OA31-067). Send it without that character; this style cannot carry it in a value.",
            "secret one",
        ),
        (
            "parameter-value-unsendable",
            search.clone(),
            None,
            Some(r#"{"query":{"q":"x"},"header":{"x-tenant":["secret,two"]}}"#),
            "The header parameter \"X-Tenant\" holds a value that cannot be sent: an item or member holding , or = reads as a delimiter of the header's value (OA31-067). Send it without that character; this style cannot carry it in a value.",
            "secret,two",
        ),
        (
            "parameter-value-unsendable",
            at("/labels/{tags}", "get"),
            None,
            Some(r#"{"path":{"tags":["secret.three"]}}"#),
            "The path parameter \"tags\" holds a value that cannot be sent: under the exploded label style, an item or member holding . reads as its delimiter (OA31-067). Send it without that character; this style cannot carry it in a value.",
            "secret.three",
        ),
        (
            "parameter-value-unsendable",
            search.clone(),
            None,
            Some(r#"{"query":{"q":"x","pipes":["secret|pipe"]}}"#),
            "The query parameter \"pipes\" holds a value that cannot be sent: the item at /query/pipes/0 holds |, which reads as a delimiter of pipeDelimited (OA31-067). Send it without that character; this style cannot carry it in a value.",
            "secret|pipe",
        ),
        (
            "parameter-value-unsendable",
            search.clone(),
            None,
            Some(r#"{"query":{"q":"x","commas":["secret,comma"]}}"#),
            "The query parameter \"commas\" holds a value that cannot be sent: the item at /query/commas/0 holds a comma under allowReserved, which reads as a delimiter of form (OA31-067). Send it without that character; this style cannot carry it in a value.",
            "secret,comma",
        ),
        (
            "parameter-required-absent",
            search.clone(),
            None,
            Some(r#"{"query":{"sort":["secret-four"]}}"#),
            "The query parameter \"q\" is required, and the request gives it no value (OA31-055, OA31-061).",
            "secret-four",
        ),
        (
            "path-segment-empty",
            at("/facets/{facets}", "get"),
            None,
            Some(r#"{"path":{"facets":""}}"#),
            "The path parameter \"facets\" expands to an empty segment, which names another resource, so it cannot be sent (OA31-068).",
            "secret",
        ),
        (
            "path-concrete-collision",
            at("/items/{id}", "get"),
            None,
            Some(r#"{"path":{"id":"new"}}"#),
            "The binding's path \"/items/{id}\" expands, with the input's values, to the path of the Paths key \"/items/new\", which has no templates and which OAS matches first, so it cannot be sent (OA31-092).",
            "secret",
        ),
        (
            "target-absent",
            at("/gone", "get"),
            None,
            Some("{}"),
            "The source has no operation at the binding's path \"/gone\" and method get.",
            "secret",
        ),
        (
            "adaptation-unimplemented",
            json!({"path": "/search", "method": "get", "input": "$.secret"}),
            None,
            Some("{}"),
            r#"The binding's input is a JSONata expression, which this implementation does not evaluate, so it cannot act on the binding. An input member map fills request slots from top-level members or constants and gathers remaining members with "*" (OA31-043). A member map evaluates nothing, so it cannot unwrap a member or compute a value."#,
            "$.secret",
        ),
        (
            "adaptation-unimplemented",
            json!({"path": "/search", "method": "get", "failure": "$.secret"}),
            None,
            Some("{}"),
            "The binding's failure is a JSONata expression, which this implementation does not evaluate, so it cannot act on the binding.",
            "$.secret",
        ),
        (
            "adaptation-unimplemented",
            json!({"path": "/search", "method": "get", "output": "$.secret"}),
            None,
            Some("{}"),
            "The binding's output is a JSONata expression, which this implementation does not evaluate, so it cannot act on the binding. An output member map places the response value under a member, spreads an object's members with \"*\", and takes header members (OA31-045). A member map evaluates nothing, so it cannot unwrap a member or compute a value.",
            "$.secret",
        ),
        (
            "credential-unsendable",
            at("/secured", "get"),
            Some(
                json!({"security": ["Token"], "credentials": {ORIGIN: {"Token": "secret token!"}}}),
            ),
            Some("{}"),
            "The credential context gives for the security scheme \"Token\" cannot be sent: a bearer token must be a b64token (OA31-101).",
            "secret token!",
        ),
        (
            "credential-form-invalid",
            at("/secured", "get"),
            Some(json!({"credentials": {ORIGIN: {"Login": "secret-login"}}})),
            Some("{}"),
            "The credential context gives for the security scheme \"Login\" at \"https://pre.example.test\" is not in its scheme's form, an object of two strings, username and password (OA31-101, OA31-127).",
            "secret-login",
        ),
        (
            "credentials-origin-invalid",
            at("/secured", "get"),
            Some(json!({"credentials": {"HTTPS://Secret.Example.Test:443": {"Token": "t"}}})),
            Some("{}"),
            "Use the ASCII serialization of the origin as the credentials key",
            "Secret",
        ),
        (
            "security-unusable",
            at("/plain", "get"),
            Some(json!({"credentials": {"http://plain.example.test": {"Token": "secret-token"}}})),
            Some("{}"),
            "No security alternative of the operation is usable at the destination: each one a kind rule leaves usable needs a bearer token, which requires HTTPS or a connection guaranteed to go directly to a loopback address with no proxy (OA31-098, OA31-102).",
            "secret-token",
        ),
    ];
    for (code, binding, context, value, expected, supplied) in cases {
        let message = refusal_message(call(binding, context, value).await, code);
        assert!(message.contains(expected), "{code}: {message}");
        assert!(!message.contains(supplied), "{code}: {message}");
    }
}

#[tokio::test]
async fn a_call_of_a_target_with_no_usable_security_alternative_says_why_each_is_unusable() {
    // OA31-098: two credentials in one header, and a header API key at a field OA31-108
    // forbids. The refusal names each alternative and the field, as a pull does.
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Unusable", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {
            "Token": {"type": "http", "scheme": "bearer"},
            "Login": {"type": "http", "scheme": "basic"},
            "CookieKey": {"type": "apiKey", "in": "header", "name": "Cookie"}
        }},
        "paths": {"/two": {"get": {
            "security": [{"Token": [], "Login": []}, {"CookieKey": []}],
            "responses": {"204": {"description": "empty"}}
        }}}
    });
    let data = sdk::source_data(&document, None);
    let request = sdk::request(
        KIND_31,
        &data,
        &json!({"path": "/two", "method": "get"}),
        Some(&json!({"credentials": {ORIGIN: {"Token": "secret-token"}}})),
    );
    let message = refusal_message(
        OpenApi::default()
            .call_result(&request, Some(&input("{}")))
            .await,
        "security-alternative-unusable",
    );
    assert_eq!(
        message,
        r#"Every security alternative is unusable under OA31-098, so no call can elect one. "Login" and "Token": two of its credentials go in the header "authorization"; "CookieKey": the API key "CookieKey" goes in the header "Cookie", which an API key cannot use (OA31-104, OA31-108, OA31-114). Correct the description at /paths/~1two/get/security/0."#
    );
    assert!(!message.contains("secret-token"));
}

#[tokio::test]
async fn every_supplied_value_for_a_parameter_without_a_description_is_refused() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let mut doc = document();
        doc["openapi"] = json!(version);
        for (location, name) in [("query", "q"), ("header", "X-Filter"), ("cookie", "sid")] {
            doc["paths"]["/items/mine"]["get"]["parameters"] =
                json!([{"name":name, "in":location, "type":"string"}]);
            let binding = json!({"path":"/items/mine","method":"get"});
            let request = sdk::request(kind, &sdk::source_data(&doc, None), &binding, None);
            let provider = OpenApi::default();
            assert!(matches!(
                provider.call_result(&request, None).await.unwrap(),
                Call::Sent
            ));
            for value in [Value::Null, json!([]), json!({}), json!("word")] {
                let key = if location == "header" {
                    "x-filter"
                } else {
                    name
                };
                let input = JsonValue::parse(json!({location:{key:value}}).to_string()).unwrap();
                let Call::Refused(why) =
                    provider.call_result(&request, Some(&input)).await.unwrap()
                else {
                    panic!("expected refusal for {input:?}")
                };
                assert_eq!(why.code(), "parameter-unsendable");
                assert_eq!(
                    why.class(),
                    Some(openbindings_openapi::RefusalClass::CannotBeSent)
                );
                assert_eq!(
                    why.message().unwrap(),
                    format!(
                        "The {location} parameter \"{name}\" is declared, but a value for it cannot be sent: it declares neither schema nor content (OA31-023). Leave it out of the request."
                    )
                );
            }
        }
    }
}

#[tokio::test]
async fn the_binding_members_named_in_an_expression_refusal_are_fixed_words() {
    for names in [
        &["input"][..],
        &["output", "failure"],
        &["input", "output", "failure"],
    ] {
        let mut binding = json!({"path":"/items/mine","method":"get"});
        for name in names {
            binding[*name] = json!("$.value");
        }
        let request = request(binding, None, KIND_31);
        let Call::Refused(why) = OpenApi::default()
            .call_result(&request, None)
            .await
            .unwrap()
        else {
            panic!("expression must refuse")
        };
        assert_eq!(why.code(), "adaptation-unimplemented");
        assert!(
            why.message_spans()
                .unwrap()
                .iter()
                .all(|s| matches!(s, openbindings_openapi::MessageSpan::Fixed(_)))
        );
    }
}

#[tokio::test]
async fn an_optional_schema_cookie_names_the_input_member_to_leave_out() {
    let mut api = document();
    let mut cookie = json!({"in":"cookie","name":"sid","schema":{"type":"string"}});
    for required in [false, true] {
        cookie["required"] = json!(required);
        api["paths"]["/items/mine"]["get"]["parameters"] = json!([cookie]);
        let data = sdk::source_data(&api, None);
        let request = sdk::request(
            KIND_31,
            &data,
            &json!({"path":"/items/mine","method":"get", "input":{"cookie":{"sid":"session"}}}),
            None,
        );
        let input = JsonValue::parse(r#"{"session":["x"]}"#).unwrap();
        let Ok(Call::Refused(refusal)) =
            OpenApi::default().call_result(&request, Some(&input)).await
        else {
            panic!("a cookie cannot send an array");
        };
        assert_eq!(
            refusal
                .message()
                .unwrap()
                .contains(r#"leave "session" out"#),
            !required
        );
    }
}

#[tokio::test]
async fn an_api_key_supplied_by_an_input_member_is_private_in_refusal_text() {
    let marker = "private-header-marker";
    let doc = json!({
        "openapi":"3.1.2", "info":{"title":"Keys","version":"1"},
        "servers":[{"url":ORIGIN}],
        "components":{"securitySchemes":{"Key":{"type":"apiKey","in":"header","name":"X-Key"}}},
        "security":[{"Key":[]}],
        "paths":{"/keyed":{"get":{"parameters":[
            {"in":"header","name":"X-Key","schema":{"type":"string"}}
        ],"responses":{"204":{"description":"ok"}}}}}
    });
    let data = sdk::source_data(&doc, None);
    let binding = json!({"path":"/keyed","method":"get","input":{"header":{"X-Key":"token"}}});
    let value = JsonValue::parse(json!({"token":format!("{marker}\r\n")}).to_string()).unwrap();
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let request = || sdk::request(KIND_31, &data, &binding, None);
    let Call::Refused(why) = provider
        .call_result(&request(), Some(&value))
        .await
        .unwrap()
    else {
        panic!("invalid header should be refused");
    };
    assert!(why.message().unwrap().contains("X-Key"));
    for text in [format!("{why:?}"), why.to_string()] {
        assert!(!text.contains(marker));
    }
    let (outcome, why) = sdk::diagnosed(&provider, request(), &[value.text()]).await;
    assert_eq!(outcome.unwrap_err().code(), "ERR_REFUSED");
    let diagnostic = why.unwrap();
    assert!(!format!("{diagnostic:?}").contains(marker));
    assert!(!diagnostic.to_string().contains(marker));
    assert!(seen.borrow().is_empty());
}
