#[path = "support/sdk.rs"]
mod sdk;

use openbindings_openapi::{KIND_31, OpenApi};
use openbindings_source_pull::{CancellationToken, PullRequest, SourcePullerExt};
use serde_json_compat::{Value, json};

fn reference(name: &str) -> Value {
    json!({"$ref":format!("#/components/schemas/{name}")})
}

fn source(edit: &str) -> Value {
    let (first, second, wrapper) = match edit {
        "before" => ("A", "B", "Wrapper"),
        "chain" => ("Moved", "A", "MovedWrapper"),
        "trade" => ("B", "A", "MovedWrapper"),
        "reuse" => ("Moved", "B", "MovedWrapper"),
        _ => unreachable!(),
    };
    let mut schemas = json!({
        (first): {"type":"integer"},
        (second): {"type":"string"},
        (wrapper): {"type":"object","properties":{"child":reference(first)}},
    });
    let mut paths = json!({});
    let mut add = |name: &str, schema: Value| {
        paths[format!("/{name}")] = json!({"post":{
            "operationId":name,
            "requestBody":{"required":true,"content":{"application/json":{"schema":schema}}},
            "responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema}}}}
        }});
    };
    let r = reference(first);
    for (name, schema) in [
        ("direct", r.clone()),
        ("array", json!({"type":"array","items":r})),
        ("object", json!({"type":"object","properties":{"member":r}})),
        ("all", json!({"allOf":[r,{"minimum":0}]})),
        ("any", json!({"anyOf":[r,{"type":"boolean"}]})),
        ("one", json!({"oneOf":[r,{"type":"boolean"}]})),
        ("nested", reference(wrapper)),
        ("second", reference(second)),
    ] {
        add(name, schema);
    }
    if edit == "reuse" {
        schemas["A"] = json!({"type":"boolean"});
        add("newOperation", reference("A"));
    }
    json!({"openapi":"3.1.2","info":{"title":"Reuse","version":"1"},
        "servers":[{"url":"https://example.test"}],"paths":paths,"components":{"schemas":schemas}})
}

async fn pull(obi: &Value) -> (Value, Value) {
    let request = PullRequest::new(sdk::conformant(&obi.to_string()), "api");
    let (result, prospective) = OpenApi::default()
        .pull_source(request, CancellationToken::new())
        .await
        .unwrap()
        .into_pulled()
        .unwrap();
    (
        sdk::result_json(&result),
        serde_json_compat::from_str(&prospective.value().text()).unwrap(),
    )
}

fn empty(edit: &str) -> Value {
    json!({"openbindings":"0.2.0","operations":{},
        "sources":{"api":{"kind":KIND_31,"data":{"document":source(edit)}}}})
}

// The fixtures are acyclic. Compare the entire input and output after resolving
// local references, including references in composed schemas.
fn resolved(obi: &Value, schema: &Value) -> Value {
    if let Some(reference) = schema.get("$ref") {
        let name = reference
            .as_str()
            .unwrap()
            .strip_prefix("#/schemas/")
            .unwrap();
        return resolved(obi, obi["schemas"].get(name).expect(name));
    }
    match schema {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(k, v)| (k.clone(), resolved(obi, v)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(|v| resolved(obi, v)).collect()),
        _ => schema.clone(),
    }
}

fn contract(obi: &Value, name: &str) -> [Value; 2] {
    ["input", "output"].map(|side| resolved(obi, &obi["operations"][name][side]))
}

fn apply(obi: &mut Value, row: &Value) {
    let proposal = &row["proposal"];
    if let Some(name) = row["schema"].as_str() {
        obi["schemas"][name] = proposal["schema"].clone();
    } else {
        let name = row["binding"].as_str().unwrap();
        let operation = obi["bindings"][name]["operation"]
            .as_str()
            .unwrap()
            .to_owned();
        for side in ["input", "output"] {
            if let Some(value) = proposal.get(side) {
                obi["operations"][&operation][side] = value.clone();
            }
        }
    }
}

