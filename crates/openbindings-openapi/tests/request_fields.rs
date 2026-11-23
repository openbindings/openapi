//! Request fields the kinds decide: `Accept` lists the distinct media keys the target's
//! Response Objects declare, in document order of first occurrence and without weights,
//! and is omitted when none is declared; a key that is not a media range makes the target
//! unusable. An API key cannot be sent at a connection, framing, `Host`, `Cookie` or
//! `Proxy-` field. A request that can be refused is refused before any challenge.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_30, KIND_31, OpenApi};
use serde_json_compat::{Value, json};
use wire::{Seen, Source, Wire, call, challenge, host, source};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];
const ORIGIN: &str = "https://fields.example.test";

fn document(version: &str) -> Value {
    let get = |responses: Value| json!({"get": {"responses": responses}});
    json!({
        "openapi": version,
        "info": {"title": "Fields", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {
            "responses": {"Problem": {"description": "problem", "content": {
                "application/problem+json": {}, "text/plain": {}
            }}},
            "securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}
        },
        "paths": {
            "/many": get(json!({
                "200": {"description": "ok", "content": {"application/json": {}, "text/csv; header=present": {}}},
                "404": {"$ref": "#/components/responses/Problem"},
                "default": {"description": "other", "content": {"application/json": {}, "*/*": {}}}
            })),
            "/none": get(json!({"204": {"description": "empty"}})),
            "/malformed": get(json!({"200": {"description": "ok", "content": {"application/json": {}, "json": {}}}})),
            "/required-body": {"post": {
                "security": [{"Token": []}],
                "requestBody": {"required": true, "content": {"application/json": {}}},
                "responses": {"204": {"description": "empty"}}
            }}
        }
    })
}
async fn send(src: &Source, path: &str, method: &str, input: &str) -> Result<Wire, String> {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let result = call(&provider, src, path, method, &[input], None).await;
    let seen = seen.borrow();
    match result {
        Ok(()) => Ok(seen[0].clone()),
        Err(error) => {
            assert!(seen.is_empty(), "a refusal or challenge precedes the host");
            Err(error.code().to_owned())
        }
    }
}

#[tokio::test]
async fn accept_lists_the_declared_response_media_in_one_spelling_and_order() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        // Each range in its canonical spelling, equal spellings once, in ascending order,
        // whatever order the responses declare them in.
        let wire = send(&src, "/many", "get", "{}").await.unwrap();
        assert_eq!(
            wire.header("accept"),
            Some(
                "*/*, application/json, application/problem+json, text/csv; header=present, text/plain"
            ),
            "{version}"
        );
        // Without declared response media there is no `Accept`.
        let wire = send(&src, "/none", "get", "{}").await.unwrap();
        assert_eq!(wire.header("accept"), None, "{version}");
    }
}

#[tokio::test]
async fn a_response_media_key_that_is_not_a_media_range_makes_the_target_unusable() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        assert_eq!(
            send(&src, "/malformed", "get", "{}").await.unwrap_err(),
            "ERR_REFUSED"
        );
        let result = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        assert!(sdk::omissions(&result).contains(&(
            "/paths/~1malformed/get".to_owned(),
            "implementation-unsupported".to_owned(),
            "openbindings.openapi.response-media-key-unusable".to_owned()
        )));
    }
}

/// Header names an API key cannot be sent at: fields that cannot be sent as a parameter or
/// API key, and fields the kinds own, including those Fetch removes with content.
const UNSENDABLE: [&str; 19] = [
    "Host",
    "Connection",
    "Keep-Alive",
    "Proxy-Connection",
    "Content-Length",
    "Transfer-Encoding",
    "TE",
    "Trailer",
    "Upgrade",
    "Expect",
    "Cookie",
    "Proxy-Authorization",
    "proxy-anything",
    "Accept",
    "accept-encoding",
    "Content-Type",
    "Content-Encoding",
    "Content-Language",
    "Content-Location",
];

#[tokio::test]
async fn an_operation_whose_only_alternative_has_an_unsendable_api_key_is_unusable() {
    for (kind, version) in KINDS {
        for name in UNSENDABLE {
            let document = json!({
                "openapi": version,
                "info": {"title": "Keys", "version": "1"},
                "servers": [{"url": ORIGIN}],
                "components": {"securitySchemes": {"Key": {"type": "apiKey", "in": "header", "name": name}}},
                "paths": {
                    "/keyed": {"get": {"security": [{"Key": []}], "responses": {"204": {"description": "empty"}}}},
                    "/open": {"get": {"responses": {"204": {"description": "empty"}}}}
                }
            });
            let src = source(kind, &document, None);
            let result = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
            assert!(
                sdk::omissions(&result).contains(&(
                    "/paths/~1keyed/get".to_owned(),
                    "implementation-unsupported".to_owned(),
                    "openbindings.openapi.security-header-unusable".to_owned()
                )),
                "{version} {name}"
            );
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let context = json!({"credentials": {ORIGIN: {"Key": "fixture-key"}}});
            let error = call(&provider, &src, "/keyed", "get", &["{}"], Some(&context))
                .await
                .unwrap_err();
            assert_eq!(error.code(), "ERR_REFUSED", "{version} {name}");
            // Its neighbour is unaffected.
            call(&provider, &src, "/open", "get", &["{}"], None)
                .await
                .unwrap();
            assert_eq!(seen.borrow().len(), 1);
        }
    }
}

