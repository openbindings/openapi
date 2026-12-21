//! Receiver evidence is advisory on both first pull and re-check.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Options};
use openbindings_source_pull::{CancellationToken, PullLimits, PullRequest, SourcePullerExt};
use serde_json_compat::{Value, json};

const CODE: &str = "openbindings.openapi.receiver-inventory";
const LOCATION: &str = "https://example.test/api";
fn data(doc: &Value) -> String {
    sdk::source_data(doc, Some(LOCATION))
}

fn observation(api: &OpenApi, kind: &str, doc: &Value, bytes: usize) -> Option<Value> {
    let notice = api
        .receiver_notice(
            kind,
            &openbindings::JsonValue::parse(data(doc)).unwrap(),
            bytes,
            &CancellationToken::new(),
        )
        .unwrap()?;
    let v: Value = serde_json_compat::from_str(&notice.value().value().text()).unwrap();
    assert_eq!(v["code"], CODE);
    Some(v)
}

fn orders(version: &str) -> Value {
    json!({"openapi":version,"servers":[{"url":"http://localhost:8080"}],
        "paths":{"/orders":{"post":{"operationId":"createOrder","responses":{"200":{"description":"ok"}},
            "callbacks":{"updated":{"{$request.body#/callbackUrl}":{"post":{"responses":{"200":{"description":"ok"}}}}}}
        }}}
    })
}

#[tokio::test]
async fn supplementary_evidence_does_not_consume_the_checked_response_budget() {
    for (kind, v) in [(KIND_30, "3.0.3"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let doc = orders(v);
        let api = OpenApi::default();
        let req = PullRequest::new(sdk::empty(kind, &data(&doc)), sdk::SOURCE);
        let mut limits = PullLimits::default();
        limits.max_response_bytes = 1024;
        let (result, document) = api
            .pull_source_with_limits(req.clone(), CancellationToken::new(), limits)
            .await
            .ok()
            .unwrap()
            .into_pulled()
            .unwrap();
        let first = result.value().value().text();
        assert!(first.contains("loopback-server"));
        assert!(first.contains("callbacks-not-represented"));
        assert!(!first.contains(CODE));
        let before = observation(&api, kind, &doc, 4096).unwrap();
        let d = &before["details"];
        assert_eq!(d["version"], 1);
        assert_eq!(d["complete"], true);
        assert_eq!(d["declarations"][0]["parent"]["path"], "/orders");
        assert_eq!(d["methods"][0]["method"], "POST");
        assert!(!before.to_string().contains("callbackUrl"));
        limits.max_response_bytes = first.len();
        let (same, _) = api
            .pull_source_with_limits(req.clone(), CancellationToken::new(), limits)
            .await
            .ok()
            .unwrap()
            .into_pulled()
            .unwrap();
        assert_eq!(first, same.value().value().text());
        limits.max_response_bytes -= 1;
        assert!(
            api.pull_source_with_limits(req, CancellationToken::new(), limits)
                .await
                .is_err()
        );
        let next = sdk::pull_document(&api, document, sdk::SOURCE)
            .await
            .ok()
            .unwrap();
        assert_eq!(sdk::result_json(&next.result)["additions"], json!({}));
        assert_eq!(Some(before), observation(&api, kind, &doc, 4096));
    }
}

#[test]
fn partial_inventory_keeps_methods_and_excludes_expression_keys_even_in_pointers() {
    let mut doc = orders("3.1.2");
    doc["webhooks"] = json!({"event":{"post":{},"put":{}}});
    doc["paths"]["/orders"]["post"]["callbacks"] = json!({
        "updated":{"https://user:password@example.invalid/a~b?key=TOP_SECRET":{"post":{"callbacks":{
            "nested":{"{$request.header.AUTH_SECRET}":{"$ref":"absent.json#/part"}}
        }}}}, "other":{"{$request.body#/SENSITIVE_POINTER}":{"get":{}}}
    });

    let value = observation(&OpenApi::default(), KIND_31, &doc, 8192).unwrap();
    let d = &value["details"];
    assert_eq!(d["complete"], false);
    assert_eq!(d["declarations"].as_array().unwrap().len(), 4);
    assert_eq!(d["methods"].as_array().unwrap().len(), 4);
    assert_eq!(d["deferred"].as_array().unwrap().len(), 1);
    assert_eq!(d["declarations"][0]["pointer"], "/webhooks/event");
    assert!(d["declarations"][3]["parentMethod"].is_number());
    assert!(d["deferred"][0].get("pointer").is_none());
    for secret in [
        "user:password",
        "TOP_SECRET",
        "AUTH_SECRET",
        "SENSITIVE_POINTER",
        "~1~1user",
        "$request",
    ] {
        assert!(!value.to_string().contains(secret), "{secret}");
    }
}

#[test]
fn missing_budget_unsupported_or_cancelled() {
    let api = OpenApi::default();
    let doc = json!({"openapi":"3.1.2","webhooks":{"event":{"post":{},"put":{}}}});
    let note = observation(&api, KIND_31, &doc, 4096).unwrap();
    assert_eq!(note["details"]["methods"].as_array().unwrap().len(), 2);
    assert!(observation(&api, KIND_31, &doc, 32).is_none());
    // The walk also charges retained rows, which can exceed the encoded
    // byte count. An empty Path Item isolates the encoded-size boundary.
    let empty_item = json!({"openapi":"3.1.2","webhooks":{"one":{}}});
    let note = observation(&api, KIND_31, &empty_item, 4096).unwrap();
    let n = note.to_string().len();
    assert_eq!(observation(&api, KIND_31, &empty_item, n), Some(note));
    assert!(observation(&api, KIND_31, &empty_item, n - 1).is_none());
    assert!(observation(&api, KIND_20, &json!({"swagger":"2.0","paths":{}}), 4096).is_none());
    assert!(observation(&api, KIND_31, &json!({"openapi":"3.1.2","paths":{}}), 4096).is_none());
    let mut options = Options::default();
    options.limits.operations = 1;
    assert!(observation(&OpenApi::new(options).unwrap(), KIND_31, &doc, 4096).is_none());
    let token = CancellationToken::new();
    token.cancel();
    let raw = openbindings::JsonValue::parse(data(&doc)).unwrap();
    for bytes in [0, 4096] {
        assert_eq!(
            api.receiver_notice(KIND_31, &raw, bytes, &token)
                .unwrap_err()
                .kind(),
            openbindings_openapi::ErrorKind::Cancelled
        );
    }
}

#[test]
fn redacted_mounts_keep_distinct_parent_ids() {
    let doc = json!({"openapi":"3.1.2","paths":{
        "/orders:verify":{"$ref":"#/components/pathItems/request"},
        "/payments:verify":{"$ref":"#/components/pathItems/request"}},
        "components":{"pathItems":{"request":{"post":{"responses":{"200":{"description":"ok"}},
        "callbacks":{"updated":{"{$request.body#/callbackUrl}":{"post":{}}}}}}}}});
    let note = observation(&OpenApi::default(), KIND_31, &doc, 8192).unwrap();
    let decl = note["details"]["declarations"].as_array().unwrap();
    assert_eq!(decl.len(), 2);
    assert_eq!(decl[0]["parent"]["id"], 0);
    assert_eq!(decl[1]["parent"]["id"], 1);
    assert!(!note.to_string().contains(":verify"));
}
