//! OA31-059: the `arrayFormat` line a refusal states can be applied as written. An OpenAPI 3.2
//! whole-query form is told a `querystring` line, and the same form as a body a `body` line.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_32, OpenApi, Refusal, RefusalClass};
use serde_json_compat::{Deserializer, Value, json};

const FORM: &str = "application/x-www-form-urlencoded";
const FIELDS: &str = "v%5Ba%5D%5B%5D=x&v%5Ba%5D%5B%5D=y";

/// One call with this `arrayFormat`, if any: the refusal if there was one, and what was sent.
async fn call(
    operation: &Value,
    input: &Value,
    format: Option<&Value>,
) -> (Option<Refusal>, Vec<wire::Wire>) {
    let api = json!({
        "openapi": "3.2.1",
        "info": {"title": "Advice", "version": "1"},
        "servers": [{"url": "https://example.test"}],
        "paths": {"/items": {"post": operation}}
    });
    let mut binding = json!({"path": "/items", "method": "post"});
    if let Some(format) = format {
        binding["arrayFormat"] = format.clone();
    }
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let request = sdk::request(KIND_32, &sdk::source_data(&api, None), &binding, None);
    let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    let refusal = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal())
        .cloned();
    assert_eq!(result.is_err(), refusal.is_some(), "{result:?}");
    let sent = seen.borrow().clone();
    (refusal, sent)
}

/// The JSON a refusal gives for `arrayFormat`, read from its message.
fn stated_line(refusal: &Refusal) -> Value {
    let message = refusal.message().unwrap();
    let (_, rest) = message.split_once(r#""arrayFormat": "#).expect(message);
    Deserializer::from_str(rest)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn the_stated_line_names_the_forms_own_location_and_sends_the_request() {
    // `v` is an open object, so its entry is optional until a member holds an array.
    let content = json!({(FORM): {
        "schema": {"type": "object", "properties": {"v": {"type": "object"}}},
        "encoding": {"v": {"style": "deepObject", "explode": true}}
    }});
    let form = json!({"v": {"a": ["x", "y"]}});
    let responses = json!({"204": {"description": "empty"}});
    let whole_query = json!({
        "parameters": [{"name": "filter", "in": "querystring", "content": content}],
        "responses": responses
    });
    let body = json!({"requestBody": {"content": content}, "responses": responses});

    for (location, other, operation, input, target, sent_body) in [
        (
            "querystring",
            "body",
            whole_query,
            json!({"querystring": {"filter": form}}),
            format!("https://example.test/items?{FIELDS}"),
            None,
        ),
        (
            "body",
            "querystring",
            body,
            json!({"body": form}),
            "https://example.test/items".to_owned(),
            Some(FIELDS),
        ),
    ] {
        let (refusal, sent) = call(&operation, &input, None).await;
        let refusal = refusal.expect(location);
        assert!(sent.is_empty(), "{location}: {sent:?}");
        assert_eq!(refusal.code(), "array-format-required", "{refusal}");
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
        assert_eq!(refusal.remedy().kind(), "bindingData");
        assert_eq!(
            refusal.remedy().target(),
            format!("/arrayFormat/{location}/v")
        );
        let line = stated_line(&refusal);
        assert_eq!(line, json!({(location): {"v": "brackets"}}), "{refusal}");

        // The same input is sent once the stated line is in the binding, unedited.
        let (refusal, sent) = call(&operation, &input, Some(&line)).await;
        assert!(refusal.is_none(), "{location}: {refusal:?}");
        assert_eq!(sent.len(), 1, "{location}: {sent:?}");
        assert_eq!(sent[0].target, target);
        assert_eq!(sent[0].body.as_deref(), sent_body);

        // The other location's line does not work here, so naming the right one matters.
        let wrong = json!({(other): {"v": "brackets"}});
        let (refusal, sent) = call(&operation, &input, Some(&wrong)).await;
        let refusal = refusal.expect(location);
        assert!(sent.is_empty(), "{location}: {sent:?}");
        assert_eq!(refusal.remedy().target(), format!("/arrayFormat/{other}/v"));
    }
}