#[tokio::test]
async fn a_defect_disables_only_the_alternative_that_has_it() {
    for (kind, version) in KINDS {
        for name in UNSENDABLE {
            // One alternative's API key cannot be sent; the other's can, and so can two
            // credentials that would share one header only in a third alternative.
            let document = json!({
                "openapi": version,
                "info": {"title": "Keys", "version": "1"},
                "servers": [{"url": ORIGIN}],
                "components": {"securitySchemes": {
                    "Bad": {"type": "apiKey", "in": "header", "name": name},
                    "Good": {"type": "apiKey", "in": "header", "name": "X-Good"},
                    "Same": {"type": "apiKey", "in": "header", "name": "x-good"}
                }},
                "paths": {
                    "/keyed": {"get": {
                        "security": [{"Bad": []}, {"Good": []}, {"Good": [], "Same": []}],
                        "responses": {"204": {"description": "empty"}}
                    }}
                }
            });
            let src = source(kind, &document, None);
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            // Credentials for every scheme satisfy only the usable alternative.
            let context = json!({"credentials": {ORIGIN: {"Bad": "b", "Good": "g", "Same": "s"}}});
            call(&provider, &src, "/keyed", "get", &["{}"], Some(&context))
                .await
                .unwrap();
            let wire = seen.borrow()[0].clone();
            assert_eq!(wire.header("x-good"), Some("g"), "{version} {name}");
            // Electing an unusable alternative asks for the usable one instead.
            for elected in [json!(["Bad"]), json!(["Good", "Same"])] {
                let context = json!({"security": elected, "credentials": {ORIGIN: {"Bad": "b", "Good": "g", "Same": "s"}}});
                let error = call(&provider, &src, "/keyed", "get", &["{}"], Some(&context))
                    .await
                    .unwrap_err();
                let offered: Vec<_> = sdk::alternatives(&challenge(&error))
                    .iter()
                    .map(sdk::selected)
                    .collect();
                assert_eq!(offered, vec![vec!["Good".to_owned()]], "{version} {name}");
            }
            assert_eq!(seen.borrow().len(), 1);
        }
    }
}

#[tokio::test]
async fn a_request_that_can_be_refused_is_refused_before_any_challenge() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        // The required body is absent: no credential could make the request sendable, so
        // none is asked for.
        for inputs in [&[][..], &["{}"]] {
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let error = call(&provider, &src, "/required-body", "post", inputs, None)
                .await
                .unwrap_err();
            assert_eq!(error.code(), "ERR_REFUSED", "{version} {inputs:?}");
            assert!(seen.borrow().is_empty());
        }
        // With the body, the credential is what is missing.
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let error = call(
            &provider,
            &src,
            "/required-body",
            "post",
            &[r#"{"body":{}}"#],
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), "CONTEXT_REQUIRED");
    }
}