async fn check(edit: &str) {
    let (_, mut held) = pull(&empty("before")).await;
    held["sources"]["api"]["data"]["document"] = source(edit);
    held["schemas"]["Author"] = json!({"type":"null","description":"authored"});
    let (_, fresh) = pull(&empty(edit)).await;
    let (report, mut after) = pull(&held).await;
    let rows = report["report"]["existing"].as_array().unwrap();
    let proposals: Vec<_> = rows
        .iter()
        .filter(|row| row.get("proposal").is_some())
        .collect();
    for row in &proposals {
        apply(&mut after, row);
    }
    assert_eq!(after["schemas"]["Author"], held["schemas"]["Author"]);
    for name in held["operations"].as_object().unwrap().keys() {
        assert_eq!(
            contract(&after, name),
            contract(&fresh, name),
            "{edit} {name}: {report}"
        );
    }
    assert!(
        proposals.iter().all(|row| row.get("binding").is_none()),
        "Equal contracts stay current when their held schemas can be kept: {report}"
    );
    if edit == "reuse" {
        assert_eq!(
            contract(&after, "newOperation"),
            contract(&fresh, "newOperation")
        );
        assert!(
            after["operations"].get("newOperation").is_some(),
            "{report}"
        );
    }

    check_selections(&held, &fresh, &report);
}

fn check_selections(held: &Value, fresh: &Value, report: &Value) {
    let rows = report["report"]["existing"].as_array().unwrap();
    for row in rows.iter().filter(|row| row.get("proposal").is_some()) {
        let mut single = held.clone();
        if let Some(schemas) = report["additions"]["schemas"].as_object() {
            for (name, schema) in schemas {
                single["schemas"][name] = schema.clone();
            }
        }
        apply(&mut single, row);
        for name in held["operations"].as_object().unwrap().keys() {
            let current = contract(&single, name);
            assert!(
                current == contract(held, name) || current == contract(fresh, name),
                "{name} after {row}"
            );
        }
    }
}

#[tokio::test]
async fn component_rename_chain_preserves_contracts() {
    check("chain").await;
}

#[tokio::test]
async fn component_trade_preserves_contracts() {
    check("trade").await;
}

#[tokio::test]
async fn component_name_reused_by_a_new_schema_preserves_contracts() {
    check("reuse").await;
}

#[tokio::test]
async fn a_replacement_does_not_change_a_schema_reached_by_an_unassessed_binding() {
    let (_, mut held) = pull(&empty("before")).await;
    let mut changed = source("before");
    changed["components"]["schemas"]["A"] = json!({"type":"boolean"});
    held["sources"]["api"]["data"]["document"] = changed.clone();
    held["bindings"]["direct.api"]["data"]["input"] = json!("$");
    let (report, mut after) = pull(&held).await;
    let rows = report["report"]["existing"].as_array().unwrap();
    let direct = rows
        .iter()
        .find(|row| row["binding"] == "direct.api")
        .unwrap();
    assert_eq!(direct["status"], "unassessed", "{report}");
    for row in rows.iter().filter(|row| row.get("proposal").is_some()) {
        apply(&mut after, row);
    }

    assert_eq!(after["schemas"]["A"], held["schemas"]["A"]);
    assert_eq!(contract(&after, "direct"), contract(&held, "direct"));
    assert_eq!(after["operations"]["direct"], held["operations"]["direct"]);
    let fresh = pull(&json!({"openbindings":"0.2.0","operations":{},
        "sources":{"api":{"kind":KIND_31,"data":{"document":changed}}}}))
    .await
    .1;
    assert_eq!(
        contract(&after, "nested"),
        contract(&fresh, "nested"),
        "{report}"
    );
}

