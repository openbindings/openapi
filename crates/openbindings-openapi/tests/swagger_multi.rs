//! A Swagger 2.0 query array under `collectionFormat: multi` beside the OpenAPI 3.x keys
//! `style`, `explode`, `allowReserved` and `content`. Swagger 2.0 defines none of them, and
//! the client reads none of them there, so a call sends one pair per item, each item
//! percent-encoded once as data. The checks of the items and of `allowEmptyValue` still
//! refuse before any request, and a malformed declaration keeps its refusal. Under OpenAPI
//! 3.1 the same keys keep their meaning. A recording host shows the exact target each call
//! reaches, and that a refusal sends nothing.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_invocation::BindingRequest;
use openbindings_openapi::{KIND_20, KIND_31, OpenApi, Refusal};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire};

const ORIGIN: &str = "https://legacy.example";
/// The refusal of a parameter value that cannot be sent as given.
const UNSENDABLE: &str = "parameter-value-unsendable";

/// `object` with the members of `keys` added or replaced.
fn merged(object: &Value, keys: &Value) -> Value {
    let mut object = object.clone();
    for (key, value) in keys.as_object().unwrap() {
        object[key.as_str()] = value.clone();
    }
    object
}

/// One GET at `/items` declaring `parameter`, in an OpenAPI 3.1 document when it has a
/// `schema` and in a Swagger 2.0 one otherwise.
fn api(parameter: Value) -> Value {
    let openapi = parameter.get("schema").is_some();
    let operation = json!({
        "operationId": "listItems",
        "parameters": [parameter],
        "responses": {"204": {"description": "empty"}}
    });
    if openapi {
        json!({
            "openapi": "3.1.0",
            "info": {"title": "Lists", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "paths": {"/items": {"get": operation}}
        })
    } else {
        json!({
            "swagger": "2.0",
            "info": {"title": "Lists", "version": "1"},
            "host": "legacy.example",
            "schemes": ["https"],
            "paths": {"/items": {"get": operation}}
        })
    }
}

/// A Swagger 2.0 `multi` query array `v` of strings with `keys` added.
fn swagger(keys: &Value) -> Value {
    let parameter = json!({"in": "query", "name": "v", "type": "array",
        "items": {"type": "string"}, "collectionFormat": "multi"});
    api(merged(&parameter, keys))
}

/// An OpenAPI 3.1 query array `v` of strings with `keys` added.
fn openapi(keys: &Value) -> Value {
    let parameter = json!({"in": "query", "name": "v",
        "schema": {"type": "array", "items": {"type": "string"}}});
    api(merged(&parameter, keys))
}

/// The native input giving `value` to `v`.
fn native(value: Value) -> Value {
    json!({"query": {"v": value}})
}

/// Send `input` through an authored binding for `/items` of `api`: the refusal, if any, and
/// every request the host saw.
async fn send(api: &Value, input: &Value) -> (Option<Refusal>, Vec<Wire>) {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let kind = if api.get("swagger").is_some() {
        KIND_20
    } else {
        KIND_31
    };
    let binding = json!({"path": "/items", "method": "get"});
    let request = sdk::request(kind, &sdk::source_data(api, None), &binding, None);
    let text = input.to_string();
    let (result, why) = sdk::diagnosed(&provider, request, &[text.as_str()]).await;
    let refusal = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal())
        .cloned();
    let shown = why.map(|why| why.to_string()).unwrap_or_default();
    assert_eq!(result.is_err(), refusal.is_some(), "{text}: {shown}");
    let sent = seen.borrow().clone();
    (refusal, sent)
}

/// The target after the origin of the one request sent, or `None` for anything else.
fn target(sent: &[Wire]) -> Option<&str> {
    let [wire] = sent else { return None };
    wire.target.strip_prefix(ORIGIN)
}

