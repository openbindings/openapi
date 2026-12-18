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

/// Keep the original number token through the client, projection, and OBI admission.
fn numeric_source(version: &str, keyword: &str, token: &str) -> String {
    let document = json!({
        "openapi": version, "info":{"title":"Exact", "version":"1"},
        "servers":[{"url":"https://numbers.example.test"}],
        "paths":{"/x":{"post":{
            "operationId":"go",
            "requestBody":{"required":true,"content":{"application/json":{
                "schema":{(keyword):"TOKEN"}
            }}},
            "responses":{"204":{"description":"empty"}}
        }}}
    });
    json!({"document":document.to_string().replace("\"TOKEN\"",token)}).to_string()
}

#[tokio::test]
async fn exact_numeric_keywords_are_retained_or_disclosed_at_their_declaration() {
    let provider = OpenApi::default();
    let big = format!("1e{}", "9".repeat(1024));
    let small = format!("1e-{}", "9".repeat(1024));
    for (kind, version) in [
        (KIND_30, "3.0.4"),
        (KIND_31, "3.1.2"),
        (openbindings_openapi::KIND_32, "3.2.0"),
    ] {
        for keyword in [
            "maxLength",
            "minLength",
            "maxItems",
            "minItems",
            "maxProperties",
            "minProperties",
            "maxContains",
            "minContains",
            "multipleOf",
        ] {
            let multiple = keyword == "multipleOf";
            // OpenAPI 3.0 does not define either Contains keyword.
            let ignored = kind == KIND_30 && keyword.ends_with("Contains");
            for (token, valid) in [
                ("1.00000000000000001", multiple),
                ("-1e-324", false),
                ("-0.0e400", !multiple),
                ("0", !multiple),
                ("10.00e-1", true),
                ("1e-324", multiple),
                ("1e400", true),
                (big.as_str(), true),
                (small.as_str(), multiple),
            ] {
                let data = numeric_source(version, keyword, token);
                let pulled = sdk::pull_new(&provider, kind, &data)
                    .await
                    .ok()
                    .unwrap_or_else(|| panic!("pull failed for {version} {keyword} {token}"));
                let actual = pulled.document.value().at(&format!(
                    "/operations/go/input/properties/payload/{keyword}"
                ));
                assert_eq!(
                    actual.map(|v| v.text()).as_deref(),
                    (valid && !ignored).then_some(token),
                    "{version} {keyword} {token}"
                );
                if valid || ignored {
                    assert!(pulled.lossless(), "{version} {keyword} {token}");
                } else {
                    let entry = &sdk::added(&pulled.result)[0];
                    let losses = entry["lossy"].as_array().unwrap();
                    assert_eq!(losses.len(), 1);
                    assert_eq!(
                        losses[0]["reasonCode"],
                        "openbindings.openapi.schema-not-projected"
                    );
                    assert_eq!(
                        losses[0]["details"]["declaration"],
                        format!(
                            "/paths/~1x/post/requestBody/content/application~1json/schema/{keyword}"
                        )
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn retaining_an_exact_count_still_charges_its_result_bytes() {
    let mut options = openbindings_openapi::Options::default();
    options.result_bytes = 64 << 10;
    let provider = OpenApi::new(options).unwrap();
    let data = numeric_source("3.1.2", "maxItems", &"9".repeat(70_000));
    let error = sdk::pull_new(&provider, KIND_31, &data)
        .await
        .err()
        .map(sdk::operational)
        .unwrap();
    assert_eq!(error.code(), "pull-result-limit");
}
