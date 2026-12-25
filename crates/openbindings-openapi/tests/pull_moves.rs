//! Pull follows an upstream move and judges the proposed binding on the next pull.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;

use openbindings_openapi::{KIND_30, KIND_31, KIND_32, OpenApi};
use openbindings_source_pull::{CancellationToken, PullRequest, SourcePullerExt};
use serde_json_compat::{Value, json};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];

fn document(kind: &str, version: &str, paths: Value) -> Value {
    json!({"openbindings":"0.2.0","operations":{},"sources":{"api":{"kind":kind,"data":{"document":{
        "openapi": version, "info":{"title":"Inventory","version":"1"},
        "servers":[{"url":"https://api.example.test"}],"paths":paths
    }}}}})
}

fn replace_paths(document: &mut Value, paths: Value) {
    document["sources"]["api"]["data"]["document"]["paths"] = paths;
}

fn target(id: &str, path_names: &[&str]) -> Value {
    let parameters: Vec<_> = path_names
        .iter()
        .map(|name| {
            json!({
                "in":"path","name":name,"required":true,"schema":{"type":"string"}
            })
        })
        .collect();
    json!({"operationId":id,"parameters":parameters,"responses":{"204":{"description":"Empty"}}})
}

async fn pull(document: &Value, prefix: Option<&str>) -> (Value, Value, bool) {
    let request = PullRequest::new(sdk::conformant(&document.to_string()), "api");
    let request = match prefix {
        Some(prefix) => request.with_key_prefix(prefix).unwrap(),
        None => request,
    };
    let (result, prospective) = OpenApi::default()
        .pull_source(request, CancellationToken::new())
        .await
        .unwrap()
        .into_pulled()
        .unwrap();
    (
        sdk::result_json(&result),
        serde_json_compat::from_str(&prospective.value().text()).unwrap(),
        result.report().is_complete(),
    )
}

fn existing<'a>(result: &'a Value, binding: &str) -> &'a Value {
    result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["binding"] == binding)
        .unwrap()
}

fn apply(document: &mut Value, entry: &Value) {
    let key = entry["binding"].as_str().unwrap();
    let operation = document["bindings"][key]["operation"]
        .as_str()
        .unwrap()
        .to_owned();
    let proposal = &entry["proposal"];
    document["bindings"][key]["data"] = proposal["data"].clone();
    for side in ["input", "output"] {
        if let Some(schema) = proposal.get(side) {
            document["operations"][&operation][side] = schema.clone();
        }
    }
}

#[tokio::test]
async fn an_exact_match_updates_generated_slots_when_optional_query_names_collide() {
    for (kind, version) in KINDS {
        let path = "/pots/{id}";
        let mut op = target("read", &["id"]);
        let (_, mut doc, _) =
            pull(&document(kind, version, json!({(path): {"get": op}})), None).await;
        assert_eq!(
            doc["bindings"]["read.api"]["data"]["input"],
            json!({"path": {"id": "id"}})
        );

        // The path keeps the plain name. The first query parameter therefore takes
        // query_id, until a second parameter needs that name for its own plain slot.
        for (added, query_slots) in [
            ("id", json!({"id": "query_id"})),
            (
                "query_id",
                json!({"id": "query_id_2", "query_id": "query_id"}),
            ),
        ] {
            op["parameters"].as_array_mut().unwrap().push(json!({
                "in": "query", "name": added, "schema": {"type": "string"}
            }));
            replace_paths(&mut doc, json!({(path): {"get": op}}));
            let (result, _, complete) = pull(&doc, None).await;
            assert!(complete, "{result}");
            let row = existing(&result, "read.api");
            assert_eq!(row["status"], "stale", "{version}, adding {added}: {row}");
            assert_eq!(row["change"], "dangerous");
            assert_eq!(
                row["proposal"]["data"]["input"],
                json!({
                    "path": {"id": "id"}, "query": query_slots
                })
            );
            let input = &row["proposal"]["input"];
            assert_eq!(input["required"], json!(["id"]));
            for member in query_slots.as_object().unwrap().values() {
                assert_eq!(
                    input["properties"][member.as_str().unwrap()],
                    json!({"type": "string"})
                );
            }
            apply(&mut doc, row);
            assert_eq!(
                existing(&pull(&doc, None).await.0, "read.api")["status"],
                "current"
            );
        }
    }
}

