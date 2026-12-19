//! Request fields the kinds decide: `Accept` lists the distinct media keys the target's
//! Response Objects declare, in document order of first occurrence and without weights,
//! and is omitted when none is declared. A malformed media key is skipped. An API key cannot be sent at a connection, framing, `Host` or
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
async fn a_response_with_a_malformed_media_range_uses_the_valid_key() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        let wire = send(&src, "/malformed", "get", "{}").await.unwrap();
        assert_eq!(wire.header("accept"), Some("application/json"));
        let result = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        let report = sdk::result_json(&result);
        let row = report["report"]["added"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["operation"] == "get_malformed")
            .unwrap();
        assert!(
            row["lossy"]
                .as_array()
                .unwrap()
                .iter()
                .any(
                    |n| n["reasonCode"] == "openbindings.openapi.content-key-ignored"
                        && n["message"].as_str().unwrap().contains(r#""json""#)
                )
        );
    }
}

/// Header names an API key cannot be sent at: fields that cannot be sent as a parameter or
/// API key, and fields the kinds own, including those Fetch removes with content.
const UNSENDABLE: [&str; 18] = [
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
            // OA31-098 leaves the target no usable alternative: a kind rule leaves it out,
            // so it is excluded under that rule, naming the scheme and the header.
            assert!(
                sdk::omissions(&result).contains(&(
                    "/paths/~1keyed/get".to_owned(),
                    "excluded".to_owned(),
                    "openbindings.openapi.security-alternative-unusable".to_owned()
                )),
                "{version} {name}"
            );
            let report = sdk::result_json(&result)["report"].clone();
            let entry = report["omitted"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["details"]["target"] == "/paths/~1keyed/get")
                .unwrap()
                .clone();
            assert_eq!(entry["rule"], "OA31-098", "{version} {name}");
            let expected = format!(
                "No security alternative can be used: the API key \"Key\" goes in the header \"{name}\", which an API key cannot use (OA31-104, OA31-108, OA31-114)."
            );
            assert!(
                entry["message"].as_str().unwrap().starts_with(&expected),
                "{version} {name}: {entry}"
            );
            assert_eq!(
                entry["details"]["remedy"]["target"],
                "/components/securitySchemes/Key"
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
            let context =
                json!({"security":["Good"], "credentials": {ORIGIN: {"Bad":"b", "Good":"g"}}});
            call(&provider, &src, "/keyed", "get", &["{}"], Some(&context))
                .await
                .unwrap();
            assert_eq!(seen.borrow()[0].header("x-good"), Some("g"));
            for alias in ["Good", "Same"] {
                let group =
                    json!({"security":["Good","Same"], "credentials": {ORIGIN: {alias:"shared"}}});
                call(&provider, &src, "/keyed", "get", &["{}"], Some(&group))
                    .await
                    .unwrap();
                assert_eq!(
                    seen.borrow().last().unwrap().header("x-good"),
                    Some("shared")
                );
            }
            let invalid = json!({"security":["Bad"],"credentials":{ORIGIN:{"Bad":"b"}}});
            let error = call(&provider, &src, "/keyed", "get", &["{}"], Some(&invalid))
                .await
                .unwrap_err();
            let offered: Vec<_> = sdk::alternatives(&challenge(&error))
                .iter()
                .map(sdk::selected)
                .collect();
            assert_eq!(
                offered,
                vec![
                    vec!["Good".to_owned()],
                    vec!["Good".to_owned(), "Same".to_owned()]
                ]
            );
            let clash =
                json!({"security":["Good","Same"],"credentials":{ORIGIN:{"Good":"g","Same":"s"}}});
            let error = call(&provider, &src, "/keyed", "get", &["{}"], Some(&clash))
                .await
                .unwrap_err();
            assert_eq!(error.code(), "ERR_REFUSED");
            assert_eq!(seen.borrow().len(), 3);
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
                "/pets/caf%C3%A9": {"get": {"responses": {"204": {"description": "empty"}}}},
                "/pets/away": {"get": {"servers":[{"url":"https://another.example.test"}],
                    "responses":{"204":{"description":"empty"}}}}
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
        // A concrete sibling on a different declared server does not shadow the template.
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let context = json!({"credentials": {ORIGIN: {"Token":"synthetic"}}});
        call(
            &provider,
            &src,
            "/pets/{id}",
            "get",
            &[r#"{"path":{"id":"away"}}"#],
            Some(&context),
        )
        .await
        .unwrap();
        assert_eq!(seen.borrow()[0].target, format!("{ORIGIN}/pets/away"));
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
        assert_eq!(
            send(
                &src,
                "/required-expect",
                "get",
                r#"{"header":{"Expect":"x"}}"#
            )
            .await
            .unwrap_err(),
            "ERR_REFUSED",
            "{version}"
        );
        let pulled = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        assert!(
            sdk::omissions(&pulled)
                .iter()
                .any(|(at, _, code)| at == "/paths/~1required-expect/get"
                    && code == "openbindings.openapi.header-parameter-unusable"),
            "{version}"
        );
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

#[tokio::test]
async fn a_content_parameter_is_its_representation_placed_by_location() {
    for (kind, version) in KINDS {
        let param = |name: &str, location: &str, media: &str, required: bool| json!({"name": name, "in": location, "required": required, "content": {media: {}}});
        let get = |parameters: Value| json!({"get": {"parameters": parameters, "responses": {"204": {"description": "empty"}}}});
        let mut document = document(version);
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert(
            "/content/{p}".into(),
            get(json!([
                param("p", "path", "application/json", true),
                param("q", "query", "text/plain", false),
                param("j", "query", "text/json", false),
                param("u", "query", "text/plain; charset=utf-8", false),
                param("X-Text", "header", "text/plain", false),
                param("c", "cookie", "text/plain", false),
                param("f", "query", "application/x-www-form-urlencoded", false)
            ])),
        );
        paths.insert(
            "/form-required".into(),
            get(json!([param("f", "query", "multipart/form-data", true)])),
        );
        paths.insert(
            "/csv".into(),
            get(json!([param("t", "query", "text/csv", false)])),
        );
        paths.insert(
            "/spaced".into(),
            get(json!([param("a b*~", "query", "text/plain", false)])),
        );
        let src = source(kind, &document, None);
        let call = |input: Value| {
            let mut input = input;
            input["path"] = json!({"p": "x"});
            input.to_string()
        };
        // JSON is compact, its members sorted, its numbers canonical, and percent-encoded
        // once in a path; a query value takes the form serializer (a space `+`, `*` kept,
        // `~` encoded, a line break CR LF); a header or cookie carries it as it is.
        let wire = send(
            &src,
            "/content/{p}",
            "get",
            &json!({
                "path": {"p": {"b": [1e2, "/"], "a": true}},
                "query": {"q": "a b*~\n", "j": {"z": 1.50, "a": "é"}, "u": "é"},
                "header": {"x-text": "a/b+c"},
                "cookie": {"c": "b+c=[1]"}
            })
            .to_string(),
        )
        .await
        .unwrap();
        assert_eq!(
            wire.target,
            format!(
                "{ORIGIN}/content/%7B%22a%22%3Atrue%2C%22b%22%3A%5B100%2C%22%2F%22%5D%7D\
                 ?q=a+b*%7E%0D%0A&j=%7B%22a%22%3A%22%C3%A9%22%2C%22z%22%3A1.5%7D&u=%C3%A9"
            ),
            "{version}"
        );
        assert_eq!(wire.header("x-text"), Some("a/b+c"), "{version}");
        assert_eq!(wire.header("cookie"), Some("c=b+c=[1]"), "{version}");
        // A number or boolean under text is its text.
        let wire = send(
            &src,
            "/content/{p}",
            "get",
            &call(json!({"query": {"q": 1e2}})),
        )
        .await
        .unwrap();
        assert_eq!(wire.target, format!("{ORIGIN}/content/%22x%22?q=100"));
        // Text with no `charset` is sent as UTF-8 in a query, which carries its octets
        // percent-encoded (OA31-074, ruling R3-7).
        let wire = send(
            &src,
            "/content/{p}",
            "get",
            &call(json!({"query": {"q": "é"}})),
        )
        .await
        .unwrap();
        assert_eq!(wire.target, format!("{ORIGIN}/content/%22x%22?q=%C3%A9"));
        // Cannot be sent: an object under text, a non-ASCII string under text without
        // `charset=utf-8` in a header, a header value that is not visible US-ASCII, a cookie
        // value that is not cookie-octets, a form media type, and a path representation that
        // is empty.
        for input in [
            json!({"query": {"q": {"a": 1}}}),
            json!({"header": {"x-text": "é"}}),
            json!({"header": {"x-text": " a"}}),
            json!({"cookie": {"c": "a b"}}),
            json!({"cookie": {"c": "a;b"}}),
            json!({"cookie": {"c": "\"a\""}}),
            json!({"query": {"f": "a=b"}}),
        ] {
            assert_eq!(
                send(&src, "/content/{p}", "get", &call(input.clone()))
                    .await
                    .unwrap_err(),
                "ERR_REFUSED",
                "{version} {input}"
            );
        }
        // A pull offers the target with each content parameter as a member taking any
        // value, leaving out the optional one that cannot be sent.
        let pulled = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        let key = sdk::binding_for(&pulled, "/content/{p}", "get").unwrap();
        let binding = &sdk::result_json(&pulled)["additions"]["bindings"][&key];
        assert_eq!(
            binding["data"]["input"],
            json!({
                "path": {"p": "p"},
                "query": {"q": "q", "j": "j", "u": "u"},
                "header": {"X-Text": "X-Text"},
                "cookie": {"c": "c"}
            }),
            "{version}"
        );
        let added = sdk::added(&pulled);
        let entry = added.iter().find(|a| a["binding"] == key.as_str()).unwrap();
        assert!(
            entry.to_string().contains("parameter-not-sendable"),
            "{version}"
        );
        // A query name takes the form serializer with its value, as one pair (R3-6).
        let wire = send(
            &src,
            "/spaced",
            "get",
            &json!({"query": {"a b*~": "c d*~"}}).to_string(),
        )
        .await
        .unwrap();
        assert_eq!(
            wire.target,
            format!("{ORIGIN}/spaced?a+b*%7E=c+d*%7E"),
            "{version}"
        );
        // A required parameter whose media type is a form makes the target unusable; text
        // other than `text/plain` is this implementation's to refuse.
        for (path, code) in [
            ("/form-required", "content-parameter-unusable"),
            ("/csv", "parameter-representation-unimplemented"),
        ] {
            assert_eq!(
                send(&src, path, "get", "{}").await.unwrap_err(),
                "ERR_REFUSED",
                "{version} {path}"
            );
            let pulled = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
            assert!(
                sdk::omissions(&pulled).iter().any(|(at, _, omitted)| at
                    == &format!("/paths/{}/get", path.replace('/', "~1"))
                    && omitted == &format!("openbindings.openapi.{code}")),
                "{version} {path}"
            );
        }
    }
}

#[tokio::test]
async fn allow_reserved_passes_reserved_characters_in_query_values_with_the_kinds_exceptions() {
    // OA31-065 to OA31-067: under `allowReserved` a query value's reserved characters and
    // valid percent-encoded triples pass unencoded, except `#`, `&`, `+`, `=`, `[`, `]` and
    // `'`; names are always encoded; a `,` that passes cannot be sent in a `form` value that
    // is not exploded, nor the delimiter's triple under `spaceDelimited`. Elsewhere than a
    // query, `allowReserved` changes nothing.
    for (kind, version) in KINDS {
        let mut document = document(version);
        let reserved = |name: &str, extra: Value| {
            let mut parameter =
                json!({"name": name, "in": "query", "allowReserved": true, "schema": {}});
            parameter
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            parameter
        };
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert(
            "/reserved".into(),
            json!({"get": {
                "parameters": [
                    reserved("q", json!({})),
                    reserved("j", json!({"explode": false})),
                    reserved("s", json!({"style": "spaceDelimited", "explode": false})),
                    reserved("o", json!({"schema": {"type": "object"}})),
                    reserved("d", json!({"style": "deepObject", "explode": true}))
                ],
                "responses": {"204": {"description": "empty"}}
            }}),
        );
        paths.insert(
            "/ignored/{p}".into(),
            json!({"get": {
                "parameters": [
                    {"name": "p", "in": "path", "required": true, "allowReserved": true, "schema": {}},
                    {"name": "X-H", "in": "header", "allowReserved": true, "schema": {}},
                    {"name": "c", "in": "cookie", "allowReserved": true, "schema": {}}
                ],
                "responses": {"204": {"description": "empty"}}
            }}),
        );
        let src = source(kind, &document, None);
        let target = |query: Value| {
            let src = &src;
            async move {
                send(
                    src,
                    "/reserved",
                    "get",
                    &json!({"query": query}).to_string(),
                )
                .await
                .map(|wire| wire.target)
            }
        };
        for (query, expected) in [
            (
                json!({"q": "/:%2F#&+[]%z~',;!$()*@?="}),
                "q=/:%2F%23%26%2B%5B%5D%25z~%27,;!$()*@?%3D",
            ),
            (json!({"q": ["a,b", "c'"]}), "q=a,b&q=c%27"),
            (json!({"j": ["a/b", "c%2Cd"]}), "j=a/b,c%2Cd"),
            (json!({"s": ["a/b", "c,d"]}), "s=a/b%20c,d"),
            (json!({"o": {"%74oken'": "x'/"}}), "%2574oken%27=x%27/"),
            (json!({"d": {"k'": "v'/"}}), "d%5Bk%27%5D=v%27/"),
        ] {
            assert_eq!(
                target(query.clone()).await.unwrap(),
                format!("{ORIGIN}/reserved?{expected}"),
                "{version} {query}"
            );
        }
        for query in [
            json!({"j": ["a,b"]}),
            json!({"j": {"k": "a,b"}}),
            json!({"s": ["a%20b"]}),
            json!({"s": ["a b"]}),
        ] {
            assert_eq!(
                target(query.clone()).await.unwrap_err(),
                "ERR_REFUSED",
                "{version} {query}"
            );
        }
        let wire = send(
            &src,
            "/ignored/{p}",
            "get",
            &json!({"path": {"p": "a'b/c"}, "header": {"X-H": "a'b/c"}, "cookie": {"c": "a'b/c"}})
                .to_string(),
        )
        .await
        .unwrap();
        assert_eq!(
            wire.target,
            format!("{ORIGIN}/ignored/a%27b%2Fc"),
            "{version}"
        );
        assert_eq!(wire.header("x-h"), Some("a'b/c"), "{version}");
        assert_eq!(wire.header("cookie"), Some("c=a%27b%2Fc"), "{version}");
    }
}

#[tokio::test]
async fn closed_input_that_cannot_be_sent_is_refused_before_credentials_are_asked_for() {
    // A secured target asks for its credential only once every check that needs no context
    // has passed: a header value that cannot be sent, a label or matrix path expanding to a
    // concrete Paths key, and query data holding its style's delimiter refuse first.
    for (kind, version) in KINDS {
        let path = |name: &str, style: &str| {
            json!({"get": {
                "parameters": [
                    {"name": name, "in": "path", "required": true, "style": style, "schema": {"type": "string"}},
                    {"name": "X-Tag", "in": "header", "schema": {"type": "string"}}
                ],
                "responses": {"204": {"description": "empty"}}
            }})
        };
        let concrete = json!({"get": {"responses": {"204": {"description": "empty"}}}});
        let document = json!({
            "openapi": version,
            "info": {"title": "Order", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "components": {"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}},
            "security": [{"Token": []}],
            "paths": {
                "/label/{id}": path("id", "label"),
                "/label/.mine": concrete,
                "/matrix/{id}": path("id", "matrix"),
                "/matrix/;id=mine": concrete,
                "/query": {"get": {
                    "parameters": [
                        {"name": "s", "in": "query", "style": "spaceDelimited", "explode": false, "schema": {}},
                        {"name": "p", "in": "query", "style": "pipeDelimited", "explode": false, "schema": {}},
                        {"name": "d", "in": "query", "style": "deepObject", "explode": true, "schema": {}}
                    ],
                    "responses": {"204": {"description": "empty"}}
                }},
            }
        });
        let src = source(kind, &document, None);
        for (target, id, header, expected) in [
            ("/label/{id}", "mine", None, "ERR_REFUSED"),
            ("/matrix/{id}", "mine", None, "ERR_REFUSED"),
            ("/label/{id}", "rex", Some(" leading"), "ERR_REFUSED"),
            ("/label/{id}", "rex", Some("trailing\t"), "ERR_REFUSED"),
            ("/label/{id}", "rex", Some("caf\u{e9}"), "ERR_REFUSED"),
            // Another value, with a header that can be sent, is asked for the credential.
            ("/label/{id}", "rex", Some("ok"), "CONTEXT_REQUIRED"),
            ("/matrix/{id}", "rex", None, "CONTEXT_REQUIRED"),
        ] {
            let mut input = json!({"path": {"id": id}});
            if let Some(header) = header {
                input["header"] = json!({"X-Tag": header});
            }
            assert_eq!(
                send(&src, target, "get", &input.to_string())
                    .await
                    .unwrap_err(),
                expected,
                "{version} {target} {input}"
            );
        }
        for (query, expected) in [
            (json!({"s": ["x y"]}), "ERR_REFUSED"),
            (json!({"p": ["x|y"]}), "ERR_REFUSED"),
            (json!({"d": {"a]": "x"}}), "ERR_REFUSED"),
            (json!({"d": {"[a": "x"}}), "ERR_REFUSED"),
            (
                json!({"s": ["x", "y"], "p": ["x", "y"], "d": {"a": "x y|"}}),
                "CONTEXT_REQUIRED",
            ),
        ] {
            let input = json!({"query": query}).to_string();
            assert_eq!(
                send(&src, "/query", "get", &input).await.unwrap_err(),
                expected,
                "{version} {input}"
            );
        }
    }
}

#[tokio::test]
async fn an_undefined_header_member_does_not_hide_an_equal_name() {
    // Two `header` members equal ignoring case cannot be sent, whatever their values: an
    // undefined one is still a member.
    for (kind, version) in KINDS {
        let mut document = document(version);
        document["paths"]["/tagged"] = json!({"get": {
            "parameters": [{"name": "X-Tag", "in": "header", "schema": {"type": "string"}}],
            "responses": {"204": {"description": "empty"}}
        }});
        let src = source(kind, &document, None);
        for input in [
            r#"{"header":{"X-Tag":null,"x-tag":"ok"}}"#,
            r#"{"header":{"x-tag":"ok","X-TAG":null}}"#,
            r#"{"header":{"X-Tag":null,"x-tag":null}}"#,
        ] {
            assert_eq!(
                send(&src, "/tagged", "get", input).await.unwrap_err(),
                "ERR_REFUSED",
                "{version} {input}"
            );
        }
        let wire = send(&src, "/tagged", "get", r#"{"header":{"x-tag":"ok"}}"#)
            .await
            .unwrap();
        assert_eq!(wire.header("x-tag"), Some("ok"));
    }
}

#[tokio::test]
async fn a_path_item_conflict_makes_every_method_of_the_path_item_unusable() {
    // OA31-028: a request-changing field (a method, `parameters` or `servers`) present in two
    // Path Items of a `$ref` chain, or a chain returning to a Path Item already in it, makes
    // the Path Item unusable, every method it mounts included. Fields that change no request
    // are no conflict.
    let ok = || json!({"responses": {"204": {"description": "empty"}}});
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Merges", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "paths": {
            "/limited": {"$ref": "#/components/pathItems/Both", "get": ok()},
            "/servers": {"$ref": "#/components/pathItems/Served", "servers": [{"url": ORIGIN}], "get": ok()},
            "/loop": {"$ref": "#/components/pathItems/A"},
            "/merged": {"$ref": "#/components/pathItems/Both", "summary": "s", "x-note": 1}
        },
        "components": {"pathItems": {
            "Both": {"description": "e", "x-note": 2, "get": ok(), "post": ok()},
            "Served": {"servers": [{"url": ORIGIN}], "put": ok()},
            "A": {"$ref": "#/components/pathItems/B", "get": ok()},
            "B": {"$ref": "#/components/pathItems/A", "post": ok()}
        }}
    });
    let src = source(KIND_31, &document, None);
    for (path, method) in [
        ("/limited", "post"),
        ("/limited", "get"),
        ("/servers", "put"),
        ("/servers", "get"),
        ("/loop", "get"),
        ("/loop", "post"),
    ] {
        assert_eq!(
            send(&src, path, method, "{}").await.unwrap_err(),
            "ERR_REFUSED",
            "{path} {method}"
        );
    }
    // A `summary`, a `description` and `x-` members beside the `$ref` are no conflict.
    for method in ["get", "post"] {
        assert!(
            send(&src, "/merged", method, "{}").await.is_ok(),
            "/merged {method}"
        );
    }
}

/// The request supplies these two fields, so a parameter for one takes no value (OA31-104).
#[tokio::test]
async fn a_parameter_for_a_field_the_request_supplies_takes_no_value() {
    for (kind, version) in KINDS {
        for name in ["Accept-Encoding", "Content-Length"] {
            for required in [true, false] {
                let mut doc = document(version);
                doc["paths"]["/none"]["get"]["parameters"] =
                    json!([{"name": name, "in": "header", "required": required, "schema": {}}]);
                let src = source(kind, &doc, None);
                let mapped = json!({"path": "/none", "method": "get",
                    "input": {"header": {name: "mapped"}}});
                let plain = json!({"path": "/none", "method": "get"});
                for (binding, input, sent) in [
                    (&plain, json!({}), true),
                    (&plain, json!({"header": {name: null}}), true),
                    (&plain, json!({"header": {name: "5"}}), false),
                    (&mapped, json!({}), true),
                    (&mapped, json!({"mapped": null}), true),
                    (&mapped, json!({"mapped": "5"}), false),
                ] {
                    let seen = Seen::default();
                    let provider = OpenApi::default().with_transport(host(seen.clone()));
                    let input = input.to_string();
                    let result = wire::call_bound(&provider, &src, binding, &[&input], None).await;
                    let case = format!("{version} {name} {required} {binding} {input}");
                    match result {
                        Ok(()) => assert!(sent, "{case}"),
                        Err(error) => assert!(!sent && error.code() == "ERR_REFUSED", "{case}"),
                    }
                    assert_eq!(seen.borrow().len(), usize::from(sent), "{case}");
                }
            }
        }
    }
}

#[tokio::test]
async fn trace_sends_an_anonymous_request_and_refuses_sensitive_fields() {
    for (kind, version) in KINDS {
        let mut doc = document(version);
        let trace = json!({"responses":{"204":{"description":"empty"}}});
        doc["paths"] = json!({"/echo": {"trace": trace}});
        let src = source(kind, &doc, None);
        let pulled = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        assert!(
            sdk::binding_for(&pulled, "/echo", "trace").is_some(),
            "{version}"
        );
        let wire = send(&src, "/echo", "trace", "{}").await.unwrap();
        assert_eq!(wire.method, "TRACE");
        assert!(wire.body.is_none());
        assert!(wire.headers.is_empty());

        doc["paths"]["/echo"]["trace"]["parameters"] = json!([
            {"name":"Content-Length","in":"header","required":true,"schema":{"type":"integer"}}
        ]);
        let required_length = source(kind, &doc, None);
        assert!(send(&required_length, "/echo", "trace", "{}").await.is_ok());

        let op = &mut doc["paths"]["/echo"]["trace"];
        op["parameters"] = json!([
            {"name":"note","in":"header","schema":{"type":"string"}},
            {"name":"sid","in":"cookie","schema":{"type":"string"}}
        ]);
        op["requestBody"] = json!({"content":{"text/plain":{}}});
        let src = source(kind, &doc, None);
        assert!(send(&src, "/echo", "trace", "{}").await.is_ok());
        for input in [
            r#"{"header":{"note":"x"}}"#,
            r#"{"cookie":{"sid":"x"}}"#,
            r#"{"body":""}"#,
        ] {
            assert_eq!(
                send(&src, "/echo", "trace", input).await.unwrap_err(),
                "ERR_REFUSED"
            );
        }

        doc["paths"]["/echo"]["trace"]["security"] = json!([{"Token":[]}, {}]);
        let src = source(kind, &doc, None);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let ctx = json!({"credentials": {ORIGIN: {"Token": "secret"}}});
        assert_eq!(
            call(&provider, &src, "/echo", "trace", &["{}"], Some(&ctx))
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        assert!(seen.borrow().is_empty());
        assert!(send(&src, "/echo", "trace", "{}").await.is_ok());

        doc["paths"]["/echo"]["trace"]["security"] = json!([{"Token":[]}]);
        let src = source(kind, &doc, None);
        let pulled = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        assert!(sdk::binding_for(&pulled, "/echo", "trace").is_none());
        assert_eq!(
            send(&src, "/echo", "trace", "{}").await.unwrap_err(),
            "ERR_REFUSED"
        );
    }
}

#[tokio::test]
async fn a_concrete_path_matches_only_at_its_elected_destination() {
    for (server, location) in [
        (
            json!({"url":"https://{name}.example.test/v1","variables":{"name":{"default":"fields"}}}),
            None,
        ),
        (
            json!({"url":"/v1"}),
            Some("https://fields.example.test/openapi.json"),
        ),
    ] {
        for (literal, allowed) in [
            ("https://elsewhere.example.test/v1", true),
            ("https://fields.example.test/v1", false),
        ] {
            let mut doc = document("3.1.2");
            doc["servers"] = json!([server]);
            doc["paths"] = json!({
                "/x/{id}":{"get":{"parameters":[{"in":"path","name":"id","required":true,"schema":{"type":"string"}}],"responses":{"204":{"description":"ok"}}}},
                "/x/new":{"get":{"servers":[{"url":literal}],"responses":{"204":{"description":"ok"}}}}
            });
            let result = send(
                &source(KIND_31, &doc, location),
                "/x/{id}",
                "get",
                r#"{"path":{"id":"new"}}"#,
            )
            .await;
            assert_eq!(result.is_ok(), allowed, "{server} at {literal}: {result:?}");
        }
    }
}

#[tokio::test]
async fn a_swagger_concrete_path_matches_only_at_its_elected_scheme() {
    let base = |scheme: &str| format!("{scheme}://fields.example.test/v1");
    // The template's schemes, the one context elects among several, the concrete key's
    // schemes and whether the expansion is sent.
    for (template, elected, concrete, allowed) in [
        (json!(["https"]), None, json!(["http"]), true),
        (json!(["https"]), None, json!(["https"]), false),
        (
            json!(["http", "https"]),
            Some("https"),
            json!(["https"]),
            false,
        ),
        (
            json!(["https", "http"]),
            Some("https"),
            json!(["http", "https"]),
            false,
        ),
        (
            json!(["http", "https"]),
            Some("http"),
            json!(["https"]),
            true,
        ),
    ] {
        let doc = json!({
            "swagger": "2.0",
            "info": {"title": "Fields", "version": "1"},
            "host": "fields.example.test",
            "basePath": "/v1",
            "paths": {
                "/x/{id}": {"get": {
                    "schemes": template,
                    "parameters": [{"in": "path", "name": "id", "required": true, "type": "string"}],
                    "responses": {"204": {"description": "ok"}}
                }},
                "/x/new": {"get": {"schemes": concrete, "responses": {"204": {"description": "ok"}}}}
            }
        });
        let case = format!("{template} electing {elected:?} beside {concrete}");
        let context = elected.map(|scheme| json!({"server": {"url": base(scheme)}}));
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let data = sdk::source_data(&doc, None);
        let binding = json!({"path": "/x/{id}", "method": "get"});
        let request = sdk::request(
            openbindings_openapi::KIND_20,
            &data,
            &binding,
            context.as_ref(),
        );
        let (result, why) = sdk::diagnosed(&provider, request, &[r#"{"path":{"id":"new"}}"#]).await;
        let why = why.map(|why| {
            let reason = sdk::openapi(&why).refusal().map(|r| r.code().to_owned());
            (reason, why.to_string())
        });
        if allowed {
            assert!(result.is_ok(), "{case}: {why:?}");
            let seen = seen.borrow();
            assert_eq!(seen.len(), 1, "{case}");
            assert_eq!(
                seen[0].target,
                format!("{}/x/new", base(elected.unwrap_or("https"))),
                "{case}"
            );
        } else {
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{case}");
            let (reason, message) = why.expect(&case);
            assert_eq!(
                reason.as_deref(),
                Some("path-concrete-collision"),
                "{case}: {message}"
            );
            assert!(seen.borrow().is_empty(), "{case}");
        }
    }
}