/// Send `input` to `api` and add a failure unless `Ok` holds the target its one request
/// reaches, or `Err` the code and a part of the message that refuse it before any request.
async fn check(
    api: &Value,
    input: &Value,
    expected: Result<&str, (&str, &str)>,
    failures: &mut Vec<String>,
) {
    let (refusal, sent) = send(api, input).await;
    let met = match (expected, &refusal) {
        (Ok(expected), None) => target(&sent) == Some(expected),
        (Err((code, part)), Some(refusal)) => {
            let message = refusal.message().unwrap_or_default();
            refusal.code() == code && message.contains(part) && sent.is_empty()
        }
        _ => false,
    };
    if !met {
        let parameter = &api["paths"]["/items"]["get"]["parameters"][0];
        let refusal = refusal.map(|r| r.to_string());
        failures.push(format!(
            "{parameter} {input}: expected {expected:?}, refusal {refusal:?}, sent {sent:?}"
        ));
    }
}

#[tokio::test]
async fn openapi_3_keys_leave_a_multi_array_to_its_items() {
    let mut failures = Vec::new();
    for (keys, value, expected) in [
        // Without the keys, each item is data, and the client encodes it once.
        (
            json!({}),
            json!(["a&b", "c=d", "x/y"]),
            "/items?v=a%26b&v=c%3Dd&v=x%2Fy",
        ),
        (
            json!({"allowReserved": true}),
            json!(["a&b", "c=d", "x/y"]),
            "/items?v=a%26b&v=c%3Dd&v=x%2Fy",
        ),
        (
            json!({"allowReserved": true, "explode": false}),
            json!(["a,b"]),
            "/items?v=a%2Cb",
        ),
        (
            json!({"explode": false}),
            json!(["a", "b", "c"]),
            "/items?v=a&v=b&v=c",
        ),
        (
            json!({"style": "pipeDelimited"}),
            json!(["a|b"]),
            "/items?v=a%7Cb",
        ),
        (
            json!({"style": "spaceDelimited"}),
            json!(["a b"]),
            "/items?v=a%20b",
        ),
        (
            json!({"style": "deepObject"}),
            json!(["a", "b"]),
            "/items?v=a&v=b",
        ),
        (json!({"style": "matrix"}), json!(["a"]), "/items?v=a"),
        (
            json!({"content": {"application/json": {}}}),
            json!(["a", "b"]),
            "/items?v=a&v=b",
        ),
        (
            json!({"content": {"text/plain": {}}}),
            json!(["a", "b"]),
            "/items?v=a&v=b",
        ),
        (
            json!({"content": {"application/x-www-form-urlencoded": {}}}),
            json!(["a"]),
            "/items?v=a",
        ),
        (json!({"content": {}}), json!(["a"]), "/items?v=a"),
        (
            json!({"allowReserved": true, "allowEmptyValue": true}),
            json!(["a&b", ""]),
            "/items?v=a%26b&v=",
        ),
    ] {
        let api = swagger(&keys);
        check(&api, &native(value), Ok(expected), &mut failures).await;
    }
    // An optional array left out stays out.
    let api = swagger(&json!({"allowReserved": true, "style": "matrix"}));
    check(&api, &json!({}), Ok("/items"), &mut failures).await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn the_items_and_the_declaration_keep_their_refusals_beside_openapi_3_keys() {
    let keys = json!({"allowReserved": true, "explode": false, "style": "pipeDelimited"});
    let api = swagger(&keys);
    let mut failures = Vec::new();
    // Only an array of scalars or one scalar is sent, an empty item needs allowEmptyValue, and an empty
    // array never is (OA20-024).
    for (value, part) in [
        (json!({}), "needs an array of string"),
        (json!(""), "allowEmptyValue: true"),
        (json!([]), "cannot tell from an absent parameter"),
        (json!(null), "needs an array of string"),
        (json!(["a", null]), "needs an array of string"),
        (json!([["a"]]), "needs an array of string"),
        (json!(["a", ""]), "allowEmptyValue: true"),
    ] {
        let expected = Err((UNSENDABLE, part));
        check(&api, &native(value), expected, &mut failures).await;
    }
    // A required array is still required.
    let mut required = keys.clone();
    required["required"] = json!(true);
    let expected = Err(("parameter-required-absent", "required"));
    check(&swagger(&required), &json!({}), expected, &mut failures).await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));

    // A malformed Swagger declaration is refused as it is without the keys.
    for malformed in [
        json!({"collectionFormat": "bogus"}),
        json!({"items": null}),
        json!({"allowEmptyValue": true, "collectionFormat": 1}),
    ] {
        let stray = merged(&malformed, &keys);
        let input = native(json!(["a"]));
        let (plain, plain_sent) = send(&swagger(&malformed), &input).await;
        let (refusal, sent) = send(&swagger(&stray), &input).await;
        let (Some(plain), Some(refusal)) = (plain, refusal) else {
            panic!("{stray}: expected two refusals, sent {plain_sent:?} and {sent:?}");
        };
        assert!(
            plain_sent.is_empty() && sent.is_empty(),
            "{stray}: {sent:?}"
        );
        assert_eq!(refusal.code(), plain.code(), "{stray}: {refusal}");
        assert_eq!(refusal.message(), plain.message(), "{stray}: {refusal}");
    }
}