#[tokio::test]
async fn a_path_rename_keeps_the_callers_input() {
    for (kind, version) in KINDS {
        let paths = json!({"/pots/{pot}": {"get": target("read", &["pot"])}});
        let (_, mut doc, _) = pull(&document(kind, version, paths), None).await;
        let operations = doc["operations"].clone();
        replace_paths(
            &mut doc,
            json!({"/pots/{id}": {"get": target("read", &["id"])}}),
        );
        let (result, _, complete) = pull(&doc, None).await;
        assert!(complete, "{result}");
        assert_eq!(result["additions"], json!({}));
        let row = existing(&result, "read.api");
        assert_eq!(row["status"], "stale");
        assert_eq!(
            row["proposal"],
            json!({"data":{
                "path":"/pots/{id}","method":"get","input":{"path":{"id":"pot"}}
            }})
        );
        let said = row["message"].as_str().unwrap();
        assert!(said.starts_with("The source renamed this operation's path parameters: GET /pots/{pot} is now GET /pots/{id}. The path member map keeps the input member \"pot\"."), "{said}");
        apply(&mut doc, row);
        assert_eq!(doc["operations"], operations);
        let (again, _, _) = pull(&doc, None).await;
        assert_eq!(existing(&again, "read.api")["status"], "current", "{again}");
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let request = openbindings_invocation::BindingRequest::new(
            sdk::conformant(&doc.to_string()),
            "read.api",
        );
        sdk::values(&provider, request, &[r#"{"pot":"ochre"}"#])
            .await
            .unwrap();
        assert_eq!(
            seen.borrow()[0].target,
            "https://api.example.test/pots/ochre"
        );
    }
}

#[tokio::test]
async fn a_renamed_path_still_gains_each_new_optional_input() {
    let optional =
        |location: &str, name: &str| json!({"in":location,"name":name,"schema":{"type":"string"}});
    for (kind, version) in KINDS {
        let paths = json!({"/pots/{pot}":{"post":target("read", &["pot"])}});
        let (_, mut doc, _) = pull(&document(kind, version, paths), None).await;
        let mut op = target("read", &["id"]);
        let mut map = json!({"path":{"id":"pot"}});
        // The rename and the first addition come together, the others after it is applied.
        // Pull's own `pot` names the path member already, so that query parameter waits.
        for (location, name) in [("query", "page"), ("header", "X-Trace"), ("query", "pot")] {
            let parameters = op["parameters"].as_array_mut().unwrap();
            parameters.push(optional(location, name));
            replace_paths(&mut doc, json!({"/pots/{id}":{"post":op}}));
            let (result, _, complete) = pull(&doc, None).await;
            assert!(complete, "{result}");
            let row = existing(&result, "read.api");
            if name == "pot" {
                assert_eq!(row["status"], "current", "{row}");
                assert_eq!(
                    row["notices"],
                    json!([{"code":"openbindings.openapi.parameters-not-mapped",
                        "message":"The member map leaves out the declared query \"pot\" parameter. An input member has the name pull would use. Free names are \"query_pot\" for query \"pot\". Correct binding data at \"/input\".",
                        "details":{"parameters":[{"in":"query","name":"pot","member":"query_pot"}],
                            "remedy":{"kind":"bindingData","target":"/input"}}}])
                );
                break;
            }
            map[location][name] = json!(name);
            assert_eq!(row["change"], "dangerous", "{row}");
            assert!(row.get("notices").is_none(), "{row}");
            assert_eq!(row["proposal"]["data"]["input"], map);
            let mut input = doc["operations"]["read"]["input"].clone();
            input["properties"][name] = json!({"type":"string"});
            assert_eq!(row["proposal"]["input"], input);
            apply(&mut doc, row);
        }
        op["requestBody"] = json!({"content":{"application/json":{"schema":{"type":"integer"}}}});
        op["parameters"].as_array_mut().unwrap().pop();
        replace_paths(&mut doc, json!({"/pots/{id}":{"post":op}}));
        let row = existing(&pull(&doc, None).await.0, "read.api").clone();
        map["body"] = json!("payload");
        assert_eq!(row["proposal"]["data"]["input"], map, "{row}");
        let mut input = doc["operations"]["read"]["input"].clone();
        input["properties"]["payload"] = json!({"type":"integer"});
        assert_eq!(row["proposal"]["input"], input);
        apply(&mut doc, &row);
        assert_eq!(doc["operations"]["read"]["input"], input);
        let (result, _, _) = pull(&doc, None).await;
        assert_eq!(existing(&result, "read.api")["status"], "current");
    }
}

#[tokio::test]
async fn a_new_optional_input_never_takes_a_member_name_the_input_holds() {
    for (kind, version) in KINDS {
        for named in [false, true] {
            for (member, held, location, free) in [
                ("personKey", "limit", "query", "query_limit"),
                ("personKey", "payload", "body", "body_payload"),
                // The path slot itself names `payload`.
                ("payload", "payload", "body", "body_payload"),
            ] {
                let mut op = target("read", &["key"]);
                let paths = |op: &Value| json!({"/pots/{key}":{"post":op}});
                let (_, mut doc, _) = pull(&document(kind, version, paths(&op)), None).await;
                doc["bindings"]["read.api"]["data"]["input"]["path"]["key"] = json!(member);
                let mut properties = json!({(held):{"type":"boolean"}});
                properties[member] = json!({"type":"string"});
                let input = json!({"type":"object","properties":properties,
                    "required":[member],"additionalProperties":false});
                doc["operations"]["read"]["input"] = input.clone();
                if named {
                    doc["operations"]["read"]["input"] = json!({"$ref":"#/schemas/ReadInput"});
                    doc["schemas"]["ReadInput"] = input;
                }
                let schema = json!({"schema":{"type":"integer"}});
                if location == "body" {
                    op["requestBody"] = json!({"content":{"application/json":schema}});
                } else {
                    let parameter = json!({"in":"query","name":held,"schema":{"type":"integer"}});
                    op["parameters"].as_array_mut().unwrap().push(parameter);
                }
                replace_paths(&mut doc, paths(&op));
                let (result, _, _) = pull(&doc, None).await;
                let row = existing(&result, "read.api");
                // The member stays as the author wrote it, and no slot reads it.
                assert!(row["proposal"].get("data").is_none(), "{row}");
                let details = &row["notices"][0]["details"];
                let expected = if location == "body" {
                    assert_eq!(details["parameters"], json!([]));
                    &details["body"]["member"]
                } else {
                    &details["parameters"][0]["member"]
                };
                assert_eq!(expected, free, "{row}");
                // The free name works: the input then gains it.
                let input = &mut doc["bindings"]["read.api"]["data"]["input"];
                if location == "body" {
                    input["body"] = json!(free);
                } else {
                    input["query"] = json!({(held):free});
                }
                let (result, _, _) = pull(&doc, None).await;
                let row = existing(&result, "read.api");
                assert_eq!(
                    row["proposal"]["input"]["properties"][free]["type"],
                    "integer"
                );
                // The member the input already had stays, and no slot takes it.
                let kept = &row["proposal"]["input"]["properties"][held]["type"];
                if member == held {
                    assert_eq!(kept, "string", "{row}");
                    assert!(row.get("notices").is_none(), "{row}");
                } else {
                    assert_eq!(kept, "boolean", "{row}");
                    assert_eq!(row["notices"].as_array().unwrap().len(), 1, "{row}");
                    let notice = &row["notices"][0];
                    assert_eq!(
                        notice["code"],
                        "openbindings.openapi.input-members-not-taken"
                    );
                    assert_eq!(notice["details"], json!({"members":[held]}));
                }
            }
        }
    }
}

#[tokio::test]
async fn swapping_two_parameters_preserves_the_authored_map() {
    for (kind, version) in KINDS {
        let mut op = target("edit", &["aisle", "bin"]);
        op["parameters"]
            .as_array_mut()
            .unwrap()
            .push(json!({"in":"query","name":"sort","schema":{"type":"integer"}}));
        op["requestBody"] = json!({"content":{"application/json":{"schema":{"type":"string"}}}});
        let old = "/pots/{aisle}/{bin}";
        let new = "/pots/{bin}/{aisle}";
        let (_, mut doc, _) =
            pull(&document(kind, version, json!({(old):{"post":op}})), None).await;
        doc["bindings"]["edit.api"]["data"]["input"]["query"]["sort"] = json!("order");
        doc["bindings"]["edit.api"]["data"]["input"]["body"] = json!("body");
        let properties = doc["operations"]["edit"]["input"]["properties"]
            .as_object_mut()
            .unwrap();
        for (before, after) in [("sort", "order"), ("payload", "body")] {
            let property = properties.remove(before).unwrap();
            properties.insert(after.into(), property);
        }
        let operations = doc["operations"].clone();
        replace_paths(&mut doc, json!({(new):{"post":op}}));
        let (result, _, complete) = pull(&doc, None).await;
        assert!(complete, "{result}");
        let row = existing(&result, "edit.api");
        assert_eq!(row["status"], "stale");
        assert_eq!(
            row["proposal"]["data"]["input"],
            json!({"path":{"aisle":"bin","bin":"aisle"},"query":{"sort":"order"},"body":"body"})
        );
        apply(&mut doc, row);
        assert_eq!(doc["operations"], operations);
        assert_eq!(
            existing(&pull(&doc, None).await.0, "edit.api")["status"],
            "current"
        );
    }
}

#[tokio::test]
async fn jsonata_at_a_renamed_target_stays_unassessed() {
    for (kind, version) in KINDS {
        let (_, mut doc, _) = pull(
            &document(
                kind,
                version,
                json!({"/pots/{pot}":{"get":target("read",&["pot"])}}),
            ),
            None,
        )
        .await;
        doc["bindings"]["read.api"]["data"]["input"] = json!("$");
        replace_paths(
            &mut doc,
            json!({"/pots/{id}":{"get":target("read", &["id"])}}),
        );
        let (result, _, _) = pull(&doc, None).await;
        let row = existing(&result, "read.api");
        assert_eq!(row["status"], "unassessed");
        assert_eq!(row["reasonCode"], "openbindings.openapi.input-not-mapped");
        assert!(row.get("proposal").is_none());
        assert_eq!(result["additions"], json!({}));
        assert_eq!(result["report"]["omitted"], json!([]));
    }
}

#[tokio::test]
async fn the_three_stockroom_bindings_follow_the_renamed_item_parameter() {
    let paths = |id: &str| {
        json!({
            (format!("/items/{{{id}}}")):{"get":target("getItem",&[id])},
            (format!("/items/{{{id}}}/history")):{"get":target("listItemHistory",&[id])},
            (format!("/items/{{{id}}}/adjustments")):{"post":target("recordAdjustment",&[id])}
        })
    };
    for (kind, version) in KINDS {
        let (_, mut doc, _) = pull(&document(kind, version, paths("itemId")), None).await;
        for (from, to) in [
            ("getItem", "getProduct"),
            ("listItemHistory", "productHistory"),
        ] {
            let mut op = doc["operations"]
                .as_object_mut()
                .unwrap()
                .remove(from)
                .unwrap();
            op["aliases"] = json!([from]);
            doc["operations"][to] = op;
            let mut binding = doc["bindings"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("{from}.api"))
                .unwrap();
            binding["operation"] = json!(to);
            doc["bindings"][format!("{to}.api")] = binding;
        }
        let operations = doc["operations"].clone();
        replace_paths(&mut doc, paths("id"));
        let (result, _, complete) = pull(&doc, None).await;
        assert!(complete, "{result}");
        assert_eq!(result["additions"], json!({}));
        assert_eq!(result["report"]["omitted"], json!([]));
        let rows = result["report"]["existing"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert_eq!(row["status"], "stale");
            assert_eq!(
                row["proposal"]["data"]["input"]["path"],
                json!({"id":"itemId"})
            );
            apply(&mut doc, row);
        }
        assert_eq!(doc["operations"], operations);
        let (again, _, complete) = pull(&doc, None).await;
        assert!(complete, "{again}");
        for binding in [
            "getProduct.api",
            "productHistory.api",
            "recordAdjustment.api",
        ] {
            assert_eq!(existing(&again, binding)["status"], "current", "{again}");
        }
    }
}

#[tokio::test]
async fn a_generated_operation_id_follows_path_and_method_moves() {
    for (kind, version) in KINDS {
        for (path, method, prefix) in [
            ("/inventory/count", "get", None),
            ("/pots", "post", None),
            ("/inventory/count", "post", Some("stock_")),
        ] {
            let op = target("count", &[]);
            let (_, mut doc, _) = pull(
                &document(kind, version, json!({"/pots":{"get":op}})),
                prefix,
            )
            .await;
            let key = format!("{}count.api", prefix.unwrap_or(""));
            doc["bindings"][&key]["data"]["x-source-note"] = json!({"retain":true});
            replace_paths(&mut doc, json!({(path):{(method):op}}));
            let (result, _, complete) = pull(&doc, prefix).await;
            assert!(complete, "{result}");
            assert_eq!(result["additions"], json!({}));
            assert_eq!(result["report"]["omitted"], json!([]));
            let row = existing(&result, &key);
            assert_eq!(row["status"], "stale");
            assert_eq!(row["change"], "dangerous");
            assert_eq!(
                row["proposal"],
                json!({"data":{"method":method,"path":path,"input":{},"x-source-note":{"retain":true}}})
            );
            assert_eq!(
                row["message"],
                format!(
                    "The source operation moved from GET /pots to {} {path}.",
                    method.to_ascii_uppercase()
                )
            );
            apply(&mut doc, row);
            assert_eq!(
                existing(&pull(&doc, prefix).await.0, &key)["status"],
                "current"
            );
        }
    }
}

#[tokio::test]
async fn retargeting_judges_the_new_wire_data_against_the_held_operation() {
    for (kind, version) in KINDS {
        let mut op = target("count", &[]);
        op["responses"] = json!({"200":{"description":"Count","content":{"application/json":{"schema":{"type":"integer"}}}}});
        let (_, mut doc, _) =
            pull(&document(kind, version, json!({"/pots":{"get":op}})), None).await;
        doc["bindings"]["count.api"]["data"]["x-note"] = json!("keep");
        op["parameters"] =
            json!([{"name":"warehouse","in":"query","required":true,"schema":{"type":"string"}}]);
        op["responses"]["200"]["content"]["application/json"]["schema"] = json!({"type":"string"});
        replace_paths(&mut doc, json!({"/inventory/count":{"post":op}}));
        let (result, _, complete) = pull(&doc, None).await;
        assert!(complete, "{result}");
        let row = existing(&result, "count.api");
        assert_eq!(row["status"], "stale");
        assert_eq!(row["change"], "breaking");
        assert_eq!(
            row["proposal"]["data"],
            json!({"method":"post","path":"/inventory/count","responseMedia":"application/json","input":{"query":{"warehouse":"warehouse"}},"x-note":"keep"})
        );
        assert_eq!(row["proposal"]["input"]["required"], json!(["warehouse"]));
        assert_eq!(row["proposal"]["output"], json!({"type":"string"}));
        apply(&mut doc, row);
        assert_eq!(
            existing(&pull(&doc, None).await.0, "count.api")["status"],
            "current"
        );
    }
}

#[tokio::test]
async fn fallback_keys_do_not_establish_a_move() {
    for (kind, version) in KINDS {
        for (key, id) in [("get_inventory", None), ("count_pots", Some("count pots"))] {
            let (_, mut doc, _) = pull(
                &document(kind, version, json!({"/old":{"get":target(key,&[])}})),
                None,
            )
            .await;
            let mut op = target(key, &[]);
            match id {
                Some(id) => op["operationId"] = json!(id),
                None => {
                    op.as_object_mut().unwrap().remove("operationId");
                }
            }
            replace_paths(&mut doc, json!({"/inventory":{"get":op}}));
            let (result, _, complete) = pull(&doc, None).await;
            assert!(!complete);
            let binding = format!("{key}.api");
            assert_eq!(
                existing(&result, &binding)["reasonCode"],
                "openbindings.openapi.target-absent"
            );
            let omitted = &result["report"]["omitted"][0];
            assert_eq!(
                omitted["reasonCode"],
                "openbindings.openapi.binding-key-occupied"
            );
            assert_eq!(omitted["details"]["binding"], format!("bindings/{binding}"));
        }
    }
}

#[tokio::test]
async fn a_move_cannot_claim_another_sources_binding_key_or_an_already_bound_target() {
    for (kind, version) in KINDS {
        let (_, mut doc, _) = pull(
            &document(kind, version, json!({"/pots":{"get":target("count",&[])}})),
            None,
        )
        .await;
        doc["sources"]["other"] = json!({"kind":"example.other@1"});
        doc["bindings"]["count.api"]["source"] = json!("other");
        replace_paths(
            &mut doc,
            json!({"/inventory/{id}":{"get":target("count",&["id"])}}),
        );
        let (result, _, complete) = pull(&doc, None).await;
        assert!(!complete);
        assert_eq!(result["report"]["existing"], json!([]));
        assert_eq!(
            result["report"]["omitted"][0]["reasonCode"],
            "openbindings.openapi.binding-key-occupied"
        );
        doc["bindings"]["count.api"]["source"] = json!("api");
        for name in ["id", "itemId"] {
            doc["bindings"]["zOther"] = json!({"source":"api","operation":"count","data":{
                "method":"get","path":format!("/inventory/{{{name}}}"),"input":{"path":{(name):name}}
            }});
            let (result, _, _) = pull(&doc, None).await;
            assert_eq!(
                existing(&result, "count.api")["reasonCode"],
                "openbindings.openapi.target-absent"
            );
            assert_eq!(existing(&result, "zOther")["status"], "stale");
            assert_eq!(result["report"]["omitted"], json!([]));
            assert_eq!(result["additions"], json!({}));
        }
    }
}

#[tokio::test]
async fn rename_candidates_are_new_bindings_an_alias_would_reuse() {
    let op = |id: &str, output: &str| {
        let mut op = target(id, &[]);
        op["responses"] = json!({"200":{"description":"Count","content":{"application/json":{"schema":{"type":output}}}}});
        op
    };
    for (kind, version) in KINDS {
        let (_, doc, _) = pull(
            &document(kind, version, json!({"/old":{"get":op("count","integer")}})),
            None,
        )
        .await;
        for count in 0..=2 {
            let mut doc = doc.clone();
            let mut changed_input = op("byWarehouse", "integer");
            changed_input["parameters"] =
                json!([{"in":"query","name":"warehouse","schema":{"type":"string"}}]);
            let mut paths = json!({"/summary":{"get":op("summary","string")}, "/warehouse":{"get":changed_input}});
            let mut expected = Vec::new();
            for id in ["countPots", "inventoryCount"].into_iter().take(count) {
                paths[format!("/{id}")] = json!({"get":op(id,"integer")});
                expected.push(format!("bindings/{id}.api"));
            }
            let original_paths = paths.clone();
            if count > 0 {
                paths["/other"] = json!({"delete":op("deleteCount","integer")});
                paths["/more/count"] = json!({"get":op("nestedCount","integer")});
            }
            replace_paths(&mut doc, paths);
            let (result, _, complete) = pull(&doc, None).await;
            assert!(complete, "{result}");
            let row = existing(&result, "count.api");
            assert_eq!(row["status"], "unmatched");
            assert_eq!(row["reasonCode"], "openbindings.openapi.target-absent");
            assert!(row.get("proposal").is_none());
            if count == 0 {
                assert!(row["details"].get("renameCandidates").is_none(), "{row}");
                continue;
            }
            assert_eq!(
                row["details"],
                json!({"renameCandidates":expected,"remedy":{"kind":"bindingData","target":"/path"}})
            );
            if count == 2 {
                assert!(
                    row["message"]
                        .as_str()
                        .unwrap()
                        .contains(r#""bindings/countPots.api" or "bindings/inventoryCount.api""#)
                );
            }
            replace_paths(&mut doc, original_paths);
            doc["operations"]["count"]["aliases"] = json!(["countPots"]);
            let (again, _, _) = pull(&doc, None).await;
            let reused = again["report"]["added"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["binding"] == "countPots.api")
                .unwrap();
            assert_eq!(reused["reused"], true);
            assert_eq!(reused["operation"], "count");
            let after = existing(&again, "count.api");
            if count == 1 {
                assert!(after["details"].get("renameCandidates").is_none());
            } else {
                assert_eq!(
                    after["details"]["renameCandidates"],
                    json!(["bindings/inventoryCount.api"])
                );
            }
        }
    }
}

#[tokio::test]
async fn equality_of_empty_operations_gives_no_rename_evidence() {
    for (kind, version) in KINDS {
        let (_, mut doc, _) = pull(
            &document(kind, version, json!({"/old":{"get":target("old",&[])}})),
            None,
        )
        .await;
        replace_paths(&mut doc, json!({"/new":{"get":target("new",&[])}}));
        let (result, _, _) = pull(&doc, None).await;
        assert!(result["additions"]["bindings"]["new.api"].is_object());
        let row = existing(&result, "old.api");
        assert_eq!(row["reasonCode"], "openbindings.openapi.target-absent");
        assert!(row["details"].get("renameCandidates").is_none());
    }
}

#[tokio::test]
async fn input_only_rename_evidence_follows_schema_references_and_the_prefix() {
    for (kind, version) in KINDS {
        let path = |id: &str, schema: &str| {
            let mut op = target(id, &[]);
            op["parameters"] = json!([{"name":"label","in":"query","schema":{
                "$ref":format!("#/components/schemas/{schema}")
            }}]);
            json!({(format!("/{id}")):{"get":op}})
        };
        let mut original = document(kind, version, path("old", "Label"));
        original["sources"]["api"]["data"]["document"]["components"]["schemas"] =
            json!({"Label":{"type":"string"}});
        let (_, mut doc, _) = pull(&original, Some("stock_")).await;
        replace_paths(&mut doc, path("new", "Code"));
        doc["sources"]["api"]["data"]["document"]["components"]["schemas"] =
            json!({"Code":{"type":"string"}});
        let (result, _, _) = pull(&doc, Some("stock_")).await;
        assert_eq!(
            existing(&result, "stock_old.api")["details"]["renameCandidates"],
            json!(["bindings/stock_new.api"])
        );
        doc["operations"]["stock_old"]["aliases"] = json!(["stock_new"]);
        let (again, _, _) = pull(&doc, Some("stock_")).await;
        assert_eq!(again["report"]["added"][0]["reused"], true);
        assert_eq!(again["report"]["added"][0]["operation"], "stock_old");
    }
}

fn assert_unstable_repair(result: &Value) {
    let row = existing(result, "read.api");
    assert_eq!(row["status"], "unassessed", "{result}");
    assert_eq!(
        row["reasonCode"],
        "openbindings.openapi.binding-repair-unavailable"
    );
    assert_eq!(
        row["message"],
        "The next pull would take the repaired member map for its own and change its input members. Correct binding data at \"/input/path\"."
    );
    assert!(row.get("proposal").is_none());
    assert_eq!(result["additions"], json!({}));
    assert_eq!(result["report"]["omitted"], json!([]));
}

#[tokio::test]
async fn a_rename_that_would_replace_the_original_path_member_has_no_proposal() {
    for (kind, version) in KINDS {
        let paths = json!({"/pots/{path_id}": {"get": target("read", &["path_id"])}});
        let (_, mut doc, _) = pull(&document(kind, version, paths), None).await;
        // The positional repair would keep path_id. Its spelling also fits a
        // generated name for id, so the next exact pull would replace it with id.
        replace_paths(
            &mut doc,
            json!({"/pots/{id}": {"get": target("read", &["id"])}}),
        );
        let (result, _, _) = pull(&doc, None).await;
        assert_unstable_repair(&result);
    }
}

#[tokio::test]
async fn a_rename_that_would_replace_an_authored_query_member_has_no_proposal() {
    for (kind, version) in KINDS {
        let paths = |name| {
            let mut op = target("read", &[name]);
            op["parameters"].as_array_mut().unwrap().push(json!({
                "in":"query", "name":"sort", "schema":{"type":"string"}
            }));
            json!({(format!("/pots/{{{name}}}")):{"get":op}})
        };
        let (_, mut doc, _) = pull(&document(kind, version, paths("pot")), None).await;
        // The new path parameter already has the name this caller supplies. The
        // unchanged query map happens to look like a generated, qualified name.
        doc["bindings"]["read.api"]["data"]["input"] =
            json!({"path":{"pot":"id"},"query":{"sort":"query_sort"}});
        doc["operations"]["read"]["input"] = json!({"type":"object","properties":{
            "id":{"type":"string"}, "query_sort":{"type":"string"}
        },"required":["id"],"additionalProperties":false});
        assert_eq!(
            existing(&pull(&doc, None).await.0, "read.api")["status"],
            "current"
        );
        replace_paths(&mut doc, paths("id"));
        let (result, _, _) = pull(&doc, None).await;
        assert_unstable_repair(&result);
    }
}

#[tokio::test]
async fn a_rename_that_cannot_preserve_slot_values_has_no_repair() {
    for (kind, version) in KINDS {
        let original = json!({"/pots/{first}/{second}":{"get":target("read",&["first","second"])}});
        let (_, mut doc, _) = pull(&document(kind, version, original), None).await;
        // Distinct input members cannot both supply the same new parameter.
        replace_paths(
            &mut doc,
            json!({"/pots/{id}/{id}":{"get":target("read",&["id"])}}),
        );
        for native in [false, true] {
            if native {
                // With native input the old values are nested below path. A member map
                // can select only top-level members.
                doc["bindings"]["read.api"]["data"]
                    .as_object_mut()
                    .unwrap()
                    .remove("input");
                replace_paths(
                    &mut doc,
                    json!({"/pots/{a}/{b}":{"get":target("read",&["a","b"])}}),
                );
            }
            let (result, _, _) = pull(&doc, None).await;
            let row = existing(&result, "read.api");
            assert_eq!(row["status"], "unassessed");
            assert_eq!(
                row["reasonCode"],
                "openbindings.openapi.binding-repair-unavailable"
            );
            assert!(row.get("proposal").is_none());
            assert_eq!(result["additions"], json!({}));
        }
    }
}

#[tokio::test]
async fn a_rename_cannot_turn_an_authored_subset_into_a_generated_map() {
    for (kind, version) in KINDS {
        let paths = |name| {
            let mut op = target("read", &[name]);
            op["parameters"].as_array_mut().unwrap().push(json!({
                "in":"query", "name":"sort", "schema":{"type":"string"}
            }));
            json!({(format!("/pots/{{{name}}}")):{"get":op}})
        };
        let (_, mut doc, _) = pull(&document(kind, version, paths("pot")), None).await;
        // The new path parameter already has the name this caller supplies. The
        // authored map deliberately omits an optional query parameter.
        doc["bindings"]["read.api"]["data"]["input"] = json!({"path":{"pot":"id"}});
        doc["operations"]["read"]["input"] = json!({"type":"object","properties":{
            "id":{"type":"string"}
        },"required":["id"],"additionalProperties":false});
        replace_paths(&mut doc, paths("id"));
        let (result, _, _) = pull(&doc, None).await;
        assert_unstable_repair(&result);
    }
}

fn stockroom(parameters: &[(&str, &str)]) -> Value {
    let parameters: Vec<_> = parameters
        .iter()
        .map(|(location, name)| json!({"in":location,"name":name,"schema":{"type":"string"}}))
        .collect();
    json!({"/items":{"get":{"operationId":"browseLocation","parameters":parameters,
        "responses":{"204":{"description":"empty"}}}}})
}

#[tokio::test]
async fn a_warehouse_move_omits_the_query_map_when_it_moves_its_last_slot() {
    for (kind, version) in KINDS {
        let paths = stockroom(&[("query", "warehouse")]);
        let (_, mut doc, _) = pull(&document(kind, version, paths), None).await;
        let binding = "browseLocation.api";
        doc["bindings"][binding]["data"]["input"] = json!({"query":{"warehouse":"location"}});
        doc["operations"]["browseLocation"]["input"]["properties"] =
            json!({"location":{"type":"string"}});

        replace_paths(&mut doc, stockroom(&[("header", "warehouse")]));
        let (result, _, _) = pull(&doc, None).await;
        let row = existing(&result, binding);
        assert_eq!(
            row["proposal"]["data"]["input"],
            json!({"header":{"warehouse":"location"}})
        );
        apply(&mut doc, row);
        assert_eq!(
            existing(&pull(&doc, None).await.0, binding)["status"],
            "current"
        );
    }
}

#[tokio::test]
async fn an_authored_warehouse_slot_follows_its_parameter_to_a_header() {
    for (kind, version) in KINDS {
        for slot in [json!("location"), json!({"const":"east"})] {
            let paths = stockroom(&[("query", "warehouse"), ("query", "limit")]);
            let (_, mut doc, _) = pull(&document(kind, version, paths), None).await;
            let binding = "browseLocation.api";
            doc["bindings"][binding]["data"]["input"] =
                json!({"query":{"limit":"max","warehouse":slot}});
            let mut properties = json!({"max":{"type":"string"}});
            if slot.is_string() {
                properties["location"] = json!({"type":"string"});
            }
            doc["operations"]["browseLocation"]["input"]["properties"] = properties;
            replace_paths(
                &mut doc,
                stockroom(&[("header", "warehouse"), ("query", "limit")]),
            );
            let (result, prospective, _) = pull(&doc, None).await;
            let row = existing(&result, binding);
            assert_eq!(row["status"], "stale");
            assert_eq!(row["change"], "dangerous");
            assert_eq!(
                row["proposal"]["data"]["input"],
                json!({"query":{"limit":"max"},"header":{"warehouse":slot}})
            );
            assert!(row["proposal"].get("input").is_none(), "{row}");
            assert_eq!(prospective["bindings"], doc["bindings"]);
            apply(&mut doc, row);
            assert_eq!(
                existing(&pull(&doc, None).await.0, binding)["status"],
                "current"
            );
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let request = openbindings_invocation::BindingRequest::new(
                sdk::conformant(&doc.to_string()),
                binding,
            );
            let input = if slot.is_string() {
                r#"{"location":"east","max":"2"}"#
            } else {
                r#"{"max":"2"}"#
            };
            sdk::values(&provider, request, &[input]).await.unwrap();
            assert_eq!(seen.borrow()[0].header("warehouse"), Some("east"));
        }
    }
}

#[tokio::test]
async fn ambiguous_or_unsendable_slot_moves_keep_the_ordinary_repair() {
    let binding = "browseLocation.api";
    for (map, destinations, expected_header) in [
        // Two sources for the same destination.
        (
            json!({"query":{"warehouse":"location"},"cookie":{"warehouse":"area"}}),
            vec![("header", "warehouse")],
            json!(null),
        ),
        // Two possible destinations.
        (
            json!({"query":{"warehouse":"location"}}),
            vec![("header", "warehouse"), ("cookie", "warehouse")],
            json!(null),
        ),
        // An authored destination, including a differently cased header spelling.
        (
            json!({"query":{"warehouse":"location"},"header":{"Warehouse":"held"}}),
            vec![("header", "warehouse")],
            json!({"Warehouse":"held"}),
        ),
        // This constant was legal in a query but cannot become an HTTP field value.
        (
            json!({"query":{"warehouse":{"const":"two\nlines"}}}),
            vec![("header", "warehouse")],
            json!(null),
        ),
    ] {
        let mut paths = destinations;
        paths.push(("query", "limit"));
        let (_, mut doc, _) = pull(&document(KIND_31, "3.1.2", stockroom(&paths)), None).await;
        doc["bindings"][binding]["data"]["input"] = map;
        doc["bindings"][binding]["data"]["input"]["query"]["limit"] = json!("max");
        let (result, _, _) = pull(&doc, None).await;
        let row = existing(&result, binding);
        assert_eq!(row["status"], "stale", "{row}");
        let repaired = &row["proposal"]["data"]["input"];
        assert_eq!(repaired["query"], json!({"limit":"max"}));
        assert_eq!(repaired["header"], expected_header, "{row}");
        assert!(repaired["cookie"].get("warehouse").is_none());
    }
}

#[tokio::test]
async fn a_renumbered_operation_leaves_the_old_binding_key_occupied() {
    for (kind, version) in KINDS {
        let (_, mut doc, _) = pull(
            &document(kind, version, json!({"/old":{"get":target("list_1",&[])}})),
            None,
        )
        .await;
        replace_paths(
            &mut doc,
            json!({"/old":{"get":target("list_2",&[])},"/new":{"get":target("list_1",&[])}}),
        );
        let (result, _, complete) = pull(&doc, None).await;
        assert!(!complete);
        let row = &result["report"]["omitted"][0];
        assert_eq!(row["details"]["binding"], "bindings/list_1.api");
        assert_eq!(row["status"], "implementation-unsupported");
        assert_eq!(
            row["message"],
            "The generated binding key list_1.api is already held by a binding of source api. Correct the OBI document at \"/bindings/list_1.api\"."
        );
        let (prefixed, _, _) = pull(&doc, Some("new_")).await;
        assert!(
            prefixed["additions"]["bindings"]
                .get("new_list_1.api")
                .is_some()
        );
    }
}

#[tokio::test]
async fn a_route_move_and_slot_rename_preserve_callers_and_other_authored_slots() {
    for (kind, version) in KINDS {
        for (old, new) in [
            ("/lockers/{id}/events", "/events/{lockerId}"),
            ("/lockers/{id}/events", "/events/{id}"),
        ] {
            let next_name = if new.contains("{id}") {
                "id"
            } else {
                "lockerId"
            };
            let operation = |name| {
                let mut op = target("events", &[name]);
                op["parameters"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"name":"limit","in":"query","schema":{"type":"integer"}}));
                op
            };
            let (_, mut doc, _) = pull(
                &document(kind, version, json!({(old):{"get":operation("id")}})),
                None,
            )
            .await;
            doc["bindings"]["events.api"]["data"]["input"]["query"]["limit"] = json!("count");
            let props = doc["operations"]["events"]["input"]["properties"]
                .as_object_mut()
                .unwrap();
            let limit = props.remove("limit").unwrap();
            props.insert("count".into(), limit);
            replace_paths(&mut doc, json!({(new):{"post":operation(next_name)}}));
            let (result, _, _) = pull(&doc, None).await;
            let row = existing(&result, "events.api");
            assert!(row["proposal"].get("input").is_none(), "{row}");
            assert_eq!(
                row["proposal"]["data"]["input"],
                json!({"path":{(next_name):"id"},"query":{"limit":"count"}})
            );
            assert_eq!(row["proposal"]["data"]["method"], "post");
            apply(&mut doc, row);
            assert_eq!(
                existing(&pull(&doc, None).await.0, "events.api")["status"],
                "current"
            );
        }
    }
}

#[tokio::test]
async fn a_compound_move_keeps_the_callers_member_and_schema_names() {
    for (kind, version) in KINDS {
        let mut lookup = target("lookup", &[]);
        lookup["parameters"] =
            json!([{"in":"query","name":"stockCode","required":true,"schema":{"type":"string"}}]);
        lookup["responses"] = json!({"200":{"description":"ok","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Item"}}}}});
        let mut api = document(
            kind,
            version,
            json!({"/old":{"get":lookup},"/anchor":{"get":{"operationId":"anchor","responses":lookup["responses"]}}}),
        );
        api["sources"]["api"]["data"]["document"]["components"] =
            json!({"schemas":{"Item":{"type":"object"}}});
        let (_, mut doc, _) = pull(&api, None).await;
        doc["schemas"]["Product"] = doc["schemas"]
            .as_object_mut()
            .unwrap()
            .remove("Item")
            .unwrap();
        for id in ["lookup", "anchor"] {
            doc["operations"][id]["output"] = json!({"$ref":"#/schemas/Product"});
        }
        doc["bindings"]["lookup.api"]["data"]["input"]["query"]["stockCode"] = json!("sku");
        let input = &mut doc["operations"]["lookup"]["input"];
        input["properties"] = json!({"sku":{"type":"string"}});
        input["required"] = json!(["sku"]);
        lookup["operationId"] = json!("search");
        replace_paths(
            &mut doc,
            json!({"/new":{"get":lookup},"/anchor":{"get":{"operationId":"anchor","responses":lookup["responses"]}}}),
        );
        let (result, _, _) = pull(&doc, None).await;
        assert_eq!(
            existing(&result, "lookup.api")["details"]["renameCandidates"],
            json!(["bindings/search.api"]),
            "{result}"
        );
        doc["operations"]["lookup"]["aliases"] = json!(["search"]);
        let (result, _, _) = pull(&doc, None).await;
        let binding = &result["additions"]["bindings"]["search.api"];
        assert_eq!(binding["operation"], "lookup", "{result}");
        assert_eq!(binding["data"]["input"]["query"]["stockCode"], "sku");
        assert_eq!(binding["data"]["path"], "/new");
    }
}

