//! Every refusal before a request names what was refused, the rule and what to change, and
//! never repeats a value the caller supplied. A string holding an unpaired surrogate is
//! refused anywhere in the native request, whatever media type would carry it (OA31-053).
#[path = "support/sdk.rs"]
mod sdk;
use sdk::{Call, TestCall};
#[path = "support/wire.rs"]
mod wire;
use openbindings::JsonValue;
use openbindings_openapi::{KIND_30, KIND_31, KIND_32, MessageSpan, OpenApi, Options};
use serde_json_compat::{Value, json};
use wire::{Seen, host, no_host};

const ORIGIN: &str = "https://reasons.example.test";

fn document(version: &str) -> Value {
    let empty = json!({"204": {"description": "empty"}});
    let string = json!({"type": "string"});
    json!({
        "openapi": version,
        "info": {"title": "Reasons", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {
            "Token": {"type": "http", "scheme": "bearer"},
            "Key": {"type": "apiKey", "in": "query", "name": "api_key"}
        }},
        "paths": {
            "/search": {"get": {
                "parameters": [
                    {"name": "q", "in": "query", "required": true, "schema": string},
                    {"name": "X-Tenant", "in": "header", "schema": string},
                    {"name": "Connection", "in": "header", "schema": string},
                    {"name": "sid", "in": "cookie", "schema": string}
                ],
                "responses": empty
            }},
            "/charges": {"get":{"parameters":[{"in":"query","name":"expand","style":"deepObject","explode":true,"schema":{"type":"array","items":string}}],"responses":empty}},
            "/items/{id}": {"get": {
                "parameters": [{"name": "id", "in": "path", "required": true, "schema": string}],
                "responses": empty
            }},
            "/json": {"post": {
                "requestBody": {"content": {"application/json": {}}},
                "responses": empty
            }},
            "/labels": {"get":{"parameters":[{"name":"tags","in":"query","style":"spaceDelimited","explode":false,"schema":{"type":"array","items":{"type":"string"}}}],"responses":empty}},
            "/cookie": {"get":{"parameters":[{"in":"cookie","name":"prefs","content":{"application/json":{"schema":{"type":"string"}}}}],"responses":empty}},
            "/note": {"get":{"parameters":[{"in":"query","name":"note","content":{"*/*":{}}}],"responses":empty}},
            "/binary": {"post": {"requestBody":{"content":{"application/octet-stream":{}}},"responses":empty}},
            "/textjson": {"post": {
                "requestBody": {"content": {"text/json": {}}},
                "responses": empty
            }},
            "/choice": {"post": {
                "requestBody": {"required": true, "content": {"text/csv": {}, "application/xml": {}}},
                "responses": empty
            }},
            "/required": {"post": {
                "requestBody": {"required": true, "content": {"application/json": {}}},
                "responses": empty
            }},
            "/nobody": {"get": {"responses": empty}},
            "/trace": {"trace": {"security": [{"Token": []}, {}], "responses": empty}},
            "/keyed": {"get": {
                "security": [{"Key": []}],
                "parameters": [{"name": "filter", "in": "query", "style": "form", "explode": true,
                    "schema": {"type": "object"}}],
                "responses": empty
            }}
        }
    })
}

/// A refusal's code, binding data, context, input, what its message holds, and a supplied
/// value it never repeats.
type Case = (
    &'static str,
    Value,
    Option<Value>,
    Option<&'static str>,
    &'static str,
    &'static str,
);

