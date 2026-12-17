//! Pull under the 3.2 kind's r4 label, which reads a sequential success response record by
//! record: each value is a one-item array. A new operation's output says that of every value,
//! keeping what `itemSchema` says of each record and disclosing what the response schema says
//! of the whole sequence. An existing output that a one-item array breaks is kept and reported,
//! never proposed away, and what pull cannot prove stays apart from what it knows. The r3
//! label keeps the whole sequence as one value.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings::{ConformantDocument, Document, Edit, ExternalSchemas, JsonValue, ValueOutcome};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use openbindings_openapi::{KIND_32, KIND_32_R4, OpenApi};
use serde_json_compat::{Value, json};

const SEQUENCE_LOSS: &str = "openbindings.openapi.sequence-constraints-not-projected";
const CONFLICT: &str = "openbindings.openapi.sequence-record-output-conflict";
const INDETERMINATE: &str = "openbindings.openapi.sequence-record-output-indeterminate";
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
async fn pulled(kind: &str, api: &Value) -> sdk::Pulled {
    let data = json!({"document": api.to_string()}).to_string();
    sdk::pull_new(&OpenApi::default(), kind, &data)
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
    Document::parse(document.value().text())
        .unwrap()
        .edit(edits)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
}
/// The document with its source under another kind label, as an author moving to it would.
fn labelled(document: &ConformantDocument, kind: &str) -> ConformantDocument {
    edit(
        document,
        &[Edit::set(
            &["sources", sdk::SOURCE, "kind"],
            value(&json!(kind)),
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
    parse(document.value().text())["operations"]["items"]["output"].clone()
}
/// That the entry proposes nothing for the operation's output.
fn keeps_output(entry: &Value) {
    let proposal = entry.get("proposal");
    assert!(
        proposal.is_none_or(|p| p.get("output").is_none() && p.get("remove").is_none()),
        "{entry}"
    );
}
/// That the entry claims no item count for the records: no conflict, and nothing left open
/// that names a count.
fn claims_no_count(entry: &Value) {
    assert!(notice(entry, CONFLICT).is_none(), "{entry}");
    assert!(
        notice(entry, INDETERMINATE).is_none_or(|n| n["details"].get("requiredItems").is_none()),
        "{entry}"
    );
}

#[tokio::test]
async fn r4_offers_each_record_as_a_one_item_array_without_whole_sequence_constraints() {
    for media in MEDIA {
        let pulled = pulled(KIND_32_R4, &batches(media)).await;
        let result = sdk::result_json(&pulled.result);
        let data = &result["additions"]["bindings"]["items.api"]["data"];
        assert_eq!(data["responseMedia"], media, "{result}");
        assert_eq!(
            result["additions"]["operations"]["items"]["output"],
            json!({"type":"array","minItems":1,"maxItems":1,"items":{"$ref":"#/schemas/Number"}}),
            "{media} {result}"
        );
        // The whole sequence's minItems constrains no value: a record is never two.
        for (text, expect) in [
            ("[1]", true),
            ("[1,2]", false),
            ("[]", false),
            ("[false]", false),
            ("1", false),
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
async fn r4_carries_a_plain_whole_sequence_items_to_each_record() {
    // Plain items apply to every element alike, so each record keeps them, and nothing of
    // the whole sequence is lost.
    let plain = api(json!({"application/jsonl":{
        "schema":{"type":"array","description":"All of them","items":{"$ref":"#/components/schemas/Number"}}
    }}));
    let result = sdk::result_json(&pulled(KIND_32_R4, &plain).await.result);
    assert_eq!(
        result["additions"]["operations"]["items"]["output"],
        json!({"type":"array","minItems":1,"maxItems":1,"items":{"$ref":"#/schemas/Number"}}),
        "{result}"
    );
    assert!(!losses(&result, "items").contains(&SEQUENCE_LOSS.to_owned()));

    // Both itemSchema and plain items hold for each record.
    let both = api(json!({"application/jsonl":{
        "schema":{"type":"array","items":{"minimum":0}},
        "itemSchema":{"type":"integer"}
    }}));
    let document = pulled(KIND_32_R4, &both).await.document;
    for (text, expect) in [("[0]", true), ("[-1]", false), ("[0.5]", false)] {
        assert_eq!(satisfies(&document, "items", text), expect, "{text}");
    }

    // prefixItems makes items positional, which no single record shows.
    let positional = api(json!({"application/jsonl":{
        "schema":{"type":"array","prefixItems":[{"type":"string"}],"items":{"type":"integer"}}
    }}));
    let result = sdk::result_json(&pulled(KIND_32_R4, &positional).await.result);
    assert_eq!(
        result["additions"]["operations"]["items"]["output"],
        json!({"type":"array","minItems":1,"maxItems":1}),
        "{result}"
    );
    assert!(losses(&result, "items").contains(&SEQUENCE_LOSS.to_owned()));
}

#[tokio::test]
async fn a_json_array_response_stays_one_whole_output_under_either_label() {
    let array = api(json!({"application/json":{
        "schema":{"type":"array","minItems":2,"items":{"$ref":"#/components/schemas/Number"}}
    }}));
    for kind in [KIND_32, KIND_32_R4] {
        let pulled = pulled(kind, &array).await;
        let result = sdk::result_json(&pulled.result);
        assert_eq!(
            result["additions"]["operations"]["items"]["output"],
            json!({"type":"array","minItems":2,"items":{"$ref":"#/schemas/Number"}}),
            "{kind} {result}"
        );
        assert!(satisfies(&pulled.document, "items", "[1,2]"), "{kind}");
        assert!(!losses(&result, "items").contains(&SEQUENCE_LOSS.to_owned()));
    }
}

#[tokio::test]
async fn r3_keeps_the_whole_sequence_and_its_output_stays_current() {
    let pulled = pulled(KIND_32, &batches("application/x-ndjson")).await;
    let result = sdk::result_json(&pulled.result);
    assert_eq!(
        result["additions"]["operations"]["items"]["output"],
        json!({"allOf":[
            {"type":"array","items":{"$ref":"#/schemas/Number"}},
            {"type":"array","minItems":2}
        ]}),
        "{result}"
    );
    assert!(!losses(&result, "items").contains(&SEQUENCE_LOSS.to_owned()));
    let (result, _) = repulled(pulled.document).await;
    let items = entry(&result, "items.api");
    assert_eq!(items["status"], "current", "{result}");
    assert!(notice(items, CONFLICT).is_none() && notice(items, INDETERMINATE).is_none());
}

#[tokio::test]
async fn r4_reports_an_authored_output_one_record_breaks_and_keeps_it() {
    // An r3 pull wrote the whole sequence's minItems beside the item shape, in allOf.
    let r3 = pulled(KIND_32, &batches("application/x-ndjson"))
        .await
        .document;
    let held = output(&r3);
    let document = labelled(&r3, KIND_32_R4);
    let (result, after) = repulled(document).await;
    let items = entry(&result, "items.api");
    assert_eq!(items["status"], "unassessed", "{result}");
    assert_eq!(items["reasonCode"], CONFLICT, "{result}");
    keeps_output(items);
    let conflict = notice(items, CONFLICT).expect("a conflict notice");
    assert_eq!(conflict["details"]["requiredItems"], 2, "{conflict}");
    assert_eq!(conflict["details"]["recordItems"], 1, "{conflict}");
    let message = conflict["message"].as_str().unwrap();
    assert!(message.contains("at least 2 items"), "{message}");
    assert!(message.contains("one-item array"), "{message}");
    assert!(notice(items, INDETERMINATE).is_none(), "{items}");
    // What the whole sequence says is not carried, and the report says so.
    assert!(notice(items, SEQUENCE_LOSS).is_some(), "{items}");
    assert_eq!(output(&after.document), held);
    assert!(!after.complete());
}

#[tokio::test]
async fn r4_follows_named_and_composed_authored_outputs_to_their_item_count() {
    let r3 = pulled(KIND_32, &batches("application/jsonl"))
        .await
        .document;
    let authored = json!({"allOf":[{"$ref":"#/schemas/Batch"},{"description":"A batch"}]});
    let document = edit(
        &labelled(&r3, KIND_32_R4),
        &[
            Edit::set(
                &["schemas", "Batch"],
                value(&json!({"type":"array","minItems":3})),
            ),
            Edit::set(&["operations", "items", "output"], value(&authored)),
        ],
    );
    let (result, after) = repulled(document).await;
    let items = entry(&result, "items.api");
    assert_eq!(items["reasonCode"], CONFLICT, "{result}");
    assert_eq!(
        notice(items, CONFLICT).unwrap()["details"]["requiredItems"],
        3
    );
    keeps_output(items);
    assert_eq!(output(&after.document), authored);
    let schemas = &parse(after.document.value().text())["schemas"];
    assert_eq!(schemas["Batch"], json!({"type":"array","minItems":3}));
}

#[tokio::test]
async fn r4_leaves_an_output_open_when_another_representation_can_answer() {
    // The binding asks for records, but the 200 also offers a JSON array.
    let api = api(json!({
        "application/json":{"schema":{"type":"array","items":{"$ref":"#/components/schemas/Number"}}},
        "application/x-ndjson":{"itemSchema":{"$ref":"#/components/schemas/Number"}}
    }));
    let first = pulled(KIND_32_R4, &api).await.document;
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
    let items = entry(&result, "items.api");
    let open = notice(items, INDETERMINATE).unwrap_or_else(|| panic!("{result}"));
    assert_eq!(open["details"]["requiredItems"], 2, "{open}");
    assert!(open["details"].get("recordItems").is_none(), "{open}");
    assert!(notice(items, CONFLICT).is_none(), "{items}");
    keeps_output(items);
    assert_eq!(output(&after.document), authored);
}

#[tokio::test]
async fn r4_leaves_a_mapped_or_expressed_output_open() {
    let first = pulled(KIND_32_R4, &batches("application/jsonl"))
        .await
        .document;
    // An output map puts each record under a member: its arrays prove nothing either way.
    let mapped = json!({"type":"object","properties":{
        "records":{"type":"array","minItems":2}
    },"required":["records"]});
    let document = edit(
        &first,
        &[
            Edit::set(
                &["bindings", "items.api", "data", "output"],
                value(&json!({"body":"records"})),
            ),
            Edit::set(&["operations", "items", "output"], value(&mapped)),
        ],
    );
    let (result, after) = repulled(document).await;
    let items = entry(&result, "items.api");
    assert!(notice(items, INDETERMINATE).is_some(), "{result}");
    assert!(notice(items, CONFLICT).is_none(), "{items}");
    keeps_output(items);
    assert_eq!(output(&after.document), mapped);

    // A JSONata output can make a larger array of each record.
    let authored = json!({"type":"array","minItems":2});
    let document = edit(
        &first,
        &[
            Edit::set(
                &["bindings", "items.api", "data", "output"],
                value(&json!("$append($, $)")),
            ),
            Edit::set(&["operations", "items", "output"], value(&authored)),
        ],
    );
    let (result, after) = repulled(document).await;
    let items = entry(&result, "items.api");
    assert_eq!(items["status"], "unassessed", "{result}");
    assert_eq!(items["reasonCode"], "openbindings.openapi.output-adapted");
    let open = notice(items, INDETERMINATE).unwrap_or_else(|| panic!("{result}"));
    assert!(
        open["message"].as_str().unwrap().contains("JSONata"),
        "{open}"
    );
    assert!(notice(items, CONFLICT).is_none(), "{items}");
    keeps_output(items);
    assert_eq!(output(&after.document), authored);
}

#[tokio::test]
async fn r4_proposes_the_narrower_record_output_for_a_whole_sequence_without_a_count() {
    // An r3 output of any number of records admits every one-item array, so narrowing it
    // weakens nothing.
    let api = api(json!({"application/jsonl":{
        "itemSchema":{"$ref":"#/components/schemas/Number"}
    }}));
    let r3 = pulled(KIND_32, &api).await.document;
    assert_eq!(
        output(&r3),
        json!({"type":"array","items":{"$ref":"#/schemas/Number"}})
    );
    let (result, _) = repulled(labelled(&r3, KIND_32_R4)).await;
    let items = entry(&result, "items.api");
    assert_eq!(items["status"], "stale", "{result}");
    assert_eq!(
        items["proposal"]["output"],
        json!({"type":"array","minItems":1,"maxItems":1,"items":{"$ref":"#/schemas/Number"}}),
        "{items}"
    );
    assert!(notice(items, CONFLICT).is_none() && notice(items, INDETERMINATE).is_none());
}

#[tokio::test]
async fn r4_reads_an_item_count_however_json_spells_the_integer() {
    let r3 = pulled(KIND_32, &batches("application/jsonl"))
        .await
        .document;
    let r4 = labelled(&r3, KIND_32_R4);
    for (count, required) in [
        ("2.0", Some(2)),
        ("2e0", Some(2)),
        ("20E-1", Some(2)),
        ("0.3e1", Some(3)),
        ("1.0", None),
        ("1e0", None),
        ("10e-1", None),
        // A count past u64 is not reported, and a zero claims none, however large the exponent.
        ("1e400", None),
        ("1e99999999999999999999", None),
        ("0e99999999999999999999", None),
    ] {
        let authored = format!(r#"{{"type":"array","minItems":{count}}}"#);
        let authored = JsonValue::parse(authored).unwrap();
        let document = edit(
            &r4,
            &[Edit::set(&["operations", "items", "output"], authored)],
        );
        let (result, after) = repulled(document).await;
        let items = entry(&result, "items.api");
        match required {
            Some(required) => {
                assert_eq!(items["reasonCode"], CONFLICT, "{count} {result}");
                let conflict = notice(items, CONFLICT).unwrap();
                assert_eq!(
                    conflict["details"]["requiredItems"], required,
                    "{count} {conflict}"
                );
                keeps_output(items);
                assert!(!after.complete(), "{count}");
            }
            None => claims_no_count(items),
        }
    }
}

#[tokio::test]
async fn r4_names_the_member_a_map_puts_each_record_in_and_what_it_requires() {
    let first = pulled(KIND_32_R4, &batches("application/jsonl"))
        .await
        .document;
    let mapped = json!({"type":"object","properties":{
        "records":{"allOf":[{"$ref":"#/schemas/Batch"}]}
    }});
    let document = edit(
        &first,
        &[
            Edit::set(
                &["schemas", "Batch"],
                value(&json!({"type":"array","minItems":3})),
            ),
            Edit::set(
                &["bindings", "items.api", "data", "output"],
                value(&json!({"body":"records"})),
            ),
            Edit::set(&["operations", "items", "output"], value(&mapped)),
        ],
    );
    let (result, after) = repulled(document).await;
    let items = entry(&result, "items.api");
    let open = notice(items, INDETERMINATE).unwrap_or_else(|| panic!("{result}"));
    assert_eq!(open["details"]["requiredItems"], 3, "{open}");
    assert_eq!(open["details"]["member"], "records", "{open}");
    assert!(open["details"].get("recordItems").is_none(), "{open}");
    let message = open["message"].as_str().unwrap();
    assert!(message.contains(r#"member "records""#), "{message}");
    assert!(notice(items, CONFLICT).is_none(), "{items}");
    keeps_output(items);
    assert_eq!(output(&after.document), mapped);
}

#[tokio::test]
async fn r4_takes_no_item_count_from_annotations_negations_or_elsewhere_in_the_output() {
    let first = pulled(KIND_32_R4, &batches("application/jsonl"))
        .await
        .document;
    // Each count is data, an annotation, a negation, another member, or a branch the mapped
    // value need not take: none is required where the records go.
    let mapped = json!({"type":"object",
        "properties":{
            "records":{"type":"array","default":[1,2],"examples":[[1,2,3]]},
            "others":{"type":"array","minItems":3}
        },
        "default":{"records":[1,2]},
        "examples":[{"records":[1,2,3,4]}],
        "x-note":{"minItems":4},
        "not":{"properties":{"records":{"minItems":5}},"required":["forbidden"]},
        "anyOf":[{"required":["records"]},{"properties":{"records":{"minItems":6}}}]
    });
    for adapted in [json!({"body":"records"}), json!("{'records': $}")] {
        let document = edit(
            &first,
            &[
                Edit::set(
                    &["bindings", "items.api", "data", "output"],
                    value(&adapted),
                ),
                Edit::set(&["operations", "items", "output"], value(&mapped)),
            ],
        );
        let (result, _) = repulled(document).await;
        claims_no_count(entry(&result, "items.api"));
    }
    // Values reaching the output as they are meet only its own count.
    let direct = json!({"type":"array",
        "default":[1,2],
        "examples":[[1,2,3]],
        "x-batch":{"minItems":4},
        "not":{"minItems":5},
        "anyOf":[{"type":"array"},{"minItems":6}]
    });
    let document = edit(
        &first,
        &[Edit::set(
            &["operations", "items", "output"],
            value(&direct),
        )],
    );
    let (result, _) = repulled(document).await;
    claims_no_count(entry(&result, "items.api"));
}

#[tokio::test]
async fn r4_follows_no_reference_an_id_may_have_moved() {
    let r3 = pulled(KIND_32, &batches("application/jsonl"))
        .await
        .document;
    let r4 = edit(
        &labelled(&r3, KIND_32_R4),
        &[Edit::set(
            &["schemas", "Batch"],
            value(&json!({"type":"array","minItems":3})),
        )],
    );
    let authored = |output: &Value, map: Option<Value>| {
        let mut edits = vec![Edit::set(&["operations", "items", "output"], value(output))];
        edits.extend(
            map.as_ref()
                .map(|map| Edit::set(&["bindings", "items.api", "data", "output"], value(map))),
        );
        edited(&r4, &edits).unwrap_or_else(|| {
            panic!(
                "output {output} with map {map:?} is not conformant in {}",
                r4.value().text()
            )
        })
    };
    // Without an `$id`, the reference names the document's Batch, which one record breaks.
    let (result, _) = repulled(authored(&json!({"$ref":"#/schemas/Batch"}), None)).await;
    let items = entry(&result, "items.api");
    assert_eq!(items["reasonCode"], CONFLICT, "{result}");
    assert_eq!(
        notice(items, CONFLICT).unwrap()["details"]["requiredItems"],
        3
    );

    // Under an `$id`, the same spelling names nothing: `schemas` in the embedded resource is
    // no schema location, so conformance refuses the output before pull sees it.
    let misplaced = json!({"$id":"https://records.example/batch","$ref":"#/schemas/Batch",
        "schemas":{"Batch":{"type":"array"}}});
    let misplacing = [Edit::set(
        &["operations", "items", "output"],
        value(&misplaced),
    )];
    assert!(
        edited(&r4, &misplacing).is_none(),
        "output {misplaced} is conformant in {}",
        r4.value().text()
    );

    // Under an `$id`, `#/$defs/Batch` names the embedded resource's own Batch, which has no
    // count, so pull claims none.
    let embedded = json!({"$id":"https://records.example/batch","$ref":"#/$defs/Batch",
        "$defs":{"Batch":{"type":"array"}}});
    let page = json!({"$id":"https://records.example/page","type":"object",
        "properties":{"records":{"$ref":"#/$defs/Batch"}},
        "$defs":{"Batch":{"type":"array"}}});
    for (output, map) in [
        (embedded.clone(), None),
        (json!({"allOf":[embedded]}), None),
        (page, Some(json!({"body":"records"}))),
    ] {
        let (result, _) = repulled(authored(&output, map)).await;
        claims_no_count(entry(&result, "items.api"));
    }
}
