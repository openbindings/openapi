#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::JsonValue;
use openbindings_openapi::{KIND_30, KIND_31, KIND_32, OpenApi};
use serde_json_compat::{Value, json};

use openbindings::{ExternalSchemas, ValueOutcome};
use openbindings_invocation::BindingRequest;
use openbindings_json_schema_evaluator::DefaultEvaluator;
async fn answer(
    doc: openbindings::ConformantDocument,
    binding: &str,
    status: u16,
    body: &str,
) -> Vec<String> {
    let headers = vec![Header::new("Content-Type", b"application/json")];
    let body = body.as_bytes().to_vec();
    let provider = OpenApi::default().with_transport(
        move |request: PreparedRequest, cancellation: Cancellation| {
            let (headers, body) = (headers.clone(), body.clone());
            async move {
                request
                    .invoke(
                        cancellation,
                        &HostCapabilities::programmable(),
                        move |_, _| async move {
                            let mut response = ResponseInput::new(
                                status,
                                headers,
                                body.into(),
                                BodyState::Complete,
                                Provenance::Wire,
                            );
                            response.header_delivery = HeaderDelivery::Complete;
                            TransportResult {
                                response: Some(response),
                                upload: UploadState::Complete,
                                error_detail: None,
                            }
                        },
                    )
                    .await
            }
        },
    );
    let (frames, end) = sdk::drive(&provider, BindingRequest::new(doc, binding), &["{}"]).await;
    end.unwrap();
    frames
}

