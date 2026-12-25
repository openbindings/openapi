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
    for value in ["[1]", "[[]]", "[[1],2]"] {
        let input = format!(r#"{{"body":{{"file":{value}}}}}"#);
        assert!(
            wire::call_bound(&provider, &source, &data, &[&input], None)
                .await
                .is_err(),
            "{value}"
        );
        assert!(seen.borrow().is_empty());
    }
    // An item with no entry takes the defaults: a number without a schema is text (OA32-042, OA31-078).
    // Text beyond US-ASCII names its charset, as in a request body (OA31-036, OA31-074).
    for (value, parts) in [
        ("[[1]]", &[("application/json", "1")][..]),
        ("[[1,2]]", &[("application/json", "1"), ("text/plain", "2")]),
        (
            r#"[[1,"é"]]"#,
            &[
                ("application/json", "1"),
                ("text/plain; charset=utf-8", "é"),
            ],
        ),
    ] {
        let input = format!(r#"{{"body":{{"file":{value}}}}}"#);
        wire::call_bound(&provider, &source, &data, &[&input], None)
            .await
            .unwrap();
        holds_one_list(&seen.borrow_mut().pop().unwrap(), parts);
        assert!(seen.borrow().is_empty());
    }
}

/// Check every byte of a form that holds one `multipart/mixed` field, whose parts are these.
fn holds_one_list(sent: &wire::Wire, parts: &[(&str, &str)]) {
    let after = |text: &str, before| text.split_once(before).unwrap().1.to_owned();
    let outer = after(sent.header("content-type").unwrap(), "boundary=");
    let text = sent.body.as_deref().unwrap();
    let inner = after(text, "multipart/mixed; boundary=");
    let inner = inner.split_once("\r\n").unwrap().0;
    assert_ne!(inner, outer);
    let held: String = parts
        .iter()
        .map(|(media, content)| format!("--{inner}\r\nContent-Type: {media}\r\n\r\n{content}\r\n"))
        .collect();
    let expected = format!(
        "--{outer}\r\nContent-Disposition: form-data; name=\"file\"\r\nContent-Type: multipart/mixed; boundary={inner}\r\n\r\n{held}--{inner}--\r\n\r\n--{outer}--\r\n"
    );
    assert_eq!(text, expected);
    println!("wire {text:?}");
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
async fn an_entry_without_a_type_takes_the_default_and_unhandled_ones_refuse() {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/items","method":"post"});
    // An entry that names no type leaves OA31-078's default, text for a number (OA32-042).
    let api = source(json!({"contentType":"multipart/mixed","itemEncoding":{}}));
    let listed = wire::source(KIND_32, &api, None);
    let input = r#"{"body":{"file":[[1]]}}"#;
    wire::call_bound(&provider, &listed, &data, &[input], None)
        .await
        .unwrap();
    holds_one_list(&seen.borrow_mut().pop().unwrap(), &[("text/plain", "1")]);
    for entry in [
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
