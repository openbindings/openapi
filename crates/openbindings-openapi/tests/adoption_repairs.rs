#[path = "support/sdk.rs"]
mod sdk;

use openbindings_openapi::{KIND_31, OpenApi, Options, ResourceInput};
use serde_json_compat::{Value, json};

fn operation(id: &str, schema: Value) -> Value {
    json!({"operationId": id, "responses": {
        "200": {"description": "Success", "content": {"application/json": {"schema": schema}}}
    }})
}

fn interface(document: Value) -> Value {
    json!({
        "openbindings": "0.2.0",
        "operations": {},
        "sources": {"api": {"kind": KIND_31, "data": {
            "document": document, "location": "https://description.example.test/openapi.json"
        }}}
    })
}

#[tokio::test]
async fn supplying_the_missing_request_and_response_schema_makes_the_binding_current() {
    let mut operation = operation("save", json!({"$ref":"parts.json#/$defs/Record"}));
    operation["requestBody"] = json!({"required": true, "content": {
        "application/json": {"schema": {"$ref":"parts.json#/$defs/Record"}}
    }});
    let mut obi = interface(json!({
        "openapi":"3.1.2", "info":{"title":"Records","version":"1"},
        "paths":{"/records":{"post":operation}}
    }));
    let admitted = |value: &Value| sdk::conformant(&value.to_string());
    let mut options = Options::default();
    options.resources.push(
        ResourceInput::at(
            "https://description.example.test/parts.json",
            br#"{"$defs":{"Record":{"type":"object","properties":{"id":{"type":"string"}}}}}"#
                .as_slice(),
        )
        .unwrap(),
    );
    let complete = OpenApi::new(options).unwrap();
    let offered = sdk::pull_document(&complete, admitted(&obi), "api")
        .await
        .unwrap();
    let additions = &sdk::result_json(&offered.result)["additions"];
    for field in ["operations", "bindings"] {
        obi[field] = additions[field].clone();
    }

    let incomplete = OpenApi::new(Options::default()).unwrap();
    let missing = sdk::pull_document(&incomplete, admitted(&obi), "api")
        .await
        .unwrap();
    let missing = sdk::result_json(&missing.result);
    let entry = &missing["report"]["existing"][0];
    assert_eq!(
        entry["reasonCode"],
        "openbindings.openapi.referenced-resource-missing"
    );
    assert_eq!(
        entry["details"]["remedy"],
        json!({"kind":"resource","target":"https://description.example.test/parts.json"})
    );
    let message = entry["message"].as_str().unwrap();
    assert!(message.contains("/requestBody/"), "{entry}");
    assert!(message.contains("/responses/200/"), "{entry}");

    let restored = sdk::pull_document(&complete, admitted(&obi), "api")
        .await
        .unwrap();
    let restored = sdk::result_json(&restored.result);
    assert_eq!(
        restored["report"]["existing"][0]["status"], "current",
        "{restored}"
    );
}

#[tokio::test]
async fn unordered_branch_renames_keep_the_named_entry_and_additions_follow_it() {
    for keyword in ["anyOf", "oneOf", "allOf"] {
        let source_ref = json!({"$ref":"#/components/schemas/Entry"});
        let held_ref = json!({"$ref":"#/schemas/Stored"});
        let source_leaf = if keyword == "allOf" {
            json!({"type": "object"})
        } else {
            json!({"type": "null"})
        };
        let source_entry = json!({"type":"object","properties":{"next": {
            (keyword): [source_ref, source_leaf]
        }}});
        let held_branches = if keyword == "allOf" {
            [held_ref.clone(), source_leaf]
        } else {
            [source_leaf, held_ref.clone()]
        };
        let held_entry = json!({"type":"object","properties":{"next": {
            (keyword): held_branches
        }}});
        let mut obi = interface(json!({
            "openapi": "3.1.2", "info": {"title": "Entries", "version":"1"},
            "paths": {
                "/first":{"get":operation("first", source_ref.clone())},
                "/second":{"get":operation("second", source_ref)}
            },
            "components":{"schemas":{"Entry":source_entry}}
        }));
        obi["schemas"] = json!({"Stored":held_entry});
        obi["operations"] = json!({"first": {
            "input":{"type":"object","properties":{},"additionalProperties":false},
            "output":held_ref
        }});
        obi["bindings"] = json!({"first.api": {
            "operation":"first","source":"api","data":{
                "method":"get","path":"/first","input":{},"responseMedia":"application/json"
            }
        }});
        let provider = OpenApi::new(Options::default()).unwrap();
        let pull = sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), "api")
            .await
            .unwrap();
        let result = sdk::result_json(&pull.result);
        let entries = result["report"]["existing"].as_array().unwrap();
        assert!(
            entries
                .iter()
                .any(|row| row["schema"] == "Stored" && row["status"] == "current"),
            "{keyword}: {result}"
        );
        assert_eq!(
            result["additions"]["operations"]["second"]["output"], held_ref,
            "{keyword}: {result}"
        );
        assert!(
            result["additions"].get("schemas").is_none(),
            "{keyword}: {result}"
        );
    }
}
