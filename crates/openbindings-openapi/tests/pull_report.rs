//! Pull reports against documents that already account for the source: current, stale,
//! unmatched and unassessed bindings, reuse of an existing operation, conflicts, and
//! targets matched by their `{path, method}` data, never by position.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings::{ConformantDocument, Document, Edit, JsonValue};
use openbindings_openapi::{KIND_31, OpenApi};
use serde_json_compat::{Value, json};

const PARCELS: &str = include_str!("fixtures/parcels/parcels.json");

fn data(text: &str) -> String {
    json!({"document": text}).to_string()
}
/// Everything a first pull of the parcels source offers, adopted.
async fn adopted() -> ConformantDocument {
    sdk::pull_new(&OpenApi::default(), KIND_31, &data(PARCELS))
        .await
        .ok()
        .unwrap()
        .document
}
fn edit(document: &ConformantDocument, edits: &[Edit]) -> ConformantDocument {
    let text = document.value().text();
    Document::parse(&*text)
        .unwrap()
        .edit(edits)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .expect("conformant edited document")
}
fn value(v: &Value) -> JsonValue {
    JsonValue::parse(v.to_string()).unwrap()
}
async fn report(document: ConformantDocument) -> (Value, sdk::Pulled) {
    let pulled = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    (sdk::result_json(&pulled.result), pulled)
}
/// Each existing entry's binding key with its status and reason code.
fn existing(result: &Value) -> Vec<(String, String, Option<String>)> {
    result["report"]["existing"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            (
                entry["binding"].as_str().unwrap().to_owned(),
                entry["status"].as_str().unwrap().to_owned(),
                entry["reasonCode"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

#[tokio::test]
async fn source_deprecation_is_reported_on_addition() {
    let description = json!({"openapi":"3.1.2","info":{"title":"Pins","version":"1"},
        "paths":{"/pins/{id}":{"put":{"operationId":"pinNote","deprecated":true,
        "parameters":[{"in":"path","name":"id","required":true,"schema":{"type":"string"}}],
        "responses":{"204":{"description":"Done"}}}}}});
    let result = sdk::pulled(
        &OpenApi::default(),
        KIND_31,
        &sdk::source_data(&description, None),
    )
    .await;
    let added = sdk::added(&result);
    assert_eq!(added[0]["binding"], "pinNote.api");
    assert_eq!(
        added[0]["notices"],
        json!([{"code":"openbindings.openapi.deprecated-operation","message":"The source marks PUT /pins/{id} deprecated."}])
    );
}

#[tokio::test]
async fn source_deprecation_is_a_notice_on_each_matched_binding() {
    let description = json!({"openapi":"3.1.0","info":{"title":"Reports","version":"1"},
        "paths":{"/read":{"get":{"operationId":"read","responses":{"204":{"description":"Done"}}}}}});
    let added = sdk::pull_new(
        &OpenApi::default(),
        KIND_31,
        &json!({"document":description}).to_string(),
    )
    .await
    .ok()
    .unwrap();
    let adopted: Value = serde_json_compat::from_str(&added.text()).unwrap();
    for status in ["current", "stale", "unassessed"] {
        let mut doc = adopted.clone();
        if status == "stale" {
            doc["operations"]["read"]["output"] = json!({"type":"string"});
        } else if status == "unassessed" {
            doc["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/read"]["get"]["parameters"] =
                json!([{"in":"header","name":"Host","required":true,"schema":{"type":"string"}}]);
        }
        // The authored recommendations are independent of the source's mark.
        doc["operations"]["read"]["deprecated"] = json!(status == "current");
        doc["bindings"]["read.api"]["deprecated"] = json!(status != "current");
        let (baseline, before) = report(sdk::conformant(&doc.to_string())).await;
        let row = &baseline["report"]["existing"][0];
        assert_eq!(row["status"], status, "{baseline}");
        assert!(row.get("notices").is_none());

        doc["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/read"]["get"]["deprecated"] =
            json!(true);
        let (mut marked, after) = report(sdk::conformant(&doc.to_string())).await;
        let row = marked["report"]["existing"][0].as_object_mut().unwrap();
        assert_eq!(
            row.remove("notices"),
            Some(json!([{
                "code":"openbindings.openapi.deprecated-operation",
                "message":"The source marks GET /read deprecated.",
                "details":{"method":"get","path":"/read"}
            }]))
        );
        assert_eq!(marked, baseline);
        assert_eq!(after.complete(), before.complete());
        assert_eq!(
            serde_json_compat::from_str::<Value>(&after.text()).unwrap(),
            doc
        );
    }
}

#[tokio::test]
async fn only_authored_maps_get_one_notice_for_unmapped_parameters() {
    let region = json!({"in":"header","name":"Region","schema":{"type":"string"}});
    let q = json!({"in":"query","name":"q","schema":{"type":"string"}});
    let tag = json!({"in":"query","name":"tag","schema":{"type":"string"}});
    let description = json!({"openapi":"3.1.2","info":{"title":"Stock","version":"1"},
    "paths":{
        "/json/items/search":{"get":{"operationId":"searchStock","parameters":[region,q],
            "responses":{"204":{"description":"Done"}}}},
        "/json/items":{"get":{"operationId":"listItems","parameters":[q],
            "responses":{"204":{"description":"Done"}}}}
    }});
    let pulled = sdk::pull_new(
        &OpenApi::default(),
        KIND_31,
        &sdk::source_data(&description, None),
    )
    .await
    .ok()
    .unwrap();
    let mut obi: Value = serde_json_compat::from_str(&pulled.text()).unwrap();
    // As in the refresh repro, the author renamed the header member and left out `q`.
    obi["bindings"]["searchStock.api"]["data"]["input"] = json!({"header":{"REGION":"area"}});
    obi["operations"]["searchStock"]["input"]["properties"] = json!({"area":{"type":"string"}});
    obi["sources"][sdk::SOURCE]["data"]["document"] = description;
    let paths = &mut obi["sources"][sdk::SOURCE]["data"]["document"]["paths"];
    paths["/json/items/search"]["get"]["parameters"] = json!([region, q, tag]);
    let (result, pulled) = report(sdk::conformant(&obi.to_string())).await;
    let entries = result["report"]["existing"].as_array().unwrap();
    let search = entries
        .iter()
        .find(|row| row["binding"] == "searchStock.api")
        .unwrap();
    assert_eq!(
        search,
        &json!({
            "binding":"searchStock.api", "status":"current", "notices":[{
                "code":"openbindings.openapi.parameters-not-mapped",
                "message":"The member map leaves out the declared parameters query \"q\", query \"tag\". Correct binding data at \"/input\".",
                "details":{"parameters":[{"in":"query","name":"q"},{"in":"query","name":"tag"}],"remedy":{"kind":"bindingData","target":"/input"}}
            }]
        })
    );
    assert!(pulled.complete(), "{result}");
    assert_eq!(
        serde_json_compat::from_str::<Value>(&pulled.text()).unwrap(),
        obi
    );

    // Refresh the generated map's target too. Give the authored map a slot for each
    // declared parameter, including a constant for `tag`.
    obi["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/json/items"]["get"]["parameters"] =
        json!([q, tag]);
    obi["bindings"]["searchStock.api"]["data"]["input"]["query"] =
        json!({"q":"keywords","tag":{"const":"active"}});
    obi["operations"]["searchStock"]["input"]["properties"]["keywords"] = json!({"type":"string"});
    let (result, _) = report(sdk::conformant(&obi.to_string())).await;
    let entries = result["report"]["existing"].as_array().unwrap();
    let search = entries
        .iter()
        .find(|row| row["binding"] == "searchStock.api")
        .unwrap();
    assert_eq!(
        search,
        &json!({"binding":"searchStock.api","status":"current"})
    );
    let list = entries
        .iter()
        .find(|row| row["binding"] == "listItems.api")
        .unwrap();
    assert_eq!(list["status"], "stale");
    assert_eq!(list["proposal"]["data"]["input"]["query"]["tag"], "tag");
    assert!(list.get("notices").is_none());
}

const HELD_TREE: &str = "#/schemas/Definitions/$defs/Tree";

fn recursive_output(value_type: &str, closing: Value, bound: bool) -> ConformantDocument {
    let mut obi = json!({
        "openbindings": "0.2.0",
        "operations": {
            "walk": {
                "input": {"type": "object", "properties": {}, "additionalProperties": false},
                "output": {"$ref": HELD_TREE}
            }
        },
        "schemas": {
            "Definitions": {"$defs": {"Tree": {"type": "object", "properties": {
                "value": {"type": value_type}, "next": closing
            }}}}
        },
        "sources": {(sdk::SOURCE): {"kind": KIND_31, "data": {"document": {
            "openapi": "3.1.2",
            "info": {"title": "Tree", "version": "1"},
            "paths": {"/walk": {"get": {
                "operationId": "walk",
                "responses": {"200": {"description": "Tree", "content": {
                    "application/json": {"schema": {"$ref": "#/components/schemas/Node"}}
                }}}
            }}},
            "components": {"schemas": {"Node": {"type": "object", "properties": {
                "value": {"type": "string"}, "next": {"$ref": "#/components/schemas/Node"}
            }}}}
        }}}}
    });
    if bound {
        obi["bindings"] = json!({"walk.api": {
            "operation": "walk", "source": sdk::SOURCE,
            "data": {"path": "/walk", "method": "get", "responseMedia":"application/json", "input": {}}
        }});
    }
    sdk::conformant(&obi.to_string())
}

#[tokio::test]
async fn recursive_output_can_realize_an_existing_operation() {
    let (result, pulled) = report(recursive_output(
        "string",
        json!({"$ref": HELD_TREE}),
        false,
    ))
    .await;
    assert!(pulled.complete(), "{result}");
    assert_eq!(result["report"]["added"][0]["binding"], "walk.api");
    assert_eq!(result["report"]["added"][0]["reused"], true);
    assert!(result["additions"].get("operations").is_none());

    let (result, _) = report(recursive_output(
        "integer",
        json!({"$ref": HELD_TREE}),
        false,
    ))
    .await;
    let omitted = &result["report"]["omitted"][0];
    assert_eq!(omitted["status"], "conflict", "{result}");
    assert_eq!(
        omitted["reasonCode"],
        "openbindings.openapi.operation-conflict"
    );
    assert_eq!(omitted["existing"], "operations/walk");

    let (result, pulled) = report(recursive_output(
        "string",
        json!({"$ref": HELD_TREE, "type": "object"}),
        false,
    ))
    .await;
    let omitted = &result["report"]["omitted"][0];
    assert_eq!(omitted["status"], "implementation-unsupported", "{result}");
    assert_eq!(
        omitted["reasonCode"],
        "openbindings.openapi.comparison-unavailable"
    );
    assert!(!pulled.complete());
}

#[tokio::test]
async fn recursive_output_is_current_through_a_differently_spelled_reference() {
    // The nested pointer cannot be accounted for as a relocated key. Pull follows it.
    let (result, pulled) =
        report(recursive_output("string", json!({"$ref": HELD_TREE}), true)).await;
    assert!(pulled.complete(), "{result}");
    assert_eq!(
        existing(&result),
        [("walk.api".into(), "current".into(), None)]
    );
    assert!(result["additions"].as_object().unwrap().is_empty());
}

#[tokio::test]
async fn a_missing_side_reuses_the_name_established_by_another_binding() {
    let source = json!({
        "openapi":"3.1.0","info":{"title":"Store","version":"1"},
        "paths":{"/price":{"post":{"operationId":"read",
        "requestBody":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/Money"}}}},
        "responses":{"200":{
            "description":"price","content":{"application/json":{"schema":{
                "type":"object","properties":{"amount":{"$ref":"#/components/schemas/Money"}}
            }}}
        }}}}},
        "components":{"schemas":{"Money":{"type":"number"}}}
    });
    let pulled = sdk::pull_new(
        &OpenApi::default(),
        KIND_31,
        &sdk::source_data(&source, None),
    )
    .await
    .ok()
    .unwrap();
    for name in ["another", "second"] {
        let mut doc: Value = serde_json_compat::from_str(&pulled.text()).unwrap();
        let price = doc["schemas"]
            .as_object_mut()
            .unwrap()
            .remove("Money")
            .unwrap();
        doc["schemas"]["Price"] = price;
        let member = doc["bindings"]["read.api"]["data"]["input"]["body"]
            .as_str()
            .unwrap()
            .to_owned();
        doc["operations"]["read"]["input"]["properties"][&member]["$ref"] =
            json!("#/schemas/Price");
        doc["operations"]["read"]["output"]["properties"]["amount"]["$ref"] =
            json!("#/schemas/Price");
        doc["operations"][name] = json!({});
        doc["bindings"][name] = json!({"operation":name,"source":sdk::SOURCE,"data":{"path":"/price","method":"post","input":{"body":"payload"}}});
        let (result, pulled) = report(sdk::conformant(&doc.to_string())).await;
        assert!(pulled.complete(), "{result}");
        let row = result["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["binding"] == name)
            .unwrap();
        assert_eq!(
            row["proposal"]["output"]["properties"]["amount"]["$ref"], "#/schemas/Price",
            "{result}"
        );
        assert_eq!(
            row["proposal"]["input"]["properties"]["payload"]["$ref"], "#/schemas/Price",
            "{result}"
        );
        assert!(result["additions"].get("schemas").is_none(), "{result}");

        // A matching shape outside a corresponding position is not evidence.
        doc["schemas"]["Amount"] = json!({"type":"number"});
        doc["schemas"]["Price"] = json!({"type":"string"});
        let (result, _) = report(sdk::conformant(&doc.to_string())).await;
        let row = result["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["binding"] == name)
            .unwrap();
        let target = &row["proposal"]["output"]["properties"]["amount"]["$ref"];
        assert_eq!(target, "#/schemas/Money", "{result}");

        // Two held positions name different equal schemas. Neither wins.
        doc["schemas"]["Price"] = json!({"type":"number"});
        doc["operations"]["other"] = doc["operations"]["read"].clone();
        doc["operations"]["other"]["output"]["properties"]["amount"]["$ref"] =
            json!("#/schemas/Amount");
        doc["bindings"]["other"] = json!({"operation":"other","source":sdk::SOURCE,"data":{"path":"/price","method":"post","input":{"body":member}}});
        let (result, _) = report(sdk::conformant(&doc.to_string())).await;
        let row = result["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["binding"] == name)
            .unwrap();
        assert_eq!(
            row["proposal"]["output"]["properties"]["amount"]["$ref"], "#/schemas/Money",
            "{result}"
        );
    }
}

#[tokio::test]
async fn unrelated_proposal_preserves_a_renamed_annotated_recursive_schema() {
    let get = |name, schema| {
        json!({"get":{"operationId":name,"responses":{"200":{
            "description":"OK","content":{"application/json":{"schema":{"$ref":schema}}}
        }}}})
    };
    let source = json!({
        "openapi":"3.1.0","info":{"title":"Trees","version":"2"},
        "paths":{
            "/tree":get("getTree", "#/components/schemas/Tree"),
            "/other":get("getOther", "#/components/schemas/Other")
        },
        "components":{"schemas":{
            "Tree":{"type":"object","properties":{
                "name":{"type":"string"},
                "children":{"type":"array","items":{"$ref":"#/components/schemas/Tree"}}
            }},
            "Other":{"type":"integer"}
        }}
    });
    let pulled = sdk::pull_new(
        &OpenApi::default(),
        KIND_31,
        &sdk::source_data(&source, None),
    )
    .await
    .ok()
    .unwrap();
    let mut doc: Value = serde_json_compat::from_str(&pulled.text()).unwrap();
    let mut node = doc["schemas"]
        .as_object_mut()
        .unwrap()
        .remove("Tree")
        .unwrap();
    node["description"] = json!("Local description");
    node["properties"]["children"]["items"]["$ref"] = json!("#/schemas/Node");
    doc["schemas"]["Node"] = node;
    doc["operations"]["getTree"]["output"]["$ref"] = json!("#/schemas/Node");
    doc["schemas"]["Other"] = json!({"type":"string"});

    for (name_type, status) in [("string", "current"), ("integer", "stale")] {
        doc["schemas"]["Node"]["properties"]["name"]["type"] = json!(name_type);
        let (result, pulled) = report(sdk::conformant(&doc.to_string())).await;
        assert!(pulled.complete(), "{result}");
        let rows = result["report"]["existing"].as_array().unwrap();
        let schema = |name: &str| rows.iter().find(|e| e["schema"] == name).unwrap();
        assert_eq!(schema("Other")["status"], "stale", "{result}");
        assert_eq!(schema("Node")["status"], status, "{result}");
        if status == "current" {
            assert!(result["additions"].get("schemas").is_none(), "{result}");
        }
    }
}

const FACETS_REFERENCE: &str = "http://127.0.0.1:19732/schemas/common.json#/$defs/FacetList";
const FACETS_RELATIVE: &str = "schemas/common.json#/$defs/FacetList";
const FACETS_LOCATION: &str = "http://127.0.0.1:19732/openapi.json";

/// The r2-own31 getFacets operation, with the held OpenAPI source and bundled schema.
fn facets() -> Value {
    json!({
        "openbindings": "0.2.0",
        "operations": {
            "getFacets": {
                "input": {"type": "object", "properties": {}, "additionalProperties": false},
                "output": {"$ref": FACETS_REFERENCE}
            }
        },
        "sources": {
            "catalog": {"kind": KIND_31, "data": {
                "location": FACETS_LOCATION,
                "document": {
                    "openapi": "3.1.0",
                    "info": {"title": "Catalog", "version": "1"},
                    "paths": {"/facets": {"get": {
                        "operationId": "getFacets",
                        "responses": {"200": {"description": "Facets", "content": {
                            "application/json": {"schema": {"$ref": FACETS_RELATIVE}}
                        }}}
                    }}}
                }
            }}
        },
        "bindings": {
            "getFacets.catalog": {
                "operation": "getFacets", "source": "catalog",
                "data": {"path": "/facets", "method": "get", "responseMedia":"application/json", "input": {}}
            }
        },
        "schemas": {
            "common": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "http://127.0.0.1:19732/schemas/common.json",
                "$defs": {"FacetList": {"type": "array", "items": {"type": "string"}}}
            }
        }
    })
}

async fn facets_report(obi: Value) -> (Value, sdk::Pulled) {
    let pulled = sdk::pull_document(
        &OpenApi::default(),
        sdk::conformant(&obi.to_string()),
        "catalog",
    )
    .await
    .ok()
    .unwrap();
    let result = sdk::result_json(&pulled.result);
    let entries = result["report"]["existing"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{result}");
    assert_eq!(entries[0]["binding"], "getFacets.catalog");
    (entries[0].clone(), pulled)
}

#[tokio::test]
async fn a_whole_external_output_with_the_same_reference_is_unjudged_and_blocks_pruning() {
    let (entry, pulled) = facets_report(facets()).await;
    assert_eq!(entry["status"], "unassessed");
    assert_eq!(
        entry["reasonCode"],
        "openbindings.openapi.only-unjudged-members"
    );
    assert_eq!(
        entry["message"],
        format!(
            "The whole output refers to \"{FACETS_REFERENCE}\", and pull cannot see changes inside that file. Supply the resource at http://127.0.0.1:19732/schemas/common.json."
        )
    );
    assert!(entry.get("proposal").is_none());
    assert!(!pulled.exhaustive());
    assert!(!pulled.complete());
    assert!(sdk::added(&pulled.result).is_empty());
}

#[tokio::test]
async fn a_whole_external_output_requires_the_same_absolute_reference() {
    for (location, reference, agrees) in [
        (
            FACETS_LOCATION,
            "schemas/other.json#/$defs/FacetList",
            false,
        ),
        (FACETS_LOCATION, "schemas/common.json#/$defs/Facet", false),
        (
            "http://127.0.0.1:19732/v2/openapi.json",
            FACETS_RELATIVE,
            false,
        ),
        (
            "http://127.0.0.1:19732/v2/openapi.json",
            "../schemas/common.json#/$defs/FacetList",
            true,
        ),
    ] {
        let mut obi = facets();
        let data = &mut obi["sources"]["catalog"]["data"];
        data["location"] = json!(location);
        data["document"]["paths"]["/facets"]["get"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["$ref"] = json!(reference);
        let (entry, _) = facets_report(obi).await;
        assert_eq!(entry["status"], "unassessed");
        let reason = if agrees {
            assert!(
                entry["message"]
                    .as_str()
                    .unwrap()
                    .contains(FACETS_REFERENCE)
            );
            "openbindings.openapi.only-unjudged-members"
        } else {
            "openbindings.openapi.referenced-resource-missing"
        };
        assert_eq!(
            entry["reasonCode"], reason,
            "{location}, {reference}: {entry}"
        );
    }

    // A document-local pointer can reach the same schema via its bundled $id.
    // The operation itself must carry the absolute reference for row 64w.
    let mut obi = facets();
    obi["operations"]["getFacets"]["output"] = json!({"$ref": "#/schemas/common/$defs/FacetList"});
    let (entry, _) = facets_report(obi).await;
    assert_eq!(entry["status"], "unassessed");
    assert_eq!(
        entry["reasonCode"],
        "openbindings.openapi.referenced-resource-missing"
    );
}

#[tokio::test]
async fn a_whole_external_output_cannot_hide_response_input_or_binding_changes() {
    for responses in [
        json!({"201": {"description": "Facets", "content": {
            "application/json": {"schema": {"$ref": FACETS_RELATIVE}}
        }}}),
        json!({"200": {"description": "Facets", "content": {
            "application/vnd.catalog+json": {"schema": {"$ref": FACETS_RELATIVE}}
        }}}),
    ] {
        let mut obi = facets();
        let changed_media = responses["200"]["content"]
            .get("application/vnd.catalog+json")
            .is_some();
        obi["sources"]["catalog"]["data"]["document"]["paths"]["/facets"]["get"]["responses"] =
            responses;
        let (entry, _) = facets_report(obi).await;
        if changed_media {
            assert_eq!(entry["status"], "stale");
            assert_eq!(
                entry["proposal"]["data"]["responseMedia"],
                "application/vnd.catalog+json"
            );
            assert!(entry["proposal"].get("output").is_none());
            assert!(
                entry["notices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n["code"] == "openbindings.openapi.response-media-unmatched")
            );
        } else {
            assert_eq!(entry["status"], "unassessed");
            assert_eq!(
                entry["reasonCode"],
                "openbindings.openapi.referenced-resource-missing"
            );
        }
    }

    let mut obi = facets();
    let current_input = obi["operations"]["getFacets"]["input"].clone();
    // A member the map does not take changes nothing.
    obi["operations"]["getFacets"]["input"]["properties"]["filter"] = json!({"type": "string"});
    let (entry, _) = facets_report(obi.clone()).await;
    assert_eq!(entry["status"], "unassessed", "{entry}");
    assert!(entry.get("proposal").is_none(), "{entry}");
    obi["operations"]["getFacets"]["input"] = json!({"type": "array"});
    let (entry, _) = facets_report(obi).await;
    assert_eq!(entry["status"], "stale");
    assert_eq!(entry["proposal"], json!({"input": current_input}));
    assert!(
        entry["message"]
            .as_str()
            .unwrap()
            .contains("needs a resource the source did not supply")
    );

    let mut obi = facets();
    obi["bindings"]["getFacets.catalog"]["data"]["input"]["query"] = json!({"filter": "filter"});
    let (entry, _) = facets_report(obi).await;
    assert_eq!(entry["status"], "stale");
    assert_eq!(
        entry["proposal"]["data"],
        json!({"path": "/facets", "method": "get", "responseMedia":"application/json", "input": {}})
    );
    assert!(entry.get("reasonCode").is_none());
}

#[tokio::test]
async fn a_repeated_pull_finds_its_own_bindings_current_and_adds_nothing() {
    let document = adopted().await;
    let keys: Vec<_> = document
        .bindings()
        .unwrap()
        .iter()
        .map(|b| b.key().to_owned())
        .collect();
    assert_eq!(
        keys,
        ["createParcel.api", "get_parcels_parcelId.api", "health.api"]
    );
    let (result, pulled) = report(document).await;
    assert!(pulled.complete());
    assert!(result["additions"].as_object().unwrap().is_empty());
    assert!(sdk::added(&pulled.result).is_empty());
    assert_eq!(
        existing(&result),
        keys.iter()
            .map(|key| (key.clone(), "current".to_owned(), None))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn an_offering_inserted_ahead_of_bound_ones_adds_only_itself() {
    let document = adopted().await;
    let mut api: Value = serde_json_compat::from_str(PARCELS).unwrap();
    let mut paths = serde_json_compat::Map::new();
    paths.insert(
        "/alpha".into(),
        json!({"get": {"responses": {"204": {"description": "empty"}}}}),
    );
    paths.extend(api["paths"].as_object().unwrap().clone());
    api["paths"] = Value::Object(paths);
    let moved = edit(
        &document,
        &[Edit::set(
            &["sources", sdk::SOURCE, "data"],
            value(&json!({"document": api.to_string()})),
        )],
    );
    let (result, pulled) = report(moved).await;
    assert!(pulled.complete());
    let added = sdk::added(&pulled.result);
    assert_eq!(added.len(), 1);
    assert_eq!(added[0]["binding"], "get_alpha.api");
    assert!(
        existing(&result)
            .iter()
            .all(|(_, status, _)| status == "current")
    );
}

#[tokio::test]
async fn a_changed_schema_is_proposed_and_what_cannot_be_judged_is_unassessed() {
    // A target whose body schema the projection cannot carry whole: its reference does
    // not resolve here.
    let mut api: Value = serde_json_compat::from_str(PARCELS).unwrap();
    api["paths"]["/lossy"] = json!({"post": {
        "operationId": "lossy",
        "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/missing"}}}},
        "responses": {"204": {"description": "empty"}}
    }});
    let source = data(&api.to_string());
    let document = sdk::pull_new(&OpenApi::default(), KIND_31, &source)
        .await
        .ok()
        .unwrap()
        .document;
    let changed = edit(
        &document,
        &[
            // An input the source no longer describes, on an exact projection.
            Edit::set(
                &["operations", "health", "input"],
                value(&json!({"type": "array"})),
            ),
            // An output the source no longer describes.
            Edit::set(
                &["operations", "get_parcels_parcelId", "output"],
                value(&json!({"type": "array"})),
            ),
            // An input that differs from the projection beside the member whose schema
            // it leaves out.
            Edit::set(
                &["operations", "lossy", "input"],
                value(&json!({"type": "object", "required": ["payload"]})),
            ),
        ],
    );
    let offered = |key: &str, slot: &str| -> Value {
        let operation = document.operation(key).unwrap();
        let schema = if slot == "input" {
            operation.input()
        } else {
            operation.output()
        };
        serde_json_compat::from_str(&schema.unwrap().json().text()).unwrap()
    };
    let (result, pulled) = report(changed).await;
    assert!(pulled.complete());
    assert_eq!(
        existing(&result),
        [
            ("createParcel.api".to_owned(), "current".to_owned(), None),
            (
                "get_parcels_parcelId.api".to_owned(),
                "stale".to_owned(),
                None
            ),
            ("health.api".to_owned(), "stale".to_owned(), None),
            ("lossy.api".to_owned(), "stale".to_owned(), None),
        ]
    );
    let entries = result["report"]["existing"].as_array().unwrap();
    assert_eq!(entries[1]["change"], "breaking");
    assert_eq!(
        entries[1]["proposal"],
        json!({"output": offered("get_parcels_parcelId", "output")})
    );
    assert_eq!(entries[2]["change"], "breaking");
    assert_eq!(
        entries[2]["proposal"],
        json!({"input": offered("health", "input")})
    );
    // The input is judged around `payload`, which the projection does not carry whole: the
    // rest differs, so pull proposes its own input, keeping the operation's own schema for
    // `payload` where it declares one, and names what it left unjudged.
    // The operation's input admits undeclared members, and still does.
    let mut open = offered("lossy", "input");
    let closed = open.as_object_mut().unwrap().remove("additionalProperties");
    assert_eq!(closed, Some(json!(false)));
    // Beside `payload`, which stays unjudged, it takes nothing from callers.
    assert_eq!(entries[3]["change"], "dangerous");
    assert_eq!(entries[3]["proposal"], json!({"input": open}));
    assert_eq!(
        entries[3]["message"],
        r#"The operation's input adds "/properties/payload". Pull leaves the operation's input member payload unjudged, because it leaves out some source constraints."#
    );
    // Nothing is added for a target an existing binding accounts for.
    assert!(sdk::added(&pulled.result).is_empty());
    // An author's refinement of only that member is left unjudged, and said so.
    let body = json!({"type": "object", "properties": {"id": {"type": "string"}}});
    let mut refined = offered("lossy", "input");
    refined["properties"]["payload"] = body.clone();
    let refined = edit(
        &document,
        &[Edit::set(
            &["operations", "lossy", "input"],
            value(&refined),
        )],
    );
    let (result, pulled) = report(refined.clone()).await;
    assert!(!pulled.complete());
    let entries = result["report"]["existing"].as_array().unwrap();
    assert_eq!(entries[3]["status"], "unassessed");
    assert_eq!(
        entries[3]["reasonCode"],
        "openbindings.openapi.only-unjudged-members"
    );
    assert_eq!(
        entries[3]["message"],
        "Pull found no difference outside the unjudged members. Pull leaves the operation's input member payload unjudged, because it leaves out some source constraints."
    );
    // Decision panel row 64. Pull cannot blank an individual member beneath an applicator.
    let composed = edit(
        &refined,
        &[Edit::set(
            &["operations", "lossy", "input"],
            value(&json!({"allOf": [offered("lossy", "input"), {
                "properties": {"payload": body}
            }]})),
        )],
    );
    let (result, _) = report(composed).await;
    assert_eq!(
        result["report"]["existing"][3]["reasonCode"],
        "openbindings.openapi.comparison-around-members-unavailable"
    );
    // When the source changes a part it carries, pull proposes that change and keeps the
    // author's member.
    let mut moved = api.clone();
    moved["paths"]["/lossy"]["post"]["parameters"] =
        json!([{"name": "dry", "in": "query", "schema": {"type": "boolean"}}]);
    let moved = edit(
        &refined,
        &[Edit::set(
            &["sources", sdk::SOURCE, "data"],
            value(&json!({"document": moved.to_string()})),
        )],
    );
    let (result, _) = report(moved).await;
    let lossy = result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["binding"] == "lossy.api")
        .unwrap();
    assert_eq!(lossy["status"], "stale", "{result}");
    assert_eq!(lossy["change"], "dangerous");
    assert_eq!(lossy["proposal"]["input"]["properties"]["payload"], body);
    assert_eq!(
        lossy["proposal"]["input"]["properties"]["dry"],
        json!({"type": "boolean"})
    );
    // An annotation the author added changes nothing the pull would write.
    let mut annotated = offered("health", "input");
    annotated["description"] = json!("Checks the service.");
    let annotated = edit(
        &document,
        &[Edit::set(
            &["operations", "health", "input"],
            value(&annotated),
        )],
    );
    let (result, _) = report(annotated).await;
    assert!(
        existing(&result)
            .iter()
            .all(|(_, status, _)| status == "current")
    );
}

#[tokio::test]
async fn a_change_is_classified_by_its_effect_on_callers() {
    let document = adopted().await;
    let parcels: Value = serde_json_compat::from_str(PARCELS).unwrap();
    let pulled_with = |parameters: Value| {
        let mut api = parcels.clone();
        api["paths"]["/parcels/{parcelId}"]["get"]["parameters"] = parameters;
        edit(
            &document,
            &[Edit::set(
                &["sources", sdk::SOURCE, "data"],
                value(&json!({"document": api.to_string()})),
            )],
        )
    };
    let path =
        json!({"name": "parcelId", "in": "path", "required": true, "schema": {"type": "string"}});
    let query = |required: bool| json!({"name": "parcelId", "in": "query", "required": required, "schema": {"type": "string"}});
    let fields = json!({"name": "fields", "in": "query", "schema": {"type": "string"}});
    for (parameters, change, slots) in [
        // A new optional parameter: a caller of the old input is unaffected.
        (json!([path, query(false), fields]), "dangerous", Some(2)),
        // Requiring the parameter excludes an old input. For removal the SDK gives no incompatible verdict.
        (json!([path, query(true)]), "breaking", None),
        (json!([path]), "dangerous", Some(0)),
    ] {
        let (result, _) = report(pulled_with(parameters.clone())).await;
        let entry = result["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["binding"] == "get_parcels_parcelId.api")
            .unwrap()
            .clone();
        assert_eq!(entry["status"], "stale", "{parameters}");
        assert_eq!(entry["change"], change, "{parameters}");
        // The member map is pull's, so a proposal carries the data pull would write now
        // when its slots change.
        let data = entry["proposal"].get("data");
        assert_eq!(
            data.map(|d| d["input"]["query"].as_object().map_or(0, |q| q.len())),
            slots,
            "{parameters}"
        );
        assert!(entry["proposal"]["input"].is_object(), "{parameters}");
    }
}

#[tokio::test]
async fn bindings_naming_no_target_are_unmatched_and_adapted_ones_unassessed() {
    let document = adopted().await;
    let binding =
        |data: Value| value(&json!({"operation": "health", "source": sdk::SOURCE, "data": data}));
    let changed = edit(
        &document,
        &[
            Edit::set(
                &["bindings", "gone"],
                binding(json!({"path": "/gone", "method": "get"})),
            ),
            Edit::set(&["bindings", "text"], binding(json!("/health get"))),
            Edit::set(
                &["bindings", "shouted"],
                binding(json!({"path": "/health", "method": "GET"})),
            ),
            Edit::set(
                &["bindings", "adapted"],
                binding(json!({"path": "/health", "method": "get", "output": "$"})),
            ),
            Edit::set(
                &["bindings", "adapted-bodyless"],
                binding(json!({
                    "path": "/health", "method": "get", "output": "$",
                    "input": {"body": "payload"}
                })),
            ),
            Edit::set(
                &["bindings", "adapted-unmatched"],
                binding(json!({
                    "path": "/health", "method": "get", "output": "$",
                    "responseMedia": "image/png"
                })),
            ),
            Edit::set(
                &["bindings", "unparsed"],
                binding(json!({"path": "/health", "method": "get", "output": "$ +"})),
            ),
            Edit::set(
                &["bindings", "undefined"],
                binding(json!({"path": "/health", "method": "get", "operationId": "health"})),
            ),
            Edit::set(
                &["bindings", "gone-undefined"],
                binding(json!({"path": "/gone", "method": "get", "operationId": "gone"})),
            ),
            Edit::set(
                &["bindings", "mapped"],
                value(
                    &json!({"operation": "get_parcels_parcelId", "source": sdk::SOURCE, "data":
                    {"path": "/parcels/{parcelId}", "method": "get", "responseMedia":"application/json", "input": {"path": {"parcelId": "id"}, "query": {"parcelId": "near"}}}}),
                ),
            ),
            Edit::set(
                &["bindings", "native"],
                binding(json!({"path": "/health", "method": "get"})),
            ),
            Edit::set(
                &["bindings", "keyed"],
                binding(
                    json!({"path": "/health", "method": "get", "input": {}, "failure": ["404"], "x-note": 1}),
                ),
            ),
        ],
    );
    let (result, pulled) = report(changed).await;
    let entries = existing(&result);
    let status = |key: &str| {
        entries
            .iter()
            .find(|(binding, _, _)| binding == key)
            .map(|(_, status, reason)| (status.as_str(), reason.as_deref()))
            .unwrap()
    };
    assert_eq!(
        status("gone"),
        ("unmatched", Some("openbindings.openapi.target-absent"))
    );
    assert_eq!(
        status("shouted"),
        ("unmatched", Some("openbindings.openapi.target-absent"))
    );
    assert_eq!(
        status("text"),
        (
            "unmatched",
            Some("openbindings.openapi.binding-data-unrecognized")
        )
    );
    assert_eq!(
        status("adapted"),
        ("unassessed", Some("openbindings.openapi.output-adapted"))
    );
    // A binding that every call refuses, whatever its input, is not told to keep an expression.
    assert_eq!(
        status("adapted-bodyless"),
        (
            "unassessed",
            Some("openbindings.openapi.member-map-unusable")
        )
    );
    assert_eq!(
        status("adapted-unmatched"),
        (
            "unassessed",
            Some("openbindings.openapi.response-media-unmatched")
        )
    );
    assert_eq!(
        status("unparsed"),
        (
            "unassessed",
            Some("openbindings.openapi.binding-data-invalid")
        )
    );
    // A member the kinds do not define makes the data not valid under the kind: it still
    // names its target, which cannot be judged.
    assert_eq!(
        status("undefined"),
        (
            "unassessed",
            Some("openbindings.openapi.binding-data-invalid")
        )
    );
    // A member map an author shaped is left as written, since the wire requires nothing new
    // here, and judged through itself: it gives the operation an input of `id` and `near`.
    // The operation's input, written for pull's own map, lacks `id`. Its members that the map
    // does not take stay.
    assert_eq!(status("mapped"), ("stale", None));
    let mapped = result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["binding"] == "mapped")
        .unwrap();
    assert_eq!(
        mapped["proposal"],
        json!({"input": {"type": "object",
            "properties": {"id": {"type": "string"}, "near": {"type": "string"},
                "parcelId": {"type": "string"}, "query_parcelId": {"type": "string"}},
            "required": ["id", "parcelId"], "additionalProperties": false}})
    );
    assert_eq!(mapped["change"], "breaking");
    // So is an input passed as the native request.
    assert_eq!(
        status("native"),
        ("unassessed", Some("openbindings.openapi.input-not-mapped"))
    );
    // `failure` keys and extension members leave the member map and schemas as pull
    // writes them.
    assert_eq!(status("keyed"), ("current", None));
    assert_eq!(
        status("gone-undefined"),
        ("unmatched", Some("openbindings.openapi.target-absent"))
    );
    assert_eq!(status("health.api"), ("current", None));
    assert_eq!(entries.len(), 15);
    assert!(sdk::added(&pulled.result).is_empty());
}

#[tokio::test]
async fn an_existing_operation_with_the_offered_schemas_is_reused() {
    let first = adopted().await;
    let input = first.operation("health").unwrap().input().unwrap().json();
    // `health` is already realized through another source, with the same schemas.
    let elsewhere = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"ping":{{"aliases":["health"],"input":{input}}}}},"sources":{{"{source}":{{"kind":"{KIND_31}","data":{data}}},"other":{{"kind":"example.other@1"}}}},"bindings":{{"ping.other":{{"operation":"ping","source":"other"}}}}}}"#,
        input = input.text(),
        source = sdk::SOURCE,
        data = data(PARCELS),
    );
    let (result, pulled) = report(sdk::conformant(&elsewhere)).await;
    let added = sdk::added(&pulled.result);
    let reused: Vec<_> = added.iter().filter(|a| a.get("reused").is_some()).collect();
    assert_eq!(reused.len(), 1);
    assert_eq!(reused[0]["binding"], "health.api");
    assert_eq!(reused[0]["operation"], "ping");
    assert!(result["additions"]["operations"].get("health").is_none());
    assert_eq!(
        pulled
            .document
            .binding("health.api")
            .unwrap()
            .operation_key(),
        "ping"
    );
    // Another source's binding is not this pull's to report.
    assert!(existing(&result).is_empty());
}

#[tokio::test]
async fn an_existing_operation_with_other_schemas_is_a_conflict() {
    let document = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"health":{{"description":"Authored"}}}},"sources":{{"{source}":{{"kind":"{KIND_31}","data":{data}}}}}}}"#,
        source = sdk::SOURCE,
        data = data(PARCELS),
    );
    let (result, pulled) = report(sdk::conformant(&document)).await;
    let conflict = result["report"]["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["status"] == "conflict")
        .unwrap();
    assert_eq!(conflict["item"], "operations/health");
    assert_eq!(conflict["existing"], "operations/health");
    assert!(conflict["offered"]["input"].is_object());
    assert!(conflict["offered"].get("output").is_none());
    // The author's operation is untouched and nothing else is bound to it.
    assert!(pulled.document.binding("health.api").is_none());
    assert_eq!(
        pulled
            .document
            .operation("health")
            .unwrap()
            .description()
            .as_deref(),
        Some("Authored")
    );
    assert_eq!(sdk::added(&pulled.result).len(), 2);
}

