//! A null, array or object supplied for a Swagger 2.0 parameter that declares no array. None
//! has a text form, so a call refuses it before any request instead of leaving the parameter
//! out, and a preflight refuses a constant holding one. A parameter given no value is still
//! left out. Under OpenAPI 3.x a null, `[]` or `{}` stays undefined.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Preflight, Refusal};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire};

const UNSENDABLE: &str = "parameter-value-unsendable";
/// Values with no text form. The first six were dropped, as RFC 6570 leaves them undefined.
const SHAPES: &[&str] = &[
    "null",
    "[]",
    "[null]",
    "{}",
    r#"{"a":null}"#,
    "[null,null]",
    r#"["a"]"#,
    r#"["a","b"]"#,
    r#"{"a":"b"}"#,
];

/// One GET at `/items/{id}` under `kind`, whose `q` and `v` have `keys` added.
fn api(kind: &str, ty: &str, keys: &Value) -> Value {
    let parameter = |location: &str, name: &str| {
        let mut parameter = json!({"in": location, "name": name});
        if kind == KIND_20 {
            parameter["type"] = json!(ty);
        } else {
            parameter["schema"] = json!({"type": ty});
        }
        if location == "path" {
            parameter["required"] = json!(true);
        } else {
            for (key, value) in keys.as_object().unwrap() {
                parameter[key.as_str()] = value.clone();
            }
        }
        parameter
    };
    let mut api = json!({
        "info": {"title": "Items", "version": "1"},
        "paths": {"/items/{id}": {"get": {
            "parameters": [parameter("path", "id"), parameter("query", "q"),
                parameter("header", "v")],
            "responses": {"204": {"description": "empty"}}
        }}}
    });
    if kind == KIND_20 {
        api["swagger"] = json!("2.0");
        api["host"] = json!("api.example");
        api["schemes"] = json!(["https"]);
    } else {
        api["openapi"] = json!(match kind {
            KIND_30 => "3.0.4",
            KIND_31 => "3.1.0",
            _ => "3.2.0",
        });
        api["servers"] = json!([{"url": "https://api.example"}]);
    }
    api
}

/// Send the JSON text `input` through a binding with `map` as its member map, if any.
async fn send(
    kind: &str,
    api: &Value,
    map: Option<Value>,
    input: &str,
) -> (Option<Refusal>, Vec<Wire>) {
    let mut binding = json!({"path": "/items/{id}", "method": "get"});
    if let Some(map) = map {
        binding["input"] = map;
    }
    let request = sdk::request(kind, &sdk::source_data(api, None), &binding, None);
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
    let refusal = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal())
        .cloned();
    assert_eq!(result.is_err(), refusal.is_some(), "{input}");
    let sent = seen.borrow().clone();
    (refusal, sent)
}

