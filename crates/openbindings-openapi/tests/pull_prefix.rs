//! The source-puller `keyPrefix` is applied before comparing or offering any item.
#[path = "support/sdk.rs"]
mod sdk;

use openbindings::{ConformantDocument, JsonValue};
use openbindings_openapi::{ErrorKind, KIND_31, OpenApi};
use openbindings_source_pull::{
    CancellationToken, CarrierErrorKind, PullRequest, RequestError, SourcePullerExt,
};
use serde_json_compat::{Value, json};

fn source(paths: Value, schemas: Value) -> Value {
    json!({"kind": KIND_31, "data": {"document": {
        "openapi": "3.1.2", "info": {"title": "Prefix fixtures", "version": "1"},
        "servers": [{"url": "https://catalog.example.test"}],
        "paths": paths, "components": {"schemas": schemas}
    }}})
}

fn target(key: &str, output: Value) -> Value {
    json!({"operationId": key, "responses": {"200": {"description": "Results",
        "content": {"application/json": {"schema": output}}}}})
}

async fn pull(document: &Value, source: &str, prefix: Option<&str>) -> (Value, ConformantDocument) {
    let request = PullRequest::new(sdk::conformant(&document.to_string()), source);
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
    (sdk::result_json(&result), prospective)
}

fn value(document: &ConformantDocument) -> Value {
    serde_json_compat::from_str(&document.value().text()).unwrap()
}

#[tokio::test]
async fn a_text_prefix_avoids_the_word_count_conflict() {
    // The source-puller contract's prefixedTextTools example, with OpenAPI describing
    // repeat and a count of code points. The document already has a word count.
    let text = json!({"type": "string"});
    let integer = json!({"type": "integer", "minimum": 0});
    let post = |name, output| {
        let mut operation = target(name, output);
        operation["requestBody"] = json!({"required": true, "content": {
            "application/json": {"schema": text}
        }});
        json!({"post": operation})
    };
    let mut document = json!({
        "openbindings": "0.2.0", "name": "Text tools",
        "operations": {"count": {
            "input": {"type": "object", "properties": {"payload": text},
                "required": ["payload"], "additionalProperties": false},
            "output": {"type": "object", "properties": {"words": integer}, "required": ["words"]}
        }},
        "sources": {"words": {"kind": "example.words@1"}, "text": source(
            json!({"/repeat": post("repeat", text.clone()), "/count": post("count", integer.clone())}),
            json!({}))},
        "bindings": {"countWords": {"operation": "count", "source": "words", "data": "words"}}
    });
    let (ordinary, _) = pull(&document, "text", None).await;
    assert_eq!(ordinary["report"]["omitted"][0]["item"], "operations/count");
    assert_eq!(ordinary["report"]["omitted"][0]["status"], "conflict");

    let (prefixed, prospective) = pull(&document, "text", Some("text_")).await;
    assert_eq!(prefixed["report"]["omitted"], json!([]));
    assert_eq!(
        prefixed["additions"]["operations"]["text_count"]["output"],
        integer
    );
    assert_eq!(
        prefixed["additions"]["operations"]["text_repeat"]["output"],
        text
    );
    assert_eq!(
        prefixed["additions"]["bindings"]["text_count.text"]["operation"],
        "text_count"
    );
    assert_eq!(
        prefixed["additions"]["bindings"]["text_repeat.text"]["operation"],
        "text_repeat"
    );
    assert_eq!(
        prefixed["additions"]["bindings"]["text_count.text"]["data"]["path"],
        "/count"
    );
    assert_eq!(
        value(&prospective)["operations"]["count"],
        document["operations"]["count"]
    );

    // An original alias can claim the prefixed name. The existing label names the primary key.
    document["operations"]["count"]["aliases"] = json!(["text_count"]);
    let (conflict, _) = pull(&document, "text", Some("text_")).await;
    let entry = &conflict["report"]["omitted"][0];
    assert_eq!(entry["status"], "conflict");
    assert_eq!(entry["item"], "operations/text_count");
    assert_eq!(entry["existing"], "operations/count");

    document["operations"]["count"]["output"] = integer;
    let (reused, _) = pull(&document, "text", Some("text_")).await;
    assert!(
        reused["additions"]["operations"]
            .get("text_count")
            .is_none()
    );
    assert_eq!(
        reused["additions"]["bindings"]["text_count.text"]["operation"],
        "count"
    );
}

fn catalog(amount: &str) -> Value {
    let mut list = target("listItems", json!({"$ref": "#/components/schemas/Item"}));
    // This is an instance value. It spells a reference but the member map sends it as text.
    list["parameters"] = json!([{"in": "query", "name": "label", "required": true,
        "schema": {"type": "string", "const": "#/schemas/Item"}}]);
    source(
        json!({"/items": {"get": list}}),
        json!({
            "Item": {"type": "object", "properties": {"amount": {"type": amount},
                "part": {"$ref": "#/components/schemas/Part"}}},
            "Part": {"type": "string"}
        }),
    )
}