#[tokio::test]
async fn an_openapi_31_query_array_still_reads_its_keys() {
    let mut failures = Vec::new();
    // allowReserved passes `/`, and the reserved characters that would make a pair stay
    // encoded.
    check(
        &openapi(&json!({"allowReserved": true})),
        &native(json!(["a&b", "c=d", "x/y"])),
        Ok("/items?v=a%26b&v=c%3Dd&v=x/y"),
        &mut failures,
    )
    .await;
    check(
        &openapi(&json!({})),
        &native(json!(["a&b", "x/y"])),
        Ok("/items?v=a%26b&v=x%2Fy"),
        &mut failures,
    )
    .await;
    // A delimiter of the style, and a comma under allowReserved without explode, refuse.
    for (keys, value, part) in [
        (
            json!({"style": "pipeDelimited"}),
            json!(["a|b"]),
            "delimiter of pipeDelimited",
        ),
        (
            json!({"allowReserved": true, "explode": false}),
            json!(["a,b"]),
            "a comma under allowReserved",
        ),
    ] {
        let expected = Err((UNSENDABLE, part));
        check(&openapi(&keys), &native(value), expected, &mut failures).await;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn a_pull_projects_a_multi_array_beside_openapi_3_keys_and_its_binding_sends_it() {
    let keys = json!({"allowReserved": true, "style": "matrix", "content": {"text/*": {}}});
    let data = sdk::source_data(&swagger(&keys), None);
    let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &data)
        .await
        .unwrap_or_else(|_| panic!("the pull completes"));
    let report = sdk::result_json(&pulled.result);
    assert_eq!(sdk::added(&pulled.result).len(), 1, "{report}");
    assert!(sdk::omissions(&pulled.result).is_empty(), "{report}");
    // No content is read, so no range is read as text.
    let text = report.to_string();
    assert!(!text.contains("parameter-range-reading"), "{report}");
    let key = sdk::binding_for(&pulled.result, "/items", "get").expect("the GET is offered");
    let binding = &report["additions"]["bindings"][key.as_str()];
    let operation = &report["additions"]["operations"][binding["operation"].as_str().unwrap()];
    // Without allowEmptyValue, each item is its own pair and takes a bound.
    let property = &operation["input"]["properties"]["v"];
    assert_eq!(property["type"], "array", "{report}");
    assert_eq!(property["items"]["type"], "string", "{report}");
    assert_eq!(property["items"]["minLength"], 1, "{report}");

    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let request = BindingRequest::new(pulled.document.clone(), key);
    let input = json!({"v": ["a&b", "x/y"]}).to_string();
    let (result, why) = sdk::diagnosed(&provider, request, &[input.as_str()]).await;
    let why = why.map(|why| why.to_string());
    assert!(result.is_ok(), "{why:?}");
    let sent = seen.borrow();
    assert_eq!(target(&sent), Some("/items?v=a%26b&v=x%2Fy"), "{sent:?}");
}