#[tokio::test]
async fn an_occupied_binding_key_is_disclosed_not_renamed() {
    let document = format!(
        r#"{{"openbindings":"0.2.0","operations":{{"status":{{}}}},"sources":{{"{source}":{{"kind":"{KIND_31}","data":{data}}},"other":{{"kind":"example.other@1"}}}},"bindings":{{"health.api":{{"operation":"status","source":"other"}}}}}}"#,
        source = sdk::SOURCE,
        data = data(PARCELS),
    );
    let (result, pulled) = report(sdk::conformant(&document)).await;
    assert!(!pulled.complete());
    let omitted = &result["report"]["omitted"][0];
    assert_eq!(omitted["status"], "implementation-unsupported");
    assert_eq!(
        omitted["reasonCode"],
        "openbindings.openapi.binding-key-occupied"
    );
    assert_eq!(omitted["item"], "operations/health");
    assert!(omitted.get("existing").is_none());
    // The report names the binding that holds the key, and its source.
    assert_eq!(
        omitted["message"],
        "The generated binding key health.api is already held by a binding of source other. Correct the OBI document at \"/bindings/health.api\"."
    );
    assert_eq!(omitted["details"]["binding"], "bindings/health.api");
    assert_eq!(sdk::added(&pulled.result).len(), 2);
    assert_eq!(
        pulled.document.binding("health.api").unwrap().source_key(),
        "other"
    );
}

