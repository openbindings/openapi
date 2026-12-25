//! The `Accept` field of a Swagger 2.0 request: the effective `produces`, whatever the
//! responses declare (OA20-041), or the value supplied for an `Accept` header parameter
//! (OA20-032).
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_20, OpenApi};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire, host, host_replies, source};

const XML: &str = "application/xml";
const JSON: &str = "application/json";

/// One operation at `/items` with a `200` holding `schema`, if any, and an optional `Accept`
/// header parameter.
fn api(method: &str, root: Option<Value>, own: Option<Value>, schema: bool) -> Value {
    let mut response = json!({"description": "items"});
    if schema {
        response["schema"] = json!({"type": "object"});
    }
    let mut api = json!({
        "swagger": "2.0",
        "info": {"title": "Items", "version": "1"},
        "host": "items.example.test",
        "schemes": ["https"],
        "paths": {"/items": {method: {
            "parameters": [{"name": "Accept", "in": "header", "type": "string"}],
            "responses": {"200": response}
        }}}
    });
    if let Some(root) = root {
        api["produces"] = root;
    }
    if let Some(own) = own {
        api["paths"]["/items"][method]["produces"] = own;
    }
    api
}

/// The one request sent, or the refusal's code.
async fn call(api: &Value, method: &str, more: Value, input: &str) -> Result<Wire, String> {
    let mut binding = json!({"path": "/items", "method": method});
    for (name, value) in more.as_object().unwrap() {
        binding[name.as_str()] = value.clone();
    }
    let source = source(KIND_20, api, None);
    let request = sdk::request(KIND_20, &source.data, &binding, None);
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
    let sent = seen.borrow();
    match (result, sent.as_slice()) {
        (Ok(_), [one]) => Ok(one.clone()),
        (Err(_), []) => {
            let why = why.expect("a reason");
            Err(sdk::openapi(&why).refusal().unwrap().code().to_owned())
        }
        (result, sent) => panic!("{result:?}, {sent:?}"),
    }
}