#[tokio::test]
async fn an_alias_preserves_a_member_map_even_when_the_default_input_has_the_same_shape() {
    for (kind, version) in KINDS {
        let mut search = target("search", &[]);
        search["parameters"] = json!([
            {"in":"query","name":"first","schema":{"type":"string"}},
            {"in":"query","name":"last","schema":{"type":"string"}}
        ]);
        let (_, mut doc, _) = pull(
            &document(kind, version, json!({"/old":{"get":search}})),
            None,
        )
        .await;
        let mapped = json!({"first":"last","last":"first"});
        doc["bindings"]["search.api"]["data"]["input"]["query"] = mapped.clone();
        doc["operations"]["search"]["aliases"] = json!(["lookup"]);
        search["operationId"] = json!("lookup");
        replace_paths(&mut doc, json!({"/new":{"get":search}}));
        let (result, _, _) = pull(&doc, None).await;
        let binding = &result["additions"]["bindings"]["lookup.api"];
        assert_eq!(binding["operation"], "search", "{result}");
        assert_eq!(binding["data"]["input"]["query"], mapped, "{result}");
    }
}

#[tokio::test]
async fn rename_candidates_with_authored_maps_fit_the_pull_budget() {
    const COUNT: usize = 160;
    let paths = |prefix: &str| {
        let mut paths = serde_json_compat::Map::new();
        for i in 0..COUNT {
            let properties: serde_json_compat::Map<_, _> = (0..40)
                .map(|j| {
                    (
                        format!("field_{i:03}_{j:04}"),
                        json!({"type":"string","maxLength":64}),
                    )
                })
                .collect();
            paths.insert(
                format!("/{prefix}/r{i}"),
                json!({"post":{"operationId":format!("{prefix}{i}"),
                "requestBody":{"required":true,"content":{"application/json":{"schema":
                    {"type":"object","properties":properties}}}},
                "responses":{"204":{"description":"ok"}}}}),
            );
        }
        Value::Object(paths)
    };
    for (kind, version) in KINDS {
        let (_, mut doc, _) = pull(&document(kind, version, paths("old")), None).await;
        for i in 0..COUNT {
            doc["bindings"][format!("old{i}.api")]["data"]["input"] = json!({"body":"body"});
            let input = &mut doc["operations"][format!("old{i}")]["input"];
            let properties = input["properties"].as_object_mut().unwrap();
            let body = properties.remove("payload").unwrap();
            properties.insert("body".into(), body);
            input["required"] = json!(["body"]);
        }
        replace_paths(&mut doc, paths("new"));
        let (result, _, complete) = pull(&doc, None).await;
        assert!(complete);
        for i in 0..COUNT {
            let row = existing(&result, &format!("old{i}.api"));
            assert_eq!(
                row["details"]["renameCandidates"],
                json!([format!("bindings/new{i}.api")])
            );
        }
    }
}

