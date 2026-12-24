//! Pull under the 3.2 kind, which reads a sequential success response record by record: each
//! value is one record. A new operation's output is what `itemSchema` says of a record, and
//! what the response schema says of the whole sequence is disclosed. An existing output that
//! the record's schema would widen, such as one written for the whole sequence, is kept and
//! reported, never proposed away. An ordinary JSON array stays one whole value, which the
//! response schema's count constrains.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings::{ConformantDocument, Document, Edit, ExternalSchemas, JsonValue, ValueOutcome};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use openbindings_openapi::{KIND_32, OpenApi};
use serde_json_compat::{Value, json};

const SEQUENCE_LOSS: &str = "openbindings.openapi.sequence-constraints-not-projected";
const KEPT: &str = "openbindings.openapi.sequence-record-output-indeterminate";
const MEDIA: [&str; 4] = [
    "application/jsonl",
    "application/x-ndjson",
    "application/json-seq",
    "application/geo+json-seq",
];

/// A description whose one operation answers 200 with `content`.
fn api(content: Value) -> Value {
    json!({"openapi":"3.2.1","info":{"title":"Records","version":"1"},
        "servers":[{"url":"https://stream.example"}],
        "paths":{"/items":{"get":{"operationId":"items",
            "responses":{"200":{"description":"ok","content":content}}}}},
        "components":{"schemas":{"Number":{"type":"integer"}}}})
}
/// A sequence under `media` of at least two records, each a `Number`.
fn batches(media: &str) -> Value {
    api(json!({(media):{
        "schema":{"type":"array","minItems":2},
        "itemSchema":{"$ref":"#/components/schemas/Number"}
    }}))
}
/// An authored output holding [`batches`] as one whole value: the shape of every item beside
/// the count of them all.
fn whole_sequence() -> Value {
    json!({"allOf":[
        {"type":"array","items":{"$ref":"#/schemas/Number"}},
        {"type":"array","minItems":2}
    ]})
}
async fn pulled(api: &Value) -> sdk::Pulled {
    let data = json!({"document": api.to_string()}).to_string();
    sdk::pull_new(&OpenApi::default(), KIND_32, &data)
        .await
        .ok()
        .unwrap()
}
async fn repulled(document: ConformantDocument) -> (Value, sdk::Pulled) {
    let pulled = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    (sdk::result_json(&pulled.result), pulled)
}
fn value(v: &Value) -> JsonValue {
    JsonValue::parse(v.to_string()).unwrap()
}
fn edit(document: &ConformantDocument, edits: &[Edit]) -> ConformantDocument {
    edited(document, edits).unwrap_or_else(|| {
        panic!(
            "conformant edited document: the edits leave {} non-conformant",
            document.value().text()
        )
    })
}
/// The document with `edits` applied, when it stays conformant.
fn edited(document: &ConformantDocument, edits: &[Edit]) -> Option<ConformantDocument> {
    Document::parse(&*document.value().text())
        .unwrap()
        .edit(edits)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
}
/// The document with `authored` as the operation's output.
fn authoring(document: &ConformantDocument, authored: &Value) -> ConformantDocument {
    edit(
        document,
        &[Edit::set(
            &["operations", "items", "output"],
            value(authored),
        )],
    )
}
fn parse(text: &str) -> Value {
    serde_json_compat::from_str(text).unwrap()
}
/// The `existing` entry for the binding `name`.
fn entry<'a>(result: &'a Value, name: &str) -> &'a Value {
    result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["binding"] == name)
        .unwrap_or_else(|| panic!("no entry for {name} in {result}"))
}
/// The notice of an existing entry with `code`, if any.
fn notice<'a>(entry: &'a Value, code: &str) -> Option<&'a Value> {
    entry["notices"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|n| n["code"] == code)
}
/// The loss codes the added binding of operation `key` discloses.
fn losses(result: &Value, key: &str) -> Vec<String> {
    let binding = format!("{key}.{}", sdk::SOURCE);
    result["report"]["added"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["binding"] == binding)
        .and_then(|a| a["lossy"].as_array())
        .into_iter()
        .flatten()
        .map(|loss| loss["reasonCode"].as_str().unwrap().to_owned())
        .collect()
}
/// Whether a value satisfies the operation's output. The check is the test's own.
fn satisfies(document: &ConformantDocument, key: &str, text: &str) -> bool {
    let contract = document
        .operation(key)
        .unwrap()
        .output()
        .unwrap()
        .prepare(&DefaultEvaluator::new(), &ExternalSchemas::default())
        .unwrap();
    matches!(
        contract.evaluate(&JsonValue::parse(text).unwrap()),
        ValueOutcome::Satisfies
    )
}
fn output(document: &ConformantDocument) -> Value {
    parse(&document.value().text())["operations"]["items"]["output"].clone()
}
/// That the entry proposes nothing for the operation's output.
fn keeps_output(entry: &Value) {
    let proposal = entry.get("proposal");
    assert!(
        proposal.is_none_or(|p| p.get("output").is_none() && p.get("remove").is_none()),
        "{entry}"
    );
}
/// That the entry keeps the authored output because a record's schema would widen it.
fn reports_kept(entry: &Value) {
    assert_eq!(entry["status"], "unassessed", "{entry}");
    assert_eq!(entry["reasonCode"], KEPT, "{entry}");
    let kept = notice(entry, KEPT).unwrap_or_else(|| panic!("{entry}"));
    let message = kept["message"].as_str().unwrap();
    assert!(
        message.contains("each record its own output value"),
        "{message}"
    );
    keeps_output(entry);
}

