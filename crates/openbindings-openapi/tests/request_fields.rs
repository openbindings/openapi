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
        // Other text goes the same way (OA31-063, OA31-073).
        let wire = send(
            &src,
            "/csv",
            "get",
            &json!({"query": {"t": "a,\"b\"\n"}}).to_string(),
        )
        .await
        .unwrap();
        assert_eq!(
            wire.target,
            format!("{ORIGIN}/csv?t=a%2C%22b%22%0D%0A"),
            "{version}"
        );
        // A required parameter whose media type is a form makes the target unusable.
        for (path, code) in [("/form-required", "content-parameter-unusable")] {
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

/// OpenAPI 3.2 takes no line break conversion from RFC 1866 (OA32-018).
#[tokio::test]
async fn a_line_break_in_a_3_2_content_parameter_goes_as_given() {
    let mut document = document("3.2.0");
    let param =
        |name: &str, media: &str| json!({"name": name, "in": "query", "content": {media: {}}});
    document["paths"]["/lines"] = json!({"get": {
        "parameters": [param("p", "text/plain"), param("c", "text/csv")],
        "responses": {"204": {"description": "empty"}}
    }});
    let src = source(openbindings_openapi::KIND_32, &document, None);
    let input = json!({"query": {"p": "a\nb\rc\r\nd", "c": "1\n2\r\n"}}).to_string();
    let wire = send(&src, "/lines", "get", &input).await.unwrap();
    assert_eq!(
        wire.target,
        format!("{ORIGIN}/lines?p=a%0Ab%0Dc%0D%0Ad&c=1%0A2%0D%0A")
    );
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
async fn a_swagger_read_only_property_is_refused_by_its_place_before_credentials() {
    // OAS 2: a property whose Schema Object is `readOnly: true` must not be sent. The body
    // leads the search: a recursive schema, a schema-valued `additionalProperties` and a
    // `readOnly` beside `$ref`, which a Reference Object ignores. No supplied value is quoted,
    // and the secured operation refuses before its credential is asked for.
    let doc = json!({
        "swagger": "2.0",
        "info": {"title": "Fields", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "securityDefinitions": {"Key": {"type": "apiKey", "name": "X-Key", "in": "header"}},
        "definitions": {
            "Node": {"type": "object", "properties": {
                "id": {"type": "integer", "readOnly": true},
                "children": {"type": "array", "items": {"$ref": "#/definitions/Node"}},
                "labels": {"type": "object", "additionalProperties": {"$ref": "#/definitions/Label"}},
                "owner": {"$ref": "#/definitions/Owner", "readOnly": true}
            }},
            "Label": {"properties": {"stamp": {"type": "string", "readOnly": true}}},
            "Owner": {"type": "object", "properties": {"name": {"type": "string"}}}
        },
        "paths": {"/nodes": {"post": {
            "security": [{"Key": []}],
            "parameters": [{"in": "body", "name": "body", "required": true,
                "schema": {"$ref": "#/definitions/Node"}}],
            "responses": {"204": {"description": "ok"}}
        }}}
    });
    let data = sdk::source_data(&doc, None);
    let binding = json!({"path": "/nodes", "method": "post"});
    let context = json!({"credentials": {"https://fields.example.test": {"Key": "k"}}});
    let secret = "s3cr3t-supplied";
    for (body, refused) in [
        (
            json!({"children": [{"children": [{"id": secret}]}]}),
            Some("/body/children/0/children/0/id"),
        ),
        (
            json!({"labels": {"a": {"stamp": null}}}),
            Some("/body/labels/a/stamp"),
        ),
        (
            json!({"children": [{"children": [{"labels": {"b": {}}}]}], "extra": secret}),
            None,
        ),
        (
            json!({"owner": {"name": secret}, "labels": {"a": secret}}),
            None,
        ),
        (json!({"children": secret, "id_": 1}), None),
    ] {
        let input = json!({"body": body}).to_string();
        for context in [None, Some(&context)] {
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let request = sdk::request(openbindings_openapi::KIND_20, &data, &binding, context);
            let (result, why) = sdk::diagnosed(&provider, request, &[input.as_str()]).await;
            let case = format!("{input} with context {}", context.is_some());
            match refused {
                Some(pointer) => {
                    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{case}");
                    let why = why.expect(&case);
                    let reason = sdk::openapi(&why).refusal().map(|r| r.code().to_owned());
                    let message = why.to_string();
                    assert_eq!(
                        reason.as_deref(),
                        Some("body-unsendable"),
                        "{case}: {message}"
                    );
                    assert!(message.contains(pointer), "{case}: {message}");
                    assert!(!message.contains(secret), "{case}: {message}");
                    assert!(seen.borrow().is_empty(), "{case}");
                }
                None if context.is_some() => {
                    assert!(result.is_ok(), "{case}: {:?}", why.map(|w| w.to_string()));
                    assert_eq!(seen.borrow().len(), 1, "{case}");
                }
                None => {
                    assert_eq!(result.unwrap_err().code(), "CONTEXT_REQUIRED", "{case}");
                    assert!(seen.borrow().is_empty(), "{case}");
                }
            }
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

/// The error code if refused, and every request the host saw.
async fn probe(src: &Source, path: &str, input: &str) -> (Option<String>, Vec<Wire>) {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let result = call(&provider, src, path, "post", &[input], None).await;
    let sent = seen.borrow().to_vec();
    (result.err().map(|error| error.code().to_owned()), sent)
}

fn bytes<B: AsRef<[u8]>>(body: &Option<B>) -> Option<Vec<u8>> {
    body.as_ref().map(|body| body.as_ref().to_vec())
}

/// Swagger 2.0 §6.4.18.2.1: the discriminator's value selects the named model inheriting the
/// referenced one through `allOf`, so that model's `readOnly` property is not sent. A value
/// naming the base, a definition that does not inherit it, or none selects nothing.
#[tokio::test]
async fn a_swagger_read_only_property_of_a_discriminated_subtype_is_not_sent() {
    let to = |name: &str| json!({"$ref": format!("#/definitions/{name}")});
    let pack = || json!({"type": "object", "properties": {"packSize": {"type": "integer", "readOnly": true}}});
    let doc = json!({
        "swagger": "2.0",
        "info": {"title": "Pets", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "definitions": {
            "Pet": {"type": "object", "discriminator": "petType", "required": ["petType"],
                "properties": {"petType": {"type": "string"}}},
            "Dog": {"allOf": [to("Pet"), pack()]},
            "Cat": pack()
        },
        "paths": {"/pets": {"post": {
            "consumes": ["application/json"],
            "parameters": [{"in": "body", "name": "body", "required": true, "schema": to("Pet")}],
            "responses": {"204": {"description": "ok"}}
        }}}
    });
    let default = openbindings_openapi::Options::default;
    let body = json!({"petType": "Dog", "packSize": 3});
    let (reason, message, sent) = posted(default(), &doc, "/pets", &body).await;
    assert_eq!(reason.as_deref(), Some("body-unsendable"), "{message}");
    assert!(message.contains("/body/packSize"), "{message}");
    assert_eq!(sent, 0);
    for body in [
        json!({"petType": "Dog"}),
        json!({"petType": "Pet", "packSize": 3}),
        json!({"petType": "Cat", "packSize": 3}),
        json!({"packSize": 3}),
    ] {
        let (reason, message, sent) = posted(default(), &doc, "/pets", &body).await;
        assert_eq!((reason, sent), (None, 1), "{body}: {message}");
    }
}

/// Swagger 2.0: a selected subtype that is itself `readOnly` decides the property holding the
/// object only when the schema that property's `properties` entry applies selects it. Selected
/// through another `allOf` schema's `additionalProperties`, beside a schema naming the member,
/// it declares no property; the named `readOnly` properties of either still apply.
#[tokio::test]
async fn a_swagger_read_only_subtype_decides_only_the_property_whose_schema_selects_it() {
    let to = |name: &str| json!({"$ref": format!("#/definitions/{name}")});
    let read_only = || json!({"type": "string", "readOnly": true});
    let body = |schema: Value| {
        json!({"post": {
            "parameters": [{"in": "body", "name": "body", "required": true, "schema": schema}],
            "responses": {"204": {"description": "ok"}}
        }})
    };
    let doc = json!({
        "swagger": "2.0",
        "info": {"title": "Pets", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "definitions": {
            "Pet": {"type": "object", "discriminator": "petType",
                "properties": {"petType": {"type": "string"}}},
            "Sealed": {"allOf": [to("Pet")], "readOnly": true},
            "Tagged": {"allOf": [to("Pet"), {"properties": {"badge": read_only()}}]},
            "Named": {"type": "object", "properties": {
                "pet": {"type": "object", "properties": {"tag": read_only()}}
            }},
            "Open": {"type": "object", "additionalProperties": to("Pet")},
            "Held": {"type": "object", "properties": {"pet": to("Pet")}}
        },
        "paths": {
            "/merged": body(json!({"allOf": [to("Named"), to("Open")]})),
            "/held": body(to("Held"))
        }
    });
    let default = openbindings_openapi::Options::default;
    let mut failures = Vec::new();
    for (path, body, refused) in [
        ("/merged", json!({"pet": {"petType": "Sealed"}}), None),
        (
            "/merged",
            json!({"pet": {"petType": "Sealed", "tag": "t"}}),
            Some("/body/pet/tag"),
        ),
        (
            "/merged",
            json!({"pet": {"petType": "Tagged", "badge": "b"}}),
            Some("/body/pet/badge"),
        ),
        (
            "/held",
            json!({"pet": {"petType": "Sealed"}}),
            Some("/body/pet"),
        ),
        (
            "/held",
            json!({"pet": {"petType": "Tagged", "badge": "b"}}),
            Some("/body/pet/badge"),
        ),
        ("/held", json!({"pet": {"petType": "Tagged"}}), None),
    ] {
        let (reason, message, sent) = posted(default(), &doc, path, &body).await;
        let ok = match refused {
            Some(place) => {
                reason.as_deref() == Some("body-unsendable") && message.contains(place) && sent == 0
            }
            None => reason.is_none() && sent == 1,
        };
        if !ok {
            failures.push(format!(
                "{path} {body}: got {reason:?}, {sent} sent: {message}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Swagger 2.0: a discriminator naming a definition whose inheritance runs through a
/// reference that does not resolve, an `allOf` member or the definition itself, leaves the
/// object undecided where that choice applies: at its first member, or at the property whose
/// schema selects it, under an escaped name too, and never as `readOnly`. A resolved subtype,
/// a definition that does not inherit the base, the base, an absent value and a schema with
/// no discriminator are unaffected.
#[tokio::test]
async fn a_swagger_discriminated_definition_whose_inheritance_does_not_resolve_is_undecided() {
    let to = |name: &str| json!({"$ref": format!("#/definitions/{name}")});
    let pack = || json!({"type": "object", "properties": {"packSize": {"type": "integer", "readOnly": true}}});
    let body = |schema: Value| {
        json!({"post": {
            "parameters": [{"in": "body", "name": "body", "required": true, "schema": schema}],
            "responses": {"204": {"description": "ok"}}
        }})
    };
    let doc = json!({
        "swagger": "2.0",
        "info": {"title": "Pets", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "definitions": {
            "Pet": {"type": "object", "discriminator": "petType", "required": ["petType"],
                "properties": {"petType": {"type": "string"}}},
            "Slashed": {"type": "object", "discriminator": "pet/type", "required": ["pet/type"],
                "properties": {"pet/type": {"type": "string"}}},
            "Dog": {"allOf": [to("Missing")],
                "properties": {"packSize": {"type": "integer", "readOnly": true}}},
            "Pup": to("Missing"),
            "Hound": {"allOf": [to("Pet"), pack()]},
            "Cat": pack(),
            "Held": {"type": "object", "properties": {"pet": to("Pet")}},
            "Open": {"type": "object", "additionalProperties": to("Pet")}
        },
        "paths": {
            "/pets": body(to("Pet")),
            "/slashed": body(to("Slashed")),
            "/held": body(to("Held")),
            "/open": body(to("Open")),
            "/plain": body(json!({"type": "object", "properties": {"petType": {"type": "string"}}}))
        }
    });
    let unresolved = "parameter-declaration-unusable";
    let undecided = |text: &'static str| Some((unresolved, text));
    let default = openbindings_openapi::Options::default;
    let mut failures = Vec::new();
    // (target, body, the refusal's reason and a text its message holds, or none if sent)
    for (path, body, refused) in [
        (
            "/pets",
            json!({"petType": "Dog", "packSize": 3}),
            undecided("/definitions/Dog/allOf/0"),
        ),
        (
            "/pets",
            json!({"petType": "Pup", "packSize": 3}),
            undecided("/definitions/Pup"),
        ),
        (
            "/pets",
            json!({"petType": "Dog"}),
            undecided(r#"at "/body/petType" "#),
        ),
        (
            "/held",
            json!({"pet": {"petType": "Dog"}}),
            undecided(r#"at "/body/pet" "#),
        ),
        (
            "/open",
            json!({"x": {"petType": "Pup"}}),
            undecided(r#"at "/body/x/petType" "#),
        ),
        (
            "/slashed",
            json!({"pet/type": "Dog"}),
            undecided(r#"at "/body/pet~1type" "#),
        ),
        (
            "/pets",
            json!({"petType": "Hound", "packSize": 3}),
            Some(("body-unsendable", r#"at "/body/packSize" "#)),
        ),
        ("/pets", json!({"petType": "Cat", "packSize": 3}), None),
        ("/pets", json!({"petType": "Pet", "packSize": 3}), None),
        ("/pets", json!({"petType": "Missing", "packSize": 3}), None),
        ("/pets", json!({"packSize": 3}), None),
        ("/held", json!({"pet": {"petType": "Cat"}}), None),
        ("/slashed", json!({"pet/type": "Cat", "packSize": 3}), None),
        ("/plain", json!({"petType": "Dog", "packSize": 3}), None),
    ] {
        let (reason, message, sent) = posted(default(), &doc, path, &body).await;
        let ok = match refused {
            Some((why, text)) => {
                reason.as_deref() == Some(why)
                    && message.contains(text)
                    && (why != unresolved || !message.contains("declares readOnly"))
                    && sent == 0
            }
            None => reason.is_none() && sent == 1,
        };
        if !ok {
            failures.push(format!(
                "{path} {body}: got {reason:?}, {sent} sent: {message}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Post `body` to `path` of `doc` under default options with `resources` supplied, the entry
/// document at `location` when one is given, and check the outcome. Nothing is fetched.
/// `refused` names a definition and a property its second `allOf` member declares
/// `readOnly`. The post is then a `body-unsendable` refusal naming the body member and that
/// declaration, with nothing sent. Without it, one request goes to the target carrying the
/// body unchanged.
async fn check_post(
    resources: Vec<openbindings_openapi::ResourceInput>,
    location: Option<&str>,
    doc: &Value,
    path: &str,
    body: &Value,
    refused: Option<(&str, &str)>,
) -> Result<(), String> {
    let mut options = openbindings_openapi::Options::default();
    options.resources = resources;
    let seen = Seen::default();
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(host(seen.clone()));
    let data = sdk::source_data(doc, location);
    let binding = json!({"path": path, "method": "post"});
    let request = sdk::request(openbindings_openapi::KIND_20, &data, &binding, None);
    let input = json!({"body": body}).to_string();
    let (result, why) = sdk::diagnosed(&provider, request, &[input.as_str()]).await;
    let reason = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal().map(|r| r.code().to_owned()));
    let message = why.map(|why| why.to_string()).unwrap_or_default();
    let sent = seen.borrow().to_vec();
    let ok = match refused {
        Some((definition, property)) => {
            let place = format!(r#"at "/body/{property}" "#);
            let declared = format!("/definitions/{definition}/allOf/1/properties/{property}");
            result.is_err()
                && reason.as_deref() == Some("body-unsendable")
                && message.contains(&place)
                && message.contains(&declared)
                && sent.is_empty()
        }
        None => {
            let received = sent
                .first()
                .and_then(|wire| bytes(&wire.body))
                .and_then(|body| String::from_utf8(body).ok())
                .and_then(|text| serde_json_compat::from_str::<Value>(&text).ok());
            result.is_ok()
                && sent.len() == 1
                && sent[0].target == format!("{ORIGIN}{path}")
                && sent[0].header("content-type") == Some("application/json")
                && received.as_ref() == Some(body)
        }
    };
    if ok {
        return Ok(());
    }
    let bodies: Vec<_> = sent
        .iter()
        .map(|wire| bytes(&wire.body).map(|b| String::from_utf8_lossy(&b).into_owned()))
        .collect();
    Err(format!(
        "{path} {body}: got {reason:?}, sent {bodies:?}: {message}"
    ))
}

/// Swagger 2.0 §6.4.18.2.1 for a description split across resources. A discriminator declared
/// in a supplied resource takes its value as the name of a definition in the entry document,
/// and selects that definition when it inherits the declaring `Pet`. The entry's `Dog`
/// inheriting it then decides, and the resource's own `Dog` is never searched, whether or not
/// the entry has a `Dog`. An entry `Dog` inheriting the entry's own `Pet` of the same name is
/// no subtype of the resource's. A value naming no definition, an absent value and a schema
/// with no discriminator select nothing. Selection within the entry document is a control.
#[tokio::test]
async fn a_swagger_discriminator_from_another_resource_selects_by_the_entry_definitions() {
    /// What the entry document's own `Dog` inherits.
    #[derive(Clone, Copy, Debug)]
    enum Dog {
        /// The resource's `Pet`.
        Inherits,
        /// A `Pet` of the entry's own, beside the resource's of the same name.
        Local,
        /// The entry has no `Dog`.
        Absent,
    }
    const ENTRY: &str = "https://descriptions.example.invalid/pets/root.json";
    const PETS: &str = "https://descriptions.example.invalid/pets/pets.json";
    let pet = format!("{PETS}#/definitions/Pet");
    let base = json!({"type": "object", "discriminator": "petType", "required": ["petType"],
        "properties": {"petType": {"type": "string"}}});
    let resource = json!({
        "swagger": "2.0",
        "info": {"title": "Pet models", "version": "1"},
        "paths": {},
        "definitions": {
            "Pet": base.clone(),
            "Dog": {"allOf": [{"$ref": "#/definitions/Pet"},
                {"properties": {"packSize": {"type": "integer", "readOnly": true}}}]}
        }
    });
    let body = |schema: Value| {
        json!({"post": {
            "parameters": [{"in": "body", "name": "body", "required": true, "schema": schema}],
            "responses": {"204": {"description": "ok"}}
        }})
    };
    let entry = |dog: Dog| {
        let badge = json!({"properties": {"badge": {"type": "integer", "readOnly": true}}});
        let mut definitions = json!({
            "Animal": {"type": "object", "discriminator": "kind", "required": ["kind"],
                "properties": {"kind": {"type": "string"}}},
            "Lion": {"allOf": [{"$ref": "#/definitions/Animal"},
                {"properties": {"mane": {"type": "integer", "readOnly": true}}}]}
        });
        let mut paths = json!({
            "/pets": body(json!({"$ref": pet.as_str()})),
            "/animals": body(json!({"$ref": "#/definitions/Animal"})),
            "/plain": body(json!({"type": "object", "properties": {"petType": {"type": "string"}}}))
        });
        match dog {
            Dog::Inherits => {
                definitions["Dog"] = json!({"allOf": [{"$ref": pet.as_str()}, badge]});
            }
            Dog::Local => {
                definitions["Pet"] = base.clone();
                definitions["Dog"] = json!({"allOf": [{"$ref": "#/definitions/Pet"}, badge]});
                paths["/local"] = body(json!({"$ref": "#/definitions/Pet"}));
            }
            Dog::Absent => {}
        }
        json!({
            "swagger": "2.0",
            "info": {"title": "Pets", "version": "1"},
            "host": "fields.example.test",
            "schemes": ["https"],
            "consumes": ["application/json"],
            "definitions": definitions,
            "paths": paths
        })
    };
    let resources = || {
        let bytes = resource.to_string().into_bytes();
        vec![openbindings_openapi::ResourceInput::at(PETS, bytes).unwrap()]
    };
    let packed = || json!({"petType": "Dog", "packSize": 3});
    let badged = || json!({"petType": "Dog", "badge": 3});
    let mut failures = Vec::new();
    // (what the entry's own `Dog` inherits, target, body, then the definition and property of
    // the expected refusal, none if sent)
    for (dog, path, body, refused) in [
        (Dog::Inherits, "/pets", packed(), None),
        (Dog::Inherits, "/pets", badged(), Some(("Dog", "badge"))),
        (Dog::Inherits, "/pets", json!({"petType": "Dog"}), None),
        (Dog::Absent, "/pets", packed(), None),
        (Dog::Absent, "/pets", json!({"petType": "Dog"}), None),
        (Dog::Local, "/pets", packed(), None),
        (Dog::Local, "/pets", badged(), None),
        (Dog::Local, "/local", badged(), Some(("Dog", "badge"))),
        (
            Dog::Inherits,
            "/pets",
            json!({"petType": "Bird", "packSize": 3}),
            None,
        ),
        (Dog::Inherits, "/pets", json!({"badge": 3}), None),
        (
            Dog::Inherits,
            "/animals",
            json!({"kind": "Lion", "mane": 1}),
            Some(("Lion", "mane")),
        ),
        (Dog::Inherits, "/animals", json!({"kind": "Lion"}), None),
        (
            Dog::Inherits,
            "/plain",
            json!({"petType": "Dog", "packSize": 3, "badge": 3}),
            None,
        ),
    ] {
        let doc = entry(dog);
        let outcome = check_post(resources(), Some(ENTRY), &doc, path, &body, refused).await;
        if let Err(failure) = outcome {
            failures.push(format!("entry Dog {dog:?} {failure}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Swagger 2.0 §6.4.18.1 requires a `discriminator` to be listed in its schema's `required`.
/// A base whose `required` is absent, is empty or lists other names is a description defect.
/// A supplied value naming a definition that inherits the base still selects it, so that
/// definition's `readOnly` property is refused. A value naming the subtype alone, a definition
/// that does not inherit the base and an absent value are sent as written.
#[tokio::test]
async fn a_swagger_discriminator_selects_whether_or_not_required_lists_it() {
    let to = |name: &str| json!({"$ref": format!("#/definitions/{name}")});
    let pack = || json!({"type": "object", "properties": {"packSize": {"type": "integer", "readOnly": true}}});
    let base = |required: Option<Value>| {
        let mut base = json!({"type": "object", "discriminator": "petType",
            "properties": {"petType": {"type": "string"}}});
        if let Some(required) = required {
            base["required"] = required;
        }
        base
    };
    let body = |schema: Value| {
        json!({"post": {
            "parameters": [{"in": "body", "name": "body", "required": true, "schema": schema}],
            "responses": {"204": {"description": "ok"}}
        }})
    };
    let doc = json!({
        "swagger": "2.0",
        "info": {"title": "Pets", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "definitions": {
            "Listed": base(Some(json!(["petType"]))),
            "Unlisted": base(None),
            "Empty": base(Some(json!([]))),
            "Other": base(Some(json!(["name"]))),
            "ListedDog": {"allOf": [to("Listed"), pack()]},
            "UnlistedDog": {"allOf": [to("Unlisted"), pack()]},
            "EmptyDog": {"allOf": [to("Empty"), pack()]},
            "OtherDog": {"allOf": [to("Other"), pack()]},
            "Cat": pack()
        },
        "paths": {
            "/listed": body(to("Listed")),
            "/unlisted": body(to("Unlisted")),
            "/empty": body(to("Empty")),
            "/other": body(to("Other"))
        }
    });
    let mut failures = Vec::new();
    // (target, body, then the definition and property of the expected refusal, none if sent)
    for (path, body, refused) in [
        (
            "/listed",
            json!({"petType": "ListedDog", "packSize": 3}),
            Some(("ListedDog", "packSize")),
        ),
        (
            "/unlisted",
            json!({"petType": "UnlistedDog", "packSize": 3}),
            Some(("UnlistedDog", "packSize")),
        ),
        (
            "/empty",
            json!({"petType": "EmptyDog", "packSize": 3}),
            Some(("EmptyDog", "packSize")),
        ),
        (
            "/other",
            json!({"name": "n", "petType": "OtherDog", "packSize": 3}),
            Some(("OtherDog", "packSize")),
        ),
        ("/unlisted", json!({"petType": "UnlistedDog"}), None),
        ("/unlisted", json!({"petType": "Cat", "packSize": 3}), None),
        ("/unlisted", json!({"packSize": 3}), None),
    ] {
        let outcome = check_post(Vec::new(), None, &doc, path, &body, refused).await;
        if let Err(failure) = outcome {
            failures.push(failure);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Swagger 2.0: a Schema Object property with `readOnly: true` MUST NOT be sent in a request.
/// A body holding one, `null` included, is not sent, wherever the schema reaches it: directly,
/// nested, in array items, through a local `definitions` reference or `allOf`. Leaving it out
/// sends the body as written, undeclared members and equal names elsewhere included.
#[tokio::test]
async fn a_swagger_read_only_property_is_not_sent_in_a_request_body() {
    let read_only = |kind: &str| json!({"type": kind, "readOnly": true});
    let object = |properties: Value| json!({"type": "object", "properties": properties});
    let post = |schema: Value| {
        json!({"post": {
            "parameters": [
                {"name": "id", "in": "query", "type": "string"},
                {"name": "payload", "in": "body", "required": true, "schema": schema}
            ],
            "responses": {"204": {"description": "empty"}}
        }})
    };
    let document = json!({
        "swagger": "2.0",
        "info": {"title": "ReadOnly", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "definitions": {
            "Owner": object(json!({"id": {"type": "integer"}})),
            "Pet": object(json!({
                "id": read_only("integer"), "name": {"type": "string"},
                "friend": {"$ref": "#/definitions/Owner"}
            })),
            "Base": object(json!({"created": read_only("string")}))
        },
        "paths": {
            "/direct": post(object(json!({
                "id": read_only("integer"), "name": {"type": "string"},
                "owner": object(json!({"id": {"type": "integer"}}))
            }))),
            "/nested": post(object(json!({
                "etag": {"type": "string"},
                "meta": object(json!({"etag": read_only("string"), "id": {"type": "integer"}}))
            }))),
            "/array": post(object(json!({
                "id": {"type": "integer"},
                "tags": {"type": "array", "items": object(json!({
                    "id": read_only("integer"), "label": {"type": "string"}
                }))}
            }))),
            // Each position has its own schema, beside one for every item.
            "/pair": post(object(json!({
                "pair": {
                    "items": [{"type": "string"}, {"$ref": "#/definitions/Pet"}, object(json!({}))],
                    "allOf": [{"items": {"$ref": "#/definitions/Base"}}]
                }
            }))),
            "/ref": post(json!({"$ref": "#/definitions/Pet"})),
            "/all-of": post(json!({"allOf": [
                {"$ref": "#/definitions/Base"},
                object(json!({"name": {"type": "string"}, "log": object(json!({"created": {"type": "string"}}))}))
            ]}))
        }
    });
    // (target, bodies holding a read-only member, a body without one sent byte for byte)
    let cases: [(&str, &[&str], &str); 6] = [
        (
            "/pair",
            &[
                r#"{"pair":["a",{"id":1}]}"#,
                r#"{"pair":["a",{"id":null},{}]}"#,
                r#"{"pair":["a",{"created":"t"}]}"#,
                r#"{"pair":["a",{},{},{"created":"t"}]}"#,
            ],
            r#"{"pair":[{"id":1},{"name":"a"},{"id":2},{"id":3}]}"#,
        ),
        (
            "/direct",
            &[r#"{"id":1,"name":"a"}"#, r#"{"id":null,"name":"a"}"#],
            r#"{"extra":{"id":5},"name":"a","owner":{"id":7}}"#,
        ),
        (
            "/nested",
            &[
                r#"{"meta":{"etag":"x"}}"#,
                r#"{"meta":{"etag":null,"id":1}}"#,
            ],
            r#"{"etag":"top","extra":{"etag":"x"},"meta":{"id":1}}"#,
        ),
        (
            "/array",
            &[
                r#"{"tags":[{"label":"a"},{"id":2,"label":"b"}]}"#,
                r#"{"tags":[{"id":null}]}"#,
            ],
            r#"{"id":3,"tags":[{"label":"a"},{"label":"b"}]}"#,
        ),
        (
            "/ref",
            &[r#"{"id":1,"name":"a"}"#, r#"{"id":null}"#],
            r#"{"friend":{"id":2},"name":"a"}"#,
        ),
        (
            "/all-of",
            &[r#"{"created":"t","name":"a"}"#, r#"{"created":null}"#],
            r#"{"log":{"created":"t"},"name":"a"}"#,
        ),
    ];
    let src = source(openbindings_openapi::KIND_20, &document, None);
    let mut failures = Vec::new();
    for (path, forbidden, allowed) in cases {
        for body in forbidden {
            let input = format!(r#"{{"body":{body}}}"#);
            let (code, sent) = probe(&src, path, &input).await;
            if code.as_deref() != Some("ERR_REFUSED") || !sent.is_empty() {
                failures.push(format!("{path} {input}: {code:?}, {} sent", sent.len()));
            }
        }
        // The same names as a query parameter, an undeclared member and a member that is
        // not read-only go as written.
        let input = format!(r#"{{"body":{allowed},"query":{{"id":"9"}}}}"#);
        let (code, sent) = probe(&src, path, &input).await;
        let expected = format!("{ORIGIN}{path}?id=9");
        let ok = code.is_none()
            && sent.len() == 1
            && sent[0].target == expected
            && sent[0].header("content-type") == Some("application/json")
            && bytes(&sent[0].body).as_deref() == Some(allowed.as_bytes());
        if !ok {
            let seen: Vec<_> = sent
                .iter()
                .map(|w| {
                    let body = bytes(&w.body).map(|b| String::from_utf8_lossy(&b).into_owned());
                    (
                        w.target.clone(),
                        w.header("content-type").map(str::to_owned),
                        body,
                    )
                })
                .collect();
            failures.push(format!("{path} {input}: {code:?}, sent {seen:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A Swagger 2.0 document whose body schema recurses through array items, maps a member
/// of any name to a label, and composes the label from a diamond of `allOf` references; and
/// a second body whose two schemas include each other through `allOf`.
fn read_only_document() -> Value {
    let to = |name: &str| json!({"$ref": format!("#/definitions/{name}")});
    let body = |schema: Value| {
        json!({"post": {
            "parameters": [{"in": "body", "name": "body", "required": true, "schema": schema}],
            "responses": {"204": {"description": "ok"}}
        }})
    };
    json!({
        "swagger": "2.0",
        "info": {"title": "ReadOnly", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "definitions": {
            "Node": {"type": "object", "properties": {
                "id": {"type": "integer", "readOnly": true},
                "children": {"type": "array", "items": to("Node")},
                "labels": {"type": "object", "additionalProperties": to("Label")}
            }},
            "Label": {"allOf": [to("Stamped"), to("Named")]},
            "Stamped": {"allOf": [to("Base")], "properties": {"stamp": {"type": "string", "readOnly": true}}},
            "Named": {"allOf": [to("Base")], "properties": {"name": {"type": "string"}}},
            "Base": {"type": "object", "properties": {"kind": {"type": "string"}}},
            "Loop": {"allOf": [to("Sealed")], "properties": {"open": {"type": "string"}}},
            "Sealed": {"allOf": [to("Loop")], "properties": {"sealed": {"type": "string", "readOnly": true}}}
        },
        "paths": {"/nodes": body(to("Node")), "/looped": body(to("Loop"))}
    })
}

/// Post `body` to `path` of `doc` with `options`: the refusal's reason, the diagnostic's
/// message, and the number of requests the host saw.
async fn posted(
    options: openbindings_openapi::Options,
    doc: &Value,
    path: &str,
    body: &Value,
) -> (Option<String>, String, usize) {
    let seen = Seen::default();
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(host(seen.clone()));
    let data = sdk::source_data(doc, None);
    let binding = json!({"path": path, "method": "post"});
    let request = sdk::request(openbindings_openapi::KIND_20, &data, &binding, None);
    let input = json!({"body": body}).to_string();
    let (result, why) = sdk::diagnosed(&provider, request, &[input.as_str()]).await;
    let reason = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal().map(|r| r.code().to_owned()));
    let message = why.map(|why| why.to_string()).unwrap_or_default();
    assert_eq!(result.is_err(), reason.is_some(), "{path}: {message}");
    let sent = seen.borrow().len();
    (reason, message, sent)
}

#[tokio::test]
async fn a_swagger_read_only_search_shares_schemas_across_a_wide_and_deep_body() {
    // One long map key holding a wide array, whose items share one schema set, and a deep
    // chain through the recursive schema: the place found is named, and nothing sent.
    let doc = read_only_document();
    let default = openbindings_openapi::Options::default;
    let long = "k".repeat(128);
    let key = long.as_str();
    let wide = |last: Value| {
        let mut children: Vec<Value> = (0..256)
            .map(|_| json!({"labels": {key: {"name": "n", "kind": "k"}}, "extra": [1, {}]}))
            .collect();
        children.push(json!({"labels": {key: last}}));
        json!({"children": children})
    };
    let secret = "s3cr3t-supplied";
    let body = wide(json!({"stamp": secret}));
    let (reason, message, sent) = posted(default(), &doc, "/nodes", &body).await;
    assert_eq!(reason.as_deref(), Some("body-unsendable"), "{message}");
    assert!(
        message.contains("/body/children/256/labels/kkkk"),
        "{message}"
    );
    assert!(!message.contains(secret), "{message}");
    assert_eq!(sent, 0);
    let mut deep = json!({"id": null});
    for _ in 0..12 {
        deep = json!({"children": [{}, deep]});
    }
    let (reason, message, sent) = posted(default(), &doc, "/nodes", &deep).await;
    let place = format!("/body{}/id", "/children/1".repeat(12));
    assert_eq!(reason.as_deref(), Some("body-unsendable"), "{message}");
    assert!(message.contains(&place), "{place}: {message}");
    assert_eq!(sent, 0);
    // The same shape without a readOnly member is sent.
    let body = wide(json!({"kind": secret}));
    let (reason, message, sent) = posted(default(), &doc, "/nodes", &body).await;
    assert_eq!((reason, sent), (None, 1), "{message}");
}

#[tokio::test]
async fn a_swagger_read_only_search_ends_an_all_of_cycle() {
    let doc = read_only_document();
    let default = openbindings_openapi::Options::default;
    let body = json!({"sealed": "x"});
    let (reason, message, sent) = posted(default(), &doc, "/looped", &body).await;
    assert_eq!(reason.as_deref(), Some("body-unsendable"), "{message}");
    assert!(message.contains("/body/sealed"), "{message}");
    assert_eq!(sent, 0);
    let body = json!({"open": "x"});
    let (reason, message, sent) = posted(default(), &doc, "/looped", &body).await;
    assert_eq!((reason, sent), (None, 1), "{message}");
}

#[tokio::test]
async fn a_swagger_read_only_search_stops_at_its_work_budget() {
    // Each item opened is charged before it is read: a body wider than the budget is refused
    // with the budget's own reason, and a narrow one under the same budget is sent.
    let doc = read_only_document();
    let budget = || {
        let mut options = openbindings_openapi::Options::default();
        options.limits.schema_fact_work = 256;
        options
    };
    let wide = json!({"children": vec![json!({}); 300]});
    let (reason, message, sent) = posted(budget(), &doc, "/nodes", &wide).await;
    assert_eq!(reason.as_deref(), Some("description-limit"), "{message}");
    assert!(
        message.contains("readOnly") && message.contains("limits.schema_fact_work"),
        "{message}"
    );
    assert_eq!(sent, 0);
    let narrow = json!({"children": [{}, {"labels": {"a": {"name": "n"}}}]});
    let (reason, message, sent) = posted(budget(), &doc, "/nodes", &narrow).await;
    assert_eq!((reason, sent), (None, 1), "{message}");
}

/// Swagger 2.0: a body whose schema reaches no `readOnly` property costs no schema fact work
/// per element to inspect. Under a small budget a few thousand records go as written, beside
/// an unreferenced definition and a sibling branch the body leaves out, each declaring one.
#[tokio::test]
async fn a_swagger_body_reaching_no_read_only_property_costs_no_work_per_element() {
    /// Whether one request was sent, to the target, with the body's bytes unchanged.
    async fn dispatch(src: &Source, path: &str, body: &str) -> Result<(), String> {
        let mut options = openbindings_openapi::Options::default();
        options.limits.schema_fact_work = 1024;
        let seen = Seen::default();
        let provider = OpenApi::new(options)
            .unwrap()
            .with_transport(host(seen.clone()));
        let input = format!(r#"{{"body":{body}}}"#);
        let result = call(&provider, src, path, "post", &[input.as_str()], None).await;
        let sent = seen.borrow().to_vec();
        let ok = result.is_ok()
            && sent.len() == 1
            && sent[0].target == format!("{ORIGIN}{path}")
            && sent[0].header("content-type") == Some("application/json")
            && bytes(&sent[0].body).as_deref() == Some(body.as_bytes());
        if ok {
            return Ok(());
        }
        let code = result.err().map(|error| error.code().to_owned());
        Err(format!("{code:?}, {} sent", sent.len()))
    }
    let read_only =
        || json!({"type": "object", "properties": {"stamp": {"type": "string", "readOnly": true}}});
    let rows = json!({"type": "array", "items": {"type": "object", "properties": {"a": {"type": "string"}}}});
    let post = |schema: Value| {
        json!({"post": {
            "parameters": [{"name": "payload", "in": "body", "required": true, "schema": schema}],
            "responses": {"204": {"description": "empty"}}
        }})
    };
    let document = json!({
        "swagger": "2.0",
        "info": {"title": "ReadOnly", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "definitions": {"Unused": read_only()},
        "paths": {
            "/rows": post(rows.clone()),
            "/sibling": post(json!({"type": "object", "properties": {
                "rows": rows, "meta": read_only()
            }}))
        }
    });
    let src = source(openbindings_openapi::KIND_20, &document, None);
    let mut failures = Vec::new();
    // A tiny control, then an array wider than the budget.
    for count in [2, 3000] {
        let records: Vec<_> = (0..count).map(|i| format!(r#"{{"a":"r{i}"}}"#)).collect();
        let records = records.join(",");
        for (path, body) in [
            ("/rows", format!("[{records}]")),
            ("/sibling", format!(r#"{{"rows":[{records}]}}"#)),
        ] {
            if let Err(why) = dispatch(&src, path, &body).await {
                failures.push(format!("{path} with {count} records: {why}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Swagger 2.0: a local body schema reference that does not resolve, met where the body
/// decides which of its present members are `readOnly`, leaves the body unsent: at the root,
/// through `allOf`, at a supplied property, `null` included, and at a present array item.
/// Where the body leaves that place out, omits an optional body, or the reference sits in a
/// definition no body reaches, the request goes as written.
#[tokio::test]
async fn a_swagger_unresolved_body_reference_is_not_sent_where_it_decides_read_only() {
    let missing = || json!({"$ref": "#/definitions/Missing"});
    let object = |properties: Value| json!({"type": "object", "properties": properties});
    let post = |required: bool, schema: Value| {
        json!({"post": {
            "parameters": [{"name": "payload", "in": "body", "required": required, "schema": schema}],
            "responses": {"204": {"description": "empty"}}
        }})
    };
    let name = || json!({"type": "string"});
    let document = json!({
        "swagger": "2.0",
        "info": {"title": "Unresolved", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "definitions": {
            "Dangling": object(json!({"next": {"$ref": "#/definitions/Nowhere"}})),
            "Plain": object(json!({"name": name()}))
        },
        "paths": {
            "/root": post(true, missing()),
            "/all-of": post(true, json!({"allOf": [missing(), object(json!({"name": name()}))]})),
            "/property": post(true, object(json!({"name": name(), "owner": missing()}))),
            "/below": post(true, object(json!({
                "name": name(), "meta": object(json!({"owner": missing()}))
            }))),
            "/items": post(true, object(json!({"tags": {"type": "array", "items": missing()}}))),
            "/optional": post(false, missing()),
            "/plain": post(true, json!({"$ref": "#/definitions/Plain"}))
        }
    });
    // (target, bodies the unresolved reference decides, bodies sent byte for byte)
    let cases: [(&str, &[&str], &[&str]); 7] = [
        ("/root", &[r#"{"name":"a"}"#], &[]),
        ("/all-of", &[r#"{"name":"a"}"#], &[]),
        (
            "/property",
            &[r#"{"owner":{"id":1}}"#, r#"{"name":"a","owner":null}"#],
            &[r#"{"name":"a"}"#],
        ),
        (
            "/below",
            &[r#"{"meta":{"owner":{}}}"#, r#"{"meta":{"owner":null}}"#],
            &[r#"{"name":"a"}"#, r#"{"meta":{}}"#],
        ),
        (
            "/items",
            &[r#"{"tags":[{"id":1}]}"#],
            &[r#"{"tags":[]}"#, "{}"],
        ),
        ("/optional", &[r#"{"id":1}"#], &[]),
        ("/plain", &[], &[r#"{"name":"a"}"#]),
    ];
    let src = source(openbindings_openapi::KIND_20, &document, None);
    let describe = |sent: &[Wire]| -> Vec<_> {
        sent.iter()
            .map(|w| {
                let body = bytes(&w.body).map(|b| String::from_utf8_lossy(&b).into_owned());
                (w.target.clone(), body)
            })
            .collect()
    };
    let mut failures = Vec::new();
    for (path, refused, allowed) in cases {
        for body in refused {
            let input = format!(r#"{{"body":{body}}}"#);
            let (code, sent) = probe(&src, path, &input).await;
            if code.is_none() || !sent.is_empty() {
                let seen = describe(&sent);
                failures.push(format!(
                    "{path} {input}: expected unsent, got {code:?}, sent {seen:?}"
                ));
            }
        }
        for body in allowed {
            let input = format!(r#"{{"body":{body}}}"#);
            let (code, sent) = probe(&src, path, &input).await;
            let ok = code.is_none()
                && sent.len() == 1
                && sent[0].target == format!("{ORIGIN}{path}")
                && bytes(&sent[0].body).as_deref() == Some(body.as_bytes());
            if !ok {
                let seen = describe(&sent);
                failures.push(format!(
                    "{path} {input}: expected as written, got {code:?}, sent {seen:?}"
                ));
            }
        }
    }
    // An optional body left out goes without one: nothing is present for the reference to decide.
    let (code, sent) = probe(&src, "/optional", "{}").await;
    let ok = code.is_none()
        && sent.len() == 1
        && sent[0].target == format!("{ORIGIN}/optional")
        && bytes(&sent[0].body).unwrap_or_default().is_empty();
    if !ok {
        let seen = describe(&sent);
        failures.push(format!(
            "/optional {{}}: expected no body, got {code:?}, sent {seen:?}"
        ));
    }
    // The member the reference leaves undecided is named, and never said to be readOnly.
    for (path, body, place) in [
        ("/root", json!({"name": "a"}), "/body/name"),
        (
            "/property",
            json!({"name": "a", "owner": null}),
            "/body/owner",
        ),
        ("/below", json!({"meta": {"owner": {}}}), "/body/meta/owner"),
        ("/items", json!({"tags": [{"id": 1}]}), "/body/tags/0/id"),
    ] {
        let options = openbindings_openapi::Options::default();
        let (reason, message, sent) = posted(options, &document, path, &body).await;
        let ok = reason.as_deref() == Some("parameter-declaration-unusable")
            && message.contains(place)
            && !message.contains("declares readOnly")
            && sent == 0;
        if !ok {
            failures.push(format!(
                "{path} {body}: got {reason:?}, {sent} sent: {message}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Swagger 2.0: under `allOf`, a member one schema names and another reaches only through
/// `additionalProperties` takes that schema's nested `readOnly` field too, and is not sent
/// holding it.
#[tokio::test]
async fn a_swagger_read_only_field_from_another_all_of_schemas_additional_properties_is_not_sent() {
    let to = |name: &str| json!({"$ref": format!("#/definitions/{name}")});
    let doc = json!({
        "swagger": "2.0",
        "info": {"title": "ReadOnly", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "definitions": {
            "Named": {"type": "object", "properties": {
                "meta": {"type": "object", "properties": {"note": {"type": "string"}}}
            }},
            "Open": {"type": "object", "additionalProperties": {"type": "object", "properties": {
                "stamp": {"type": "string", "readOnly": true}
            }}}
        },
        "paths": {"/merged": {"post": {
            "parameters": [{"in": "body", "name": "body", "required": true,
                "schema": {"allOf": [to("Named"), to("Open")]}}],
            "responses": {"204": {"description": "ok"}}
        }}}
    });
    let default = openbindings_openapi::Options::default;
    for body in [
        json!({"meta": {"stamp": "x"}}),
        json!({"meta": {"note": "n", "stamp": null}}),
    ] {
        let (reason, message, sent) = posted(default(), &doc, "/merged", &body).await;
        assert!(reason.is_some(), "{body}: not refused: {message}");
        assert!(message.contains("/body/meta/stamp"), "{body}: {message}");
        assert_eq!(sent, 0, "{body}: {message}");
    }
    let body = json!({"meta": {"note": "n"}, "other": {"note": "m"}});
    let (reason, message, sent) = posted(default(), &doc, "/merged", &body).await;
    assert_eq!((reason, sent), (None, 1), "{body}: {message}");
}

/// Swagger 2.0: an optional PATCH body whose `consumes` mixes a concrete JSON type with
/// `text/plain` or another non-form concrete type, in either order, elects no algorithm. Left
/// out, the request goes without content; supplied, it goes only under a JSON `media` the
/// binding names, as that label, and never under another type or none. An optional POST body
/// follows the same rule, and a required body keeps its refusals.
#[tokio::test]
async fn a_swagger_optional_body_under_mixed_consumes_is_omissible_and_sent_only_as_elected_json() {
    let json_patch = "application/json-patch+json";
    let mut failures = Vec::new();
    for other in ["text/plain", "application/xml"] {
        for consumes in [json!([json_patch, other]), json!([other, json_patch])] {
            let operation = |required: bool| {
                json!({
                    "consumes": consumes,
                    "parameters": [{"name": "payload", "in": "body", "required": required,
                        "schema": {"type": "array"}}],
                    "responses": {"204": {"description": "empty"}}
                })
            };
            let doc = json!({
                "swagger": "2.0",
                "info": {"title": "Patch", "version": "1"},
                "host": "fields.example.test",
                "schemes": ["https"],
                "paths": {
                    "/optional": {"patch": operation(false), "post": operation(false)},
                    "/required": {"patch": operation(true)}
                }
            });
            let src = source(openbindings_openapi::KIND_20, &doc, None);
            let body = r#"[{"op":"remove","path":"/a"}]"#;
            let supplied = format!(r#"{{"body":{body}}}"#);
            let supplied = supplied.as_str();
            // (path, method, media, input, the Content-Type and bytes sent, or none sent)
            let cases = [
                ("/optional", "patch", None, "{}", Some((None, ""))),
                ("/optional", "patch", None, supplied, None),
                (
                    "/optional",
                    "patch",
                    Some(json_patch),
                    supplied,
                    Some((Some(json_patch), body)),
                ),
                (
                    "/optional",
                    "patch",
                    Some(json_patch),
                    "{}",
                    Some((None, "")),
                ),
                ("/optional", "patch", Some(other), supplied, None),
                ("/optional", "patch", Some(other), "{}", Some((None, ""))),
                ("/optional", "post", None, "{}", Some((None, ""))),
                ("/optional", "post", None, supplied, None),
                ("/optional", "post", Some(other), supplied, None),
                (
                    "/optional",
                    "post",
                    Some(json_patch),
                    supplied,
                    Some((Some(json_patch), body)),
                ),
                ("/required", "patch", None, "{}", None),
                ("/required", "patch", None, supplied, None),
                (
                    "/required",
                    "patch",
                    Some(json_patch),
                    supplied,
                    Some((Some(json_patch), body)),
                ),
            ];
            for (path, method, media, input, expected) in cases {
                let mut binding = json!({"path": path, "method": method});
                if let Some(media) = media {
                    binding["media"] = json!(media);
                }
                let seen = Seen::default();
                let provider = OpenApi::default().with_transport(host(seen.clone()));
                let result = wire::call_bound(&provider, &src, &binding, &[input], None).await;
                let sent = seen.borrow().to_vec();
                let code = result.err().map(|error| error.code().to_owned());
                let ok = match expected {
                    Some((content_type, bytes_sent)) => {
                        code.is_none()
                            && sent.len() == 1
                            && sent[0].target == format!("{ORIGIN}{path}")
                            && sent[0].header("content-type") == content_type
                            && bytes(&sent[0].body).unwrap_or_default() == bytes_sent.as_bytes()
                    }
                    None => code.as_deref() == Some("ERR_REFUSED") && sent.is_empty(),
                };
                if !ok {
                    let seen: Vec<_> = sent
                        .iter()
                        .map(|w| {
                            let body = bytes(&w.body).map(|b| b.len());
                            (w.header("content-type").map(str::to_owned), body)
                        })
                        .collect();
                    failures.push(format!(
                        "{consumes} {method} {path} media {media:?} {input}: got {code:?}, sent {seen:?}"
                    ));
                }
            }
            // A pull writes no algorithm for the optional PATCH body.
            let pulled = sdk::pulled(
                &OpenApi::default(),
                openbindings_openapi::KIND_20,
                &src.data,
            )
            .await;
            match sdk::binding_for(&pulled, "/optional", "patch") {
                Some(key) => {
                    let binding = &sdk::result_json(&pulled)["additions"]["bindings"][&key];
                    if !binding["data"]["media"].is_null() {
                        failures.push(format!("{consumes}: pull wrote media {binding}"));
                    }
                }
                None => failures.push(format!("{consumes}: pull offered no optional PATCH")),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A `content` parameter under a type that is neither JSON nor text is a string in Base64 for
/// its octets, and `us-ascii` text holds nothing else (OA31-063, OA31-073, OA31-074).
#[tokio::test]
async fn content_of_any_media_type_is_sent_in_every_location() {
    for (kind, version) in KINDS {
        let param = |name: &str, location: &str, media: &str| json!({"name": name, "in": location, "required": location == "path", "content": {media: {"schema": {"type": "object"}}}});
        let mut document = document(version);
        document["paths"]["/octets/{p}"] = json!({"get": {"parameters": [
            param("p", "path", "image/png"),
            param("q", "query", "application/cbor"),
            param("X-H", "header", "application/octet-stream"),
            param("c", "cookie", "application/octet-stream"),
            param("a", "query", "text/plain; charset=us-ascii"),
            param("l", "query", "application/json; charset=us-ascii"),
            param("X-C", "header", "text/csv")
        ], "responses": {"204": {"description": "empty"}}}});
        let src = source(kind, &document, None);
        let call = |rest: Value| {
            let mut input = json!({"path": {"p": "/w=="}});
            input
                .as_object_mut()
                .unwrap()
                .extend(rest.as_object().unwrap().clone());
            input.to_string()
        };
        let whole = json!({"query": {"q": "oWFhAQ==", "a": "a b", "l": {"b": 1}},
            "header": {"X-H": "aGkgdQ==", "X-C": "a,b"}, "cookie": {"c": "aGk="}});
        let wire = send(&src, "/octets/{p}", "get", &call(whole))
            .await
            .unwrap();
        assert_eq!(
            wire.target,
            format!("{ORIGIN}/octets/%FF?q=%A1aa%01&a=a+b&l=%7B%22b%22%3A1%7D"),
            "{version}"
        );
        assert_eq!(wire.header("x-h"), Some("hi u"), "{version}");
        assert_eq!(wire.header("x-c"), Some("a,b"), "{version}");
        assert_eq!(wire.header("cookie"), Some("c=hi"), "{version}");
        // Not Base64, not canonical, no string, not ASCII, and octets that a field, a cookie or
        // a path segment cannot hold.
        for input in [
            json!({"query": {"q": "%%"}}),
            json!({"query": {"q": "/x=="}}),
            json!({"query": {"q": {"a": 1}}}),
            json!({"query": {"a": "\u{e9}"}}),
            json!({"header": {"X-H": "Cg=="}}),
            json!({"header": {"X-C": "\u{e9}"}}),
            json!({"cookie": {"c": "IA=="}}),
            json!({"path": {"p": "Li4="}}),
        ] {
            assert_eq!(
                send(&src, "/octets/{p}", "get", &call(input.clone()))
                    .await
                    .unwrap_err(),
                "ERR_REFUSED",
                "{version} {input}"
            );
        }
        // The caller gives a string in Base64, whatever the declared schema says.
        let pulled = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        let key = sdk::binding_for(&pulled, "/octets/{p}", "get").unwrap();
        let pulled = sdk::result_json(&pulled);
        let operation = pulled["additions"]["bindings"][&key]["operation"]
            .as_str()
            .unwrap();
        let input = &pulled["additions"]["operations"][operation]["input"];
        assert_eq!(
            input["properties"]["q"],
            json!({"type": "string", "contentEncoding": "base64"}),
            "{version} {input}"
        );
    }
}
