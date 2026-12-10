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

#[tokio::test]
async fn a_reference_move_updates_the_operation_and_keeps_both_component_names() {
    use openbindings_invocation::OperationRequest;
    use openbindings_openapi::transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    };
    use openbindings_openapi::{Cancellation, Header};

    let reference = |name| json!({"$ref": format!("#/components/schemas/{name}")});
    let shapes = [
        ("", json!(null)),
        ("/items", json!({"type":"array","items":null})),
        ("/allOf/1", json!({"allOf":[{"type":"object"},null]})),
        ("/anyOf/0", json!({"anyOf":[null,{"type":"null"}]})),
        (
            "/properties/record",
            json!({"type":"object","properties":{"record":null}}),
        ),
    ];
    let plain =
        json!({"type":"object","required":["data"],"properties":{"data":{"type":"string"}}});
    let geo = json!({"type":"object","required":["geometry"],"properties":{"geometry":{"type":"string"}}});
    let provider = OpenApi::default();
    for (shape_pointer, shape) in shapes {
        let with = |name| {
            let mut schema = shape.clone();
            *schema.pointer_mut(shape_pointer).unwrap() = reference(name);
            schema
        };
        // Start from each layout: only the operation, either component used
        // elsewhere, and both components used elsewhere.
        for (uses_plain, uses_geo) in [(false, false), (true, false), (false, true), (true, true)] {
            for change in ["publisher", "responseMedia", "media"] {
                let request = change == "media";
                let method = if request { "post" } else { "get" };
                let mut op = operation(
                    "target",
                    if request {
                        json!({"type":"boolean"})
                    } else {
                        with("Plain")
                    },
                );
                let alternate_media = json!({"schema":with("Geo")});
                if request {
                    op["requestBody"] = json!({"required":true,"content":{
                        "application/json":{"schema":with("Plain")},
                        "application/vnd.geo+json":alternate_media
                    }});
                } else if change == "responseMedia" {
                    op["responses"]["200"]["content"]["application/vnd.geo+json"] = alternate_media;
                }
                let mut paths = json!({"/x":{(method):op}});
                for (keep, name) in [(uses_plain, "Plain"), (uses_geo, "Geo")] {
                    if keep {
                        paths[format!("/{name}")] = json!({"get":operation(name, reference(name))});
                    }
                }
                let obi = interface(json!({
                    "openapi":"3.1.2", "info":{"title":"Records","version":"1"},
                    "servers":[{"url":"https://api.example.test"}],
                    "components":{"schemas":{"Plain":plain,"Geo":geo}},
                    "paths":paths
                }));
                let initial =
                    sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), "api")
                        .await
                        .unwrap();
                let mut held: Value = serde_json_compat::from_str(&initial.text()).unwrap();
                if change == "publisher" {
                    held["sources"]["api"]["data"]["document"]["paths"]["/x"]["get"]["responses"]
                        ["200"]["content"]["application/json"]["schema"] = with("Geo");
                } else {
                    held["bindings"]["target.api"]["data"][change] =
                        json!("application/vnd.geo+json");
                }
                let result =
                    sdk::pull_document(&provider, sdk::conformant(&held.to_string()), "api")
                        .await
                        .unwrap();
                let report = sdk::result_json(&result.result);
                let entries = report["report"]["existing"].as_array().unwrap();
                let row = entries
                    .iter()
                    .find(|row| row["binding"] == "target.api")
                    .unwrap();
                let (side, prefix) = if request {
                    ("input", "/properties/payload")
                } else {
                    ("output", "")
                };
                let pointer = format!("{prefix}{shape_pointer}/$ref");
                assert_eq!(row["status"], "stale", "{change}, {pointer}: {report}");
                assert_eq!(
                    row["proposal"][side].pointer(&pointer),
                    Some(&json!("#/schemas/Geo")),
                    "{report}"
                );
                assert!(
                    row["message"].as_str().unwrap().contains(&pointer),
                    "{report}"
                );
                assert!(
                    entries
                        .iter()
                        .filter(|e| e["schema"].is_string())
                        .all(|e| e["status"] == "current"),
                    "{report}"
                );
                if !uses_geo {
                    assert_eq!(report["additions"]["schemas"]["Geo"], geo);
                }

                let mut applied: Value = serde_json_compat::from_str(&result.text()).unwrap();
                applied["operations"]["target"][side] = row["proposal"][side].clone();
                if let Some(data) = row["proposal"].get("data") {
                    applied["bindings"]["target.api"]["data"] = data.clone();
                }
                let document = sdk::conformant(&applied.to_string());
                let checked = sdk::pull_document(&provider, document.clone(), "api")
                    .await
                    .unwrap();
                let checked = sdk::result_json(&checked.result);
                assert!(
                    checked["report"]["existing"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|e| e["status"] == "current"),
                    "{checked}"
                );

                let value = json!({"geometry":"map"});
                let value = match shape_pointer {
                    "/items" => json!([value]),
                    "/properties/record" => json!({"record":value}),
                    _ => value,
                };
                let body = value.to_string();
                let media = if change == "responseMedia" {
                    "application/vnd.geo+json"
                } else {
                    "application/json"
                };
                let answer: std::sync::Arc<[u8]> = if request {
                    b"true".as_slice().into()
                } else {
                    body.as_bytes().into()
                };
                let invoker = sdk::operations(provider.share(
                    |prepared: PreparedRequest, cancel: Cancellation| {
                        let body = body.clone();
                        let answer = answer.clone();
                        async move {
                            prepared
                                .invoke(
                                    cancel,
                                    &HostCapabilities::programmable(),
                                    |wire, _| async move {
                                        if request {
                                            assert_eq!(
                                                wire.body().unwrap().as_ref(),
                                                body.as_bytes()
                                            );
                                            assert!(wire.headers().iter().any(|h| {
                                                h.name().eq_ignore_ascii_case("content-type")
                                                    && h.value() == b"application/vnd.geo+json"
                                            }));
                                        }
                                        let mut response = ResponseInput::new(
                                            200,
                                            vec![Header::new("Content-Type", media)],
                                            answer,
                                            BodyState::Complete,
                                            Provenance::Wire,
                                        );
                                        response.header_delivery = HeaderDelivery::Complete;
                                        TransportResult {
                                            upload: UploadState::Complete,
                                            response: Some(response),
                                            error_detail: None,
                                        }
                                    },
                                )
                                .await
                        }
                    },
                ));
                let input = if request {
                    json!({"payload":value}).to_string()
                } else {
                    "{}".to_owned()
                };
                let (outputs, terminal) = sdk::operate(
                    &invoker,
                    OperationRequest::operation(document, "target"),
                    &[&input],
                )
                .await;
                terminal.unwrap();
                assert_eq!(
                    serde_json_compat::from_str::<Value>(&outputs[0]).unwrap(),
                    if request { json!(true) } else { value }
                );
            }
        }
    }
}