#[tokio::test]
async fn every_refusal_carries_a_message_naming_what_was_refused() {
    let at = |path: &str, method: &str| json!({"path": path, "method": method});
    let search = at("/search", "get");
    let token = json!({"credentials": {ORIGIN: {"Token": "secret-token"}}});
    let cases: Vec<Case> = vec![
        (
            "parameter-value-unsendable",
            json!({"path":"/labels","method":"get","input":{"query":{"tags":"labels"}}}),
            None,
            Some(r#"{"labels":["hw","urgent fix"]}"#),
            "\"/labels/1\" holds a space",
            "urgent fix",
        ),
        (
            "array-format-unusable",
            at("/charges", "get"),
            None,
            Some(r#"{"query":{"expand":["secret-customer"]}}"#),
            r#"needs "arrayFormat": {"query":{"expand":"brackets"}}"#,
            "OA31-067",
        ),
        (
            "parameter-value-unsendable",
            at("/cookie", "get"),
            None,
            Some(r#"{"cookie":{"prefs":"secret-cookie"}}"#),
            r#"its JSON representation requires a quotation mark, which a cookie cannot carry (OA31-072)."#,
            "secret-cookie",
        ),
        (
            "parameter-value-unsendable",
            at("/note", "get"),
            None,
            Some(r#"{"query":{"note":null}}"#),
            "its content media type is text, which takes a string, number or boolean (OA31-063).",
            "array or object",
        ),
        (
            "body-unsendable",
            at("/binary", "post"),
            None,
            Some(r#"{"body":"invalid!"}"#),
            "canonical Base64",
            "invalid!",
        ),
        (
            "parameter-undeclared",
            search.clone(),
            None,
            Some(r#"{"query":{"q":"x","nope":"secret-1"}}"#),
            r#"The operation declares no query parameter "nope", only "q" (OA31-053)."#,
            "secret-1",
        ),
        (
            "header-parameter-repeated",
            search.clone(),
            None,
            Some(r#"{"query":{"q":"x"},"header":{"X-Tenant":"secret-2","x-tenant":"b"}}"#),
            r#"The request gives the header parameter "X-Tenant" twice"#,
            "secret-2",
        ),
        (
            "parameter-unsendable",
            search.clone(),
            None,
            Some(r#"{"query":{"q":"x"},"header":{"Connection":"secret-3"}}"#),
            r#"The header parameter "Connection" cannot be sent: it names a field a header parameter cannot be sent as (OA31-108). Leave it out of the request."#,
            "secret-3",
        ),
        (
            "parameter-unsendable",
            search.clone(),
            None,
            Some(r#"{"query":{"q":"x"},"cookie":{"sid":["secret-4","second"]}}"#),
            r#"The cookie parameter "sid" holds an array or object, which does not make one cookie pair under its name (OA31-072)."#,
            "secret-4",
        ),
        (
            "input-not-native",
            search.clone(),
            None,
            Some(r#"{"querry":{"q":"secret-5"}}"#),
            "The input member \"/querry\" is none of path, query, header, cookie, body and filename (OA31-053).",
            "secret-5",
        ),
        (
            "input-not-native",
            search.clone(),
            None,
            Some(r#"["secret-6"]"#),
            "The input is not an object (OA31-053).",
            "secret-6",
        ),
        (
            "input-duplicate-name",
            search.clone(),
            None,
            Some(r#"{"query":{"q":"secret-7","q":"y"}}"#),
            "The input repeats a member at",
            "secret-7",
        ),
        (
            "binding-data-invalid",
            json!({"path": "/search", "method": "GET"}),
            None,
            None,
            "The binding data is not valid: method is not a lowercase Path Item method key",
            "secret",
        ),
        (
            "binding-data-invalid",
            json!({"path": "/search", "method": "get", "parameters": {}}),
            None,
            None,
            "the member is undefined. The defined members are path, method, media, partMedia, arrayFormat, responseMedia, responseRecords, input, output, failure and members beginning x-",
            "secret",
        ),
        (
            "member-map-unusable",
            json!({"path": "/search", "method": "get", "input": {"query": {"q": "q", "zzz": "z"}}}),
            None,
            None,
            r#"The operation declares no query parameter "zzz" for the member map's slot (OA31-054)."#,
            "secret",
        ),
        (
            "member-map-unusable",
            json!({"path": "/search", "method": "get", "input": {}}),
            None,
            None,
            r#"The query parameter "q" is required, and the member map has no slot for it (OA31-055)."#,
            "secret",
        ),
        (
            "media-unmatched",
            json!({"path": "/nobody", "method": "get", "media": "application/json"}),
            None,
            None,
            r#"The binding names the request media "application/json", but the operation declares no request body (OA31-024). Remove media."#,
            "secret",
        ),
        (
            "body-undeclared",
            at("/nobody", "get"),
            None,
            Some(r#"{"body":"secret-8"}"#),
            "The request gives a body, and the operation declares no request body (OA31-055).",
            "secret-8",
        ),
        (
            "body-required-absent",
            at("/required", "post"),
            None,
            Some("{}"),
            "The request body is required, and the request gives none (OA31-055).",
            "secret",
        ),
        (
            "request-media-unchosen",
            at("/choice", "post"),
            None,
            Some(r#"{"body":"secret-9"}"#),
            r#"declares "application/xml", "text/csv", so a binding's media must name a concrete type (OA31-033)."#,
            "secret-9",
        ),
        (
            "path-dot-segment",
            at("/items/{id}", "get"),
            None,
            Some(r#"{"path":{"id":".."}}"#),
            r#"The path "/items/{id}" expands to a path with a . or .. segment"#,
            "secret",
        ),
        (
            "trace-unsendable",
            at("/trace", "trace"),
            Some(token.clone()),
            None,
            r#"The security alternative "Token" needs a credential, which a TRACE request cannot carry (OA31-109)."#,
            "secret-token",
        ),
        (
            "context-server-invalid",
            at("/nobody", "get"),
            Some(json!({"server": {"secret": 1}})),
            None,
            "Context server has a member other than url, variables and baseUrl",
            "secret\"",
        ),
        (
            "context-security-invalid",
            at("/nobody", "get"),
            Some(json!({"security": "secret-11"})),
            None,
            "Context security must be an array",
            "secret-11",
        ),
        (
            "context-credentials-invalid",
            at("/nobody", "get"),
            Some(json!({"credentials": {ORIGIN: "secret-12"}})),
            None,
            "An origin entry in context credentials must be an object keyed by scheme name",
            "secret-12",
        ),
        (
            "unsupported-kind",
            at("/nobody", "get"),
            None,
            None,
            "",
            "secret",
        ),
    ];
    for version in ["3.1.2", "3.0.4"] {
        let kind = if version == "3.1.2" { KIND_31 } else { KIND_30 };
        let data = sdk::source_data(&document(version), None);
        for (code, binding, context, value, expected, supplied) in &cases {
            let kind = if *code == "unsupported-kind" {
                "local.openapi-3.1.r2"
            } else {
                kind
            };
            let request = sdk::request(kind, &data, binding, context.as_ref());
            let value = value.map(|v| JsonValue::parse(v).unwrap());
            let decided = OpenApi::default()
                .call_result(&request, value.as_ref())
                .await;
            let refusal = match decided {
                Ok(Call::Refused(refusal)) => refusal,
                other => panic!("{code} {version}: {other:?}"),
            };
            assert_eq!(refusal.code(), *code, "{version} {refusal}");
            if matches!(
                *code,
                "body-unsendable"
                    | "parameter-value-unsendable"
                    | "parameter-unsendable"
                    | "request-media-unchosen"
                    | "trace-unsendable"
            ) {
                let expected = openbindings_openapi::RefusalClass::CannotBeSent;
                assert_eq!(refusal.class(), Some(expected), "{refusal}");
            }
            let message = refusal.message().expect("every refusal has a message");
            assert!(message.contains(expected), "{code} {version}: {message}");
            assert!(!message.contains(supplied), "{code} {version}: {message}");
        }
    }
}

#[tokio::test]
async fn a_host_setting_a_refusal_follows_is_named() {
    let data = sdk::source_data(&document("3.1.2"), None);
    let mut options = Options::default();
    options.caller_base_url = false;
    let request = sdk::request(
        KIND_31,
        &data,
        &json!({"path": "/nobody", "method": "get"}),
        Some(&json!({"server": {"baseUrl": "https://secret.example.test"}})),
    );
    match OpenApi::new(options)
        .unwrap()
        .call_result(&request, None)
        .await
    {
        Ok(Call::Refused(refusal)) => {
            assert_eq!(refusal.code(), "caller-base-url-refused");
            let message = refusal.message().unwrap();
            assert!(
                message.starts_with(
                    "Context gives server.baseUrl, and this host accepts no base URL."
                ),
                "{message}"
            );
            assert!(!message.contains("secret"));
        }
        other => panic!("{other:?}"),
    }
}

/// A host that hides a credential hides it in the values of a message. A key as short as `q` must
/// not cut letters out of the word `query`, so a location is this adapter's own wording.
#[tokio::test]
async fn a_parameter_location_is_wording_and_no_value() {
    let data = sdk::source_data(&document("3.2.0"), None);
    let binding = json!({"path": "/nobody", "method": "get"});
    for location in ["path", "query", "header", "cookie", "querystring"] {
        let request = sdk::request(KIND_32, &data, &binding, None);
        let input = json!({location: {"x": "v"}}).to_string();
        let provider = OpenApi::default().with_transport(no_host());
        let (result, why) = sdk::diagnosed(&provider, request, &[&input]).await;
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{location}");
        let why = why.unwrap();
        // The helper checks every message that way.
        let refusal = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(refusal.code(), "parameter-undeclared", "{location}");
        let said = format!("The operation declares no {location} parameter \"x\"");
        assert!(refusal.message().unwrap().starts_with(&said), "{refusal}");
        let spans = refusal.message_spans().unwrap();
        assert_eq!(spans[1], MessageSpan::Fixed(location), "{refusal}");
    }
}

#[tokio::test]
async fn limits_name_the_setting_and_its_bound() {
    let data = sdk::source_data(&document("3.1.2"), None);
    let mut options = Options::default();
    options.context_bytes = 8;
    let request = sdk::request(
        KIND_31,
        &data,
        &json!({"path": "/nobody", "method": "get"}),
        Some(&json!({"security": []})),
    );
    match OpenApi::new(options)
        .unwrap()
        .call_result(&request, None)
        .await
    {
        Ok(Call::Refused(refusal)) => {
            assert_eq!(refusal.code(), "context-limit");
            assert_eq!(
                refusal.message(),
                Some(
                    "The context takes 15 bytes, more than context_bytes, 8. Reduce the work or raise context_bytes."
                )
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_unpaired_surrogate_is_refused_under_every_media_type() {
    // OA31-053 refuses an unpaired surrogate in JSON or a parameter before any request.
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let source = wire::source(kind, &document(version), None);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        for (path, input) in [
            ("/textjson", r#"{"body":{"v":"\ud800"}}"#),
            ("/json", r#"{"body":{"v":"\ud800"}}"#),
            ("/json", r#"{"body":{"\udc00":1}}"#),
        ] {
            let error = wire::call(&provider, &source, path, "post", &[input], None)
                .await
                .unwrap_err();
            assert_eq!(error.code(), "ERR_REFUSED", "{version} {path} {input}");
            let request = sdk::request(
                kind,
                &source.data,
                &json!({"path": path, "method": "post"}),
                None,
            );
            let value = JsonValue::parse(input).unwrap();
            match OpenApi::default().call_result(&request, Some(&value)).await {
                Ok(Call::Refused(refusal)) => {
                    assert_eq!(refusal.code(), "body-unsendable");
                    assert!(
                        refusal.message().unwrap().contains(
                            "it holds a string or member name with an unpaired surrogate (OA31-053)."
                        ),
                        "{refusal}"
                    );
                }
                other => panic!("{other:?}"),
            }
        }
        let error = wire::call(
            &provider,
            &source,
            "/search",
            "get",
            &[r#"{"query":{"q":"\ud800"}}"#],
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED");
        assert!(seen.borrow().is_empty(), "{:?}", seen.borrow());
        // A well-formed pair is a character and is sent.
        wire::call(
            &provider,
            &source,
            "/textjson",
            "post",
            &[r#"{"body":{"v":"😀"}}"#],
            None,
        )
        .await
        .unwrap();
        assert_eq!(seen.borrow().len(), 1);
        seen.borrow_mut().clear();
    }
}

#[tokio::test]
async fn a_quoted_json_cookie_names_its_input_member() {
    for required in [true, false] {
        let mut api = document("3.1.2");
        api["paths"]["/cookie"]["get"]["parameters"][0]["required"] = json!(required);
        let data = sdk::source_data(&api, None);
        let binding =
            json!({"path":"/cookie","method":"get","input":{"cookie":{"prefs":"choice"}}});
        let request = sdk::request(KIND_31, &data, &binding, None);
        let provider = OpenApi::default();
        for (value, cause) in [
            (json!("private"), "requires a quotation mark"),
            (json!([1, 2]), "holds a character a cookie cannot carry"),
        ] {
            let call = provider
                .call_result(&request, Some(&sdk::value(&json!({"choice":value}))))
                .await;
            let Ok(Call::Refused(why)) = call else {
                panic!("{call:?}")
            };
            let message = why.message().unwrap();
            assert!(message.contains(cause), "{message}");
            assert!(message.ends_with("input at \"/choice\"."), "{message}");
            assert!(!message.contains("private"));
        }
        let omitted = provider
            .call_result(&request, Some(&sdk::value(&json!({}))))
            .await;
        match omitted {
            Ok(Call::Sent) => assert!(!required),
            Ok(Call::Refused(why)) if required => {
                assert_eq!(why.code(), "parameter-required-absent");
            }
            omitted => panic!("{omitted:?}"),
        }
    }
}

#[tokio::test]
async fn query_delimiter_refusals_identify_the_one_item_or_member() {
    for (style, value, problem) in [
        (
            "spaceDelimited",
            json!(["secret%20value"]),
            "the item at \"/a~1b/0\" holds %20 under allowReserved",
        ),
        (
            "pipeDelimited",
            json!({"p/q":"secret|value"}),
            "the member at \"/a~1b/p~1q\" holds |",
        ),
        (
            "pipeDelimited",
            json!({"~key":"secret%7cvalue"}),
            "the member at \"/a~1b/~0key\" holds %7C under allowReserved",
        ),
        (
            "deepObject",
            json!({"name[":"secret"}),
            "the member name at \"/a~1b/name[\" holds [",
        ),
        (
            "form",
            json!({"tag":"secret,value"}),
            "the member at \"/a~1b/tag\" holds a comma under allowReserved",
        ),
        (
            "spaceDelimited",
            json!("secret"),
            "the value at \"/a~1b\" is a string, and spaceDelimited takes an array or object (OA31-059)",
        ),
    ] {
        let mut api = document("3.1.2");
        let param = &mut api["paths"]["/labels"]["get"]["parameters"][0];
        param["schema"] = json!({});
        param["style"] = json!(style);
        param["explode"] = json!(style == "deepObject");
        param["allowReserved"] = json!(true);
        let data = sdk::source_data(&api, None);
        let binding = json!({"path":"/labels","method":"get","input":{"query":{"tags":"a/b"}}});
        let request = sdk::request(KIND_31, &data, &binding, None);
        let call = OpenApi::default()
            .call_result(&request, Some(&sdk::value(&json!({"a/b":value}))))
            .await;
        let Ok(Call::Refused(why)) = call else {
            panic!("{call:?}")
        };
        let message = why.message().unwrap();
        assert!(
            message.contains(problem) && !message.contains("secret"),
            "{message}"
        );
    }
}

#[tokio::test]
async fn a_query_style_refusal_identifies_a_constant_in_binding_data() {
    let mut api = document("3.1.2");
    api["paths"]["/labels"]["get"]["parameters"][0]["style"] = json!("spaceDelimited");
    let data = sdk::source_data(&api, None);
    for (constant, cause) in [
        (
            json!(["a b"]),
            "the item in the binding's constant at \"/input/query/tags/const/0\" holds a space",
        ),
        (
            json!({"a/b~c":"a b"}),
            "the member in the binding's constant at \"/input/query/tags/const/a~1b~0c\" holds a space",
        ),
    ] {
        let binding =
            json!({"path":"/labels","method":"get","input":{"query":{"tags":{"const":constant}}}});
        let request = sdk::request(KIND_31, &data, &binding, None);
        let call = OpenApi::default().call_result(&request, None).await;
        let Ok(Call::Refused(why)) = call else {
            panic!("{call:?}")
        };
        assert!(why.message().unwrap().contains(cause), "{why}");
    }
}

#[tokio::test]
async fn form_body_and_optional_parameter_refusals_keep_their_causes() {
    use openbindings_openapi::RefusalClass::{CannotBeSent, Excluded};
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        for media in ["application/x-www-form-urlencoded", "multipart/form-data"] {
            let mut api = document(version);
            api["paths"]["/json"]["post"]["requestBody"]["content"] =
                json!({(media):{"schema":{"type":"object"}}});
            let request = sdk::request(
                kind,
                &sdk::source_data(&api, None),
                &json!({"path":"/json","method":"post"}),
                None,
            );
            let Ok(Call::Refused(why)) = OpenApi::default()
                .call_result(&request, Some(&sdk::value(&json!({"body":"text"}))))
                .await
            else {
                panic!("expected form refusal")
            };
            assert_eq!(
                (why.code(), why.class()),
                ("body-unsendable", Some(CannotBeSent)),
                "{why}"
            );
        }
        for (location, name, decl, value, class) in [
            (
                "cookie",
                "sid",
                json!({"schema":{}}),
                json!({"id":1}),
                CannotBeSent,
            ),
            (
                "cookie",
                "bad name",
                json!({"schema":{}}),
                json!("id"),
                CannotBeSent,
            ),
            (
                "header",
                "bad name",
                json!({"schema":{}}),
                json!("id"),
                CannotBeSent,
            ),
            (
                "query",
                "p[",
                json!({"style":"deepObject","explode":true,"schema":{}}),
                json!({"x":1}),
                CannotBeSent,
            ),
            (
                "query",
                "p",
                json!({"content":{"text/plain; charset=iso-8859-1":{}}}),
                json!("id"),
                Excluded,
            ),
            (
                "query",
                "p",
                json!({"style":"deepObject","explode":true,"schema":{}}),
                json!({"inner[":"v"}),
                CannotBeSent,
            ),
        ] {
            let mut api = document(version);
            let mut param = decl;
            param["in"] = json!(location);
            param["name"] = json!(name);
            api["paths"]["/labels"]["get"]["parameters"] = json!([param]);
            let request = sdk::request(
                kind,
                &sdk::source_data(&api, None),
                &json!({"path":"/labels","method":"get"}),
                None,
            );
            let input = sdk::value(&json!({(location):{(name):value}}));
            let Ok(Call::Refused(why)) =
                OpenApi::default().call_result(&request, Some(&input)).await
            else {
                panic!("expected {location} refusal")
            };
            assert_eq!(
                (why.code(), why.class()),
                (
                    if location == "query" && name == "p" && param["style"] == "deepObject" {
                        "parameter-value-unsendable"
                    } else {
                        "parameter-unsendable"
                    },
                    Some(class)
                ),
                "{why}"
            );
        }
    }
}

#[tokio::test]
async fn a_part_header_that_is_left_out_is_not_read() {
    // OA31-083: only `Content-Transfer-Encoding` can go with a part, so a flaw in the
    // declaration of another header refuses nothing (OA31-023).
    for header in [
        json!({"$ref": "#/components/headers/Absent"}),
        json!({"$ref": 5}),
        json!({"required": "yes"}),
        json!({"in": "header"}),
        json!(5),
    ] {
        let mut api = document("3.1.2");
        api["paths"]["/json"]["post"]["requestBody"]["content"] = json!({
            "multipart/form-data":{
                "schema":{"type":"object","properties":{"v":{"type":"string"}}},
                "encoding":{"v":{"headers":{"X-Trace":header}}}
            }
        });
        let request = sdk::request(
            KIND_31,
            &sdk::source_data(&api, None),
            &json!({"path":"/json","method":"post"}),
            None,
        );
        let input = sdk::value(&json!({"body":{"v":"abc"}}));
        let call = OpenApi::default().call_result(&request, Some(&input)).await;
        assert!(matches!(call, Ok(Call::Sent)), "{header}: {call:?}");
    }
}

#[tokio::test]
async fn a_required_content_parameter_preserves_its_declaration_class() {
    use openbindings_openapi::RefusalClass::{CannotBeSent, Excluded};
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        for (media, class, cause) in [
            (
                "application/x-www-form-urlencoded",
                CannotBeSent,
                "its content media type is a form, whose representation holds its own encoding (OA31-063)",
            ),
            (
                "text/plain; charset=iso-8859-1",
                Excluded,
                "its content media type is text in a charset other than UTF-8 or US-ASCII (OA31-074)",
            ),
        ] {
            let mut api = document(version);
            api["paths"]["/labels"]["get"]["parameters"] = json!([{
                "name":"p","in":"query","required":true,"content":{(media): {}}
            }]);
            let request = sdk::request(
                kind,
                &sdk::source_data(&api, None),
                &json!({"path":"/labels","method":"get"}),
                None,
            );
            let Ok(Call::Refused(why)) = OpenApi::default().call_result(&request, None).await
            else {
                panic!("expected a declaration refusal for {media}")
            };
            assert_eq!(
                (why.code(), why.class()),
                ("content-parameter-unusable", Some(class)),
                "{why}"
            );
            assert!(
                why.message().unwrap().starts_with(&format!(
                    r#"The required query parameter "p" cannot be sent because {cause}."#
                )),
                "{why}"
            );
            assert_eq!(why.remedy().kind(), "description");
        }
    }
}

#[tokio::test]
async fn required_parameter_names_follow_their_rules() {
    use openbindings_openapi::RefusalClass::{CannotBeSent, Unusable};
    for (location, name, code, class) in [
        (
            "cookie",
            "bad name",
            "cookie-parameter-unusable",
            CannotBeSent,
        ),
        (
            "header",
            "bad name",
            "header-parameter-unusable",
            CannotBeSent,
        ),
        ("header", "Host", "header-parameter-unusable", Unusable),
    ] {
        let mut api = document("3.1.2");
        api["paths"]["/labels"]["get"]["parameters"] = json!([{
            "name":name, "in":location, "required":true, "schema":{}
        }]);
        let request = sdk::request(
            KIND_31,
            &sdk::source_data(&api, None),
            &json!({"path":"/labels","method":"get"}),
            None,
        );
        let Ok(Call::Refused(why)) = OpenApi::default().call_result(&request, None).await else {
            panic!("expected refusal for {name}");
        };
        assert_eq!((why.code(), why.class()), (code, Some(class)), "{why}");
    }
}
