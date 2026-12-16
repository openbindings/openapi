//! OA32-030. A first-level nested URL form uses the existing field planner.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_32, OpenApi, Options};
use serde_json_compat::{Value, json};
fn api() -> Value {
    json!({
        "openapi": "3.2.1",
        "info": {"title":"Forms","version":"1"},
        "servers": [{"url":"https://example.test"}],
        "paths": {"/items":{"post":{
            "operationId":"forms",
            "requestBody":{"required":true,"content":{"multipart/form-data":{
                "schema":{"type":"object","properties":{"inner":{"type":"object","properties":{"a":{"type":"string"},"n":{"type":"integer"}}}},"required":["inner"]},
                "encoding":{"inner":{"contentType":"application/x-www-form-urlencoded","encoding":{"a":{"style":"form"},"n":{"contentType":"application/json"}}}}
            }}},
            "responses":{"204":{"description":"Empty"}}
        }}}
    })
}

#[tokio::test]
async fn nested_form_is_one_named_part_and_shares_the_outer_limit() {
    let api = api();
    let source = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let data = json!({"path":"/items","method":"post"});
    let input = r#"{"body":{"inner":{"n":9007199254740993,"a":"a&b+%"}}}"#;
    let mut options = Options::default();
    options.limits.form_parts = 2;
    let limited = OpenApi::new(options)
        .unwrap()
        .with_transport(wire::host(seen.clone()));
    assert!(
        wire::call_bound(&limited, &source, &data, &[input], None)
            .await
            .is_err()
    );
    assert!(seen.borrow().is_empty());
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    wire::call_bound(&provider, &source, &data, &[input], None)
        .await
        .unwrap();
    let sent = seen.borrow_mut().pop().unwrap().body.unwrap();
    assert!(sent.contains("name=\"inner\"\r\nContent-Type: application/x-www-form-urlencoded\r\n\r\na=a%26b%2B%25&n=9007199254740993\r\n"),"{sent}");
    assert!(!sent.contains("filename"));
    let run = sdk::pull_new(&provider, KIND_32, &sdk::source_data(&api, None))
        .await
        .ok()
        .unwrap();
    let obi: Value = serde_json_compat::from_str(&run.text()).unwrap();
    let input = &obi["operations"]["forms"]["input"];
    assert_eq!(
        input["properties"]["payload"]["properties"]["inner"]["type"], "object",
        "{input}"
    );
}
#[tokio::test]
async fn deeper_or_incompatible_values_never_send_a_prefix() {
    let mut api = api();
    let provider = OpenApi::default();
    let seen = wire::Seen::default();
    let provider = provider.with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/items","method":"post"});
    let source = wire::source(KIND_32, &api, None);
    assert!(
        wire::call_bound(
            &provider,
            &source,
            &data,
            &[r#"{"body":{"inner":"a=b"}}"#],
            None
        )
        .await
        .is_err()
    );
    api["paths"]["/items"]["post"]["requestBody"]["content"]["multipart/form-data"]["encoding"]["inner"]
        ["encoding"]["a"] = json!({"contentType":"application/x-www-form-urlencoded","encoding":{"x":{"style":"form"}}});
    let source = wire::source(KIND_32, &api, None);
    assert!(
        wire::call_bound(
            &provider,
            &source,
            &data,
            &[r#"{"body":{"inner":{"a":{"x":"y"}}}}"#],
            None
        )
        .await
        .is_err()
    );
    assert!(seen.borrow().is_empty());
}