/// Each level refers twice to the next, so the paths double at every level.
#[tokio::test]
async fn rename_candidates_compare_a_shared_schema_once() {
    const LEVELS: usize = 12;
    const COUNT: usize = 6;
    let returning = |id: String, member: String| {
        json!({"get":{"operationId":id,"responses":{"200":{"description":"ok","content":{
            "application/json":{"schema":{"type":"object",
                "properties":{member:{"$ref":"#/components/schemas/L0"}}}}
        }}}}})
    };
    let paths = |prefix: &str| {
        let path = |i: usize| {
            let target = returning(format!("{prefix}{i}"), format!("member{i}"));
            (format!("/{prefix}/r{i}"), target)
        };
        Value::Object((0..COUNT).map(path).collect())
    };
    let mut schemas = serde_json_compat::Map::new();
    for level in 0..LEVELS {
        let next = if level + 1 < LEVELS {
            json!({"$ref": format!("#/components/schemas/L{}", level + 1)})
        } else {
            json!({"type":"string"})
        };
        schemas.insert(
            format!("L{level}"),
            json!({"type":"object","properties":{"a":next.clone(),"b":next}}),
        );
    }
    for (kind, version) in KINDS {
        let mut api = document(kind, version, paths("old"));
        api["sources"]["api"]["data"]["document"]["components"]["schemas"] =
            Value::Object(schemas.clone());
        let (_, mut doc, _) = pull(&api, None).await;
        replace_paths(&mut doc, paths("new"));
        let (result, _, complete) = pull(&doc, None).await;
        assert!(complete);
        for i in 0..COUNT {
            let row = existing(&result, &format!("old{i}.api"));
            assert_eq!(
                row["details"]["renameCandidates"],
                json!([format!("bindings/new{i}.api")])
            );
        }
    }
}

