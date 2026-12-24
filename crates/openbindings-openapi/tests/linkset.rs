//! OA32-032. Pulled schemas stay logical. Headers and bodies use the same bytes.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_32, OpenApi};
use serde_json_compat::{Value, json};

#[tokio::test]
async fn body_and_header_take_the_model_and_send_rfc9264() {
    let media = json!({"application/linkset":{"$ref":"#/components/mediaTypes/Links"}});
    let api = json!({
        "openapi": "3.2.1",
        "info": {"title":"Links","version":"1"},
        "servers": [{"url":"https://example.test"}],
        "paths": {"/items":{"post":{
            "operationId":"links",
            "parameters":[{"in":"header","name":"Link","required":true,"content":media}],
            "requestBody":{"required":true,"content":media},
            "responses":{"204":{"description":"Empty"}}
        }}},
        "components":{"mediaTypes":{"Links":{"schema":{"type":"object","required":["linkset"]}}}}
    });
    let source = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/items","method":"post"});
    let model = json!({"linkset":[{"next":[{"href":"/more"},{"href":"/last"}]}]});
    let invalid = json!({"linkset":[{"next":[{"href":"/more"},{"href":"a\r\nX: b"}]}]});
    for (header, body) in [(&invalid, &model), (&model, &invalid)] {
        let input = json!({"header":{"Link":header},"body":body});
        assert!(
            wire::call_bound(&provider, &source, &data, &[&input.to_string()], None)
                .await
                .is_err()
        );
        assert!(seen.borrow().is_empty());
    }
    let input = json!({"header":{"Link":model},"body":model});
    wire::call_bound(&provider, &source, &data, &[&input.to_string()], None)
        .await
        .unwrap();
    let sent = seen.borrow_mut().pop().unwrap();
    let expected = r#"</more>; rel="next", </last>; rel="next""#;
    assert_eq!(sent.header("link"), Some(expected));
    assert_eq!(sent.body.as_deref(), Some(expected));
    let run = sdk::pull_new(&provider, KIND_32, &sdk::source_data(&api, None))
        .await
        .ok()
        .unwrap();
    let obi: Value = serde_json_compat::from_str(&run.text()).unwrap();
    let input = &obi["operations"]["links"]["input"];
    for name in ["Link", "payload"] {
        assert_eq!(input["properties"][name]["type"], "object", "{input}");
    }

    // An `itemSchema` describes the items of a sequential media type alone (OA32-041).
    let mut items = api;
    items["components"]["mediaTypes"]["Links"]["itemSchema"] = json!({});
    let source = wire::source(KIND_32, &items, None);
    let input = json!({"header":{"Link":model},"body":model});
    wire::call_bound(&provider, &source, &data, &[&input.to_string()], None)
        .await
        .unwrap();
    let sent = seen.borrow_mut().pop().unwrap();
    assert_eq!(sent.header("link"), Some(expected));
    assert_eq!(sent.body.as_deref(), Some(expected));
}

#[tokio::test]
async fn link_language_syntax_applies_to_each_attribute_in_body_and_header() {
    let media = json!({"application/linkset":{"schema":{"type":"object"}}});
    let api = json!({"openapi":"3.2.1","info":{"title":"Links","version":"1"},"servers":[{"url":"https://example.test"}],"paths":{"/items":{"post":{"parameters":[{"in":"header","name":"Link","content":media}],"requestBody":{"content":media},"responses":{"204":{"description":"empty"}}}}}});
    let src = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/items","method":"post"});
    for (tag, valid) in [
        ("x", false),
        ("en-a", false),
        ("en-x", false),
        ("en--US", false),
        ("1a", false),
        ("x-private", true),
        ("i-klingon", true),
        ("en-Latn-US-u-ca-gregory-x-One", true),
    ] {
        for attr in [
            json!({"href":"/a","hreflang":[tag]}),
            json!({"href":"/a","title*":[{"language":tag,"value":"A"}]}),
        ] {
            let value = json!({"linkset":[{"next":[attr]}]});
            for input in [json!({"header":{"Link":value}}), json!({"body":value})] {
                let result =
                    wire::call_bound(&provider, &src, &data, &[&input.to_string()], None).await;
                assert_eq!(result.is_ok(), valid, "{input}");
                if valid {
                    let sent = seen.borrow_mut().pop().unwrap();
                    let transmitted = sent.header("link").or(sent.body.as_deref()).unwrap();
                    assert!(transmitted.contains(tag), "{transmitted}");
                }
                assert!(seen.borrow().is_empty());
            }
        }
    }
}