#[tokio::test]
async fn pull_keeps_an_authored_schema_beside_an_annotated_alias() {
    let provider = OpenApi::default();
    let mut obi = interface(json!({
        "openapi":"3.1.2","info":{"title":"Places","version":"1"},
        "paths":{"/x":{"get":operation("x",json!({"$ref":"#/components/schemas/Geo"}))}},
        "components":{"schemas":{"Geo":{"type":"string"}}}
    }));
    let pull = async |doc: &Value| {
        sdk::pull_document(&provider, sdk::conformant(&doc.to_string()), "api")
            .await
            .unwrap()
    };
    obi = serde_json_compat::from_str(&pull(&obi).await.text()).unwrap();
    obi["operations"]["x"]["output"] = json!({"$ref":"#/schemas/GeoSrc"});
    obi["schemas"]["GeoSrc"] = json!({"type":"string","description":"My annotation"});
    obi["schemas"]["Geo"] = json!({"type":"integer","description":"My schema"});
    for (source_type, expected) in [
        ("string", "current"),
        ("integer", "stale"),
        ("boolean", "stale"),
    ] {
        obi["sources"]["api"]["data"]["document"]["components"]["schemas"]["Geo"]["type"] =
            json!(source_type);
        let checked = pull(&obi).await;
        let report = sdk::result_json(&checked.result);
        let rows = report["report"]["existing"].as_array().unwrap();
        assert!(
            rows.iter()
                .any(|r| r["schema"] == "GeoSrc" && r["status"] == expected),
            "{report}"
        );
        assert!(rows.iter().all(|r| r["schema"] != "Geo"), "{report}");
    }
}