#[tokio::test]
async fn an_annotation_only_rename_keeps_its_candidate_even_if_the_target_is_omitted() {
    let returning = |id: &str, schema: Value| {
        json!({"get":{"operationId":id,"responses":{"200":{
            "description":"ok","content":{"application/json":{"schema":schema}}
        }}}})
    };
    let authored = json!({"type":"object","properties":{"id":{"type":"integer"}}});
    let mut described = authored.clone();
    described["description"] = json!("Order description");
    described["examples"] = json!([{"id":7}]);
    described["properties"]["id"]["xml"] = json!({"attribute":true});
    let first = document(
        KIND_31,
        "3.1.2",
        json!({"/orders/old":returning("oldOrder",json!({"$ref":"#/components/schemas/Order"}))}),
    );
    let mut first = first;
    first["sources"]["api"]["data"]["document"]["components"] =
        json!({"schemas":{"Order":authored}});
    let (_, mut doc, _) = pull(&first, None).await;
    replace_paths(
        &mut doc,
        json!({"/orders/new":returning("newOrder",json!({"$ref":"#/components/schemas/Order"}))}),
    );
    let mut openapi = doc["sources"]["api"]["data"]["document"].clone();
    openapi["components"]["schemas"]["Order"] = described.clone();
    doc["sources"]["api"]["data"]["document"] = openapi.clone();
    let (result, _, _) = pull(&doc, None).await;
    assert_eq!(
        existing(&result, "oldOrder.api")["details"]["renameCandidates"],
        json!(["operations/newOrder"]),
        "{result}"
    );
    let omission = result["report"]["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["item"] == "operations/newOrder")
        .unwrap();
    assert_eq!(
        omission["reasonCode"],
        "openbindings.openapi.schema-conflict"
    );
    assert_eq!(omission["existing"], "schemas/Order");

    openapi["paths"]["/orders/new"] = returning("newOrder", described.clone());
    doc["sources"]["api"]["data"]["document"] = openapi.clone();
    let (result, _, _) = pull(&doc, None).await;
    assert_eq!(
        existing(&result, "oldOrder.api")["details"]["renameCandidates"],
        json!(["bindings/newOrder.api"]),
        "{result}"
    );

    openapi["paths"]["/orders/new"]["get"]["responses"]["200"]["content"]["application/json"]["schema"]
        ["properties"]["id"]["type"] = json!("string");
    doc["sources"]["api"]["data"]["document"] = openapi.clone();
    let (result, _, _) = pull(&doc, None).await;
    assert!(
        existing(&result, "oldOrder.api")["details"]
            .get("renameCandidates")
            .is_none(),
        "{result}"
    );
}

#[tokio::test]
async fn a_refresh_keeps_the_request_media_of_an_additional_method() {
    let schema = json!({"type":"object","properties":{"id":{"type":"string"}}});
    let mut op = json!({"operationId":"copyItem","requestBody":{"required":true,"content":{
        "application/json":{"schema":schema},"application/vnd.example+json":{"schema":schema}
    }},"responses":{"204":{"description":"Empty"}}});
    let paths = |op: &Value| json!({"/items":{"additionalOperations":{"COPY":op}}});
    // Pull offers no such body while its type is open, so it starts from the one type.
    let mut sole = op.clone();
    sole["requestBody"]["content"]
        .as_object_mut()
        .unwrap()
        .remove("application/json");
    let (_, mut pulled, _) = pull(&document(KIND_32, "3.2.0", paths(&sole)), None).await;
    replace_paths(&mut pulled, paths(&op));
    op["parameters"] =
        json!([{"name":"to","in":"query","required":true,"schema":{"type":"string"}}]);
    for member in ["payload", "item"] {
        let mut doc = pulled.clone();
        let data = &mut doc["bindings"]["copyItem.api"]["data"];
        data["media"] = json!("application/vnd.example+json");
        // With another member name the author's own map is repaired, not written anew.
        data["input"]["body"] = json!(member);
        let (current, _, _) = pull(&doc, None).await;
        if member == "payload" {
            assert_eq!(existing(&current, "copyItem.api")["status"], "current");
        }
        replace_paths(&mut doc, paths(&op));
        let (result, _, _) = pull(&doc, None).await;
        let row = existing(&result, "copyItem.api");
        assert_eq!(
            row["proposal"]["data"],
            json!({"path":"/items","additionalMethod":"COPY","media":"application/vnd.example+json",
                "input":{"query":{"to":"to"},"body":member}}),
            "{row}"
        );
    }
}

#[tokio::test]
async fn a_refreshed_side_brings_the_schema_of_a_property_named_as_a_keyword() {
    for (kind, version) in KINDS {
        let op = |properties: Value| {
            json!({"/items":{"get":{"operationId":"list","responses":{"200":{"description":"Found",
                "content":{"application/json":{"schema":{"type":"object","properties":properties}}}}}}}})
        };
        let mut doc = document(kind, version, op(json!({"id":{"type":"string"}})));
        doc["sources"]["api"]["data"]["document"]["components"] =
            json!({"schemas":{"Choice":{"type":"object","properties":{"name":{"type":"string"}}}}});
        let (_, mut doc, _) = pull(&doc, None).await;
        for name in ["default", "enum", "const", "example", "examples"] {
            let reference = json!({"$ref":"#/components/schemas/Choice"});
            replace_paths(
                &mut doc,
                op(json!({"id":{"type":"string"},(name):reference})),
            );
            let (result, prospective, _) = pull(&doc, None).await;
            let row = existing(&result, "list.api");
            assert_eq!(
                row["proposal"]["output"]["properties"][name]["$ref"], "#/schemas/Choice",
                "{row}"
            );
            assert!(
                prospective["schemas"]["Choice"].is_object(),
                "{name}: {prospective}"
            );
        }
    }
}

#[tokio::test]
async fn a_break_shown_without_the_pattern_pull_left_out_is_breaking() {
    let (kind, version) = KINDS[1];
    let source = |inline: bool, name: &Value, item: &Value| {
        let reference = json!({"$ref": "#/components/schemas/Item"});
        let schema = if inline { item } else { &reference };
        let mut doc = document(
            kind,
            version,
            json!({"/items": {"get": {"operationId": "read", "responses": {"200": {
                "description": "Item", "content": {"application/json":
                    {"schema": schema}}}}}}}),
        );
        doc["sources"]["api"]["data"]["document"]["components"] =
            json!({"schemas": {"Name": name, "Item": item}});
        doc
    };
    let object = |properties: Value| json!({"type": "object", "properties": properties});
    let (number, flag) = (json!({"type": "integer"}), json!({"type": "boolean"}));
    let text = |pattern: &str| json!({"type": "string", "pattern": pattern});
    // Pull cannot write this pattern. It takes at least one character that is no space.
    let word = text(r"[^\s]+");
    let named = json!({"$ref": "#/components/schemas/Name"});
    let nullable = json!({"type": "string", "nullable": true, "pattern": r"[^\s]+"});
    let some = json!({"type": "string", "minLength": 1});
    // The schemas before, those after, and a reply that only the later ones allow.
    for (before, after, reply) in [
        (
            (&word, object(json!({"tag": word, "n": number}))),
            (&word, object(json!({"tag": word, "n": flag}))),
            Some(json!({"tag": "x", "n": true})),
        ),
        (
            (&word, object(json!({"tag": named, "n": number}))),
            (&word, object(json!({"tag": named}))),
            Some(json!({"tag": "x", "n": "y"})),
        ),
        (
            (&text("^a$"), object(json!({"tag": named, "n": number}))),
            (&word, object(json!({"tag": named}))),
            Some(json!({"tag": "x", "n": "y"})),
        ),
        (
            (&word, object(json!({"tag": word}))),
            (&word, object(json!({"tag": nullable}))),
            Some(json!({"tag": null})),
        ),
        // The source's own pattern still asks for a character, so no reply changes.
        (
            (&word, object(json!({"tag": some}))),
            (&word, object(json!({"tag": word}))),
            None,
        ),
    ] {
        for (inline, entry) in [(false, "Item"), (true, "read.api")] {
            let (_, mut doc, _) = pull(&source(inline, before.0, &before.1), None).await;
            doc["sources"] = source(inline, after.0, &after.1)["sources"].clone();
            let (result, _, _) = pull(&doc, None).await;
            let rows = result["report"]["existing"].as_array().unwrap();
            let row = rows
                .iter()
                .find(|row| row["schema"] == entry || row["binding"] == entry)
                .unwrap_or_else(|| panic!("{entry}: {result}"));
            let label = if reply.is_some() {
                "breaking"
            } else {
                "dangerous"
            };
            assert_eq!(row["change"], label, "{} to {}: {row}", before.1, after.1);
            if let Some(reply) = &reply {
                let none = json!({});
                let held = json!({"$defs": doc.get("schemas").unwrap_or(&none),
                    "allOf": [doc["operations"]["read"]["output"]]});
                let held = held.to_string().replace("#/schemas/", "#/$defs/");
                let held = openbindings::JsonValue::parse(held).unwrap();
                assert!(
                    !sdk::satisfies(&held, &reply.to_string()),
                    "{held:?} {reply}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_pattern_pull_leaves_out_holds_back_neither_the_schema_nor_the_move() {
    let (kind, version) = KINDS[1];
    let source = |path: &str, text: Value, size: bool| {
        let mut properties = json!({"name": text});
        if size {
            properties["size"] = json!({"type": "integer"});
        }
        json!({"openapi": version, "info": {"title": "Inventory", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {(path): {"get": {"operationId": "read",
                "parameters": [{"in": "query", "name": "name", "schema": text}],
                "responses": {"200": {"description": "Item", "content": {"application/json":
                    {"schema": {"$ref": "#/components/schemas/Item"}}}}}}}},
            "components": {"schemas": {"Item": {"type": "object", "properties": properties}}}})
    };
    let pattern = |pattern: &str| json!({"type": "string", "pattern": pattern});
    let mut doc = document(kind, version, json!({}));
    doc["sources"]["api"]["data"]["document"] = source("/v1/items", pattern("^a$"), false);
    let (_, held, _) = pull(&doc, None).await;

    // In OpenAPI 3.0 this class takes one UTF-16 unit, which no pattern pull writes can say.
    let mut doc = held.clone();
    doc["sources"]["api"]["data"]["document"] = source("/v2/items", pattern("[^\\s]+"), true);
    let (result, _, complete) = pull(&doc, None).await;
    assert!(complete, "{result}");
    let moved = existing(&result, "read.api").clone();
    let item = result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["schema"] == "Item")
        .unwrap()
        .clone();
    assert_eq!(moved["proposal"]["data"]["path"], "/v2/items");
    let name = json!({"type": "string"});
    assert_eq!(moved["proposal"]["input"]["properties"]["name"], name);
    assert_eq!(
        item["proposal"]["schema"]["properties"],
        json!({"name": name, "size": {"type": "integer"}})
    );
    for row in [&moved, &item] {
        assert_eq!(row["status"], "stale", "{result}");
        assert_eq!(row["change"], "dangerous");
        assert_eq!(
            row["notices"][0]["code"],
            "openbindings.openapi.schema-not-projected"
        );
    }
    let rows = |result: &Value| {
        let rows = result["report"]["existing"].as_array().unwrap();
        ["read.api", "Item"].map(|key| {
            let of = |row: &&Value| row["binding"] == key || row["schema"] == key;
            assert_eq!(rows.len(), 2, "{result}");
            rows.iter().find(of).expect(key).clone()
        })
    };
    apply(&mut doc, &moved);
    doc["schemas"]["Item"] = item["proposal"]["schema"].clone();
    let (result, _, _) = pull(&doc, None).await;
    // What is left out is said for as long as it is, with nothing to change.
    for row in rows(&result) {
        assert_eq!(row["status"], "current", "{result}");
        assert_eq!(
            row["notices"][0]["code"],
            "openbindings.openapi.schema-not-projected"
        );
    }

    // A schema pull cannot read keeps what the document holds.
    let mut doc = held;
    doc["sources"]["api"]["data"]["document"] = source(
        "/v1/items",
        json!({"$ref": "#/components/schemas/None"}),
        true,
    );
    let (result, _, _) = pull(&doc, None).await;
    for row in rows(&result) {
        assert_eq!(row["status"], "unassessed", "{result}");
        assert!(row.get("proposal").is_none());
    }
}

#[tokio::test]
async fn a_query_rename_must_not_hand_an_authored_subset_back_to_pull() {
    for (kind, version) in KINDS.into_iter().chain([(KIND_32, "3.2.0")]) {
        for required in [false, true] {
            let paths = |name: &str| {
                let mut op = target("read", &[]);
                op["parameters"] = json!([
                    {"in":"query", "name":name, "required":required, "schema":{"type":"integer"}},
                    {"in":"query", "name":"sort", "schema":{"type":"string"}}
                ]);
                json!({"/read":{"get":op}})
            };
            let (_, mut doc, _) = pull(&document(kind, version, paths("native")), None).await;
            doc["bindings"]["read.api"]["data"]["input"] = json!({"query":{"native":"tray"}});
            let input = &mut doc["operations"]["read"]["input"];
            input["properties"] = json!({"tray":{"type":"integer"}});
            if required {
                input["required"] = json!(["tray"]);
            }
            let (current, _, _) = pull(&doc, None).await;
            assert_eq!(existing(&current, "read.api")["status"], "current");
            replace_paths(&mut doc, paths("shelf"));
            let (result, _, _) = pull(&doc, None).await;
            let row = existing(&result, "read.api");
            assert_eq!(row["status"], "unassessed", "{result}");
            assert_eq!(
                row["reasonCode"],
                "openbindings.openapi.binding-repair-unavailable"
            );
            assert_eq!(row["details"]["remedy"]["target"], "/input");
            assert!(row.get("proposal").is_none());
            assert_eq!(result["additions"], json!({}));
            assert_eq!(result["report"]["omitted"], json!([]));
        }
    }
}

#[tokio::test]
async fn dropping_the_last_authored_slot_when_pull_would_add_nothing() {
    for (kind, version) in KINDS {
        let paths = stockroom(&[("query", "warehouse")]);
        let (_, mut doc, _) = pull(&document(kind, version, paths), None).await;
        let binding = "browseLocation.api";
        doc["bindings"][binding]["data"]["input"] = json!({"query":{"warehouse":"location"}});
        doc["operations"]["browseLocation"]["input"]["properties"] =
            json!({"location":{"type":"string"}});
        replace_paths(&mut doc, stockroom(&[]));
        let (result, _, _) = pull(&doc, None).await;
        let row = existing(&result, binding);
        assert_eq!(row["status"], "stale", "{row}");
        assert_eq!(row["proposal"]["data"]["input"], json!({}));
        apply(&mut doc, row);
        assert_eq!(
            existing(&pull(&doc, None).await.0, binding)["status"],
            "current"
        );
    }
}