#[tokio::test]
async fn offers_each_record_without_whole_sequence_constraints() {
    for media in MEDIA {
        let pulled = pulled(&batches(media)).await;
        let result = sdk::result_json(&pulled.result);
        let data = &result["additions"]["bindings"]["items.api"]["data"];
        assert_eq!(data["responseMedia"], media, "{result}");
        assert_eq!(
            result["additions"]["operations"]["items"]["output"],
            json!({"$ref":"#/schemas/Number"}),
            "{media} {result}"
        );
        // The whole sequence's type and minItems constrain no value.
        for (text, expect) in [
            ("1", true),
            ("[1]", false),
            ("[1,2]", false),
            ("[]", false),
            ("false", false),
        ] {
            assert_eq!(
                satisfies(&pulled.document, "items", text),
                expect,
                "{media} {text}"
            );
        }
        assert!(
            losses(&result, "items").contains(&SEQUENCE_LOSS.to_owned()),
            "{result}"
        );
    }
}

#[tokio::test]
async fn carries_a_plain_whole_sequence_items_to_each_record() {
    // Plain items apply to every element alike, so each record keeps them, and nothing of
    // the whole sequence is lost.
    let plain = api(json!({"application/jsonl":{
        "schema":{"type":"array","description":"All of them","items":{"$ref":"#/components/schemas/Number"}}
    }}));
    let result = sdk::result_json(&pulled(&plain).await.result);
    assert_eq!(
        result["additions"]["operations"]["items"]["output"],
        json!({"$ref":"#/schemas/Number"}),
        "{result}"
    );
    assert!(!losses(&result, "items").contains(&SEQUENCE_LOSS.to_owned()));

    // Both itemSchema and plain items hold for each record.
    let both = api(json!({"application/jsonl":{
        "schema":{"type":"array","items":{"minimum":0}},
        "itemSchema":{"type":"integer"}
    }}));
    let document = pulled(&both).await.document;
    for (text, expect) in [("0", true), ("-1", false), ("0.5", false)] {
        assert_eq!(satisfies(&document, "items", text), expect, "{text}");
    }

    // prefixItems makes items positional, which no single record shows.
    let positional = api(json!({"application/jsonl":{
        "schema":{"type":"array","prefixItems":[{"type":"string"}],"items":{"type":"integer"}}
    }}));
    let result = sdk::result_json(&pulled(&positional).await.result);
    assert_eq!(
        result["additions"]["operations"]["items"]["output"],
        json!({}),
        "{result}"
    );
    assert!(losses(&result, "items").contains(&SEQUENCE_LOSS.to_owned()));
}

#[tokio::test]
async fn a_json_array_response_stays_one_whole_output_its_count_constrains() {
    let array = api(json!({"application/json":{
        "schema":{"type":"array","minItems":2,"items":{"$ref":"#/components/schemas/Number"}}
    }}));
    let pulled = pulled(&array).await;
    let result = sdk::result_json(&pulled.result);
    assert_eq!(
        result["additions"]["operations"]["items"]["output"],
        json!({"type":"array","minItems":2,"items":{"$ref":"#/schemas/Number"}}),
        "{result}"
    );
    // The count holds of the one whole value, unlike any record of a sequence.
    for (text, expect) in [
        ("[1,2]", true),
        ("[1,2,3]", true),
        ("[1]", false),
        ("[]", false),
        ("[1,false]", false),
    ] {
        assert_eq!(satisfies(&pulled.document, "items", text), expect, "{text}");
    }
    assert!(!losses(&result, "items").contains(&SEQUENCE_LOSS.to_owned()));

    // An output authored for the whole sequence raises nothing against one whole value, and
    // its count still holds of it.
    let authored = authoring(&pulled.document, &whole_sequence());
    let (result, after) = repulled(authored).await;
    let items = entry(&result, "items.api");
    assert!(notice(items, KEPT).is_none(), "{items}");
    assert!(notice(items, SEQUENCE_LOSS).is_none(), "{items}");
    for (text, expect) in [("[1,2]", true), ("[1]", false)] {
        assert_eq!(
            satisfies(&after.document, "items", text),
            expect,
            "{text} {result}"
        );
    }

    let (result, _) = repulled(pulled.document).await;
    let items = entry(&result, "items.api");
    assert_eq!(items["status"], "current", "{result}");
    assert!(notice(items, KEPT).is_none());
}

