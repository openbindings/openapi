//! A pull discloses each source schema it cannot carry whole: every shape JSON Schema 2020-12
//! does not admit and a reference that does not resolve, under either kind, names
//! `schema-not-projected` for the binding that needs it.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings_openapi::{KIND_30, KIND_31, OpenApi};
use serde_json_compat::{Value, json};

/// A target whose 200 response carries `schema` as JSON.
fn returning(schema: Value) -> Value {
    json!({"get": {"responses": {"200": {"description": "x", "content": {"application/json": {"schema": schema}}}}}})
}

/// Each case's name and the schema its operation returns.
fn cases(thirty: bool) -> Vec<(&'static str, Value)> {
    let mut cases = vec![
        ("badType", json!({"type": 5})),
        ("badRequired", json!({"type": "object", "required": "name"})),
        ("badProps", json!({"type": "object", "properties": [1]})),
        ("badItems", json!({"type": "array", "items": 3})),
        ("emptyAllOf", json!({"allOf": []})),
        (
            "propNotSchema",
            json!({"type": "object", "properties": {"a": "string"}}),
        ),
        ("danglingRef", json!({"$ref": "#/components/schemas/Nope"})),
        (
            "badKeywords",
            json!({"type": "string", "minLength": "three", "pattern": 7, "enum": "a"}),
        ),
    ];
    if thirty {
        // OpenAPI 3.0's own keyword forms.
        cases.push((
            "badExclusive",
            json!({"type": "number", "minimum": 1, "exclusiveMinimum": "yes"}),
        ));
    } else {
        cases.push((
            "dependencies",
            json!({"type": "object", "dependencies": {"a": ["b"]}}),
        ));
        cases.push(("badType31", json!({"type": ["string", "nothing"]})));
    }
    cases
}

#[tokio::test]
async fn each_schema_pull_cannot_carry_is_disclosed_for_its_binding() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let cases = cases(kind == KIND_30);
        let paths: serde_json_compat::Map<String, Value> = cases
            .iter()
            .map(|(name, schema)| {
                let mut target = returning(schema.clone());
                target["get"]["operationId"] = json!(name);
                (format!("/{name}"), target)
            })
            .collect();
        let document = json!({
            "openapi": version,
            "info": {"title": "Losses", "version": "1"},
            "servers": [{"url": "https://losses.example.test"}],
            "paths": paths,
            "components": {"schemas": {}}
        });
        let data = sdk::source_data(&document, None);
        let result = sdk::pulled(&OpenApi::default(), kind, &data).await;
        let wire = sdk::result_json(&result);
        let added = wire["report"]["added"].as_array().unwrap();
        for (name, _) in &cases {
            let entry = added
                .iter()
                .find(|e| e["operation"] == *name)
                .unwrap_or_else(|| panic!("{version} {name} is not added: {wire}"));
            assert!(
                entry["lossy"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|l| l["reasonCode"] == "openbindings.openapi.schema-not-projected"),
                "{version} {name}: {entry}"
            );
        }
        // What is written is a schema the operation can carry: the pulled document is
        // conformant.
        let pulled = sdk::pull_new(&OpenApi::default(), kind, &data)
            .await
            .ok()
            .unwrap();
        assert!(pulled.exhaustive());
    }
}
