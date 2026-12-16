//! OA32-030. Each outer item has its own ordered list of positional parts.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_32, OpenApi};
use serde_json_compat::{Value, json};

fn source(encoding: Value) -> Value {
    json!({"openapi":"3.2.1","info":{"title":"Items","version":"1"},"servers":[{"url":"https://api.example"}],
    "paths":{"/items":{"post":{"requestBody":{"content":{"multipart/form-data":{"encoding":{"file":encoding}}}}}}}})
}

#[tokio::test]
async fn q32_034_distinguishes_outer_values_from_inner_parts() {
    let api = source(
        json!({"contentType":"multipart/mixed","prefixEncoding":[{"contentType":"application/json"}]}),
    );
    let source = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/items","method":"post"});
    for value in ["[1]", "[[]]", "[[1,2]]", "[[1],2]"] {
        let input = format!(r#"{{"body":{{"file":{value}}}}}"#);
        assert!(
            wire::call_bound(&provider, &source, &data, &[&input], None)
                .await
                .is_err(),
            "{value}"
        );
        assert!(seen.borrow().is_empty());
    }
    wire::call_bound(
        &provider,
        &source,
        &data,
        &[r#"{"body":{"file":[[1]]}}"#],
        None,
    )
    .await
    .unwrap();
    let sent = seen.borrow_mut().pop().unwrap();
    let outer = sent
        .header("content-type")
        .unwrap()
        .split_once("boundary=")
        .unwrap()
        .1;
    let text = sent.body.as_deref().unwrap();
    let inner = text
        .split_once("multipart/mixed; boundary=")
        .unwrap()
        .1
        .split_once("\r\n")
        .unwrap()
        .0;
    assert_ne!(inner, outer);
    let expected = format!(
        "--{outer}\r\nContent-Disposition: form-data; name=\"file\"\r\nContent-Type: multipart/mixed; boundary={inner}\r\n\r\n--{inner}\r\nContent-Type: application/json\r\n\r\n1\r\n--{inner}--\r\n\r\n--{outer}--\r\n"
    );
    assert_eq!(text, expected);
    println!("Q32-034 positive wire {text:?}");
}

#[tokio::test]
async fn positions_repeat_without_flattening_and_both_boundaries_avoid_collisions() {
    let api = source(
        json!({"contentType":"multipart/mixed","prefixEncoding":[{"contentType":"application/json"},{"contentType":"text/plain"},{"contentType":"application/octet-stream"}],"itemEncoding":{"contentType":"application/json"}}),
    );
    let source = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/items","method":"post"});
    let input = r#"{"body":{"file":[[[1,2],"openapi-inner-0000000000000000 openapi-boundary-0000000000000000","YWJj",null,9007199254740993],[false]]}}"#;
    wire::call_bound(&provider, &source, &data, &[input], None)
        .await
        .unwrap();
    let sent = seen.borrow_mut().pop().unwrap();
    let text = sent.body.as_deref().unwrap();
    assert_eq!(text.matches("name=\"file\"").count(), 2, "{text}");
    assert!(
        text.starts_with("--openapi-boundary-0000000000000001\r\n"),
        "{text}"
    );
    assert!(
        text.contains("boundary=openapi-inner-0000000000000001\r\n"),
        "{text}"
    );
    for content in ["[1,2]", "abc", "null", "9007199254740993", "false"] {
        assert!(text.contains(&format!("\r\n\r\n{content}\r\n")), "{text}");
    }
    println!("Mixed ordered wire {text:?}");
}

#[tokio::test]
async fn refuse_implicit_types_unhandled_headers_and_deeper_encoding() {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/items","method":"post"});
    for entry in [
        json!({}),
        json!({"contentType":"*/*"}),
        json!({"contentType":"application/json","headers":{"X-Required":{"required":true,"schema":{"type":"string"}}}}),
        json!({"contentType":"multipart/mixed","itemEncoding":{"contentType":"application/json"}}),
    ] {
        let api = source(json!({"contentType":"multipart/mixed","itemEncoding":entry}));
        let source = wire::source(KIND_32, &api, None);
        assert!(
            wire::call_bound(
                &provider,
                &source,
                &data,
                &[r#"{"body":{"file":[[1]]}}"#],
                None
            )
            .await
            .is_err(),
            "{entry}"
        );
        assert!(seen.borrow().is_empty());
    }
}