#[tokio::test]
async fn a_replaced_source_proposes_the_moved_health_target_under_its_key() {
    let document = adopted().await;
    let mut api: Value = serde_json_compat::from_str(PARCELS).unwrap();
    let health = api["paths"]["/health"].take();
    api["paths"].as_object_mut().unwrap().remove("/health");
    api["paths"]["/status"] = health;
    let replaced = edit(
        &document,
        &[Edit::set(
            &["sources", sdk::SOURCE, "data"],
            value(&json!({"document": api.to_string()})),
        )],
    );
    let (result, pulled) = report(replaced).await;
    assert!(pulled.complete());
    let row = result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["binding"] == "health.api")
        .unwrap();
    assert_eq!(row["status"], "stale");
    assert_eq!(
        row["proposal"],
        json!({"data":{"method":"get","path":"/status","input":{}}})
    );
    assert_eq!(
        row["message"],
        "The source operation moved from GET /health to GET /status."
    );
    assert_eq!(result["report"]["omitted"], json!([]));
}

#[tokio::test]
async fn a_parameter_schema_is_carried_whole_with_its_annotations_and_constraints() {
    use openbindings_openapi::KIND_30;
    for (kind, version, annotations, carried) in [
        (
            KIND_31,
            "3.1.2",
            json!({"title": "Query", "description": "Search text", "$comment": "free text",
                   "examples": ["parcel"], "default": "a", "deprecated": false,
                   "readOnly": false, "writeOnly": false, "example": "parcel",
                   "externalDocs": {"url": "https://docs.example.test"}}),
            None,
        ),
        // OpenAPI 3.0's `nullable: false` is its default and has no JSON Schema keyword.
        (
            KIND_30,
            "3.0.4",
            json!({"title": "Query", "description": "Search text", "example": "parcel",
                   "default": "a", "deprecated": false, "readOnly": false,
                   "writeOnly": false, "nullable": false,
                   "externalDocs": {"url": "https://docs.example.test"}}),
            Some("nullable"),
        ),
    ] {
        let source = |schema: Value| {
            data(
                &json!({
                    "openapi": version,
                    "info": {"title": "Annotations", "version": "1"},
                    "servers": [{"url": "https://api.example.test"}],
                    "paths": {"/items": {"get": {
                        "parameters": [{"name": "q", "in": "query", "schema": schema}],
                        "responses": {"204": {"description": "empty"}}
                    }}}
                })
                .to_string(),
            )
        };
        let mut annotated = annotations.clone();
        annotated["type"] = json!("string");
        let mut constrained = annotated.clone();
        constrained["maxLength"] = json!(3);
        for schema in [annotated, constrained] {
            let first = sdk::pull_new(&OpenApi::default(), kind, &source(schema.clone()))
                .await
                .ok()
                .unwrap();
            assert!(first.lossless(), "{version} {schema}");
            let mut expected = schema.clone();
            expected.as_object_mut().unwrap().remove("example");
            expected["examples"] = json!(["parcel"]);
            if let Some(dropped) = carried {
                expected.as_object_mut().unwrap().remove(dropped);
            }
            let input: Value = serde_json_compat::from_str(
                first
                    .document
                    .operation("get_items")
                    .unwrap()
                    .input()
                    .unwrap()
                    .json()
                    .text()
                    .as_ref(),
            )
            .unwrap();
            assert_eq!(input["properties"]["q"], expected, "{version}");
            // An author's input that differs from the exact projection is stale.
            let changed = edit(
                &first.document,
                &[Edit::set(
                    &["operations", "get_items", "input"],
                    value(&json!({"type": "object"})),
                )],
            );
            let (result, _) = report(changed).await;
            let (_, status, reason) = existing(&result).remove(0);
            assert_eq!((status.as_str(), reason), ("stale", None), "{version}");
        }
    }
}