#[tokio::test]
async fn keeps_and_reports_an_output_written_for_the_whole_sequence() {
    let first = pulled(&batches("application/x-ndjson")).await.document;
    // Beside the item shape in allOf, through the document's own schemas, and without a count.
    let batch = json!({"allOf":[{"$ref":"#/schemas/Batch"},{"description":"A batch"}]});
    for held in [
        whole_sequence(),
        batch,
        json!({"type":"array","items":{"$ref":"#/schemas/Number"}}),
    ] {
        let document = edit(
            &first,
            &[
                Edit::set(
                    &["schemas", "Batch"],
                    value(&json!({"type":"array","minItems":3})),
                ),
                Edit::set(&["operations", "items", "output"], value(&held)),
            ],
        );
        let (result, after) = repulled(document).await;
        let items = entry(&result, "items.api");
        reports_kept(items);
        // What the whole sequence says is not carried, and the report says so.
        assert!(notice(items, SEQUENCE_LOSS).is_some(), "{items}");
        assert_eq!(output(&after.document), held);
        let schemas = &parse(&after.document.value().text())["schemas"];
        assert_eq!(schemas["Batch"], json!({"type":"array","minItems":3}));
        assert!(!after.complete());
    }
}

#[tokio::test]
async fn keeps_the_output_when_another_representation_can_answer() {
    // The binding asks for records, but the 200 also offers a JSON array.
    let api = api(json!({
        "application/json":{"schema":{"type":"array","items":{"$ref":"#/components/schemas/Number"}}},
        "application/x-ndjson":{"itemSchema":{"$ref":"#/components/schemas/Number"}}
    }));
    let first = pulled(&api).await.document;
    let authored = json!({"type":"array","minItems":2});
    let document = edit(
        &first,
        &[
            Edit::set(
                &["bindings", "items.api", "data", "responseMedia"],
                value(&json!("application/x-ndjson")),
            ),
            Edit::set(&["operations", "items", "output"], value(&authored)),
        ],
    );
    let (result, after) = repulled(document).await;
    reports_kept(entry(&result, "items.api"));
    assert_eq!(output(&after.document), authored);
}

#[tokio::test]
async fn keeps_a_mapped_or_expressed_output() {
    let first = pulled(&batches("application/jsonl")).await.document;
    let adapted = |map: Value, authored: &Value| {
        edit(
            &first,
            &[
                Edit::set(&["bindings", "items.api", "data", "output"], value(&map)),
                Edit::set(&["operations", "items", "output"], value(authored)),
            ],
        )
    };
    // An output map puts each record under a member, which the held output has as an array.
    let mapped = json!({"type":"object","properties":{
        "records":{"type":"array","minItems":2}
    },"required":["records"]});
    let (result, after) = repulled(adapted(json!({"body":"records"}), &mapped)).await;
    reports_kept(entry(&result, "items.api"));
    assert_eq!(output(&after.document), mapped);

    // Pull cannot tell what a JSONata output makes of each record.
    let authored = json!({"type":"array","minItems":2});
    let (result, after) = repulled(adapted(json!("[$, $]"), &authored)).await;
    let items = entry(&result, "items.api");
    assert_eq!(items["status"], "unassessed", "{result}");
    assert_eq!(items["reasonCode"], "openbindings.openapi.output-adapted");
    assert!(notice(items, KEPT).is_none(), "{items}");
    keeps_output(items);
    assert_eq!(output(&after.document), authored);
}

#[tokio::test]
async fn proposes_a_narrower_record_output() {
    // An authored output of a number or a string admits every record, so narrowing it weakens
    // nothing.
    let api = api(json!({"application/jsonl":{
        "itemSchema":{"$ref":"#/components/schemas/Number"}
    }}));
    let first = pulled(&api).await.document;
    let wider = json!({"anyOf":[{"$ref":"#/schemas/Number"},{"type":"string"}]});
    let (result, _) = repulled(authoring(&first, &wider)).await;
    let items = entry(&result, "items.api");
    assert_eq!(items["status"], "stale", "{result}");
    assert_eq!(
        items["proposal"]["output"],
        json!({"$ref":"#/schemas/Number"}),
        "{items}"
    );
    assert!(notice(items, KEPT).is_none());
}