async fn check_nested_updates(trade: bool) {
    let mut before = empty("before");
    let document = &mut before["sources"]["api"]["data"]["document"];
    document["components"]["schemas"]["Inner"] = json!({"type":"integer"});
    document["components"]["schemas"]["Outer"] = json!({
        "type":"object","properties":{"child":reference("Inner")}
    });
    document["paths"]["/nested"]["post"]["requestBody"]["content"]["application/json"]["schema"] =
        reference("Outer");
    document["paths"]["/nested"]["post"]["responses"]["200"]["content"]["application/json"]["schema"] =
        reference("Outer");

    let mut target = before.clone();
    let document = &mut target["sources"]["api"]["data"]["document"];
    document["components"]["schemas"]["Inner"] = json!({"type":"boolean"});
    document["components"]["schemas"]["Outer"]["properties"]["label"] = json!({"type":"string"});
    if trade {
        document["components"]["schemas"]["A"] = json!({"type":"string","minLength":1});
        document["components"]["schemas"]["B"] = json!({"type":"integer","minimum":1});
        for (name, operation) in document["paths"].as_object_mut().unwrap() {
            if name == "/nested" {
                continue;
            }
            let replacement = if name == "/second" { "A" } else { "B" };
            replace_fixture_ref(
                &mut operation["post"]["requestBody"]["content"]["application/json"]["schema"],
                replacement,
            );
            replace_fixture_ref(
                &mut operation["post"]["responses"]["200"]["content"]["application/json"]["schema"],
                replacement,
            );
        }
    }

    let (_, mut held) = pull(&before).await;
    held["sources"]["api"]["data"]["document"] =
        target["sources"]["api"]["data"]["document"].clone();
    let (_, fresh) = pull(&target).await;
    let (report, mut after) = pull(&held).await;
    let proposals: Vec<_> = report["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row.get("proposal").is_some())
        .collect();
    let mut updated: Vec<_> = proposals
        .iter()
        .filter_map(|row| row["schema"].as_str())
        .collect();
    updated.sort_unstable();
    assert_eq!(updated, ["Inner", "Outer"], "{report}");
    let added: Vec<_> = report["additions"]["schemas"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        added,
        if trade { vec!["A_2", "B_2"] } else { vec![] },
        "{report}"
    );
    assert!(
        proposals.iter().all(|row| row["binding"] != "nested.api"),
        "{report}"
    );

    for row in proposals {
        if let Some(schema) = row["schema"].as_str() {
            let mut single = held.clone();
            apply(&mut single, row);
            assert_ne!(
                contract(&single, "nested"),
                contract(&held, "nested"),
                "{schema}"
            );
            assert_ne!(
                contract(&single, "nested"),
                contract(&fresh, "nested"),
                "{schema}"
            );
        }
        apply(&mut after, row);
    }
    for name in held["operations"].as_object().unwrap().keys() {
        assert_eq!(
            contract(&after, name),
            contract(&fresh, name),
            "{name}: {report}"
        );
    }
}

fn replace_fixture_ref(value: &mut Value, name: &str) {
    match value {
        Value::Object(fields) => {
            if fields.contains_key("$ref") {
                *value = reference(name);
            } else {
                for value in fields.values_mut() {
                    replace_fixture_ref(value, name);
                }
            }
        }
        Value::Array(items) => {
            for value in items {
                replace_fixture_ref(value, name);
            }
        }
        _ => {}
    }
}

#[tokio::test]
async fn nested_schema_updates_can_be_applied_in_place() {
    check_nested_updates(false).await;
}

#[tokio::test]
async fn nested_schema_updates_stay_in_place_beside_a_trade() {
    check_nested_updates(true).await;
}

#[tokio::test]
async fn a_replacement_preserves_another_binding_of_the_same_operation() {
    let mut source = empty("before");
    source["sources"]["api"]["data"]["document"]["components"]["schemas"]["B"] =
        json!({"type":"integer"});
    let (_, mut held) = pull(&source).await;
    held["bindings"]["second.api"]["operation"] = json!("direct");
    held["sources"]["api"]["data"]["document"]["components"]["schemas"]["A"] =
        json!({"type":"boolean"});

    let (report, mut after) = pull(&held).await;
    let rows = report["report"]["existing"].as_array().unwrap();
    for name in ["direct.api", "second.api"] {
        let row = rows.iter().find(|row| row["binding"] == name).unwrap();
        assert_eq!(row["status"], "unassessed", "{report}");
    }
    for row in rows.iter().filter(|row| row.get("proposal").is_some()) {
        apply(&mut after, row);
    }
    assert_eq!(contract(&after, "direct"), contract(&held, "direct"));
    assert_eq!(after["schemas"]["A"], held["schemas"]["A"]);
}

#[tokio::test]
async fn a_schema_update_can_require_an_edit_to_a_previously_equal_slot() {
    let mut before = empty("before");
    let document = &mut before["sources"]["api"]["data"]["document"];
    document["components"]["schemas"]["Item"] = json!({"type":"integer"});
    let operation = &mut document["paths"]["/direct"]["post"];
    operation["requestBody"]["content"]["application/json"]["schema"] = reference("Item");
    operation["responses"]["200"]["content"]["application/json"]["schema"] = json!({
        "type":"object","properties":{"left":reference("Item"),"right":{"type":"boolean"}}
    });

    let mut target = before.clone();
    let document = &mut target["sources"]["api"]["data"]["document"];
    document["components"]["schemas"]["Item"] = json!({"type":"boolean"});
    document["paths"]["/direct"]["post"]["responses"]["200"]["content"]["application/json"]["schema"] = json!({
        "type":"object","properties":{"left":{"type":"integer"},"right":reference("Item")}
    });

    let (_, mut held) = pull(&before).await;
    let (_, fresh) = pull(&target).await;
    held["sources"] = target["sources"].clone();
    assert_eq!(contract(&held, "direct")[1], contract(&fresh, "direct")[1]);
    let (report, mut after) = pull(&held).await;
    let rows = report["report"]["existing"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["schema"] == "Item" && row["status"] == "stale")
    );
    for row in rows.iter().filter(|row| row.get("proposal").is_some()) {
        apply(&mut after, row);
    }
    assert_eq!(
        contract(&after, "direct"),
        contract(&fresh, "direct"),
        "{report}"
    );
}