/// A document whose one operation `op` declares no input, with `bindings` bindings of
/// the source realizing it at `GET /items` through the member map pull writes, a target
/// with `parameters` exactly projected query parameters.
fn many_stale_bindings(parameters: usize, bindings: usize) -> ConformantDocument {
    let parameters: Vec<Value> = (0..parameters)
        .map(|n| json!({"name": format!("q{n}"), "in": "query", "schema": {"type": "string"}}))
        .collect();
    let source = data(
        &json!({
            "openapi": "3.1.2",
            "info": {"title": "Wide", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/items": {"get": {
                "parameters": parameters,
                "responses": {"204": {"description": "empty"}}
            }}}
        })
        .to_string(),
    );
    let map: serde_json_compat::Map<String, Value> = (0..parameters.len())
        .map(|n| (format!("q{n}"), json!(format!("q{n}"))))
        .collect();
    let bindings: serde_json_compat::Map<String, Value> = (0..bindings)
        .map(|n| {
            (
                format!("b{n}"),
                json!({"operation": "op", "source": sdk::SOURCE,
                       "data": {"path": "/items", "method": "get", "input": {"query": map}}}),
            )
        })
        .collect();
    sdk::conformant(
        &json!({
            "openbindings": "0.2.0",
            "operations": {"op": {}},
            "sources": {sdk::SOURCE: {"kind": KIND_31, "data": serde_json_compat::from_str::<Value>(&source).unwrap()}},
            "bindings": bindings
        })
        .to_string(),
    )
}