#[tokio::test]
async fn a_templated_target_that_expands_to_a_concrete_key_is_refused_before_any_challenge() {
    // A request matches a concrete Paths key before a templated one. The check is on the
    // serialized path, and it comes before context is read, so no credential is asked
    // for a request that cannot be sent.
    for (kind, version) in KINDS {
        let document = json!({
            "openapi": version,
            "info": {"title": "Precedence", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "components": {"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}},
            "security": [{"Token": []}],
            "paths": {
                "/pets/{id}": {"get": {
                    "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
                    "responses": {"204": {"description": "empty"}}
                }},
                "/pets/mine": {"get": {"responses": {"204": {"description": "empty"}}}},
                "/pets/caf%C3%A9": {"get": {"responses": {"204": {"description": "empty"}}}}
            }
        });
        let src = source(kind, &document, None);
        for id in ["mine", "café"] {
            let input = json!({"path": {"id": id}}).to_string();
            assert_eq!(
                send(&src, "/pets/{id}", "get", &input).await.unwrap_err(),
                "ERR_REFUSED",
                "{version} {id}"
            );
        }
        // Another value is asked for the credential, then sent.
        let input = json!({"path": {"id": "rex"}}).to_string();
        assert_eq!(
            send(&src, "/pets/{id}", "get", &input).await.unwrap_err(),
            "CONTEXT_REQUIRED",
            "{version}"
        );
    }
}

#[tokio::test]
async fn header_parameters_are_one_field_line_each_named_ignoring_case() {
    for (kind, version) in KINDS {
        let header = |name: &str, required: bool| json!({"name": name, "in": "header", "required": required, "schema": {"type": "string"}});
        let get = |parameters: Value| json!({"get": {"parameters": parameters, "responses": {"204": {"description": "empty"}}}});
        let mut document = document(version);
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert(
            "/headers".into(),
            get(json!([
                header("X-Trace", false),
                header("Connection", false)
            ])),
        );
        paths.insert(
            "/required-expect".into(),
            get(json!([header("Expect", true)])),
        );
        paths.insert(
            "/accept-encoding".into(),
            get(json!([header("Accept-Encoding", false)])),
        );
        let src = source(kind, &document, None);
        // A native `header` member names its parameter ignoring ASCII case.
        let wire = send(&src, "/headers", "get", r#"{"header":{"x-TRACE":"a/b c"}}"#)
            .await
            .unwrap();
        assert_eq!(wire.header("x-trace"), Some("a/b c"), "{version}");
        for input in [
            // A value for an optional header whose field cannot be sent.
            r#"{"header":{"connection":"close"}}"#,
            // Not visible US-ASCII, or beginning or ending with space or tab.
            r#"{"header":{"X-Trace":"café"}}"#,
            r#"{"header":{"X-Trace":" a"}}"#,
            r#"{"header":{"X-Trace":"a\t"}}"#,
            r#"{"header":{"X-Trace":"a\r\nX-Injected: 1"}}"#,
            // Two members equal ignoring case.
            r#"{"header":{"X-Trace":"a","x-trace":"b"}}"#,
        ] {
            assert_eq!(
                send(&src, "/headers", "get", input).await.unwrap_err(),
                "ERR_REFUSED",
                "{version} {input}"
            );
        }
        // An empty value is sent as written, and an absent optional one contributes nothing.
        let wire = send(&src, "/headers", "get", r#"{"header":{"X-Trace":""}}"#)
            .await
            .unwrap();
        assert_eq!(wire.header("x-trace"), Some(""), "{version}");
        assert_eq!(
            send(&src, "/headers", "get", "{}")
                .await
                .unwrap()
                .header("x-trace"),
            None
        );
        // A required header that cannot be sent, or one naming a content field the kinds
        // own, makes the target unusable.
        for path in ["/required-expect", "/accept-encoding"] {
            assert_eq!(
                send(&src, path, "get", r#"{"header":{"Expect":"x"}}"#)
                    .await
                    .unwrap_err(),
                "ERR_REFUSED",
                "{version} {path}"
            );
            let pulled = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
            assert!(
                sdk::omissions(&pulled).iter().any(|(at, _, code)| at
                    == &format!("/paths/{}/get", path.replace('/', "~1"))
                    && code == "openbindings.openapi.header-parameter-unusable"),
                "{version} {path}"
            );
        }
    }
}

#[tokio::test]
async fn a_cookie_parameter_is_one_pair_of_one_scalar() {
    for (kind, version) in KINDS {
        let cookie = |name: &str, required: bool| json!({"name": name, "in": "cookie", "required": required, "schema": {}});
        let get = |parameters: Value| json!({"get": {"parameters": parameters, "responses": {"204": {"description": "empty"}}}});
        let mut document = document(version);
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert(
            "/cookies".into(),
            get(json!([cookie("theme", false), cookie("pref", false)])),
        );
        paths.insert("/required-odd".into(), get(json!([cookie("a b", true)])));
        paths.insert("/token-name".into(), get(json!([cookie("a+b~!", true)])));
        let src = source(kind, &document, None);
        // Pairs in effective parameter order, values percent-encoded as in a path.
        let wire = send(
            &src,
            "/cookies",
            "get",
            r#"{"cookie":{"pref":"a/b c","theme":7}}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            wire.header("cookie"),
            Some("theme=7; pref=a%2Fb%20c"),
            "{version}"
        );
        // An array or object would be several pairs or hold a `,`.
        for input in [
            r#"{"cookie":{"theme":["a","b"]}}"#,
            r#"{"cookie":{"theme":{"a":1}}}"#,
        ] {
            assert_eq!(
                send(&src, "/cookies", "get", input).await.unwrap_err(),
                "ERR_REFUSED",
                "{version} {input}"
            );
        }
        // A required cookie whose name is not a token makes the target unusable. A token
        // name goes unchanged.
        assert_eq!(
            send(&src, "/required-odd", "get", r#"{"cookie":{"a b":"x"}}"#)
                .await
                .unwrap_err(),
            "ERR_REFUSED"
        );
        let wire = send(&src, "/token-name", "get", r#"{"cookie":{"a+b~!":"x y"}}"#)
            .await
            .unwrap();
        assert_eq!(wire.header("cookie"), Some("a+b~!=x%20y"), "{version}");
    }
}
