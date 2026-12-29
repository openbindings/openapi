//! Verify the public documents separately from how the binding reader uses them.
mod support;
use openbindings_openapi::{KIND_31, KIND_32};
use openbindings_openapi_exposure::{Address, Edition, Place};
use serde_json::{Value, json};
use support::*;

#[test]
fn new_descriptions_default_to_3_2_and_keep_an_array_as_one_json_response() {
    let output = json!({"type": "array", "items": {"type": "integer", "minimum": 1}});
    let doc = document(json!({"list": {"input": false, "output": output}}));
    let all = set(&doc, vec![("list", Place::at("GET", "/list"))]).unwrap();
    let described = all
        .describe(&Address {
            server: "https://shop.example".into(),
            sign_in: None,
            own_reading: true,
        })
        .unwrap();
    assert_eq!(described.openapi["openapi"], "3.2.1");
    let obi: Value = serde_json::from_str(&described.document.value().text()).unwrap();
    assert_eq!(obi["sources"]["http"]["kind"], KIND_32);
    assert_eq!(
        obi["sources"]["http"]["data"]["document"],
        described.openapi
    );
    let response = &described.openapi["paths"]["/list"]["get"]["responses"]["200"];
    assert_eq!(
        response["content"]["application/json"],
        json!({"schema": output})
    );
}

#[tokio::test]
async fn a_record_is_an_array_and_an_event_carries_that_array_as_text() {
    let output = json!({"type": "array", "items": {"type": "integer", "minimum": 1}});
    let doc = document(json!({"watch": {"input": false, "output": output}}));
    let route = Place::at("GET", "/watch");
    for (place, media) in [
        (route.clone().lines(), "application/jsonl"),
        (route.events(), "text/event-stream"),
    ] {
        let all = set(&doc, vec![("watch", place)]).unwrap();
        for (edition, version, kind) in [
            (Edition::V31, "3.1.1", KIND_31),
            (Edition::V32, "3.2.1", KIND_32),
        ] {
            let described = all.describe_for(&address(), edition).unwrap();
            let obi: Value = serde_json::from_str(&described.document.value().text()).unwrap();
            assert_eq!(obi["sources"]["http"]["kind"], kind);
            assert_eq!(
                obi["sources"]["http"]["data"]["document"],
                described.openapi
            );
            assert_eq!(described.openapi["openapi"], version);
            assert_eq!(obi["operations"]["watch"]["output"], output);
            let data = &obi["bindings"]["watch.http"]["data"];
            assert_eq!(data["responseMedia"], media);
            let response = &described.openapi["paths"]["/watch"]["get"]["responses"]["200"];
            let content = &response["content"][media];
            assert!(content.is_object() && content.get("schema").is_none());
            let disclosed = described.notes.iter().any(|n| n.contains("each value"));
            assert_eq!(disclosed, edition == Edition::V31);
            if media == "text/event-stream" {
                assert_eq!(data["output"], "$json(data)");
            } else {
                assert!(data.get("output").is_none());
            }
            if edition == Edition::V31 {
                assert_eq!(data["responseRecords"], true);
                assert!(content.get("itemSchema").is_none());
            } else {
                assert!(data.get("responseRecords").is_none());
                let item = &content["itemSchema"];
                if media == "text/event-stream" {
                    assert_eq!(item["type"], "object");
                    assert_eq!(item["required"], json!(["data"]));
                    assert_eq!(
                        item["properties"]["data"],
                        json!({
                            "type": "string", "contentMediaType": "application/json", "contentSchema": output
                        })
                    );
                } else {
                    assert_eq!(item, &output);
                }
            }
            let host = Host::new(&all, Gives::Many(vec![json!([1, 2]), json!([])], true));
            let seen = call(&host, &described, "watch", None).await;
            assert_eq!(seen.error, None);
            assert_eq!(seen.values, ["[1,2]", "[]"]);
            assert_eq!(host.sent.lock().unwrap().len(), 1);
            assert_eq!(host.reached.lock().unwrap().len(), 1);
        }
    }
}