async fn check_removed_endpoint(shared: bool) {
    let (_, mut held) = pull(&empty("before")).await;
    let document = &mut held["sources"]["api"]["data"]["document"];
    document["paths"].as_object_mut().unwrap().remove("/direct");
    document["components"]["schemas"]["A"] = json!({"type":"boolean"});
    if shared {
        held["sources"]["other"] = json!({"kind":"example.other@1"});
        held["bindings"]["direct.other"] = json!({"operation":"direct","source":"other"});
    }

    let (report, mut after) = pull(&held).await;
    for row in report["report"]["existing"].as_array().unwrap() {
        if row.get("proposal").is_some() {
            apply(&mut after, row);
        }
    }
    let held_contract = contract(&after, "direct") == contract(&held, "direct");
    assert_eq!(held_contract, shared, "{report}");
    assert_eq!(after["schemas"].get("A_2").is_some(), shared, "{report}");
    assert_eq!(
        contract(&after, "array")[1],
        json!({"type":"array","items":{"type":"boolean"}}),
        "{report}"
    );
}

#[tokio::test]
async fn a_binding_to_a_removed_endpoint_does_not_rename_a_schema_still_in_use() {
    check_removed_endpoint(false).await;
}

#[tokio::test]
async fn another_source_keeps_the_schema_of_an_operation_whose_endpoint_was_removed() {
    check_removed_endpoint(true).await;
}

/// Two sources share an operation, and one of them moves its reply to a new schema.
async fn changed_shared_operation() -> (Value, Value) {
    let (_, mut held) = pull(&empty("before")).await;
    held["sources"]["other"] = held["sources"]["api"].clone();
    held["bindings"]["direct.other"] = held["bindings"]["direct.api"].clone();
    held["bindings"]["direct.other"]["source"] = json!("other");
    let document = &mut held["sources"]["api"]["data"]["document"];
    document["components"]["schemas"]["New"] = json!({"type":"array","items":reference("Deeper")});
    document["components"]["schemas"]["Deeper"] = json!({"type":"boolean"});
    let reply = &mut document["paths"]["/direct"]["post"]["responses"]["200"];
    reply["content"]["application/json"]["schema"] = reference("New");
    let (report, after) = pull(&held).await;
    let rows = report["report"]["existing"].as_array().unwrap();
    let row = rows.iter().find(|row| row["binding"] == "direct.api");
    (row.unwrap().clone(), after)
}

#[tokio::test]
async fn a_withdrawn_proposal_adds_none_of_its_schemas() {
    let (_, after) = changed_shared_operation().await;
    for name in ["New", "Deeper"] {
        assert!(after["schemas"].get(name).is_none(), "{after}");
    }
}

#[tokio::test]
async fn a_shared_operation_says_what_changed_and_that_it_is_shared() {
    let (row, _) = changed_shared_operation().await;
    assert_eq!(
        row,
        json!({"binding":"direct.api","status":"unassessed",
            "reasonCode":"openbindings.openapi.operation-contract-shared",
            "message":"The operation's output changes \"/$ref\". Changing this operation's schema may break binding \"direct.other\", which shares it. Give the dependent bindings their own operations.",
            "details":{"remedy":{"kind":"obiDocument","target":"/operations/direct"}}})
    );
}

#[tokio::test]
async fn a_contract_another_place_refers_to_names_that_place() {
    for (place, at) in [
        ("/operations/audit/output", "audit"),
        ("/schemas/Audit", "Audit"),
    ] {
        let (_, mut held) = pull(&empty("before")).await;
        let refers = json!({"$ref":"#/operations/direct/output"});
        if at == "audit" {
            held["operations"][at] = json!({ "output": refers });
        } else {
            held["schemas"][at] = json!({"type":"object","properties":{"last":refers}});
        }
        let document = &mut held["sources"]["api"]["data"]["document"];
        let reply = &mut document["paths"]["/direct"]["post"]["responses"]["200"];
        reply["content"]["application/json"]["schema"] = json!({"type":"boolean"});
        let (report, after) = pull(&held).await;
        let rows = report["report"]["existing"].as_array().unwrap();
        let row = rows.iter().find(|row| row["binding"] == "direct.api");
        let changed = "The operation's output removes \"/$ref\", adds \"/type\".";
        assert_eq!(
            row.unwrap(),
            &json!({"binding":"direct.api","status":"unassessed",
                "reasonCode":"openbindings.openapi.operation-contract-shared",
                "message":format!("{changed} Changing this operation's schema also changes \"{place}\", which refers to it. Give that place its own schema."),
                "details":{"remedy":{"kind":"obiDocument","target":place}}})
        );
        assert_eq!(after["operations"]["direct"], held["operations"]["direct"]);
    }
}