#[tokio::test]
async fn a_report_beyond_the_result_budget_fails_even_with_nothing_added() {
    // Each stale binding copies the target's proposed input, about 2.5 KiB here.
    let mut options = openbindings_openapi::Options::default();
    options.result_bytes = 64 << 10;
    let provider = OpenApi::new(options).unwrap();
    let within = sdk::pull_document(&provider, many_stale_bindings(64, 4), sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    let result = sdk::result_json(&within.result);
    assert!(result["additions"].as_object().unwrap().is_empty());
    assert_eq!(existing(&result).len(), 4);
    assert!(
        existing(&result)
            .iter()
            .all(|(_, status, _)| status == "stale")
    );
    // Sixty such entries are more than the budget: the pull fails before building them
    // all, although it adds nothing.
    let error = sdk::pull(&provider, many_stale_bindings(64, 60), sdk::SOURCE)
        .await
        .err()
        .map(sdk::operational)
        .unwrap();
    assert_eq!(
        (error.kind(), error.code()),
        (openbindings_openapi::ErrorKind::Limit, "pull-report-limit")
    );
}

/// Each existing entry's binding or schema, with its status.
fn statuses(result: &Value) -> Vec<(String, String)> {
    result["report"]["existing"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let item = match (entry["binding"].as_str(), entry["schema"].as_str()) {
                (Some(binding), _) => format!("bindings/{binding}"),
                (_, Some(schema)) => format!("schemas/{schema}"),
                _ => panic!("{entry}"),
            };
            (item, entry["status"].as_str().unwrap().to_owned())
        })
        .collect()
}

