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
        serde_json_compat::from_str(prospective.value().text()).unwrap(),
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

#[tokio::test]
async fn either_of_two_schema_edits_can_be_applied_without_a_mixed_contract() {
    let mut before = empty("before");
    let doc = &mut before["sources"]["api"]["data"]["document"];
    doc["components"]["schemas"]["Wrapper"]["properties"]["other"] = reference("B");
    let mut target = before.clone();
    target["sources"]["api"]["data"]["document"]["components"]["schemas"]["A"] =
        json!({"type":"boolean"});
    target["sources"]["api"]["data"]["document"]["components"]["schemas"]["B"] =
        json!({"type":"number"});
    let (_, mut held) = pull(&before).await;
    held["sources"]["api"]["data"]["document"] =
        target["sources"]["api"]["data"]["document"].clone();
    let (_, fresh) = pull(&target).await;
    let (report, mut after) = pull(&held).await;
    let rows = report["report"]["existing"].as_array().unwrap();
    for row in rows.iter().filter(|row| row.get("proposal").is_some()) {
        apply(&mut after, row);
    }

    for name in held["operations"].as_object().unwrap().keys() {
        assert_eq!(
            contract(&after, name),
            contract(&fresh, name),
            "{name}: {report}"
        );
    }
    assert_eq!(after["schemas"]["A"], held["schemas"]["A"]);
    assert_eq!(after["schemas"]["B"], held["schemas"]["B"]);
    check_selections(&held, &fresh, &report);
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