#[tokio::test]
async fn a_refresh_keeps_the_schema_of_an_operation_it_cannot_read() {
    let target = json!({"post":{"responses":{"200":{"description":"ok",
        "content":{"application/json":{"schema":reference("Record")}}}}}});
    let mut before = empty("before");
    let document = &mut before["sources"]["api"]["data"]["document"];
    document["paths"] = json!({"/one":target,"/two/{key}":target});
    document["paths"]["/one"]["post"]["operationId"] = json!("one");
    document["paths"]["/two/{key}"]["post"]["operationId"] = json!("two");
    document["paths"]["/two/{key}"]["parameters"] =
        json!([{"in":"path","name":"key","required":true,"schema":{"type":"string"}}]);
    document["components"]["schemas"] = json!({"Record":{"type":"string","minLength":4}});
    let (_, held) = pull(&before).await;
    let unread = json!({"$ref":"#/x-unread"});
    let items = json!({"A":{"$ref":"#/components/pathItems/Missing"}});
    for (replacements, at) in [
        // The reference to `A` is sound. The one in `A` is not.
        (
            json!({"/two/{key}":{"$ref":"#/components/pathItems/A"}}),
            "",
        ),
        (json!({"/two/{key}":unread}), "{key}/$ref"),
        (json!({"/two/{id}":unread}), "{id}/$ref"),
        (json!({"/two/{key}":{"$ref":"#/info/title"}}), "{key}/$ref"),
        (json!({"/two/{key}":null}), "{key}"),
        (json!({"/two/{key}":{"post":5}}), "{key}/post"),
        // The path may have moved to either of these.
        (json!({"/two/{a}":unread,"/two/{b}":unread}), "{a}/$ref"),
        (json!({"/two/{a}":null,"/two/{b}":4}), "{a}"),
        (json!({"/two/{a}":target,"/two/{b}":unread}), "{b}/$ref"),
        (json!({"/two/{a}":{},"/two/{b}":{"post":5}}), "{b}/post"),
    ] {
        let mut changed = held.clone();
        let document = &mut changed["sources"]["api"]["data"]["document"];
        let paths = document["paths"].as_object_mut().unwrap();
        paths.remove("/two/{key}");
        paths.extend(replacements.as_object().unwrap().clone());
        document["components"]["schemas"]["Record"] = json!({"type":"string"});
        document["components"]["pathItems"] = items.clone();
        let (report, mut after) = pull(&changed).await;
        let rows = report["report"]["existing"].as_array().unwrap();
        let row = rows.iter().find(|row| row["binding"] == "two.api").unwrap();
        assert_eq!(row["status"], "unassessed", "{report}");
        assert_eq!(
            row["reasonCode"],
            "openbindings.openapi.operation-description-unavailable"
        );
        let target = match at {
            "" => "/components/pathItems/A/$ref".into(),
            _ => format!("/paths/~1two~1{at}"),
        };
        assert_eq!(row["details"]["remedy"]["target"], target);
        let message = row["message"].as_str().unwrap();
        assert!(message.contains(&target), "{message}");
        for row in rows.iter().filter(|row| row.get("proposal").is_some()) {
            apply(&mut after, row);
        }
        assert_eq!(contract(&after, "two"), contract(&held, "two"), "{after}");
        assert_eq!(contract(&after, "one")[1], json!({"type":"string"}));
    }
    // Both paths it may have moved to can be read, and neither is known to be the one.
    let mut changed = held;
    let paths = &mut changed["sources"]["api"]["data"]["document"]["paths"];
    *paths = json!({"/one":target,"/two/{a}":target,"/two/{b}":target});
    let (report, _) = pull(&changed).await;
    let rows = report["report"]["existing"].as_array().unwrap();
    let row = rows.iter().find(|row| row["binding"] == "two.api").unwrap();
    assert_eq!(row["status"], "unmatched", "{report}");
}