#[tokio::test]
async fn a_schema_the_document_holds_under_another_name_is_not_judged_by_the_offered_key() {
    // The Source Puller's reference rule: a reference spelled differently on the two sides
    // is followed, and a change behind a reference is reported once, at its target's own
    // entry. A document that holds the source's `Item` as `WarehouseItem`, beside an `Item`
    // of its own, relies on nothing under `Item`, so that entry is not listed; the
    // `Supplier` both spell alike is.
    let stock = json!({
        "openapi": "3.1.2",
        "info": {"title": "Stock", "version": "1"},
        "servers": [{"url": "https://stock.example.test"}],
        "paths": {"/stock/{sku}": {"get": {
            "operationId": "getStock",
            "parameters": [{"name": "sku", "in": "path", "required": true, "schema": {"type": "string"}}],
            "responses": {"200": {"description": "ok", "content": {"application/json": {
                "schema": {"$ref": "#/components/schemas/Item"}
            }}}}
        }}},
        "components": {"schemas": {
            "Item": {"type": "object", "properties": {
                "sku": {"type": "string"},
                "supplier": {"$ref": "#/components/schemas/Supplier"}
            }},
            "Supplier": {"type": "object", "properties": {"name": {"type": "string"}}}
        }}
    })
    .to_string();
    let adopted = sdk::pull_new(&OpenApi::default(), KIND_31, &data(&stock))
        .await
        .ok()
        .unwrap()
        .document;
    let item = adopted.schema("Item").unwrap().json().text().into_owned();
    // Control: a reference spelled alike on both sides is a leaf, listed at the top level
    // and nested, and a change behind the nested one is reported at its own entry.
    let (result, pulled) = report(adopted.clone()).await;
    assert!(pulled.complete());
    assert_eq!(
        statuses(&result),
        [
            ("bindings/getStock.api".to_owned(), "current".to_owned()),
            ("schemas/Item".to_owned(), "current".to_owned()),
            ("schemas/Supplier".to_owned(), "current".to_owned()),
        ]
    );
    let changed = edit(
        &adopted,
        &[Edit::set(
            &["schemas", "Supplier"],
            value(&json!({"type": "object"})),
        )],
    );
    let (result, _) = report(changed).await;
    assert_eq!(
        statuses(&result),
        [
            ("bindings/getStock.api".to_owned(), "current".to_owned()),
            ("schemas/Item".to_owned(), "current".to_owned()),
            ("schemas/Supplier".to_owned(), "stale".to_owned()),
        ]
    );
    // The document holds the source's `Item` as `WarehouseItem`, and another `Item`.
    let renamed = edit(
        &adopted,
        &[
            Edit::set(
                &["schemas", "WarehouseItem"],
                JsonValue::parse(item).unwrap(),
            ),
            Edit::set(&["schemas", "Item"], value(&json!({"type": "string"}))),
            Edit::set(
                &["operations", "getStock", "output"],
                value(&json!({"$ref": "#/schemas/WarehouseItem"})),
            ),
        ],
    );
    let (result, pulled) = report(renamed).await;
    assert!(pulled.complete(), "{result}");
    assert_eq!(
        statuses(&result),
        [
            ("bindings/getStock.api".to_owned(), "current".to_owned()),
            ("schemas/Supplier".to_owned(), "current".to_owned()),
            ("schemas/WarehouseItem".to_owned(), "current".to_owned()),
        ]
    );
    assert!(result["additions"].as_object().unwrap().is_empty());
}

/// Five operations share the source's PickSlip, as in the r3-lifecycle case. One binding
/// maps the response body to a member. Another sends PickSlip as a request body.
async fn shared_pick_slip() -> (Value, Value) {
    let reference = json!({"$ref": "#/components/schemas/PickSlip"});
    let mut api = json!({
        "openapi": "3.1.2", "info": {"title": "Fulfillment", "version": "1"},
        "servers": [{"url": "https://stock.example.test"}],
        "paths": {},
        "components": {"schemas": {"PickSlip": {
            "type": "object", "properties": {"id": {"type": "string"}}
        }}}
    });
    for (key, path) in [
        ("getItem", "/item"),
        ("getQueue", "/queue"),
        ("getDesk", "/desk"),
        ("getArchived", "/archived"),
    ] {
        api["paths"][path] = json!({"get": {
            "operationId": key,
            "responses": {"200": {"description": "ok", "content": {"application/json": {"schema": reference}}}}
        }});
    }
    api["paths"]["/save"] = json!({"post": {
        "operationId": "saveItem", "requestBody": {"required": true, "content": {"application/json": {"schema": reference}}},
        "responses": {"204": {"description": "saved"}}
    }});
    let adopted = sdk::pull_new(&OpenApi::default(), KIND_31, &data(&api.to_string()))
        .await
        .ok()
        .unwrap();
    let mut doc: Value = serde_json_compat::from_str(&adopted.text()).unwrap();
    doc["schemas"]["DeskTicket"] = doc["schemas"]
        .as_object_mut()
        .unwrap()
        .remove("PickSlip")
        .unwrap();
    let ticket = json!({"$ref": "#/schemas/DeskTicket"});
    for key in ["getItem", "getQueue", "getDesk"] {
        doc["operations"][key]["output"] = ticket.clone();
    }
    doc["operations"]["saveItem"]["input"]["properties"]["payload"] = ticket.clone();
    doc["bindings"]["getArchived.api"]["data"]["output"] = json!({"body": "ticket"});
    doc["operations"]["getArchived"]["output"] = json!({
        "type": "object", "properties": {"ticket": ticket},
        "additionalProperties": false, "required": ["ticket"]
    });
    api["components"]["schemas"]["PickSlip"]["properties"]["bin"] = json!({"type": "integer"});
    doc["sources"]["api"]["data"]["document"] = json!(api.to_string());
    (api, doc)
}

#[tokio::test]
async fn a_shared_renamed_schema_gets_one_proposal_at_the_documents_name() {
    let (mut api, mut doc) = shared_pick_slip().await;
    let (result, _) = report(sdk::conformant(&doc.to_string())).await;
    let entries = result["report"]["existing"].as_array().unwrap();
    let bindings: Vec<_> = entries
        .iter()
        .filter(|entry| entry.get("binding").is_some())
        .collect();
    assert_eq!(bindings.len(), 5, "{result}");
    assert!(
        bindings.iter().all(|entry| entry["status"] == "current"),
        "{result}"
    );
    let proposals: Vec<_> = result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry.get("proposal").is_some())
        .collect();
    assert_eq!(proposals.len(), 1, "{result}");
    assert_eq!(proposals[0]["schema"], "DeskTicket");
    assert_eq!(
        proposals[0]["proposal"]["schema"]["properties"]["bin"],
        json!({"type": "integer"})
    );
    assert_eq!(result["additions"], json!({}));

    // Applying just that proposal settles every binding that shares the reference.
    doc["schemas"]["DeskTicket"] = proposals[0]["proposal"]["schema"].clone();
    let (result, _) = report(sdk::conformant(&doc.to_string())).await;
    assert!(
        result["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["status"] == "current"),
        "{result}"
    );

    assert!(
        result["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["schema"] == "DeskTicket" && row["status"] == "current"),
        "{result}"
    );

    // A new constraint on one output still keeps its reference to the renamed schema.
    api["paths"]["/item"]["get"]["responses"]["200"]["content"]["application/json"]["schema"]["required"] =
        json!(["bin"]);
    doc["sources"]["api"]["data"]["document"] = json!(api.to_string());
    let (result, _) = report(sdk::conformant(&doc.to_string())).await;
    let item = result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["binding"] == "getItem.api")
        .unwrap();
    assert_eq!(
        item["proposal"]["output"],
        json!({"$ref": "#/schemas/DeskTicket", "required": ["bin"]}),
        "{result}"
    );
    assert_eq!(result["additions"], json!({}));
}

#[tokio::test]
async fn inlining_one_success_branch_leaves_the_shared_error_schema_assessable() {
    let api = json!({"openapi":"3.0.4","info":{"title":"Catalog","version":"1"},
    "components":{"schemas":{"Item":{"type":"string"},"Error":{"type":"integer"}}},
    "paths":{"/items":{"post":{"operationId":"createItem","responses":{
        "201":{"description":"created","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Item"}}}},
        "default":{"description":"error","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Error"}}}}
    }}}}});
    let pulled = sdk::pull_new(
        &OpenApi::default(),
        openbindings_openapi::KIND_30,
        &data(&api.to_string()),
    )
    .await
    .ok()
    .unwrap();
    let mut doc: Value = serde_json_compat::from_str(&pulled.text()).unwrap();
    doc["schemas"].as_object_mut().unwrap().remove("Item");
    let error = json!({"$ref":"#/schemas/Error"});
    let inline = json!({"type":"string","maxLength":4});
    for branches in [json!([inline, error]), json!([error, inline])] {
        doc["operations"]["createItem"]["output"] = json!({"anyOf":branches});
        let (result, _) = report(sdk::conformant(&doc.to_string())).await;
        let rows = result["report"]["existing"].as_array().unwrap();
        let binding = rows
            .iter()
            .find(|row| row["binding"] == "createItem.api")
            .unwrap();
        assert_eq!(binding["status"], "stale", "{result}");
        assert_eq!(
            binding["proposal"]["output"]["anyOf"],
            json!([{"$ref":"#/schemas/Item"},error])
        );
        let schema = rows.iter().find(|row| row["schema"] == "Error").unwrap();
        assert_eq!(schema["status"], "current", "{result}");
        assert_eq!(
            result["additions"]["schemas"]["Item"],
            json!({"type":"string"})
        );
    }
}