#[tokio::test]
async fn two_sources_can_offer_the_same_names_and_judge_prefixed_entries() {
    let document = json!({"openbindings": "0.2.0", "operations": {}, "sources": {
        "inventory": catalog("string"), "billing": catalog("number")
    }});
    let (_, inventory) = pull(&document, "inventory", None).await;
    let inventory = value(&inventory);
    let (_, billing) = pull(&inventory, "billing", Some("billing_")).await;
    let mut document = value(&billing);
    assert_eq!(
        document["operations"]["listItems"],
        inventory["operations"]["listItems"]
    );
    assert_eq!(document["schemas"]["Item"], inventory["schemas"]["Item"]);
    assert_eq!(
        document["operations"]["billing_listItems"]["output"]["$ref"],
        "#/schemas/billing_Item"
    );
    assert_eq!(
        document["schemas"]["billing_Item"]["properties"]["part"]["$ref"],
        "#/schemas/billing_Part"
    );
    let binding = &document["bindings"]["billing_listItems.billing"];
    assert_eq!(binding["operation"], "billing_listItems");
    assert_eq!(
        binding["data"]["input"]["query"]["label"]["const"],
        "#/schemas/Item"
    );

    let (same, _) = pull(&document, "billing", Some("billing_")).await;
    assert_eq!(same["additions"], json!({}));
    let existing = same["report"]["existing"].as_array().unwrap();
    assert_eq!(existing.len(), 3, "{same}");
    assert!(
        existing.iter().all(|entry| entry["status"] == "current"),
        "{same}"
    );

    let mut newer = catalog("integer");
    newer["data"]["document"]["paths"]["/get"] = json!({"get": target(
        "getItem", json!({"$ref": "#/components/schemas/Item"})
    )});
    newer["data"]["document"]["paths"]["/broken/{missing}"] =
        json!({"get": target("broken", json!({"type": "string"}))});
    document["sources"]["billing"] = newer;
    let (drift, _) = pull(&document, "billing", Some("billing_")).await;
    assert_eq!(drift["additions"], json!({}));
    let stale = drift["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["schema"] == "billing_Item")
        .unwrap();
    assert_eq!(stale["status"], "stale");
    assert_eq!(
        stale["proposal"]["schema"]["properties"]["part"]["$ref"],
        "#/schemas/billing_Part"
    );
    let omitted = drift["report"]["omitted"].as_array().unwrap();
    assert!(
        omitted
            .iter()
            .any(|entry| entry["status"] == "excluded"
                && entry["item"] == "operations/billing_broken")
    );
    let conflict = omitted
        .iter()
        .find(|entry| entry["status"] == "conflict")
        .unwrap();
    assert_eq!(conflict["status"], "conflict");
    assert_eq!(conflict["item"], "operations/billing_getItem");
    assert_eq!(conflict["existing"], "schemas/billing_Item");
    assert_eq!(
        conflict["offered"]["properties"]["amount"]["type"],
        "integer"
    );
}

#[tokio::test]
async fn a_prefixed_pull_proposes_the_renamed_schema_under_the_documents_key() {
    let mut pick = source(
        json!({"/items": {"get": target("getItem", json!({
            "$ref": "#/components/schemas/PickSlip"
        }))}}),
        json!({"PickSlip": {"type": "string"}}),
    );
    let original = json!({"openbindings": "0.2.0", "operations": {}, "sources": {"billing": pick}});
    let (_, adopted) = pull(&original, "billing", Some("billing_")).await;
    let mut document = value(&adopted);
    document["schemas"]
        .as_object_mut()
        .unwrap()
        .remove("billing_PickSlip")
        .unwrap();
    document["schemas"]["billing_DeskTicket"] = json!({"type": "string"});
    document["operations"]["billing_getItem"]["output"] =
        json!({"$ref": "#/schemas/billing_DeskTicket"});
    pick["data"]["document"]["components"]["schemas"]["PickSlip"] = json!({"type": "integer"});
    document["sources"]["billing"] = pick;

    let (result, _) = pull(&document, "billing", Some("billing_")).await;
    assert_eq!(result["additions"], json!({}));
    let existing = result["report"]["existing"].as_array().unwrap();
    assert_eq!(existing.len(), 2, "{result}");
    assert_eq!(existing[0]["binding"], "billing_getItem.billing");
    assert_eq!(existing[0]["status"], "current");
    assert_eq!(existing[1]["schema"], "billing_DeskTicket");
    assert_eq!(
        existing[1]["proposal"]["schema"],
        json!({"type": "integer"})
    );
}

#[tokio::test]
async fn an_invalid_prefix_refuses_before_source_analysis() {
    let document = sdk::empty(KIND_31, "{}");
    let request = || PullRequest::new(document.clone(), sdk::SOURCE);
    let Err(RequestError::Shape(error)) = request().with_key_prefix("") else {
        panic!("the SDK admits a nonempty prefix only");
    };
    assert_eq!(error.kind(), CarrierErrorKind::EmptyString("keyPrefix"));

    let unpaired = JsonValue::parse(format!(
        r#"{{"interface":{},"source":"{}","keyPrefix":"\uD800"}}"#,
        document.value().text(),
        sdk::SOURCE
    ))
    .unwrap();
    for request in [
        request().with_key_prefix("billing/").unwrap(),
        request().with_key_prefix("-billing").unwrap(),
        PullRequest::from_json(&unpaired).unwrap(),
    ] {
        let Err(error) = OpenApi::default()
            .pull_source(request, CancellationToken::new())
            .await
        else {
            panic!("invalid keyPrefix must fail the pull");
        };
        let error = sdk::operational(error);
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(error.code(), "key-prefix-invalid");
    }
}
