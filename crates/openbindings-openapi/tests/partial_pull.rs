//! A pull judges a member map by what it takes (OA31-044). An operation can declare input
//! members that the map leaves alone: the binding is current all the same, and a proposal
//! made for another reason keeps them. A map stays stale when it takes a member the operation
//! or the API no longer has, or lacks something the API requires.
#[path = "support/sdk.rs"]
mod sdk;

use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi};
use serde_json_compat::{Value, json};

const BINDING: &str = "shelve.api";

/// One operation in each edition: a path parameter, two optional query parameters and a body.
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
        ];
        let mut operation =
            json!({"operationId":"shelve","responses":{"204":{"description":"Done"}}});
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
        api["paths"] = json!({"/shelves/{id}":{"post":operation}});
        (kind, api)
    })
}

/// The document a first pull of `api` gives.
async fn pulled(kind: &str, api: &Value) -> Value {
    let data = json!({"document": api.to_string()}).to_string();
    let pulled = sdk::pull_new(&OpenApi::default(), kind, &data)
        .await
        .ok()
        .unwrap();
    let document: Value = serde_json_compat::from_str(&pulled.document.value().text()).unwrap();
    assert_eq!(
        *map(&mut document.clone()),
        json!({"path":{"id":"id"},"query":{"limit":"limit","q":"q"},"body":"payload"}),
        "{kind}"
    );
    document
}
fn input(document: &mut Value) -> &mut Value {
    &mut document["operations"]["shelve"]["input"]
}
fn map(document: &mut Value) -> &mut Value {
    &mut document["bindings"][BINDING]["data"]["input"]
}
fn parameters(api: &mut Value) -> &mut Vec<Value> {
    api["paths"]["/shelves/{id}"]["post"]["parameters"]
        .as_array_mut()
        .unwrap()
}
fn remove(object: &mut Value, name: &str) -> Value {
    object.as_object_mut().unwrap().remove(name).unwrap()
}
/// The operation also requires `note`, a member of its own that no parameter or body has.
fn noted(document: &mut Value) {
    document["schemas"]["Note"] = json!({"type":"object","properties":{"text":{"type":"string"}}});
    input(document)["properties"]["note"] = json!({"$ref":"#/schemas/Note"});
    let required = input(document)["required"].as_array_mut().unwrap();
    required.push(json!("note"));
}
fn describes(document: &mut Value, api: &Value) {
    document["sources"][sdk::SOURCE]["data"]["document"] = json!(api.to_string());
}

/// What a pull reports of the document's one binding.
async fn judged(document: &Value) -> Value {
    let document = sdk::conformant(&document.to_string());
    let pulled = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    let result = sdk::result_json(&pulled.result);
    let existing = result["report"]["existing"].as_array().unwrap();
    assert_eq!(existing.len(), 1, "{result}");
    existing[0].clone()
}
/// The members a notice says the map does not take.
fn ignored(entry: &Value) -> Option<Value> {
    let notices = entry["notices"].as_array().into_iter().flatten();
    let mut found = notices.filter(|n| n["code"] == "openbindings.openapi.input-members-not-taken");
    let notice = found.next()?;
    assert!(found.next().is_none(), "{entry}");
    // Nobody has to act on it.
    assert!(notice["details"].get("remedy").is_none(), "{entry}");
    Some(notice["details"]["members"].clone())
}
/// The document with what `entry` proposes, which the next pull then finds current.
async fn settles(document: &Value, entry: &Value) {
    let mut document = document.clone();
    if let Some(data) = entry["proposal"].get("data") {
        document["bindings"][BINDING]["data"] = data.clone();
    }
    if let Some(proposed) = entry["proposal"].get("input") {
        *input(&mut document) = proposed.clone();
    }
    let after = judged(&document).await;
    assert_eq!(after["status"], "current", "{after}");
}

