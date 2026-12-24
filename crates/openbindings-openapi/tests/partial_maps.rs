//! A member map may take a part of the operation's input, as an expression may (OA31-044).
//! Each input goes through a map and through the expression that means the same, and both
//! send the same bytes.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;

use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi};
use serde_json_compat::{Value, json};

const PATH: &str = "/shelves/{id}";
const EXPRESSION: &str = r#"{"path":{"id":id},"query":{"q":q},"body":payload}"#;

/// One operation in each edition. `limit` is a declared parameter that the bindings leave
/// out, and `Host` one that the kinds cannot send.
fn editions() -> [(&'static str, Value); 4] {
    [
        (KIND_20, "2.0"),
        (KIND_30, "3.0.4"),
        (KIND_31, "3.1.2"),
        (KIND_32, "3.2.0"),
    ]
    .map(|(kind, version)| {
        let old = kind == KIND_20;
        let parameter = |location: &str, name: &str| {
            let mut declared = json!({"in":location,"name":name,"required":location == "path"});
            if old {
                declared["type"] = json!("string");
            } else {
                declared["schema"] = json!({"type":"string"});
            }
            declared
        };
        let mut parameters = vec![
            parameter("path", "id"),
            parameter("query", "q"),
            parameter("query", "limit"),
            parameter("header", "Host"),
        ];
        let mut operation = json!({"responses":{"204":{"description":"Done"}}});
        let mut api = json!({"info":{"title":"Shelves","version":"1"}});
        if old {
            api["swagger"] = json!(version);
            api["host"] = json!("shelves.example.test");
            api["schemes"] = json!(["https"]);
            operation["consumes"] = json!(["application/json"]);
            parameters.push(json!({"in":"body","name":"thing","schema":{"type":"object"}}));
        } else {
            api["openapi"] = json!(version);
            api["servers"] = json!([{"url":"https://shelves.example.test"}]);
            operation["requestBody"] =
                json!({"content":{"application/json":{"schema":{"type":"object"}}}});
        }
        operation["parameters"] = json!(parameters);
        api["paths"] = json!({PATH:{"post":operation}});
        (kind, api)
    })
}

fn map() -> Value {
    json!({"path":{"id":"id"},"query":{"q":"q"},"body":"payload"})
}

async fn sent(kind: &str, api: &Value, input_rule: &Value, input: &Value) -> wire::Wire {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let binding = json!({"path":PATH,"method":"post","input":input_rule});
    let request = sdk::request(kind, &sdk::source_data(api, None), &binding, None);
    let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    assert!(
        result.is_ok() && why.is_none(),
        "{kind} {input_rule} {input}: {result:?} {why:?}"
    );
    let mut seen = seen.take();
    assert_eq!(seen.len(), 1, "{kind} {input_rule} {input}");
    seen.remove(0)
}

#[tokio::test]
async fn a_map_and_the_equivalent_expression_ignore_the_same_members() {
    let extras = [
        ("off", json!(false)),
        ("nothing", json!(null)),
        ("zero", json!(0)),
        ("blank", json!("")),
        ("list", json!([])),
        ("object", json!({})),
        (
            "nested",
            json!({"path":{"id":"other"},"body":[1, {"q":"other"}]}),
        ),
        // Declared parameters the binding leaves out are not filled by their names.
        ("limit", json!("5")),
        ("Host", json!("elsewhere.example.test")),
        // Nor are the native request's own parts.
        ("query", json!({"limit":"5"})),
        ("body", json!({"n":2})),
    ];
    for (kind, api) in editions() {
        let plain = json!({"id":"7","q":"green tea","payload":{"n":1}});
        let expected = sent(kind, &api, &map(), &plain).await;
        assert_eq!(
            expected.target, "https://shelves.example.test/shelves/7?q=green%20tea",
            "{kind}"
        );
        assert_eq!(expected.body.as_deref(), Some(r#"{"n":1}"#), "{kind}");
        let mut inputs = vec![plain.clone()];
        let mut every = plain.clone();
        for (name, value) in &extras {
            let mut one = plain.clone();
            one[*name] = value.clone();
            every[*name] = value.clone();
            inputs.push(one);
        }
        inputs.push(every);
        for input in &inputs {
            for rule in [map(), json!(EXPRESSION)] {
                assert_eq!(
                    sent(kind, &api, &rule, input).await,
                    expected,
                    "{kind} {rule} {input}"
                );
            }
        }
    }
}

#[tokio::test]
async fn an_optional_slot_without_its_member_stays_empty_beside_an_ignored_one() {
    for (kind, api) in editions() {
        let input = json!({"id":"7","Q":"near miss","Payload":{"n":1}});
        let expected = sent(kind, &api, &map(), &json!({"id":"7"})).await;
        assert_eq!(expected.body, None, "{kind}");
        for rule in [map(), json!(EXPRESSION)] {
            assert_eq!(sent(kind, &api, &rule, &input).await, expected, "{kind}");
        }
    }
}

#[tokio::test]
async fn what_a_map_needs_is_still_required() {
    for (kind, api) in editions() {
        let binding = json!({"path":PATH,"method":"post","input":map()});
        // An ignored member does not stand in for a required one.
        let missing = json!({"q":"tea","ID":"7"});
        sdk::assert_refused(kind, &api, &binding, &missing, "parameter-required-absent").await;
        // A map takes members, so it needs an object.
        for input in [json!([]), json!("7"), json!(0), json!(false), json!(null)] {
            sdk::assert_refused(kind, &api, &binding, &input, "input-not-object").await;
        }
        // The rest slot still takes every member that no parameter slot names.
        let rest = json!({"path":{"id":"id"},"body":"*"});
        let body = sent(
            kind,
            &api,
            &rest,
            &json!({"id":"7","limit":"5","off":false}),
        )
        .await;
        let body = body.body.unwrap();
        assert_eq!(
            serde_json_compat::from_str::<Value>(&body).unwrap(),
            json!({"limit":"5","off":false}),
            "{kind}"
        );
    }
}
