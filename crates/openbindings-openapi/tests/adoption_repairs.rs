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
async fn unread_request_and_response_schemas_preserve_a_current_binding() {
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
    assert_eq!(entry["status"], "current", "{entry}");
    assert!(entry.get("judgedPartsCurrent").is_none(), "{entry}");
    let notice = &entry["notices"][0];
    assert_eq!(
        notice["code"],
        "openbindings.openapi.referenced-resource-missing"
    );
    assert_eq!(
        notice["details"]["inventory"]["requiredResources"],
        json!(["https://description.example.test/parts.json"]),
    );
    let message = notice["message"].as_str().unwrap();
    assert!(message.contains("/requestBody/"), "{notice}");
    assert!(message.contains("/responses/200/"), "{notice}");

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

#[tokio::test]
async fn a_direct_pair_and_a_unique_combinator_pair_both_name_additions() {
    let cat = json!({"type":"object","properties":{"meow":{"type":"string"}}});
    let dog = json!({"type":"object","properties":{"bark":{"type":"string"}}});
    let mut obi = interface(json!({
        "openapi":"3.1.2", "info":{"title":"Pets","version":"1"},
        "components":{"schemas":{"Cat":cat,"Dog":dog}},
        "paths":{
            "/choice":{"get":operation("aChoice", json!({"oneOf":[
                {"$ref":"#/components/schemas/Cat"},{"$ref":"#/components/schemas/Dog"}
            ]}))},
            "/dog":{"get":operation("zDog", json!({"$ref":"#/components/schemas/Dog"}))},
            "/cat":{"get":operation("cat", json!({"$ref":"#/components/schemas/Cat"}))}
        }
    }));
    let empty = json!({"type":"object","properties":{},"additionalProperties":false});
    let feline = json!({"$ref":"#/schemas/Feline"});
    let hound = json!({"$ref":"#/schemas/Hound"});
    obi["operations"] = json!({
        "aChoice":{"input":empty,"output":{"oneOf":[hound,feline]}},
        "zDog":{"input":empty,"output":hound}
    });
    obi["bindings"] = json!({
        "aChoice.api":{"source":"api","operation":"aChoice","data":{"method":"get","path":"/choice","input":{},"responseMedia":"application/json"}},
        "zDog.api":{"source":"api","operation":"zDog","data":{"method":"get","path":"/dog","input":{},"responseMedia":"application/json"}}
    });
    obi["schemas"] = json!({"Feline":cat,"Hound":dog});
    let provider = OpenApi::default();
    let pulled = sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), "api")
        .await
        .unwrap();
    let result = sdk::result_json(&pulled.result);
    assert_eq!(
        result["additions"]["operations"]["cat"]["output"], feline,
        "{result}"
    );
    assert!(result["additions"].get("schemas").is_none(), "{result}");
    assert!(
        result["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["status"] == "current"),
        "{result}"
    );
}

#[tokio::test]
async fn a_union_that_compares_the_same_is_current_whatever_its_schemas_are_called() {
    let named = json!({"type":"object","properties":{"name":{"type":"string"}}});
    let choice = |prefix: &str, names: [&str; 2]| json!({"oneOf": names.map(|name| json!({"$ref": format!("{prefix}{name}")}))});
    // Both schemas have the same contents, so no comparison can tell which name stands for
    // which, and the second case swaps two names that both sides hold.
    for (held, source) in [
        (["Feline", "Hound"], ["Cat", "Dog"]),
        (["Cat", "Cow"], ["Dog", "Cow"]),
    ] {
        let mut obi = interface(json!({
            "openapi":"3.1.2", "info":{"title":"Pets","version":"1"},
            "components":{"schemas":{"Cat":named,"Cow":named,"Dog":named}},
            "paths":{"/choice":{"get":operation("choice", choice("#/components/schemas/", source))}}
        }));
        obi["operations"] = json!({"choice":{
            "input":{"type":"object","properties":{},"additionalProperties":false},
            "output":choice("#/schemas/", held)
        }});
        obi["bindings"] = json!({"choice.api":{"source":"api","operation":"choice","data":{
            "method":"get","path":"/choice","input":{},"responseMedia":"application/json"
        }}});
        obi["schemas"] = json!({"Feline":named,"Hound":named,"Cat":named,"Cow":named,"Dog":named});
        let pulled = sdk::pull_document(
            &OpenApi::default(),
            sdk::conformant(&obi.to_string()),
            "api",
        )
        .await
        .unwrap();
        let result = sdk::result_json(&pulled.result);
        let row = &result["report"]["existing"][0];
        assert_eq!(row["binding"], "choice.api", "{result}");
        assert_eq!(row["status"], "current", "{result}");
    }
}

#[tokio::test]
async fn a_direct_rename_also_applies_to_an_authored_output_map() {
    // The description has no combinator. The held output uses allOf to put
    // the headers beside the body members, which the output map also does.
    let record = json!({"type":"object","properties":{"title":{"type":"string"}}});
    let source_ref = json!({"$ref":"#/components/schemas/Note"});
    let mut mapped = operation("aGet", source_ref.clone());
    mapped["responses"]["200"]["headers"] = json!({"ETag":{"schema":{"type":"string"}}});
    let mut obi = interface(json!({
        "openapi":"3.1.2", "info":{"title":"Notes","version":"1"},
        "components":{"schemas":{"Note":record}},
        "paths":{"/get":{"get":mapped},"/replace":{"get":operation("zReplace", source_ref)}}
    }));
    let empty = json!({"type":"object","properties":{},"additionalProperties":false});
    let held_ref = json!({"$ref":"#/schemas/NoteRecord"});
    obi["schemas"] = json!({"NoteRecord":record});
    obi["operations"] = json!({
        "aGet":{"input":empty,"output":{"allOf":[held_ref,{"type":"object","properties":{"etag":{"type":"string"}}}]}},
        "zReplace":{"input":empty,"output":held_ref}
    });
    obi["bindings"] = json!({
        "aGet.api":{"source":"api","operation":"aGet","data":{
            "method":"get","path":"/get","input":{},"responseMedia":"application/json",
            "output":{"body":"*","header":{"ETag":"etag"}}
        }},
        "zReplace.api":{"source":"api","operation":"zReplace","data":{
            "method":"get","path":"/replace","input":{},"responseMedia":"application/json"
        }}
    });
    let pulled = sdk::pull_document(
        &OpenApi::default(),
        sdk::conformant(&obi.to_string()),
        "api",
    )
    .await
    .unwrap();
    let result = sdk::result_json(&pulled.result);
    assert_eq!(result["report"]["existing"][0]["binding"], "aGet.api");
    assert_eq!(
        result["report"]["existing"][0]["status"], "current",
        "{result}"
    );
    assert!(
        result["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| { entry["schema"] == "NoteRecord" && entry["status"] == "current" }),
        "{result}"
    );
}