#[tokio::test]
async fn a_map_that_takes_a_part_of_the_declared_input_is_current() {
    for (kind, api) in editions() {
        let plain = pulled(kind, &api).await;
        let entry = judged(&plain).await;
        assert_eq!(
            (&entry["status"], ignored(&entry)),
            (&json!("current"), None)
        );

        // A member of the operation's own beside pull's map.
        let mut own = plain.clone();
        noted(&mut own);

        // A declared member that pull's map would take, and the author's leaves out.
        let mut left_out = plain.clone();
        remove(&mut map(&mut left_out)["query"], "limit");

        // A map with a name of its author's.
        let mut renamed = own.clone();
        map(&mut renamed)["path"]["id"] = json!("shelf");
        let id = remove(&mut input(&mut renamed)["properties"], "id");
        input(&mut renamed)["properties"]["shelf"] = id;
        input(&mut renamed)["required"] = json!(["shelf", "note"]);

        // The input declared by name.
        let mut named = own.clone();
        named["schemas"]["Shelving"] = input(&mut named).clone();
        *input(&mut named) = json!({"$ref":"#/schemas/Shelving"});

        for (case, document, members) in [
            ("own", own, json!(["note"])),
            ("left out", left_out, json!(["limit"])),
            ("renamed", renamed, json!(["note"])),
            ("named", named, json!(["note"])),
        ] {
            let entry = judged(&document).await;
            assert_eq!(entry["status"], "current", "{kind} {case}: {entry}");
            assert!(entry.get("proposal").is_none(), "{kind} {case}: {entry}");
            assert_eq!(ignored(&entry), Some(members), "{kind} {case}: {entry}");
        }
    }
}

#[tokio::test]
async fn a_map_that_takes_a_member_no_longer_there_is_stale() {
    for (kind, mut api) in editions() {
        // The operation dropped `q`, and the map still takes it.
        let mut document = pulled(kind, &api).await;
        noted(&mut document);
        let whole = input(&mut document).clone();
        remove(&mut input(&mut document)["properties"], "q");
        let entry = judged(&document).await;
        assert_eq!(entry["status"], "stale", "{kind}: {entry}");
        assert_eq!(entry["proposal"], json!({"input": whole}), "{kind}");
        assert_eq!(ignored(&entry), Some(json!(["note"])), "{kind}");
        settles(&document, &entry).await;

        // The API dropped `q`: its slot goes, and its member with it. A map that also left
        // `limit` out keeps leaving it out.
        *input(&mut document) = whole.clone();
        parameters(&mut api).retain(|p| p["name"] != "q");
        describes(&mut document, &api);
        let mut without = whole;
        remove(&mut without["properties"], "q");
        let mut left_out = document.clone();
        remove(&mut map(&mut left_out)["query"], "limit");
        for (document, repaired) in [
            (
                document,
                json!({"path":{"id":"id"},"query":{"limit":"limit"},"body":"payload"}),
            ),
            (left_out, json!({"path":{"id":"id"},"body":"payload"})),
        ] {
            let entry = judged(&document).await;
            assert_eq!(entry["status"], "stale", "{kind}: {entry}");
            assert_eq!(
                entry["proposal"]["data"]["input"], repaired,
                "{kind}: {entry}"
            );
            assert_eq!(entry["proposal"]["input"], without, "{kind}: {entry}");
            settles(&document, &entry).await;
        }
    }
}

#[tokio::test]
async fn a_map_that_lacks_something_the_api_requires_is_stale() {
    for (kind, mut api) in editions() {
        // The map leaves `limit` out, which was current until the API required it.
        let mut document = pulled(kind, &api).await;
        noted(&mut document);
        remove(&mut map(&mut document)["query"], "limit");
        let entry = judged(&document).await;
        assert_eq!(entry["status"], "current", "{kind}: {entry}");
        for parameter in parameters(&mut api) {
            if parameter["name"] == "limit" {
                parameter["required"] = json!(true);
            }
        }
        describes(&mut document, &api);
        let entry = judged(&document).await;
        assert_eq!(entry["status"], "stale", "{kind}: {entry}");
        assert_eq!(
            entry["proposal"]["data"]["input"]["query"]["limit"], "limit",
            "{kind}: {entry}"
        );
        let proposed = &entry["proposal"]["input"];
        assert_eq!(
            proposed["properties"]["note"],
            json!({"$ref":"#/schemas/Note"}),
            "{kind}"
        );
        let required = proposed["required"].as_array().unwrap();
        for name in ["id", "limit", "note"] {
            assert!(required.contains(&json!(name)), "{kind}: {entry}");
        }
        settles(&document, &entry).await;
    }
}