#[tokio::test]
async fn a_failure_promoted_to_output_needs_its_own_comparison() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let response = |t: &str| json!({"description":"Result","content":{"application/json":{"schema":{"type":t}}}});
        let spec = json!({"openapi":version,"info":{"title":"Case","version":"1"},
        "servers":[{"url":"https://review.invalid"}],
        "paths":{"/orders":{"get":{"operationId":"orders","responses":{
            "200":response("string"),"404":response("string"),"409":response("boolean")
        }}}}});
        let owner = OpenApi::default();
        let fresh = sdk::pull_new(&owner, kind, &sdk::source_data(&spec, None))
            .await
            .ok()
            .unwrap();
        let mut raw: Value = serde_json_compat::from_str(&fresh.text()).unwrap();
        assert_eq!(raw["operations"]["orders"]["output"]["type"], "string");
        let key = raw["bindings"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        raw["bindings"][&key]["data"]["failure"] = json!(["404"]);
        for (label, schema, wire) in [
            ("before", "string", r#""absent""#),
            ("changed", "integer", "123"),
        ] {
            raw["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/orders"]["get"]["responses"]
                ["404"] = response(schema);
            let doc = sdk::conformant(&raw.to_string());
            let pull = sdk::pull_document(&owner, doc.clone(), sdk::SOURCE)
                .await
                .ok()
                .unwrap();
            let report = sdk::result_json(&pull.result);
            let found = report["report"]["existing"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["binding"] == key)
                .unwrap();
            let after: Value = serde_json_compat::from_str(&pull.text()).unwrap();
            assert_eq!(after, raw);
            if label == "changed" {
                assert_eq!(found["status"], "unassessed", "{found}");
                assert_eq!(
                    found["reasonCode"], "openbindings.openapi.failure-output-conflict",
                    "{found}"
                );
                assert!(
                    found.get("proposal").is_none() && found.get("judgedPartsCurrent").is_none()
                );
                assert_eq!(found["details"]["response"], "404");
                assert_eq!(found["details"]["outputType"], "string");
                assert_eq!(found["details"]["offeredType"], "integer");
            } else {
                assert_eq!(found["status"], "current", "{found}");
            }
            let contract = doc
                .operation("orders")
                .unwrap()
                .output()
                .unwrap()
                .prepare(&DefaultEvaluator::new(), &ExternalSchemas::default())
                .unwrap();
            for (status, body) in [(200, r#""ok""#), (404, wire)] {
                let values = answer(doc.clone(), &key, status, body).await;
                assert_eq!(values.len(), 1);
                let value = JsonValue::parse(&values[0]).unwrap();
                let verdict = contract.evaluate(&value);
                let okay = matches!(verdict, ValueOutcome::Satisfies);
                assert!(!matches!(verdict, ValueOutcome::NoVerdict { .. }));
                assert_eq!(okay, status == 200 || label == "before");
                assert_eq!(values[0], body);
            }
        }
    }
}

#[tokio::test]
async fn precedence_no_content_and_unresolved_evidence() {
    let status = |schema: Value| json!({"description":"result","content":{"application/json":{"schema":schema}}});
    let text = status(json!({"type":"string"}));
    let number = status(json!({"type":"integer"}));
    let api = json!({"openapi":"3.1.2","info":{"title":"Exercise","version":"1"},"servers":[{"url":"https://review.invalid"}],
        "paths":{"/orders":{"get":{"operationId":"orders","responses":{"200":text}}}}});
    let owner = OpenApi::default();
    let fresh = sdk::pull_new(&owner, KIND_31, &sdk::source_data(&api, None))
        .await
        .ok()
        .unwrap();
    let original: Value = serde_json_compat::from_str(&fresh.text()).unwrap();
    let key = original["bindings"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();

    for (member, expression) in [("input", "{}"), ("output", "$")] {
        let mut doc = original.clone();
        doc["bindings"][&key]["data"]["failure"] = json!(["404"]);
        doc["bindings"][&key]["data"][member] = json!(expression);
        doc["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/orders"]["get"]["responses"]["404"] =
            number.clone();
        let pull = sdk::pull_document(&owner, sdk::conformant(&doc.to_string()), sdk::SOURCE)
            .await
            .ok()
            .unwrap();
        let report = sdk::result_json(&pull.result);
        let entry = report["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["binding"] == key)
            .unwrap();
        assert_eq!(entry["status"], "unassessed", "{entry}");
        assert!(
            entry["notices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["code"] == "openbindings.openapi.failure-output-conflict"),
            "{entry}"
        );
        let after: Value = serde_json_compat::from_str(&pull.text()).unwrap();
        assert_eq!(after, doc);
    }
    for (name, codes, extra, expected) in [
        (
            "annotations",
            json!(["404"]),
            json!({"404":status(json!({"type":"string","title":"absent","description":"new annotation"}))}),
            "current",
        ),
        (
            "media-case",
            json!(["404"]),
            json!({"404":{"description":"declared","content":{"Application/JSON":{"schema":{"type":"string"}}}}}),
            "current",
        ),
        (
            "range-order",
            json!(["409", "4XX"]),
            json!({"4XX":number}),
            "conflict",
        ),
        (
            "range-reverse",
            json!(["4XX", "409"]),
            json!({"4XX":number}),
            "conflict",
        ),
        (
            "dense",
            json!(["4XX"]),
            json!({"401":number,"402":number,"403":number,"404":number,"405":status(json!({})),"406":status(json!({}))}),
            "conflict",
        ),
        ("undeclared", json!(["404"]), json!({}), "current"),
        ("empty", json!([]), json!({"404":number}), "current"),
        (
            "none",
            json!(["404"]),
            json!({"404":{"description":"absent"}}),
            "current",
        ),
        ("other", json!(["403"]), json!({"404":number}), "current"),
        (
            "shadow",
            json!(["404"]),
            json!({"4XX":number,"404":text}),
            "current",
        ),
        (
            "class",
            json!(["4XX"]),
            json!({"404":number,"4XX":text}),
            "conflict",
        ),
        ("range", json!(["404"]), json!({"4XX":number}), "conflict"),
        (
            "fallback",
            json!(["404"]),
            json!({"default":number}),
            "conflict",
        ),
        ("proxy", json!(["407"]), json!({"407":number}), "current"),
        (
            "unavailable",
            json!(["404"]),
            json!({"404":status(json!({"$ref":"https://review.invalid/missing.json"}))}),
            "indeterminate",
        ),
        (
            "restricted",
            json!(["404"]),
            json!({"404":status(json!({"type":"integer","minimum":2}))}),
            "indeterminate",
        ),
        (
            "both",
            json!(["404", "409"]),
            json!({"404":status(json!({})),"409":number}),
            "conflict",
        ),
    ] {
        let mut doc = original.clone();
        doc["bindings"][&key]["data"]["failure"] = codes;
        doc["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/orders"]["get"]["responses"]
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let pull = sdk::pull_document(&owner, sdk::conformant(&doc.to_string()), sdk::SOURCE)
            .await
            .ok()
            .unwrap();
        let report = sdk::result_json(&pull.result);
        let entry = report["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["binding"] == key)
            .unwrap();
        let next: Value = serde_json_compat::from_str(&pull.text()).unwrap();
        assert_eq!(next, doc, "{name}");
        if name == "both" {
            assert!(
                entry["notices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n["code"] == "openbindings.openapi.failure-output-indeterminate")
            );
        }
        if matches!(name, "range-order" | "range-reverse") {
            assert_eq!(entry["details"]["status"], 400);
            assert_eq!(entry["details"]["response"], "4XX");
        }
        if name == "dense" {
            assert_eq!(entry["details"]["responses"], 4);
            assert!(
                entry["notices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n["details"]["responses"] == 2)
            );
        }
        if name == "fallback" {
            assert_eq!(entry["reasonCode"], "openbindings.openapi.output-adapted");
            assert!(
                entry["notices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n["details"]["status"] == 404
                        && n["details"]["response"] == "default"
                        && n["code"] == "openbindings.openapi.failure-output-conflict")
            );
            continue;
        }
        if expected == "indeterminate" {
            assert_eq!(entry["status"], "current", "{entry}");
            assert!(
                entry["notices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n["code"] == "openbindings.openapi.failure-output-indeterminate")
            );
            continue;
        }
        if expected == "current" {
            assert_eq!(entry["status"], "current", "{name}: {entry}");
        } else {
            assert_eq!(
                entry["reasonCode"],
                format!("openbindings.openapi.failure-output-{expected}"),
                "{name}: {entry}"
            );
            assert!(entry.get("proposal").is_none() && entry.get("judgedPartsCurrent").is_none());
        }
    }
}

#[tokio::test]
async fn additional_method_name_is_case_sensitive() {
    let spec = json!({"openapi":"3.2.0","info":{"title":"Case","version":"1"},
    "servers":[{"url":"https://review.invalid"}],
    "paths":{"/head":{"additionalOperations":{"Head":{"operationId":"getResult","responses":{
      "200":{"description":"ok","content":{"application/json":{"schema":{"type":"string"}}}},
      "404":{"description":"missing","content":{"application/json":{"schema":{"type":"integer"}}}}
    }}}}}});
    let owner = OpenApi::default();
    let initial = sdk::pull_new(&owner, KIND_32, &sdk::source_data(&spec, None))
        .await
        .ok()
        .unwrap();
    let mut doc: Value = serde_json_compat::from_str(&initial.text()).unwrap();
    let key = doc["bindings"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    assert_eq!(doc["bindings"][&key]["data"]["additionalMethod"], "Head");
    doc["bindings"][&key]["data"]["failure"] = json!(["404"]);
    let pulled = sdk::pull_document(&owner, sdk::conformant(&doc.to_string()), sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    let report = sdk::result_json(&pulled.result);
    let entry = report["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["binding"] == key)
        .unwrap();
    assert_eq!(
        entry["reasonCode"], "openbindings.openapi.failure-output-conflict",
        "{entry}"
    );
}
#[tokio::test]
async fn explicit_patch_authority_keeps_its_failure_evidence() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let response = |t: &str| json!({"description":"Result","content":{"application/json":{"schema":{"type":t}}}});
        let spec = json!({"openapi":version,"info":{"title":"Case","version":"1"},"servers":[{"url":"https://review.invalid"}],
          "paths":{"/orders":{"patch":{"operationId":"orders","requestBody":{"required":true,"content":{"application/merge-patch+json":{"schema":{"type":"object"}}}},"responses":{"200":response("string"),"404":response("integer")}}}}});
        let owner = OpenApi::default();
        let fresh = sdk::pull_new(&owner, kind, &sdk::source_data(&spec, None))
            .await
            .ok()
            .unwrap();
        let mut raw: Value = serde_json_compat::from_str(&fresh.text()).unwrap();
        let key = raw["bindings"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        let operation =
            &mut raw["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/orders"]["patch"];
        operation["requestBody"]["content"]["application/json-patch+json"] =
            json!({"schema":{"type":"array","items":{"type":"object"}}});
        raw["bindings"][&key]["data"]["media"] = json!("application/merge-patch+json");
        raw["bindings"][&key]["data"]["failure"] = json!(["404"]);
        let after = sdk::pull_document(&owner, sdk::conformant(&raw.to_string()), sdk::SOURCE)
            .await
            .ok()
            .unwrap();
        let report = sdk::result_json(&after.result);
        let row = report["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["binding"] == key)
            .unwrap();
        assert_eq!(
            row["reasonCode"], "openbindings.openapi.failure-output-conflict",
            "{row}"
        );
        assert_eq!(row["details"]["offeredType"], "integer", "{row}");
        let untouched: Value = serde_json_compat::from_str(&after.text()).unwrap();
        assert_eq!(untouched, raw);
    }
}

#[tokio::test]
async fn order_and_annotations_do_not_erase_a_proof() {
    let response = |t: &str| json!({"description":"result","content":{"application/json":{"schema":{"type":t}}}});
    let operation = |name: &str| json!({"get":{"operationId":name,"responses":{"200":response("string"),"404":response("integer")}}});
    let spec = json!({"openapi":"3.1.2","info":{"title":"Case","version":"1"},"servers":[{"url":"https://review.invalid"}],
        "paths":{"/a":operation("first"),"/b":operation("second")}});
    let owner = OpenApi::default();
    let fresh = sdk::pull_new(&owner, KIND_31, &sdk::source_data(&spec, None))
        .await
        .ok()
        .unwrap();
    let mut raw: Value = serde_json_compat::from_str(&fresh.text()).unwrap();
    for item in raw["bindings"].as_object_mut().unwrap().values_mut() {
        item["data"]["failure"] = json!(["404"]);
    }
    for selected in ["first", "second"] {
        for mode in ["plain", "description", "padded", "padded-description"] {
            let mut authored = raw.clone();
            if mode.contains("description") {
                authored["operations"][selected]["output"]["description"] =
                    json!("Customer message");
            }
            if mode.contains("padded") {
                authored["operations"][selected]["output"]["type"] = json!("PADDED");
            }
            let exact = authored
                .to_string()
                .replace("\"PADDED\"", &format!("{}\"string\"", " ".repeat(540000)));
            let doc = sdk::conformant(&exact);
            let size = doc
                .operation(selected)
                .unwrap()
                .output()
                .unwrap()
                .json()
                .text()
                .len();
            assert_eq!(size > 524288, mode.contains("padded"));
            let pull = sdk::pull_document(&owner, doc, sdk::SOURCE)
                .await
                .ok()
                .unwrap();
            let report = sdk::result_json(&pull.result);
            let rows = report["report"]["existing"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            for row in rows {
                assert_eq!(
                    row["reasonCode"], "openbindings.openapi.failure-output-conflict",
                    "{selected} {mode} {size}"
                );
            }
        }
    }
}

const CONFLICT: &str = "openbindings.openapi.failure-output-conflict";
const UNKNOWN: &str = "openbindings.openapi.failure-output-indeterminate";

fn response(t: &str) -> Value {
    json!({"description":"Result","content":{"application/json":{"schema":{"type":t}}}})
}

async fn report(owner: &OpenApi, raw: &Value) -> Value {
    let pulled = sdk::pull_document(owner, sdk::conformant(&raw.to_string()), sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    sdk::result_json(&pulled.result)
}

#[tokio::test]
async fn an_independent_failure_does_not_change_input_repairs_or_schema_names() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let api = json!({"openapi":version,"info":{"title":"References","version":"1"},
        "servers":[{"url":"https://example.test"}],
        "components":{"schemas":{"Item":{"type":"integer"}}},
        "paths":{"/orders":{"post":{"operationId":"create",
            "requestBody":{"required":true,"content":{"application/json":{"schema":{"$ref":"#/components/schemas/Item"}}}},
            "responses":{"200":response("string"),"404":response("string")}
        }}}});
        let owner = OpenApi::default();
        let fresh = sdk::pull_new(&owner, kind, &sdk::source_data(&api, None))
            .await
            .ok()
            .unwrap();
        let mut doc: Value = serde_json_compat::from_str(&fresh.text()).unwrap();
        assert_eq!(doc["schemas"]["Item"]["type"], "integer");
        doc["bindings"]["create.api"]["data"]["failure"] = json!(["404"]);
        doc["sources"]["api"]["data"]["document"]["components"]["schemas"]["Item"]["type"] =
            json!("boolean");
        for shared in [false, true] {
            let mut before = doc.clone();
            if shared {
                before["bindings"]["peer"] = before["bindings"]["create.api"].clone();
            }
            let held = report(&owner, &before).await;
            assert!(
                held["report"]["existing"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["schema"] == "Item"
                        && row["proposal"]["schema"]["type"] == "boolean"),
                "{held}"
            );
            let mut changed = before;
            changed["sources"]["api"]["data"]["document"]["paths"]["/orders"]["post"]["responses"]
                ["404"] = response("integer");
            let mut observed = report(&owner, &changed).await;
            assert!(
                observed["additions"]["schemas"].get("Item2").is_none(),
                "{observed}"
            );
            let mut affected = 0;
            for row in observed["report"]["existing"].as_array_mut().unwrap() {
                if row.get("binding").is_none() {
                    continue;
                }
                affected += 1;
                if row["reasonCode"] == CONFLICT {
                    assert_eq!(row["details"]["status"], 404);
                    assert_eq!(row["details"]["offeredType"], "integer");
                    assert_eq!(row["status"], "unassessed");
                    let fields = row.as_object_mut().unwrap();
                    for key in ["reasonCode", "message", "details"] {
                        fields.remove(key);
                    }
                    row["status"] = json!("current");
                } else {
                    let notices = row["notices"].as_array_mut().unwrap();
                    let notice = notices.pop().unwrap();
                    assert_eq!(notice["code"], CONFLICT, "{notice}");
                    assert_eq!(notice["details"]["status"], 404);
                    if notices.is_empty() {
                        row.as_object_mut().unwrap().remove("notices");
                    }
                }
            }
            assert_eq!(affected, if shared { 2 } else { 1 });
            assert_eq!(observed, held, "{version} shared={shared}");
        }
    }
}

#[tokio::test]
async fn scalar_output_direction_and_unsupported_shapes() {
    let owner = OpenApi::default();
    for (held, offered, conflict) in [("integer", "number", true), ("number", "integer", false)] {
        let api = json!({"openapi":"3.1.2","info":{"title":"Numbers","version":"1"},
        "servers":[{"url":"https://example.test"}],"paths":{"/n":{"get":{"operationId":"read",
            "responses":{"200":response(held),"404":response(offered)}
        }}}});
        let fresh = sdk::pull_new(&owner, KIND_31, &sdk::source_data(&api, None))
            .await
            .ok()
            .unwrap();
        let mut doc: Value = serde_json_compat::from_str(&fresh.text()).unwrap();
        doc["bindings"]["read.api"]["data"]["failure"] = json!(["404"]);
        let outcome = report(&owner, &doc).await;
        let prior = &outcome["report"]["existing"][0];
        if conflict {
            assert_eq!(prior["reasonCode"], CONFLICT, "{prior}");
            assert_eq!(prior["details"]["offeredType"], offered);
            assert_eq!(prior["details"]["outputType"], held);
        } else {
            assert_eq!(prior["status"], "current", "{prior}");
            assert!(prior.get("notices").is_none(), "{prior}");
        }
        doc["sources"]["api"]["data"]["document"]["paths"]["/n"]["get"]["responses"]["404"]["content"]
            ["text/plain"] = json!({"schema":{"type":"string"}});
        let uncertain = report(&owner, &doc).await;
        let row = &uncertain["report"]["existing"][0];
        assert_eq!(row["status"], "current", "{row}");
        assert_eq!(row["notices"][0]["code"], UNKNOWN, "{row}");
    }
}

#[tokio::test]
async fn failure_evidence_is_charged_and_a_cancelled_pull_returns_no_report() {
    use openbindings_source_pull::{
        CancellationToken, PullError, PullLimits, PullRequest, SourcePullerExt,
    };
    let api = json!({"openapi":"3.1.2","info":{"title":"Limit","version":"1"},
    "servers":[{"url":"https://example.test"}],"paths":{"/n":{"get":{"operationId":"read",
        "responses":{"200":response("string"),"404":response("integer")}
    }}}});
    let owner = OpenApi::default();
    let fresh = sdk::pull_new(&owner, KIND_31, &sdk::source_data(&api, None))
        .await
        .ok()
        .unwrap();
    let mut doc: Value = serde_json_compat::from_str(&fresh.text()).unwrap();
    doc["bindings"]["read.api"]["data"]["failure"] = json!(["404"]);
    let req = PullRequest::new(sdk::conformant(&doc.to_string()), sdk::SOURCE);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        owner.pull_source(req.clone(), cancelled).await,
        Err(PullError::Cancelled)
    ));
    let first = owner
        .pull_source(req.clone(), CancellationToken::new())
        .await
        .ok()
        .unwrap()
        .into_pulled()
        .unwrap()
        .0;
    let text = first.value().value().text();
    assert!(text.contains(CONFLICT));
    let mut limits = PullLimits::default();
    limits.max_response_bytes = text.len();
    let fit = owner
        .pull_source_with_limits(req.clone(), CancellationToken::new(), limits)
        .await
        .ok()
        .unwrap()
        .into_pulled()
        .unwrap()
        .0;
    assert_eq!(text, fit.value().value().text());
    limits.max_response_bytes -= 1;
    assert!(
        owner
            .pull_source_with_limits(req, CancellationToken::new(), limits)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_shared_operation_keeps_its_primary_remedy_and_separate_evidence() {
    let api = json!({"openapi":"3.1.2","info":{"title":"Shared","version":"1"},
        "servers":[{"url":"https://example.test"}],"paths":{"/orders":{"post":{"operationId":"create",
        "requestBody":{"required":true,"content":{"application/json":{"schema":{"type":"integer"}}}},
        "responses":{"200":response("string"),"404":response("string")}
    }}}});
    let owner = OpenApi::default();
    let fresh = sdk::pull_new(&owner, KIND_31, &sdk::source_data(&api, None))
        .await
        .ok()
        .unwrap();
    let mut doc: Value = serde_json_compat::from_str(&fresh.text()).unwrap();
    doc["operations"]["audit"] = json!({"output":{"$ref":"#/operations/create/input"}});
    doc["bindings"]["create.api"]["data"]["failure"] = json!(["404"]);
    doc["bindings"]["second"] = doc["bindings"]["create.api"].clone();
    doc["sources"]["api"]["data"]["document"]["paths"]["/orders"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["type"] = json!("boolean");
    let expected = report(&owner, &doc).await;
    doc["sources"]["api"]["data"]["document"]["paths"]["/orders"]["post"]["responses"]["404"] =
        response("integer");
    let mut changed = report(&owner, &doc).await;
    let rows = changed["report"]["existing"].as_array_mut().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(
            row["reasonCode"], "openbindings.openapi.operation-contract-shared",
            "{row}"
        );
        assert_eq!(
            row["details"]["remedy"]["target"],
            "/operations/audit/output"
        );
        let notices = row.as_object_mut().unwrap().remove("notices").unwrap();
        assert_eq!(notices[0]["code"], CONFLICT);
        assert_eq!(notices[0]["details"]["status"], 404);
        assert_eq!(notices[0]["details"]["outputType"], "string");
    }
    assert_eq!(changed, expected);
}

#[tokio::test]
async fn failure_proof_survives_annotations_but_never_discards_constraints() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let api = json!({"openapi":version,"info":{"title":"Metadata","version":"1"},
        "servers":[{"url":"https://example.test"}],"paths":{"/n":{"get":{"operationId":"read",
            "responses":{"200":response("string"),"404":response("integer")}
        }}}});
        let owner = OpenApi::default();
        let first = sdk::pull_new(&owner, kind, &sdk::source_data(&api, None))
            .await
            .ok()
            .unwrap();
        let mut doc: Value = serde_json_compat::from_str(&first.text()).unwrap();
        doc["bindings"]["read.api"]["data"]["failure"] = json!(["404"]);
        for annotations in [
            json!({"$comment":"explanation"}),
            json!({"default":"fallback"}),
            json!({"title":"Title","description":"Message","examples":["ok"],"default":"ok","deprecated":false,"$comment":"all six"}),
        ] {
            let mut test = doc.clone();
            test["operations"]["read"]["output"]
                .as_object_mut()
                .unwrap()
                .extend(annotations.as_object().unwrap().clone());
            let observed = report(&owner, &test).await;
            let row = &observed["report"]["existing"][0];
            assert_eq!(row["reasonCode"], CONFLICT, "{version} {annotations} {row}");
            assert_eq!(row["details"]["outputType"], "string");
            let source = &mut test["sources"]["api"]["data"]["document"]["paths"]["/n"]["get"]["responses"]
                ["404"]["content"]["application/json"]["schema"];
            source["default"] = json!(1);
            if kind != KIND_30 {
                source["$comment"] = json!("neutral");
            }
            let annotated = report(&owner, &test).await;
            assert_eq!(annotated, observed);
        }
        for (key, value) in [
            ("format", json!("uuid")),
            (
                "$schema",
                json!("https://json-schema.org/draft/2020-12/schema"),
            ),
            ("maxLength", json!(24)),
        ] {
            let mut test = doc.clone();
            test["operations"]["read"]["output"][key] = value.clone();
            if key == "maxLength" {
                test["sources"]["api"]["data"]["document"]["paths"]["/n"]["get"]["responses"]["200"]
                    ["content"]["application/json"]["schema"][key] = value;
            }
            let observed = report(&owner, &test).await;
            let row = &observed["report"]["existing"][0];
            assert_eq!(row["status"], "current", "{key} {row}");
            assert_eq!(row["notices"][0]["code"], UNKNOWN, "{key} {row}");
            assert!(
                row["notices"][0]["message"]
                    .as_str()
                    .unwrap()
                    .contains("unsupported operation output schema")
            );
        }
    }
}

#[tokio::test]
async fn only_a_proven_failure_conflict_supersedes_an_otherwise_current_judgment() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let api = json!({"openapi":version,"info":{"title":"Inputs","version":"1"},
        "servers":[{"url":"https://example.test"}],"paths":{"/orders":{"post":{"operationId":"create",
            "requestBody":{"required":true,"content":{"application/json":{"schema":{"type":"integer"}}}},
            "responses":{"200":response("string"),"404":response("string")}
        }}}});
        let owner = OpenApi::default();
        let first = sdk::pull_new(&owner, kind, &sdk::source_data(&api, None))
            .await
            .ok()
            .unwrap();
        let mut doc: Value = serde_json_compat::from_str(&first.text()).unwrap();
        doc["bindings"]["create.api"]["data"]["failure"] = json!(["404"]);
        doc["sources"]["api"]["data"]["document"]["paths"]["/orders"]["post"]["requestBody"]["content"]
            ["application/json"]["schema"] = json!({"$ref":"#/missing"});
        let expected = report(&owner, &doc).await;
        let prior = &expected["report"]["existing"][0];
        assert_eq!(prior["status"], "unassessed", "{version} {prior}");
        assert_eq!(
            prior["reasonCode"], "openbindings.openapi.only-unjudged-members",
            "{prior}"
        );
        assert_eq!(prior["judgedPartsCurrent"], true, "{prior}");
        for (schema, code) in [
            (json!({"type":"integer","minimum":0}), UNKNOWN),
            (json!({"type":"integer"}), CONFLICT),
        ] {
            doc["sources"]["api"]["data"]["document"]["paths"]["/orders"]["post"]["responses"]["404"]
                ["content"]["application/json"]["schema"] = schema;
            let mut observed = report(&owner, &doc).await;
            let row = &mut observed["report"]["existing"][0];
            if code == CONFLICT {
                assert!(row.get("judgedPartsCurrent").is_none(), "{version} {row}");
                assert_eq!(row["status"], "unassessed");
                assert_eq!(row["reasonCode"], CONFLICT);
                assert_eq!(row["details"]["status"], 404);
                assert_eq!(row["details"]["remedy"]["target"], "/bindings/create.api");
                assert_eq!(
                    row["notices"],
                    json!([{"code":prior["reasonCode"],"message":format!(
                        "This finding covers the input and successful responses only. {}",
                        prior["message"].as_str().unwrap()),
                        "details":prior["details"]}])
                );
                assert!(row.get("proposal").is_none());
                continue;
            }
            let notices = row["notices"].as_array_mut().unwrap();
            let notice = notices.pop().unwrap();
            assert_eq!(notice["code"], code, "{notice}");
            assert_eq!(notice["details"]["status"], 404);
            if notices.is_empty() {
                row.as_object_mut().unwrap().remove("notices");
            }
            assert_eq!(observed, expected, "{version} {code}");
        }
    }
}