#[tokio::test]
async fn conflicting_reference_names_leave_the_schema_change_unassessed() {
    let (_, mut doc) = shared_pick_slip().await;
    doc["schemas"]["DispatchTicket"] = doc["schemas"]["DeskTicket"].clone();
    doc["operations"]["getQueue"]["output"] = json!({"$ref": "#/schemas/DispatchTicket"});
    let (result, pulled) = report(sdk::conformant(&doc.to_string())).await;
    assert!(!pulled.complete(), "{result}");
    assert_eq!(result["additions"], json!({}));
    let entries = result["report"]["existing"].as_array().unwrap();
    assert!(
        entries.iter().all(|entry| entry.get("proposal").is_none()),
        "{result}"
    );
    for key in ["DeskTicket", "DispatchTicket"] {
        let entry = entries.iter().find(|entry| entry["schema"] == key).unwrap();
        assert_eq!(entry["status"], "unassessed");
        assert_eq!(
            entry["reasonCode"],
            "openbindings.openapi.schema-reference-ambiguous"
        );
        let message = entry["message"].as_str().unwrap();
        assert!(
            message.contains("DeskTicket") && message.contains("DispatchTicket"),
            "{message}"
        );
    }
}

#[tokio::test]
async fn a_change_below_a_renamed_schema_is_proposed_at_the_nested_target() {
    let (mut api, mut doc) = shared_pick_slip().await;
    api["components"]["schemas"]["Bin"] = json!({"type": "integer"});
    api["components"]["schemas"]["PickSlip"]["properties"]["bin"] =
        json!({"$ref": "#/components/schemas/Bin"});
    doc["schemas"]["DeskBin"] = json!({"type": "string"});
    doc["schemas"]["DeskTicket"]["properties"]["bin"] = json!({"$ref": "#/schemas/%44eskBin"});
    doc["sources"]["api"]["data"]["document"] = json!(api.to_string());

    let (result, _) = report(sdk::conformant(&doc.to_string())).await;
    let entries = result["report"]["existing"].as_array().unwrap();
    let proposals: Vec<_> = entries
        .iter()
        .filter(|entry| entry.get("proposal").is_some())
        .collect();
    assert_eq!(proposals.len(), 1, "{result}");
    assert_eq!(proposals[0]["schema"], "DeskBin");
    assert_eq!(
        proposals[0]["proposal"]["schema"],
        json!({"type": "integer"})
    );
    let parent = entries
        .iter()
        .find(|entry| entry["schema"] == "DeskTicket")
        .unwrap();
    assert_eq!(parent["status"], "current");
    assert_eq!(result["additions"], json!({}));
}

#[tokio::test]
async fn the_binding_s_selected_media_determines_its_projected_input() {
    // OA31-033 selects the request representation by the binding's authored media.
    let mut api = json!({
        "openapi": "3.1.0",
        "info": {"title": "Notes", "version": "1"},
        "servers": [{"url": "https://notes.example"}],
        "paths": {
            "/notes/{id}/text": {"put": {
                "operationId": "putNoteText",
                "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
                "requestBody": {"required": true, "content": {"text/plain": {"schema": {"type": "string"}}}},
                "responses": {"204": {"description": "ok"}}
            }},
            "/notes": {"post": {
                "operationId": "createNote",
                "requestBody": {"required": true, "content": {
                    "application/json": {"schema": {"type": "object"}},
                    "text/plain": {"schema": {"type": "string"}},
                    "text/xml": {"schema": {"$ref": "#/components/schemas/Payload"}}
                }},
                "responses": {"204": {"description": "ok"}}
            }}
        }
    });
    api["components"] = json!({"schemas":{"Payload":{"type":"object"}}});
    let document = sdk::pull_new(&OpenApi::default(), KIND_31, &data(&api.to_string()))
        .await
        .ok()
        .unwrap()
        .document;
    let media = |binding: &str, media: &str| {
        Edit::set(
            &["bindings", binding, "data", "media"],
            value(&json!(media)),
        )
    };
    let entry = |result: &Value, key: &str| {
        result["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["binding"] == key)
            .unwrap()
            .clone()
    };
    let authored = edit(
        &document,
        &[
            media("putNoteText.api", "text/plain; charset=utf-8"),
            media("createNote.api", "application/json; charset=utf-8"),
        ],
    );
    let (result, _) = report(authored.clone()).await;
    assert_eq!(
        existing(&result),
        [
            ("createNote.api".to_owned(), "current".to_owned(), None),
            ("putNoteText.api".to_owned(), "current".to_owned(), None),
        ]
    );
    // A change pull proposes keeps the author's `media` where pull writes it.
    api["paths"]["/notes/{id}/text"]["put"]["parameters"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "draft", "in": "query", "schema": {"type": "boolean"}}));
    let moved = edit(
        &authored,
        &[Edit::set(
            &["sources", sdk::SOURCE, "data"],
            value(&json!({"document": api.to_string()})),
        )],
    );
    let (result, _) = report(moved).await;
    let put = entry(&result, "putNoteText.api");
    assert_eq!(put["status"], "stale");
    assert_eq!(put["change"], "dangerous");
    assert_eq!(
        put["proposal"]["data"],
        json!({"path": "/notes/{id}/text", "method": "put", "media": "text/plain; charset=utf-8",
            "input": {"path": {"id": "id"}, "query": {"draft": "draft"}, "body": "payload"}})
    );
    let xml = edit(&document, &[media("createNote.api", "text/xml")]);
    let (result, _) = report(xml).await;
    let create = entry(&result, "createNote.api");
    assert_eq!(create["status"], "stale");
    assert_eq!(
        create["proposal"]["input"]["properties"]["payload"],
        json!({"type":"string"})
    );
    assert!(create.to_string().contains("text-body-type"));
    let other = edit(&document, &[media("createNote.api", "text/plain")]);
    let (result, _) = report(other.clone()).await;
    let create = entry(&result, "createNote.api");
    assert_eq!(create["status"], "stale", "{create}");
    let input = &create["proposal"]["input"];
    assert_eq!(input["properties"]["payload"], json!({"type":"string"}));
    let applied = edit(
        &other,
        &[Edit::set(
            &["operations", "createNote", "input"],
            value(input),
        )],
    );
    let (checked, _) = report(applied).await;
    assert_eq!(entry(&checked, "createNote.api")["status"], "current");
    // A newly required parameter and the selected text body can be adopted together.
    api["paths"]["/notes"]["post"]["parameters"] =
        json!([{"name": "version", "in": "query", "required": true, "schema": {"type": "string"}}]);
    let moved = edit(
        &other,
        &[Edit::set(
            &["sources", sdk::SOURCE, "data"],
            value(&json!({"document": api.to_string()})),
        )],
    );
    let (result, _) = report(moved).await;
    let create = entry(&result, "createNote.api");
    assert_eq!(create["status"], "stale", "{result}");
    assert_eq!(create["change"], "breaking");
    assert_eq!(create["proposal"]["data"]["media"], "text/plain");
    assert_eq!(
        create["proposal"]["data"]["input"],
        json!({"query": {"version": "version"}, "body": "payload"})
    );
    assert_eq!(
        create["proposal"]["input"],
        json!({"type": "object", "properties": {"payload": {"type": "string"}, "version": {"type": "string"}},
            "required": ["version", "payload"], "additionalProperties": false})
    );
    // Only the author may replace a withdrawn media election.
    let unmatched = edit(&document, &[media("putNoteText.api", "application/json")]);
    let (result, _) = report(unmatched).await;
    let put = entry(&result, "putNoteText.api");
    assert_eq!(put["status"], "unassessed");
    assert_eq!(put["reasonCode"], "openbindings.openapi.media-unmatched");
    assert!(put.get("proposal").is_none());
}