#[tokio::test]
async fn a_proposal_keeps_a_member_that_shares_a_parameters_name() {
    for (kind, api) in editions() {
        // The operation declares `q` for its own purpose, and the map fills the API's `q`
        // from `search`, which the operation does not declare yet.
        let mut document = pulled(kind, &api).await;
        map(&mut document)["query"]["q"] = json!("search");
        let declared = input(&mut document).clone();
        let entry = judged(&document).await;
        assert_eq!(entry["status"], "stale", "{kind}: {entry}");
        let mut proposed = declared;
        proposed["properties"]["search"] = proposed["properties"]["q"].clone();
        assert_eq!(entry["proposal"], json!({"input": proposed}), "{kind}");
        assert_eq!(ignored(&entry), Some(json!(["q"])), "{kind}: {entry}");
        settles(&document, &entry).await;
    }
}

/// An input whose members cannot be told apart, with one member the map does not take.
async fn unsplit(declare: impl Fn(&mut Value)) {
    for (kind, mut api) in editions() {
        let mut document = pulled(kind, &api).await;
        input(&mut document)["properties"]["note"] = json!({"type":"string"});
        declare(input(&mut document));
        let entry = judged(&document).await;
        assert_eq!(entry["status"], "unassessed", "{kind}: {entry}");
        assert_eq!(
            entry["reasonCode"], "openbindings.openapi.input-map-not-assessed",
            "{kind}: {entry}"
        );
        assert!(entry.get("proposal").is_none(), "{kind}: {entry}");

        // A slot the author left out does not come back when the API drops another, and the
        // input stays as it is.
        remove(&mut map(&mut document)["query"], "limit");
        parameters(&mut api).retain(|p| p["name"] != "q");
        describes(&mut document, &api);
        let entry = judged(&document).await;
        assert_eq!(entry["status"], "stale", "{kind}: {entry}");
        assert_eq!(
            entry["proposal"]["data"]["input"],
            json!({"path":{"id":"id"},"body":"payload"}),
            "{kind}: {entry}"
        );
        assert!(entry["proposal"].get("input").is_none(), "{kind}: {entry}");

        // An input that can be no object is still stale.
        *input(&mut document) = json!({"type":"array"});
        describes(&mut document, &api);
        let entry = judged(&document).await;
        assert_eq!(entry["status"], "stale", "{kind}: {entry}");
        assert!(entry["proposal"]["input"] != Value::Null, "{kind}: {entry}");
    }
}

#[tokio::test]
async fn an_input_with_all_of_is_not_repaired() {
    unsplit(|input| {
        let part = std::mem::replace(input, json!({}));
        *input = json!({"allOf":[part, {"type":"object"}]});
    })
    .await;
}

#[tokio::test]
async fn an_input_that_can_be_null_is_not_repaired() {
    unsplit(|input| input["type"] = json!(["object", "null"])).await;
}

#[tokio::test]
async fn an_input_with_dependent_members_is_not_repaired() {
    unsplit(|input| input["dependentRequired"] = json!({"note":["q"]})).await;
}

#[tokio::test]
async fn an_input_that_admits_undeclared_members_is_current_and_stays_open() {
    for (kind, api) in editions() {
        for open in [None, Some(json!(true)), Some(json!({"type":"string"}))] {
            let mut document = pulled(kind, &api).await;
            let declared = input(&mut document);
            remove(declared, "additionalProperties");
            if let Some(open) = &open {
                declared["additionalProperties"] = open.clone();
            }
            declared["description"] = json!("What to shelve.");
            let whole = declared.clone();
            let entry = judged(&document).await;
            assert_eq!(entry["status"], "current", "{kind}: {entry}");
            assert_eq!(ignored(&entry), None, "{kind}: {entry}");

            // A proposal made for another reason takes neither from the input.
            remove(&mut input(&mut document)["properties"], "q");
            let entry = judged(&document).await;
            assert_eq!(entry["status"], "stale", "{kind}: {entry}");
            assert_eq!(entry["proposal"], json!({"input": whole}), "{kind}");
            // Callers could give `q` any value, and the proposal declares it.
            if open.as_ref().is_none_or(Value::is_boolean) {
                assert_eq!(entry["change"], "breaking", "{kind}: {entry}");
            }
            settles(&document, &entry).await;
        }
    }
}