/// The native input giving `value` to the parameter at `location`, beside the path's own.
fn native(location: &str, value: &str) -> String {
    match location {
        "path" => format!(r#"{{"path":{{"id":{value}}}}}"#),
        "query" => format!(r#"{{"path":{{"id":"1"}},"query":{{"q":{value}}}}}"#),
        _ => format!(r#"{{"path":{{"id":"1"}},"header":{{"v":{value}}}}}"#),
    }
}

#[tokio::test]
async fn a_value_with_no_text_form_is_refused_and_never_dropped() {
    let mut failures = Vec::new();
    for ty in ["string", "integer"] {
        for keys in [
            json!({}),
            json!({"allowEmptyValue": true}),
            json!({"required": true}),
        ] {
            let api = api(KIND_20, ty, &keys);
            for location in ["path", "query", "header"] {
                for value in SHAPES {
                    let (why, sent) = send(KIND_20, &api, None, &native(location, value)).await;
                    let met = sent.is_empty()
                        && why.as_ref().is_some_and(|why| {
                            why.code() == UNSENDABLE
                                && why
                                    .message()
                                    .unwrap_or_default()
                                    .contains("declares no array")
                                && why.remedy().kind() == "input"
                        });
                    if !met {
                        let why = why.map(|why| why.to_string());
                        failures.push(format!(
                            "{ty} {keys} {location} {value}: {why:?}, sent {sent:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn an_optional_parameter_given_no_value_is_left_out() {
    let api = api(KIND_20, "string", &json!({}));
    for (input, query, header) in [
        (r#"{"path":{"id":"1"}}"#, "", None),
        (r#"{"path":{"id":"1"},"query":{},"header":{}}"#, "", None),
        (
            r#"{"path":{"id":"1"},"query":{"q":"a"},"header":{"v":"b"}}"#,
            "?q=a",
            Some("b"),
        ),
        (
            r#"{"path":{"id":0},"query":{"q":false},"header":{"v":""}}"#,
            "?q=false",
            Some(""),
        ),
    ] {
        let (why, sent) = send(KIND_20, &api, None, input).await;
        assert!(why.is_none(), "{input}: {why:?}");
        let id = if input.contains(r#""id":0"#) { 0 } else { 1 };
        assert_eq!(
            sent[0].target,
            format!("https://api.example/items/{id}{query}")
        );
        assert_eq!(sent[0].header("v"), header, "{input}");
    }
    // A member map leaves out the slot of an absent member, and refuses a null one.
    let map = || Some(json!({"path": {"id": "id"}, "query": {"q": "text"}}));
    let (why, sent) = send(KIND_20, &api, map(), r#"{"id":"1"}"#).await;
    assert!(why.is_none(), "{why:?}");
    assert_eq!(sent[0].target, "https://api.example/items/1");
    let (why, sent) = send(KIND_20, &api, map(), r#"{"id":"1","text":null}"#).await;
    assert!(sent.is_empty(), "{sent:?}");
    let why = why.expect("a refusal");
    assert_eq!(
        (why.remedy().kind(), why.remedy().target()),
        ("input", "/text")
    );
}

#[tokio::test]
async fn a_preflight_refuses_a_constant_with_no_text_form() {
    let data = sdk::source_data(&api(KIND_20, "string", &json!({})), None);
    let preflight = |map: Value| {
        let binding = json!({"path": "/items/{id}", "method": "get", "input": map});
        let request = sdk::request(KIND_20, &data, &binding, None);
        sdk::checked_preflight(&OpenApi::default(), &request)
    };
    for (location, name) in [("path", "id"), ("query", "q"), ("header", "v")] {
        let map = |constant: Value| {
            let mut map = json!({"path": {"id": "id"}});
            map[location][name] = json!({"const": constant});
            map
        };
        for shape in SHAPES {
            let constant: Value = serde_json_compat::from_str(shape).unwrap();
            let Ok(Preflight::Refused(why)) = preflight(map(constant)) else {
                panic!("{location} {shape} must be refused before input");
            };
            assert_eq!(why.code(), UNSENDABLE, "{location} {shape}: {why}");
            let at = format!("/input/{location}/{name}/const");
            let found = (why.remedy().kind(), why.remedy().target());
            assert_eq!(found, ("bindingData", at.as_str()));
        }
        assert!(matches!(preflight(map(json!("a"))), Ok(Preflight::Ready)));
    }
}

#[tokio::test]
async fn a_reserved_header_given_null_is_refused_too() {
    for name in ["Host", "Content-Length"] {
        let mut api = api(KIND_20, "string", &json!({}));
        api["paths"]["/items/{id}"]["get"]["parameters"][2]["name"] = json!(name);
        for value in ["null", "[]"] {
            let input = format!(r#"{{"path":{{"id":"1"}},"header":{{"{name}":{value}}}}}"#);
            let (why, sent) = send(KIND_20, &api, None, &input).await;
            assert!(sent.is_empty(), "{name} {value}: {sent:?}");
            assert_eq!(why.expect("a refusal").code(), "parameter-unsendable");
        }
    }
}

/// A null for a parameter an API key also supplies refuses. It does not leave the parameter
/// to the credential, or ask for one.
#[tokio::test]
async fn a_null_does_not_hand_its_parameter_to_a_credential() {
    let mut api = api(KIND_20, "string", &json!({}));
    api["securityDefinitions"] = json!({"key": {"type": "apiKey", "in": "query", "name": "q"}});
    api["security"] = json!([{"key": []}]);
    for value in ["null", "[]", "{}"] {
        let (why, sent) = send(KIND_20, &api, None, &native("query", value)).await;
        assert!(sent.is_empty(), "{value}: {sent:?}");
        assert_eq!(why.expect("a refusal").code(), UNSENDABLE, "{value}");
    }
}

#[tokio::test]
async fn openapi_3_still_leaves_an_undefined_value_out() {
    for kind in [KIND_30, KIND_31, KIND_32] {
        let api = api(kind, "string", &json!({}));
        for location in ["query", "header"] {
            for value in &SHAPES[..6] {
                let (why, sent) = send(kind, &api, None, &native(location, value)).await;
                assert!(why.is_none(), "{kind} {location} {value}: {why:?}");
                assert_eq!(sent[0].target, "https://api.example/items/1");
                assert_eq!(sent[0].header("v"), None);
            }
        }
    }
}