#[tokio::test]
async fn bindings_to_one_target_judge_each_authored_body_slot_under_its_selected_key() {
    for (kind, version) in [(KIND_31, "3.1.0"), (openbindings_openapi::KIND_30, "3.0.3")] {
        let selected = "application/vnd.notes+json; version=2";
        let description = json!({
            "openapi": version, "info": {"title": "Notes", "version": "1"},
            "paths": {"/notes": {"post": {
                "operationId": "create",
                "requestBody": {"required": true, "content": {
                    "application/json": {"schema": {"type": "integer"}},
                    "application/vnd.notes+json": {"schema": {"type": "boolean"}},
                    "application/*": {"schema": {"type": "number"}}
                }},
                "responses": {"204": {"description": "ok"}}
            }}}
        });
        let mut doc = json!({
            "openbindings": "0.2.0",
            "sources": {sdk::SOURCE: {"kind": kind, "data": {"document": description}}},
            "bindings": {}, "operations": {}
        });
        for (name, media) in [("standard", "application/json"), ("vendor", selected)] {
            doc["operations"][name] = json!({"input": {"type":"object", "properties":{"body":{}},
                "required":["body"], "additionalProperties":false}});
            doc["bindings"][format!("{name}.api")] = json!({"operation":name,"source":sdk::SOURCE,
                "data":{"path":"/notes","method":"post","media":media,"input":{"body":"body"}}});
        }
        let (result, _) = report(sdk::conformant(&doc.to_string())).await;
        let rows = result["report"]["existing"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for (name, schema) in [("standard", "integer"), ("vendor", "boolean")] {
            let row = rows
                .iter()
                .find(|r| r["binding"] == format!("{name}.api"))
                .unwrap();
            assert_eq!(row["status"], "stale", "{row}");
            let input = &row["proposal"]["input"];
            assert_eq!(
                input["properties"],
                json!({"body":{"type":schema}}),
                "{row}"
            );
            assert!(row["proposal"].get("data").is_none(), "{row}");
            doc["operations"][name]["input"] = input.clone();
        }
        let (after, _) = report(sdk::conformant(&doc.to_string())).await;
        assert!(
            existing(&after)
                .iter()
                .all(|(_, status, _)| status == "current"),
            "{after}"
        );
        doc["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/notes"]["post"]["requestBody"]
            ["content"]["application/json"]["schema"] = json!({"type":"string"});
        let (changed, _) = report(sdk::conformant(&doc.to_string())).await;
        let rows = changed["report"]["existing"].as_array().unwrap();
        assert_eq!(
            rows.iter().find(|r| r["binding"] == "vendor.api").unwrap()["status"],
            "current"
        );
        assert_eq!(
            rows.iter()
                .find(|r| r["binding"] == "standard.api")
                .unwrap()["status"],
            "stale"
        );
    }
}

#[tokio::test]
async fn one_wildcard_key_can_send_json_or_octets() {
    let description = json!({"openapi":"3.1.0","info":{"title":"Files","version":"1"},"paths":{
        "/file":{"post":{"operationId":"upload","requestBody":{"required":true,"content":{
            "*/*":{"schema":{"type":"integer"}}}},"responses":{"204":{"description":"ok"}}}}
    }});
    let pulled = sdk::pull_new(
        &OpenApi::default(),
        KIND_31,
        &data(&description.to_string()),
    )
    .await
    .ok()
    .unwrap();
    let mut doc: Value = serde_json_compat::from_str(&pulled.text()).unwrap();
    assert_eq!(
        doc["operations"]["upload"]["input"]["properties"]["payload"],
        json!({"type":"integer"})
    );
    doc["bindings"]["upload.api"]["data"]["media"] = json!("application/octet-stream");
    let (result, _) = report(sdk::conformant(&doc.to_string())).await;
    let row = &result["report"]["existing"][0];
    assert_eq!(row["status"], "stale", "{row}");
    let input = &row["proposal"]["input"];
    assert_eq!(
        input["properties"]["payload"],
        json!({"type":"string","contentEncoding":"base64"})
    );
    doc["operations"]["upload"]["input"] = input.clone();
    let (after, _) = report(sdk::conformant(&doc.to_string())).await;
    assert_eq!(
        after["report"]["existing"][0]["status"], "current",
        "{after}"
    );
    // An existing operation passing its native request has no body slot to judge.
    doc["bindings"]["upload.api"]["data"]
        .as_object_mut()
        .unwrap()
        .remove("input");
    let (native, _) = report(sdk::conformant(&doc.to_string())).await;
    let row = &native["report"]["existing"][0];
    assert_eq!(
        row["reasonCode"], "openbindings.openapi.input-not-mapped",
        "{row}"
    );
    assert!(row.get("proposal").is_none(), "{row}");
}

#[tokio::test]
async fn a_member_newly_required_at_any_depth_is_breaking() {
    // The source-puller interface's `breaking`: a caller that satisfied the old input may
    // fail. Newly required members and incompatible member types both break old inputs.
    let tasks = |task: Value| {
        json!({
            "openapi": "3.1.0",
            "info": {"title": "Tasks", "version": "1"},
            "servers": [{"url": "https://tasks.example"}],
            "paths": {"/tasks": {"post": {
                "operationId": "createTask",
                "requestBody": {"required": true, "content": {"application/json": {"schema": task}}},
                "responses": {"204": {"description": "ok"}}
            }}}
        })
    };
    let task = |required: Value, note: Value, due: &str| {
        json!({
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "due": {"type": due},
                "notes": {"type": "array", "items": {
                    "type": "object",
                    "properties": {"text": {"type": "string"}, "author": {"type": "string"}},
                    "required": note
                }}
            },
            "required": required
        })
    };
    let before = task(json!(["title"]), json!(["text"]), "string");
    let document = sdk::pull_new(
        &OpenApi::default(),
        KIND_31,
        &data(&tasks(before).to_string()),
    )
    .await
    .ok()
    .unwrap()
    .document;
    for (after, change) in [
        // `due` newly required in the body.
        (
            task(json!(["title", "due"]), json!(["text"]), "string"),
            "breaking",
        ),
        // `author` newly required in each note.
        (
            task(json!(["title"]), json!(["text", "author"]), "string"),
            "breaking",
        ),
        // A member's type changes, and nothing newly required.
        (
            task(json!(["title"]), json!(["text"]), "integer"),
            "breaking",
        ),
        // A requirement dropped: an old caller still satisfies the new input.
        (task(json!([]), json!(["text"]), "string"), "dangerous"),
    ] {
        let moved = edit(
            &document,
            &[Edit::set(
                &["sources", sdk::SOURCE, "data"],
                value(&json!({"document": tasks(after.clone()).to_string()})),
            )],
        );
        let (result, _) = report(moved).await;
        let entry = result["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["binding"] == "createTask.api")
            .unwrap()
            .clone();
        assert_eq!(entry["status"], "stale", "{after}");
        assert_eq!(entry["change"], change, "{after}");
    }
}

#[tokio::test]
async fn additions_use_the_schema_names_established_by_existing_bindings() {
    let (mut api, mut doc) = shared_pick_slip().await;
    api["paths"]["/new"] = api["paths"]["/item"].clone();
    api["paths"]["/new"]["get"]["operationId"] = json!("newItem");
    let response =
        &mut api["paths"]["/new"]["get"]["responses"]["200"]["content"]["application/json"];
    response["schema"] = json!({"$ref":"#/components/schemas/Batch"});
    api["components"]["schemas"]["Batch"] =
        json!({"type":"array","items":{"$ref":"#/components/schemas/PickSlip"}});
    doc["sources"]["api"]["data"]["document"] = api;
    let (result, _) = report(sdk::conformant(&doc.to_string())).await;
    assert_eq!(
        result["additions"]["schemas"]["Batch"]["items"],
        json!({"$ref":"#/schemas/DeskTicket"})
    );
    assert!(
        result["additions"]["schemas"].get("PickSlip").is_none(),
        "{result}"
    );
    doc["sources"]["api"]["data"]["document"]["paths"]["/new"]["get"]["responses"]["200"]["content"]
        ["application/json"]["schema"] = json!({"$ref":"#/components/schemas/PickSlip"});
    let (result, _) = report(sdk::conformant(&doc.to_string())).await;
    assert_eq!(
        result["additions"]["operations"]["newItem"]["output"],
        json!({"$ref":"#/schemas/DeskTicket"})
    );
    assert!(result["additions"].get("schemas").is_none(), "{result}");
}

#[tokio::test]
async fn a_new_operation_follows_an_authored_schema_name_through_a_missing_reference() {
    let get = |name| {
        json!({"get":{"operationId":name,"responses":{"200":{"description":"ok","content":{
            "application/json":{"schema":{"$ref":"#/components/schemas/Product"}}
        }}}}})
    };
    let source = json!({"openapi":"3.1.2","info":{"title":"Catalog","version":"1"},
        "components":{"schemas":{"Product":{"type":"object","properties":{"price":{"$ref":"price.json"}}}}},
        "paths":{"/product":get("product"),"/featured":get("featured")}});
    let doc = json!({"openbindings":"0.2.0","sources":{"api":{"kind":KIND_31,"data":{
        "document":source,"location":"https://example.test/catalog.json"}}},
        "operations":{"product":{"input":{"type":"object","additionalProperties":false,"properties":{}},
            "output":{"$ref":"#/schemas/CatalogItem"}}},
        "bindings":{"product.api":{"operation":"product","source":"api","data":{"path":"/product","method":"get","input":{},"responseMedia":"application/json"}}},
        "schemas":{"CatalogItem":{"type":"object","properties":{"price":{"type":"number"}}}}});
    let (result, _) = report(sdk::conformant(&doc.to_string())).await;
    assert_eq!(
        result["additions"]["operations"]["featured"]["output"],
        json!({"$ref":"#/schemas/CatalogItem"}),
        "{result}"
    );
    assert!(result["additions"].get("schemas").is_none(), "{result}");
    let added = result["report"]["added"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["operation"] == "featured")
        .unwrap();
    assert!(added["lossy"].to_string().contains("price.json"), "{added}");
    let existing = result["report"]["existing"].as_array().unwrap();
    assert!(
        existing
            .iter()
            .any(|row| row["binding"] == "product.api" && row["status"] == "unassessed"),
        "{result}"
    );
    assert!(
        !existing
            .iter()
            .any(|row| row["schema"] == "CatalogItem" && row["status"] == "current"),
        "{result}"
    );
}

#[tokio::test]
async fn extracted_union_branches_do_not_obscure_an_unchanged_named_schema() {
    let branch = |kind| json!({"type":"object","properties":{"kind":{"const":kind},"status":{"$ref":"#/components/schemas/Status"}}});
    let get = |name, schema| json!({"get":{"operationId":name,"responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema}}}}}});
    let same = json!({"type":"string","enum":["open","doing","done"]});
    let status = json!({"$ref":"#/components/schemas/Status"});
    let first = json!({"openapi":"3.1.2","info":{"title":"Tasks","version":"1"},"components":{"schemas":{"Status":same}},
        "paths":{"/events":get("events",json!({"oneOf":[branch("task"),branch("status")]})),"/status":get("status",status.clone())}});
    let initial = sdk::pull_new(&OpenApi::default(), KIND_31, &data(&first.to_string()))
        .await
        .ok()
        .unwrap();
    let mut doc: Value = serde_json_compat::from_str(&initial.text()).unwrap();
    let mut refreshed = first;
    refreshed["components"]["schemas"]["TaskEvent"] = branch("task");
    refreshed["components"]["schemas"]["StatusEvent"] = branch("status");
    refreshed["paths"]["/events"] = get(
        "events",
        json!({"oneOf":[{"$ref":"#/components/schemas/TaskEvent"},{"$ref":"#/components/schemas/StatusEvent"}]}),
    );
    doc["sources"]["api"]["data"]["document"] = refreshed;
    let (result, _) = report(sdk::conformant(&doc.to_string())).await;
    let rows = result["report"]["existing"].as_array().unwrap();
    let status = rows.iter().find(|row| row["schema"] == "Status").unwrap();
    assert_eq!(status["status"], "current", "{result}");
    assert!(status.get("proposal").is_none());
}