#[tokio::test]
async fn a_path_added_before_two_inline_schemas_keeps_their_numbers_and_contracts() {
    let provider = OpenApi::default();
    let read = |id, owner| {
        operation(
            id,
            json!({"$ref":format!("#/components/schemas/{owner}/$defs/Item")}),
        )
    };
    let pull = async |doc: &Value| {
        sdk::pull_document(&provider, sdk::conformant(&doc.to_string()), "api")
            .await
            .unwrap()
    };
    let id = json!({"$ref":"#/components/schemas/Id"});
    for (first, second) in [
        (json!({"type":"integer"}), json!({"type":"string"})),
        (
            id.clone(),
            json!({"allOf":[id],"description":"A wrapped identifier"}),
        ),
    ] {
        let mut doc = interface(json!({
            "openapi":"3.1.2","info":{"title":"Items","version":"1"},
            "components":{"schemas":{"Id":{"type":"integer"},"A":{"$defs":{"Item":first}},"B":{"$defs":{"Item":second}}}},
            "paths":{"/x":{"get":read("x","A")},"/y":{"get":read("y","B")}}
        }));
        doc = serde_json_compat::from_str(&pull(&doc).await.text()).unwrap();
        doc["sources"]["api"]["data"]["document"]["paths"]["/a"] = json!({"get":read("a","B")});
        let checked = pull(&doc).await;
        let report = sdk::result_json(&checked.result);
        assert!(
            report["report"]["existing"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["status"] == "current"),
            "{report}"
        );
        assert_eq!(
            report["additions"]["operations"]["a"]["output"], doc["operations"]["y"]["output"],
            "{report}"
        );
        assert!(report["additions"].get("schemas").is_none(), "{report}");
    }
}

#[tokio::test]
async fn a_conflicting_addition_does_not_offer_to_replace_an_unrelated_authored_schema() {
    let mut doc = interface(json!({
        "openapi":"3.1.2","info":{"title":"Places","version":"1"},
        "paths":{"/x":{"get":operation("x",json!({"$ref":"#/components/schemas/Geo"}))}},
        "components":{"schemas":{"Geo":{"type":"string"}}}
    }));
    doc["schemas"] = json!({"Geo":{"type":"integer","description":"My schema"}});
    let checked = sdk::pull_document(
        &OpenApi::default(),
        sdk::conformant(&doc.to_string()),
        "api",
    )
    .await
    .unwrap();
    let result = sdk::result_json(&checked.result);
    assert!(
        result["report"]["existing"].as_array().unwrap().is_empty(),
        "{result}"
    );
    assert_eq!(
        result["report"]["omitted"][0]["reasonCode"],
        "openbindings.openapi.schema-conflict"
    );
}

#[tokio::test]
async fn moving_the_last_reference_to_a_directional_component_changes_the_binding() {
    let provider = OpenApi::default();
    let mut doc = interface(json!({
        "openapi":"3.1.2","info":{"title":"Items","version":"1"},
        "components":{"schemas":{
            "Old":{"type":"object","properties":{"secret":{"type":"string","writeOnly":true}}},
            "New":{"type":"boolean"}
        }},
        "paths":{"/x":{"get":operation("x",json!({"$ref":"#/components/schemas/Old"}))}}
    }));
    let pull = async |doc: &Value| {
        sdk::pull_document(&provider, sdk::conformant(&doc.to_string()), "api")
            .await
            .unwrap()
    };
    doc = serde_json_compat::from_str(&pull(&doc).await.text()).unwrap();
    assert_eq!(
        doc["operations"]["x"]["output"]["$ref"],
        "#/schemas/Old-Output"
    );
    doc["sources"]["api"]["data"]["document"]["paths"]["/x"]["get"] =
        operation("x", json!({"$ref":"#/components/schemas/New"}));
    let checked = pull(&doc).await;
    let result = sdk::result_json(&checked.result);
    let row = &result["report"]["existing"][0];
    assert_eq!(row["status"], "stale", "{result}");
    assert_eq!(
        row["proposal"]["output"]["$ref"], "#/schemas/New",
        "{result}"
    );
}