#[tokio::test]
async fn the_field_lists_produces_whatever_the_responses_declare() {
    let mut failures = Vec::new();
    for method in ["get", "head", "post"] {
        for (root, own, expected) in [
            (None, None, None),
            (
                Some(json!([XML, JSON])),
                None,
                Some("application/json, application/xml"),
            ),
            (
                Some(json!([XML])),
                Some(json!(["Application/JSON"])),
                Some(JSON),
            ),
            // An empty list of the operation's own replaces the document's.
            (Some(json!([XML])), Some(json!([])), None),
        ] {
            let api = api(method, root.clone(), own.clone(), false);
            let sent = call(&api, method, json!({}), "{}").await;
            if sent.as_ref().map(|wire| wire.header("accept")) != Ok(expected) {
                failures.push(format!("{method} {root:?} {own:?}: {sent:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn a_selection_is_listed_alone_or_with_produces_beside_an_array_failure() {
    let api = api("get", Some(json!([XML, JSON])), None, true);
    for (more, expected) in [
        (json!({}), "application/json, application/xml"),
        (json!({"responseMedia": JSON}), JSON),
        (
            json!({"responseMedia": JSON, "failure": ["404"]}),
            "application/json, application/xml",
        ),
    ] {
        let sent = call(&api, "get", more, "{}").await.unwrap();
        assert_eq!(sent.header("accept"), Some(expected));
    }
}

#[tokio::test]
async fn a_produces_entry_with_a_weight_makes_the_target_unusable() {
    for schema in [false, true] {
        let api = api(
            "get",
            Some(json!([XML, "application/json;q=0.5"])),
            None,
            schema,
        );
        assert_eq!(
            call(&api, "get", json!({}), "{}").await.unwrap_err(),
            "response-media-key-unusable"
        );
    }
}

#[tokio::test]
async fn a_supplied_accept_parameter_is_the_only_field() {
    for schema in [false, true] {
        let api = api("get", Some(json!([JSON])), None, schema);
        let input = r#"{"header":{"Accept":"application/vnd.items+json"}}"#;
        let sent = call(&api, "get", json!({}), input).await.unwrap();
        // `header` also checks that there is one.
        assert_eq!(sent.header("accept"), Some("application/vnd.items+json"));
    }
}

/// A required `Accept` without a value is the generated field, or `*/*` where the description
/// generates none (OA20-032, OA20-041), so no call is stopped for it and a pull asks for none.
#[tokio::test]
async fn a_required_accept_parameter_without_a_value_takes_the_generated_field() {
    for (produces, field) in [
        (
            Some(json!([XML, JSON])),
            "application/json, application/xml",
        ),
        (Some(json!([JSON])), JSON),
        (None, "*/*"),
    ] {
        let mut api = api("get", produces, None, false);
        let parameter = &mut api["paths"]["/items"]["get"]["parameters"][0];
        parameter["required"] = json!(true);
        for input in ["{}", r#"{"header":{}}"#] {
            let sent = call(&api, "get", json!({}), input).await.unwrap();
            assert_eq!(sent.header("accept"), Some(field), "{input}");
        }
        let input = r#"{"header":{"Accept":"text/csv"}}"#;
        let sent = call(&api, "get", json!({}), input).await.unwrap();
        assert_eq!(sent.header("accept"), Some("text/csv"));

        api["paths"]["/items"]["get"]["operationId"] = json!("list");
        let data = sdk::source_data(&api, None);
        let pulled = sdk::result_json(&sdk::pulled(&OpenApi::default(), KIND_20, &data).await);
        let input = &pulled["additions"]["operations"]["list"]["input"];
        assert!(input["properties"]["Accept"].is_object(), "{pulled}");
        assert!(input["required"].is_null(), "{pulled}");
    }
}

/// An array's items are joined again to the whole field, whatever its separator (OA20-032).
#[tokio::test]
async fn a_required_accept_array_takes_the_generated_field_too() {
    let field = "application/json, application/xml";
    let moved = |to: &'static str| (307, vec![("location", to)], &b""[..]);
    for format in [None, Some("csv"), Some("ssv"), Some("tsv"), Some("pipes")] {
        let mut api = api("get", Some(json!([XML, JSON])), None, false);
        let parameter = &mut api["paths"]["/items"]["get"]["parameters"][0];
        parameter["required"] = json!(true);
        parameter["type"] = json!("array");
        parameter["items"] = json!({"type": "string"});
        if let Some(format) = format {
            parameter["collectionFormat"] = json!(format);
        }
        let sent = call(&api, "get", json!({}), "{}").await;
        let accept = sent.as_ref().map(|wire| wire.header("accept"));
        assert_eq!(accept, Ok(Some(field)), "{format:?}");

        // A supplied value gives way to the field at another origin.
        let source = source(KIND_20, &api, None);
        let binding = json!({"path": "/items", "method": "get"});
        let request = sdk::request(KIND_20, &source.data, &binding, None);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host_replies(
            seen.clone(),
            vec![moved("https://other.example.test/next"), (204, vec![], b"")],
        ));
        let input = r#"{"header":{"Accept":["text/csv"]}}"#;
        let (result, _) = sdk::diagnosed(&provider, request, &[input]).await;
        assert!(result.is_ok(), "{result:?}");
        let seen = seen.borrow();
        let sent: Vec<_> = seen.iter().map(|wire| wire.header("accept")).collect();
        assert_eq!(sent, [Some("text/csv"), Some(field)], "{format:?}");
    }
}

/// Another required header without a value still stops the call.
#[tokio::test]
async fn another_required_header_is_not_filled() {
    let mut api = api("get", Some(json!([JSON])), None, false);
    let parameter = &mut api["paths"]["/items"]["get"]["parameters"][0];
    parameter["required"] = json!(true);
    parameter["name"] = json!("X-Accept");
    let refused = call(&api, "get", json!({}), "{}").await.unwrap_err();
    assert_eq!(refused, "parameter-required-absent");
}

#[tokio::test]
async fn a_supplied_accept_parameter_ends_where_a_redirect_leaves_the_origin() {
    const VENDOR: &str = "application/vnd.items+json";
    let input = format!(r#"{{"header":{{"Accept":"{VENDOR}"}}}}"#);
    let moved = |to: &'static str| (307, vec![("location", to)], &b""[..]);
    for (produces, required, generated) in [
        (
            Some(json!([XML, JSON])),
            false,
            Some("application/json, application/xml"),
        ),
        (Some(json!([JSON])), true, Some(JSON)),
        (None, false, None),
    ] {
        let mut api = api("get", produces, None, false);
        api["paths"]["/items"]["get"]["parameters"][0]["required"] = json!(required);
        let source = source(KIND_20, &api, None);
        let binding = json!({"path": "/items", "method": "get"});
        let request = sdk::request(KIND_20, &source.data, &binding, None);
        let seen = Seen::default();
        // Once a request has gone to another origin, none carries the parameter again.
        let provider = OpenApi::default().with_transport(host_replies(
            seen.clone(),
            vec![
                moved("/second"),
                moved("https://other.example.test/third"),
                moved("https://items.example.test/fourth"),
                (204, vec![], b""),
            ],
        ));
        let (result, _) = sdk::diagnosed(&provider, request, &[&input]).await;
        assert!(result.is_ok(), "{result:?}");
        let seen = seen.borrow();
        let sent: Vec<_> = (seen.iter())
            .map(|wire| (wire.target.as_str(), wire.header("accept")))
            .collect();
        assert_eq!(
            sent,
            [
                ("https://items.example.test/items", Some(VENDOR)),
                ("https://items.example.test/second", Some(VENDOR)),
                ("https://other.example.test/third", generated),
                ("https://items.example.test/fourth", generated),
            ]
        );
    }
}
