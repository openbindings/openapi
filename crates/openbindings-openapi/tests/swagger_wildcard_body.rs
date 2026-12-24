//! A Swagger 2.0 body under a sole `*/*`, for every method but PATCH (OA20-048). It goes as
//! `application/json` where the schema's `type` rules a string out, or says nothing. A
//! declared string can mean the text itself and a binary body its octets, so each needs the
//! binding's `media`. OpenAPI 3.x keeps that rule for POST and PUT alone.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_20, KIND_31, OpenApi};
use serde_json_compat::{Value, json};
use wire::{Seen, host, source};

const JSON: &str = "application/json";
const UNCHOSEN: &str = "request-media-unchosen";
const METHODS: [&str; 5] = ["get", "delete", "options", "post", "put"];

fn api(method: &str, schema: &Value) -> Value {
    json!({
        "swagger": "2.0",
        "info": {"title": "Notes", "version": "1"},
        "host": "notes.example.test",
        "schemes": ["https"],
        "consumes": ["*/*"],
        "definitions": {"Text": {"type": "string"}},
        "paths": {"/notes": {method: {
            "operationId": "note",
            "parameters": [{"name": "body", "in": "body", "required": true, "schema": schema}],
            "responses": {"204": {"description": "empty"}}
        }}}
    })
}

/// The `Content-Type` and body one call sent, or the code of the refusal before any.
async fn call(
    kind: &str,
    api: &Value,
    method: &str,
    media: Option<&str>,
    body: &str,
) -> Result<(Option<String>, Option<String>), String> {
    let mut binding = json!({"path": "/notes", "method": method});
    if let Some(media) = media {
        binding["media"] = json!(media);
    }
    let source = source(kind, api, None);
    let request = sdk::request(kind, &source.data, &binding, None);
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let input = format!(r#"{{"body":{body}}}"#);
    let (result, why) = sdk::diagnosed(&provider, request, &[&input]).await;
    let sent = seen.borrow();
    match (result, sent.as_slice()) {
        (Ok(_), [one]) => Ok((
            one.header("content-type").map(str::to_owned),
            one.body.clone(),
        )),
        (Err(error), []) => {
            assert_eq!(error.code(), "ERR_REFUSED", "{error:?}");
            let why = why.expect("a reason");
            Err(sdk::openapi(&why).refusal().unwrap().code().to_owned())
        }
        (result, sent) => panic!("{method}: {result:?}, {sent:?}"),
    }
}

#[tokio::test]
async fn a_string_or_binary_body_needs_media_whatever_the_method() {
    let mut failures = Vec::new();
    for method in METHODS {
        for (schema, body, json) in [
            (json!({"type": "string"}), r#""hi""#, false),
            (json!({"type": ["string", "null"]}), r#""hi""#, false),
            (json!({"$ref": "#/definitions/Text"}), r#""hi""#, false),
            (json!({"format": "binary"}), r#""hi""#, false),
            (json!({"type": "object"}), r#"{"a":1}"#, true),
            (json!({"type": ["object", "null"]}), r#"{"a":1}"#, true),
            (json!({}), r#"{"a":1}"#, true),
        ] {
            let api = api(method, &schema);
            let sent = || Ok((Some(JSON.to_owned()), Some(body.to_owned())));
            let expected = if json {
                sent()
            } else {
                Err(UNCHOSEN.to_owned())
            };
            let found = call(KIND_20, &api, method, None, body).await;
            if found != expected {
                failures.push(format!("{method} {schema}: {found:?}"));
            }
            let found = call(KIND_20, &api, method, Some(JSON), body).await;
            if found != sent() {
                failures.push(format!("{method} {schema} with media: {found:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn a_pull_reports_the_choice_and_the_convention_for_a_delete() {
    let pull = async |schema: Value| {
        let data = sdk::source_data(&api("delete", &schema), None);
        let result = sdk::pulled(&OpenApi::default(), KIND_20, &data).await;
        sdk::result_json(&result)
    };
    let string = pull(json!({"type": "string"})).await;
    let omitted = &string["report"]["omitted"][0]["reasonCode"];
    assert_eq!(
        omitted,
        &format!("openbindings.openapi.{UNCHOSEN}"),
        "{string}"
    );
    let object = pull(json!({"type": "object"})).await;
    let added = &object["report"]["added"][0];
    assert!(
        added.to_string().contains("wildcard-request-json"),
        "{object}"
    );
}

#[tokio::test]
async fn openapi_3_sends_a_delete_string_as_json() {
    let api = json!({
        "openapi": "3.1.2",
        "info": {"title": "Notes", "version": "1"},
        "servers": [{"url": "https://notes.example.test"}],
        "paths": {"/notes": {"delete": {
            "requestBody": {"content": {"*/*": {"schema": {"type": "string"}}}},
            "responses": {"204": {"description": "empty"}}
        }}}
    });
    assert_eq!(
        call(KIND_31, &api, "delete", None, r#""hi""#).await,
        Ok((Some(JSON.into()), Some(r#""hi""#.into())))
    );
}
