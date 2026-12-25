//! OA32-042 and OA32-043: multipart content given as an array, the headers of parts without
//! names, and lists nested in one part (OA32-030).
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_invocation::CancellationToken;
use openbindings_openapi::{KIND_30, KIND_31, KIND_32, OpenApi, Preflight, RefusalClass};
use serde_json_compat::{Value, json};

fn api(version: &str, media: &str, content: Value) -> Value {
    json!({
        "openapi": version,
        "info": {"title": "Parts", "version": "1"},
        "servers": [{"url": "https://example.test"}],
        "paths": {"/items": {"post": {
            "operationId": "send",
            "requestBody": {"content": {media: content}},
            "responses": {"204": {"description": "Empty"}}
        }}}
    })
}

fn data(more: &Value) -> Value {
    let mut data = json!({"path": "/items", "method": "post"});
    for (name, value) in more.as_object().unwrap() {
        data[name] = value.clone();
    }
    data
}

/// The body sent, with the outer boundary as `OUT` and each nested one as `IN`, and its lines
/// divided by `|`; or the refusal's class, code and place, with nothing sent.
async fn send(
    api: &Value,
    more: &Value,
    input: &Value,
) -> Result<String, (RefusalClass, String, String)> {
    send_as(KIND_32, api, more, input).await
}
async fn send_as(
    kind: &str,
    api: &Value,
    more: &Value,
    input: &Value,
) -> Result<String, (RefusalClass, String, String)> {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let source = wire::source(kind, api, None);
    let request = sdk::request(kind, &source.data, &data(more), None);
    let (_, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    let seen = seen.borrow();
    if let Some(why) = why {
        assert!(seen.is_empty(), "{input}");
        let why = sdk::openapi(&why).refusal().unwrap();
        let at = why.remedy().target().to_owned();
        return Err((why.class().unwrap(), why.code().to_owned(), at));
    }
    assert_eq!(seen.len(), 1);
    let (_, outer) = (seen[0].header("content-type").unwrap())
        .split_once("; boundary=")
        .unwrap();
    let mut body = seen[0].body.clone().unwrap().replace(outer, "OUT");
    while let Some((_, rest)) = body.split_once("; boundary=") {
        let inner = rest.split("\r\n").next().unwrap().to_owned();
        body = body
            .replace(&format!("; boundary={inner}"), "")
            .replace(&inner, "IN");
    }
    Ok(body.replace("\r\n", "|"))
}

fn refused(class: RefusalClass, code: &str, at: &str) -> (RefusalClass, String, String) {
    (class, code.into(), at.into())
}

#[tokio::test]
async fn each_unnamed_part_says_what_it_is_written_in() {
    let types = ["text/plain", "text/xml", "text/csv", "application/xml"];
    let prefix: Vec<_> = types.iter().map(|t| json!({"contentType": t})).collect();
    let api = api(
        "3.2.0",
        "multipart/mixed",
        json!({"prefixEncoding": prefix}),
    );
    let none = json!({});
    let body = json!({"body": ["é", "<a>é</a>", "a", "PGE+"]});
    assert_eq!(
        send(&api, &none, &body).await.unwrap(),
        "--OUT|Content-Type: text/plain; charset=utf-8||é|--OUT|Content-Type: text/xml; charset=utf-8||<a>é</a>|--OUT|Content-Type: text/csv||a|--OUT|Content-Type: application/xml||<a>|--OUT--|"
    );
    for (body, at) in [
        // Only two kinds of text can be labelled.
        (json!(["a", "a", "é"]), "/body/2"),
        // The label would contradict the text.
        (
            json!(["a", "<?xml version=\"1.0\" encoding=\"latin1\"?><a>é</a>"]),
            "/body/1",
        ),
        (json!(["a", null]), "/body/1"),
        (json!(["a", {"b": 1}]), "/body/1"),
        (json!([]), "/body"),
        (json!({"a": 1}), "/body"),
        (json!("a"), "/body"),
    ] {
        assert_eq!(
            send(&api, &none, &json!({"body": body})).await.unwrap_err(),
            refused(RefusalClass::CannotBeSent, "body-unsendable", at),
            "{body}"
        );
    }
    let source = wire::source(KIND_32, &api, None);
    let provider = OpenApi::default().with_transport(wire::host(wire::Seen::default()));
    let request = sdk::request(KIND_32, &source.data, &data(&none), None);
    let (_, why) = sdk::diagnosed(&provider, request, &[r#"{"body":[]}"#]).await;
    let why = why.unwrap().to_string();
    assert!(why.contains("has at least one part (OA32-042)"), "{why}");
}

#[tokio::test]
async fn text_keeps_the_charset_that_its_description_names() {
    let nested = |media: &str| {
        let inner =
            json!({"contentType": "multipart/mixed", "itemEncoding": {"contentType": media}});
        api(
            "3.2.0",
            "multipart/form-data",
            json!({"encoding": {"file": inner}}),
        )
    };
    let unnamed = |media: &str| {
        api(
            "3.2.0",
            "multipart/mixed",
            json!({"itemEncoding": {"contentType": media}}),
        )
    };
    let named = "text/plain; charset=utf-8";
    for (declared, text, label) in [
        ("text/plain", "e", "text/plain"),
        ("text/plain", "\u{e9}", named),
        (named, "e", named),
        (named, "\u{e9}", named),
        (
            "text/plain; charset=us-ascii",
            "e",
            "text/plain; charset=us-ascii",
        ),
    ] {
        let expected = format!("Content-Type: {label}||{text}|--");
        for (api, body) in [
            (nested(declared), json!({"file": [[text]]})),
            (unnamed(declared), json!([text])),
        ] {
            let sent = send(&api, &json!({}), &json!({"body": body}))
                .await
                .unwrap();
            assert!(sent.contains(&expected), "{declared} {text}: {sent}");
        }
    }
    use RefusalClass::*;
    for (declared, text, class) in [
        ("text/plain; charset=us-ascii", "\u{e9}", CannotBeSent),
        ("text/plain; charset=iso-8859-1", "e", Excluded),
    ] {
        for (api, body) in [
            (nested(declared), json!({"file": [[text]]})),
            (unnamed(declared), json!([text])),
        ] {
            let refusal = send(&api, &json!({}), &json!({"body": body})).await;
            assert_eq!(refusal.unwrap_err().0, class, "{declared} {text}");
        }
    }
}

#[tokio::test]
async fn a_named_part_in_us_ascii_sends_only_us_ascii_text() {
    let content = json!({
        "schema": {"type": "object", "properties": {"v": {"type": "string"}}},
        "encoding": {"v": {"contentType": "text/plain; charset=us-ascii"}}
    });
    for version in ["3.0.4", "3.1.2", "3.2.0"] {
        let api = api(version, "multipart/form-data", content.clone());
        let kind = match version {
            "3.0.4" => KIND_30,
            "3.1.2" => KIND_31,
            _ => KIND_32,
        };
        let input = json!({"body": {"v": "cafe"}});
        let sent = send_as(kind, &api, &json!({}), &input).await;
        assert_eq!(
            sent.unwrap(),
            "--OUT|Content-Disposition: form-data; name=\"v\"|Content-Type: text/plain; charset=us-ascii||cafe|--OUT--|",
            "{version}"
        );
        let input = json!({"body": {"v": "caf\u{e9}"}});
        assert_eq!(
            send_as(kind, &api, &json!({}), &input).await.unwrap_err(),
            refused(RefusalClass::CannotBeSent, "body-unsendable", "/body/v"),
            "{version}"
        );
    }
}

#[tokio::test]
async fn an_entry_that_no_list_can_use_makes_the_body_unusable() {
    let base = "/paths/~1items/post/requestBody/content/multipart~1mixed";
    for (content, at) in [
        (json!({"prefixEncoding": {}}), "/prefixEncoding"),
        (json!({"prefixEncoding": [{}, 1]}), "/prefixEncoding/1"),
        (
            json!({"itemEncoding": {"contentType": "text"}}),
            "/itemEncoding/contentType",
        ),
        (
            json!({"itemEncoding": {"headers": []}}),
            "/itemEncoding/headers",
        ),
    ] {
        let api = api("3.2.0", "multipart/mixed", content.clone());
        assert_eq!(
            send(&api, &json!({}), &json!({"body": [1]}))
                .await
                .unwrap_err(),
            refused(
                RefusalClass::Unusable,
                "body-unsendable",
                &format!("{base}{at}")
            ),
            "{content}"
        );
    }
}

#[tokio::test]
async fn form_data_as_an_array_loses_no_value() {
    let api = api(
        "3.2.0",
        "multipart/form-data",
        json!({
            "prefixEncoding": [{"contentType": "application/json"}, {"style": "form"}],
            "itemEncoding": {"contentType": "text/plain, application/octet-stream"}
        }),
    );
    let choose = json!({"partMedia": {"*": "text/plain", "3": "application/octet-stream"}});
    let body = json!([{"b": null}, {"a": "x"}, {"a": "é"}, {"file": "AAE="}]);
    let input = json!({"body": body, "filename": {"3": "a.bin"}});
    assert_eq!(
        send(&api, &choose, &input).await.unwrap(),
        "--OUT|Content-Disposition: form-data; name=\"b\"|Content-Type: application/json||null|--OUT|Content-Disposition: form-data; name=\"a\"||x|--OUT|Content-Disposition: form-data; name=\"a\"|Content-Type: text/plain||é|--OUT|Content-Disposition: form-data; name=\"file\"; filename=\"a.bin\"|Content-Type: application/octet-stream||\0\u{1}|--OUT--|"
    );
    let cannot = RefusalClass::CannotBeSent;
    for (body, more, code, at) in [
        (json!([1]), json!({}), "body-unsendable", "/body/0"),
        (
            json!([{"a": 1, "b": 2}]),
            json!({}),
            "body-unsendable",
            "/body/0",
        ),
        (json!([{}]), json!({}), "body-unsendable", "/body/0"),
        // The style leaves a null out, and an array would give two parts.
        (
            json!([{"a": 1}, {"a": null}]),
            json!({}),
            "body-unsendable",
            "/body/1",
        ),
        (
            json!([{"a": 1}, {"a": [1, 2]}]),
            json!({}),
            "body-unsendable",
            "/body/1",
        ),
        (json!([]), json!({}), "body-unsendable", "/body"),
        (
            json!([{"a": 1}, {"_charset_": "us-ascii"}, {"a": "é"}]),
            json!({}),
            "body-unsendable",
            "/body/2",
        ),
        (
            json!([{"a": 1}, {"_charset_": "us-ascii"}, {"_charset_": "utf-8"}]),
            json!({}),
            "body-unsendable",
            "/body",
        ),
        (
            json!([{"a": 1}]),
            json!({"filename": {"1": "b"}}),
            "file-name-unsendable",
            "/filename/1",
        ),
        (
            json!([{"a": 1}, {"a": "x"}]),
            json!({"filename": {"1": "b"}}),
            "file-name-unsendable",
            "/filename/1",
        ),
        (
            json!([{"a": 1}]),
            json!({"filename": {"0": ["b"]}}),
            "file-name-unsendable",
            "/filename/0",
        ),
        (
            json!([{"a": 1}]),
            json!({"partHeaders": {"/0": {"X-A": "1"}}}),
            "body-unsendable",
            "/partHeaders/~10",
        ),
    ] {
        let mut input = json!({"body": body});
        for (name, value) in more.as_object().unwrap() {
            input[name] = value.clone();
        }
        assert_eq!(
            send(&api, &choose, &input).await.unwrap_err(),
            refused(cannot, code, at),
            "{input}"
        );
    }
}

/// A list whose parts declare headers of each kind.
fn headed() -> Value {
    let text = json!({"schema": {"type": "string"}});
    api(
        "3.2.0",
        "multipart/mixed",
        json!({
            "prefixEncoding": [
                {"headers": {
                    "X-b": text, "X-A": {"$ref": "#/components/headers/List"},
                    "X-Json": {"content": {"application/json": {}}}
                }},
                {"headers": {"X-Must": {"required": true, "schema": {}}}},
                {"headers": {"X-Two": text, "x-two": text}}
            ]
        }),
    )
}

#[tokio::test]
async fn part_headers_are_written_like_header_parameters() {
    let mut api = headed();
    api["components"] = json!({"headers": {"List": {"schema": {"type": "array"}}}});
    let none = json!({});
    let input = json!({
        "body": [1, 2, 3],
        "partHeaders": {
            "/1": {"x-must": "m"},
            "/0": {"x-JSON": {"b": 1}, "x-b": "2", "x-a": ["p", "q"]}
        }
    });
    // In the order of the declared names, whatever the caller's order and capitals.
    assert_eq!(
        send(&api, &none, &input).await.unwrap(),
        "--OUT|Content-Type: text/plain|X-A: p,q|X-Json: {\"b\":1}|X-b: 2||1|--OUT|Content-Type: text/plain|X-Must: m||2|--OUT|Content-Type: text/plain||3|--OUT--|"
    );
    // One without a value is left out.
    let input = json!({"body": [1], "partHeaders": {"/0": {"X-A": []}}});
    assert_eq!(
        send(&api, &none, &input).await.unwrap(),
        "--OUT|Content-Type: text/plain||1|--OUT--|"
    );
    for (body, headers, at) in [
        (json!([1, 2]), json!({}), "/body/1"),
        (json!([1, 2]), json!({"/1": {"X-Must": []}}), "/body/1"),
        (
            json!([1]),
            json!({"/1": {"X-Must": "m"}}),
            "/partHeaders/~11",
        ),
        (json!([1]), json!({"/00": {}}), "/partHeaders/~100"),
        (json!([1]), json!({"0": {}}), "/partHeaders/0"),
        (json!([1]), json!({"": {}}), "/partHeaders/"),
        (json!([[1]]), json!({"/0/0": {}}), "/partHeaders/~10~10"),
        (json!([1]), json!({"/0": "X-b"}), "/partHeaders/~10"),
        (
            json!([1]),
            json!({"/0": {"X-C": "1"}}),
            "/partHeaders/~10/X-C",
        ),
        (
            json!([1]),
            json!({"/0": {"X-b": "a\r\nb"}}),
            "/partHeaders/~10/X-b",
        ),
        (
            json!([1]),
            json!({"/0": {"X-b": "é"}}),
            "/partHeaders/~10/X-b",
        ),
        (
            json!([1]),
            json!({"/0": {"Content-type": "a/b"}}),
            "/partHeaders/~10/Content-type",
        ),
        (
            json!([1, 2, 3]),
            json!({"/1": {"X-Must": "m"}, "/2": {"X-Two": "1"}}),
            "/partHeaders/~12/X-Two",
        ),
    ] {
        let input = json!({"body": body, "partHeaders": headers});
        assert_eq!(
            send(&api, &none, &input).await.unwrap_err(),
            refused(RefusalClass::CannotBeSent, "body-unsendable", at),
            "{input}"
        );
    }
    let twice = json!({"body": [1], "partHeaders": {"/0": {"X-b": "1", "x-B": "2"}}});
    let (class, _, at) = send(&api, &none, &twice).await.unwrap_err();
    assert_eq!(class, RefusalClass::CannotBeSent);
    assert!(at.starts_with("/partHeaders/~10/"), "{at}");
    let bodiless = json!({"partHeaders": {"/0": {"X-b": "1"}}});
    assert_eq!(
        send(&api, &none, &bodiless).await.unwrap_err(),
        refused(
            RefusalClass::CannotBeSent,
            "body-unsendable",
            "/partHeaders/~10"
        )
    );
}

#[tokio::test]
async fn a_constant_that_no_input_can_repair_makes_the_binding_unusable() {
    let mut api = headed();
    api["components"] = json!({"headers": {"List": {"schema": {"type": "array"}}}});
    let map = |headers: Value| json!({"input": {"body": "parts", "partHeaders": headers}});
    let must = json!({"const": {"X-Must": "m"}});
    let input = json!({"parts": [1, 2, 3], "heads": {"X-Two": "1"}});
    assert_eq!(
        send(
            &api,
            &map(json!({"/1": must, "/2": {"const": {"X-Two": "1"}}})),
            &input
        )
        .await
        .unwrap_err(),
        refused(
            RefusalClass::Unusable,
            "body-unsendable",
            "/input/partHeaders/~12/const/X-Two"
        )
    );
    assert_eq!(
        send(&api, &map(json!({"/1": must, "/2": "heads"})), &input)
            .await
            .unwrap_err(),
        refused(
            RefusalClass::CannotBeSent,
            "body-unsendable",
            "/heads/X-Two"
        )
    );
}

#[tokio::test]
async fn a_preflight_refuses_what_every_call_meets_and_no_more() {
    let mut api = headed();
    api["components"] = json!({"headers": {"List": {"schema": {"type": "array"}}}});
    let source = wire::source(KIND_32, &api, None);
    for (map, ready) in [
        (json!({"body": {"const": [1]}}), true),
        (json!({"body": {"const": []}}), false),
        // The second part needs a header that nothing gives.
        (json!({"body": {"const": [1, 2]}}), false),
        (
            json!({"body": {"const": [1, 2]}, "partHeaders": {"/1": {"const": {"X-Must": "m"}}}}),
            true,
        ),
        // The input can give it.
        (
            json!({"body": {"const": [1, 2]}, "partHeaders": {"/1": "heads"}}),
            true,
        ),
        (
            json!({"body": "parts", "partHeaders": {"/1": "heads"}}),
            true,
        ),
    ] {
        let request = sdk::request(KIND_32, &source.data, &data(&json!({"input": map})), None);
        let found = (OpenApi::default())
            .preflight_details(&request, &CancellationToken::new())
            .unwrap();
        assert_eq!(matches!(found, Preflight::Ready), ready, "{map}: {found:?}");
    }
}

#[tokio::test]
async fn nested_lists_take_choices_headers_and_file_names_of_their_own() {
    let entry = json!({
        "contentType": "multipart/mixed",
        "prefixEncoding": [
            {"contentType": "text/plain, text/html"},
            {"contentType": "application/json", "headers": {"X-K": {"schema": {}}}}
        ]
    });
    let named = api(
        "3.2.0",
        "multipart/form-data",
        json!({"encoding": {"file": entry}}),
    );
    let choose = json!({"partMedia": {"file": {"partMedia": {"0": "text/html"}}}});
    let input = json!({
        "body": {"file": [["a", 1], ["é"]], "z": 2},
        "partHeaders": {"/file/0/1": {"X-K": "k"}},
        "filename": {"file": [null, "b"]}
    });
    let refusal = send(&named, &choose, &input).await.unwrap_err();
    assert_eq!(
        refusal,
        refused(RefusalClass::CannotBeSent, "body-unsendable", "/body/file")
    );
    let input = json!({
        "body": {"file": [["a", 1], ["e"]], "z": 2},
        "partHeaders": {"/file/0/1": {"X-K": "k"}},
        "filename": {"file": [null, "b"]}
    });
    assert_eq!(
        send(&named, &choose, &input).await.unwrap(),
        "--OUT|Content-Disposition: form-data; name=\"file\"|Content-Type: multipart/mixed||--IN|Content-Type: text/html||a|--IN|Content-Type: application/json|X-K: k||1|--IN--||--OUT|Content-Disposition: form-data; name=\"file\"; filename=\"b\"|Content-Type: multipart/mixed||--IN|Content-Type: text/html||e|--IN--||--OUT|Content-Disposition: form-data; name=\"z\"|Content-Type: text/plain||2|--OUT--|"
    );
    // The same list in a part without a name.
    let unnamed = api("3.2.0", "multipart/mixed", json!({"itemEncoding": entry}));
    let choose = json!({"partMedia": {"*": {"partMedia": {"0": "text/html"}}}});
    let input = json!({"body": [["a", 1]], "partHeaders": {"/0/1": {"X-K": "k"}}});
    assert_eq!(
        send(&unnamed, &choose, &input).await.unwrap(),
        "--OUT|Content-Type: multipart/mixed||--IN|Content-Type: text/html||a|--IN|Content-Type: application/json|X-K: k||1|--IN--||--OUT--|"
    );
    // Without the inner choice, and with content that is no list.
    for (body, more, at) in [
        (json!([["a"]]), json!({}), "/partMedia/0/partMedia/0"),
        (json!([1]), choose.clone(), "/body/0"),
        (json!([[]]), choose.clone(), "/body/0"),
        (json!([{"a": 1}]), choose.clone(), "/body/0"),
        // No text is read as finished content, Base64 or not.
        (json!(["LS1h"]), choose.clone(), "/body/0"),
        (json!([null]), choose, "/body/0"),
    ] {
        assert_eq!(
            send(&unnamed, &more, &json!({"body": body}))
                .await
                .unwrap_err(),
            refused(RefusalClass::CannotBeSent, "body-unsendable", at),
            "{body}"
        );
    }
}

#[tokio::test]
async fn a_part_in_a_sequence_format_holds_the_items_of_an_array() {
    let lines = json!({"contentType": "application/jsonl"});
    let prefix = json!([
        lines,
        {"contentType": "application/json-seq"},
        {"contentType": "text/event-stream"}
    ]);
    let unnamed = api(
        "3.2.0",
        "multipart/mixed",
        json!({"prefixEncoding": prefix}),
    );
    let none = json!({});
    let body = json!({"body": [[1, "\u{e9}"], [null], [{"data": "a"}]]});
    assert_eq!(
        send(&unnamed, &none, &body).await.unwrap(),
        "--OUT|Content-Type: application/jsonl||1\n\"\u{e9}\"\n|--OUT|Content-Type: application/json-seq||\u{1e}null\n|--OUT|Content-Type: text/event-stream||data: a\n\n|--OUT--|"
    );
    let form = api(
        "3.2.0",
        "multipart/form-data",
        json!({"itemEncoding": lines}),
    );
    assert_eq!(
        send(&form, &none, &json!({"body": [{"a": [1, 2]}]}))
            .await
            .unwrap(),
        "--OUT|Content-Disposition: form-data; name=\"a\"|Content-Type: application/jsonl||1\n2\n|--OUT--|"
    );
    // The same part inside another one, with a name and without.
    let inner = "--IN|Content-Type: application/jsonl||[1]\n|--IN--|";
    let entry = json!({"contentType": "multipart/mixed", "itemEncoding": lines});
    let nested = api("3.2.0", "multipart/mixed", json!({"itemEncoding": entry}));
    assert_eq!(
        send(&nested, &none, &json!({"body": [[[[1]]]]}))
            .await
            .unwrap(),
        format!("--OUT|Content-Type: multipart/mixed||{inner}|--OUT--|")
    );
    let named = json!({"encoding": {"f": entry}});
    let named = api("3.2.0", "multipart/form-data", named);
    assert_eq!(
        send(&named, &none, &json!({"body": {"f": [[[[1]]], [[2]]]}}))
            .await
            .unwrap(),
        format!(
            "--OUT|Content-Disposition: form-data; name=\"f\"|Content-Type: multipart/mixed||{inner}|--OUT|Content-Disposition: form-data; name=\"f\"|Content-Type: multipart/mixed||--IN|Content-Type: application/jsonl||2\n|--IN--||--OUT--|"
        )
    );
    // And inside a nested form, where each item of a member is one part.
    let entry = json!({"contentType": "multipart/form-data", "encoding": {"a": lines}});
    let named = json!({"encoding": {"f": entry}});
    let named = api("3.2.0", "multipart/form-data", named);
    assert_eq!(
        send(&named, &none, &json!({"body": {"f": {"a": [[1, 2]]}}}))
            .await
            .unwrap(),
        "--OUT|Content-Disposition: form-data; name=\"f\"|Content-Type: multipart/form-data||--IN|Content-Disposition: form-data; name=\"a\"|Content-Type: application/jsonl||1\n2\n|--IN--||--OUT--|"
    );
    // What is no array is no sequence, and Base64 is not taken for one that is finished.
    for (item, class) in [
        (json!({"a": 1}), RefusalClass::CannotBeSent),
        (json!(1), RefusalClass::CannotBeSent),
        (json!(null), RefusalClass::CannotBeSent),
        (json!("MQo="), RefusalClass::CannotBeSent),
    ] {
        assert_eq!(
            send(&unnamed, &none, &json!({"body": [item]}))
                .await
                .unwrap_err(),
            refused(class, "body-unsendable", "/body/0"),
            "{item}"
        );
    }
}

#[tokio::test]
async fn nested_content_is_one_level_deep() {
    let deep = json!({"contentType": "multipart/mixed", "itemEncoding": {
        "contentType": "multipart/mixed", "itemEncoding": {"contentType": "application/json"}
    }});
    let api = api("3.2.0", "multipart/mixed", json!({"itemEncoding": deep}));
    let refusal = send(&api, &json!({}), &json!({"body": [[[1]]]})).await;
    assert_eq!(refusal.unwrap_err().0, RefusalClass::Excluded);
}

#[tokio::test]
async fn multipart_content_takes_no_content_coding() {
    let none = json!({});
    let coded = json!({"type": "string", "contentEncoding": "base64"});
    for media in ["multipart/mixed", "multipart/form-data"] {
        let entry = json!({"contentType": media});
        let list = json!({"itemEncoding": entry, "itemSchema": coded});
        let named = json!({"encoding": {"f": entry}, "schema": {"properties": {"f": coded}}});
        for (outer, content, body) in [
            ("multipart/mixed", list, json!(["LS1h"])),
            ("multipart/form-data", named, json!({"f": "LS1h"})),
        ] {
            let api = api("3.2.0", outer, content);
            let refusal = send(&api, &none, &json!({"body": body})).await;
            let (class, code, _) = refusal.unwrap_err();
            assert_eq!(
                (class, &*code),
                (RefusalClass::NotSupported, "body-unsendable"),
                "{media} in {outer}"
            );
        }
        // Without the coding the same text is no nested content.
        let api = api(
            "3.2.0",
            "multipart/form-data",
            json!({"encoding": {"f": entry}}),
        );
        assert_eq!(
            send(&api, &none, &json!({"body": {"f": "LS1h"}})).await,
            Err(refused(
                RefusalClass::CannotBeSent,
                "body-unsendable",
                "/body/f"
            ))
        );
    }
}

/// OA32-030, OA32-041: a string for such a part is its own text where its schema declares a
/// `contentEncoding`, wherever that stands, and is never read as Base64 otherwise.
#[tokio::test]
async fn a_string_stands_for_structured_content_only_with_a_coding() {
    let none = json!({});
    let coded = json!({"type": "string", "contentEncoding": "base64"});
    let referred = json!({"anyOf": [{"$ref": "#/components/schemas/Coded"}, {"type": "array"}]});
    for media in ["application/x-www-form-urlencoded", "application/jsonl"] {
        let entry = json!({"contentType": media});
        for (content, sent) in [
            (json!({}), false),
            (json!({"itemSchema": {"type": "string"}}), false),
            (json!({"itemSchema": {"type": "object"}}), false),
            (json!({"schema": {"prefixItems": [{}, coded]}}), false),
            // Its items, and not the list, are described by a schema that admits no list.
            (
                json!({"schema": {"anyOf": [{"type": "string", "items": coded}, {"type": "array"}]}}),
                false,
            ),
            (json!({"itemSchema": coded}), true),
            (json!({"itemSchema": referred}), true),
            (json!({"schema": {"prefixItems": [coded]}}), true),
            (json!({"schema": {"allOf": [{"items": referred}]}}), true),
        ] {
            let mut content = content;
            content["itemEncoding"] = entry.clone();
            let mut unnamed = api("3.2.0", "multipart/mixed", content.clone());
            unnamed["components"] = json!({"schemas": {"Coded": coded}});
            let answer = send(&unnamed, &none, &json!({"body": ["YWI="]})).await;
            if sent {
                let part = format!(
                    "--OUT|Content-Type: {media}|Content-Transfer-Encoding: base64||YWI=|--OUT--|"
                );
                assert_eq!(answer, Ok(part), "{content}");
            } else {
                let no = refused(RefusalClass::CannotBeSent, "body-unsendable", "/body/0");
                assert_eq!(answer, Err(no), "{content}");
            }
        }
        // The same for the one member of an item of form data.
        for (member, sent) in [(json!({}), false), (coded.clone(), true)] {
            let content = json!({
                "itemEncoding": entry, "itemSchema": {"properties": {"f": member}}
            });
            let list = api("3.2.0", "multipart/form-data", content);
            let answer = send(&list, &none, &json!({"body": [{"f": "YWI="}]})).await;
            assert_eq!(answer.is_ok(), sent, "{member}: {answer:?}");
        }
        // And inside nested content, whose schemas stand in those of the part.
        let form = "application/x-www-form-urlencoded";
        for (member, sent) in [(json!({}), false), (coded.clone(), true)] {
            let inner = json!({"properties": {"a": member}});
            for (value, each) in [
                (json!({"a": "YWI="}), inner.clone()),
                (
                    json!([{"a": "YWI="}]),
                    json!({"type": "array", "items": inner}),
                ),
            ] {
                // An itemSchema describes the parts of a list, and no item of a member.
                let content = json!({
                    "schema": {"properties": {"v": each}}, "itemSchema": coded,
                    "encoding": {"v": {"contentType": form, "encoding": {"a": entry}}}
                });
                let named = api("3.2.0", "multipart/form-data", content);
                let answer = send(&named, &none, &json!({"body": {"v": value}})).await;
                if sent {
                    let body = answer.unwrap();
                    assert!(body.contains("||a=YWI%3D|"), "{body}");
                } else {
                    assert_eq!(answer.unwrap_err().0, RefusalClass::CannotBeSent, "{value}");
                }
            }
            let list = api(
                "3.2.0",
                "multipart/mixed",
                json!({
                    "itemSchema": {"type": "array", "prefixItems": [{"type": "number"}, member]},
                    "itemEncoding": {
                        "contentType": "multipart/mixed",
                        "prefixEncoding": [{}, entry]
                    }
                }),
            );
            let answer = send(&list, &none, &json!({"body": [[1, "YWI="]]})).await;
            assert_eq!(answer.is_ok(), sent, "{member}: {answer:?}");
        }
        let content = json!({
            "schema": {"properties": {"v": {"type": "array"}}}, "itemSchema": coded,
            "encoding": {"v": entry}
        });
        let named = api("3.2.0", "multipart/form-data", content);
        let answer = send(&named, &none, &json!({"body": {"v": ["YWI="]}})).await;
        if media.ends_with("urlencoded") {
            assert_eq!(answer.unwrap_err().0, RefusalClass::CannotBeSent);
        }
    }
}

/// OA32-020: also where the Encoding Object names the media type.
#[tokio::test]
async fn an_item_whose_schemas_have_no_type_in_common_is_not_sent() {
    let none = json!({});
    let clash = |first: &str, second: &str| json!({"schema": {"prefixItems": [{"type": first}]}, "itemSchema": {"type": second}});
    for media in [None, Some("application/json"), Some("application/jsonl")] {
        for (first, second, sent) in [("array", "string", false), ("array", "array", true)] {
            let mut content = clash(first, second);
            if let Some(media) = media {
                content["prefixEncoding"] = json!([{"contentType": media}]);
            }
            let unnamed = api("3.2.0", "multipart/mixed", content);
            let answer = send(&unnamed, &none, &json!({"body": [[1]]})).await;
            let no = Err(refused(
                RefusalClass::CannotBeSent,
                "body-unsendable",
                "/body/0",
            ));
            if sent {
                assert!(answer.is_ok(), "{media:?}: {answer:?}");
            } else {
                assert_eq!(answer, no, "{media:?}");
            }
        }
    }
}

/// A form leaves a null out, under a JSON type too (OA31-080, OA32-030). A list keeps it, since
/// leaving it out would move every later part (OA32-042).
#[tokio::test]
async fn a_null_is_left_out_under_a_name_and_sent_at_a_position() {
    let none = json!({});
    let json = json!({"contentType": "application/json"});
    let named = api(
        "3.2.0",
        "multipart/form-data",
        json!({"encoding": {"a": json, "b": json}}),
    );
    assert_eq!(
        send(&named, &none, &json!({"body": {"a": null, "b": [null, 1]}}))
            .await
            .unwrap(),
        "--OUT|Content-Disposition: form-data; name=\"b\"|Content-Type: application/json||1|--OUT--|"
    );
    let unnamed = api("3.2.0", "multipart/mixed", json!({"itemEncoding": json}));
    assert_eq!(
        send(&unnamed, &none, &json!({"body": [null, 1]}))
            .await
            .unwrap(),
        "--OUT|Content-Type: application/json||null|--OUT|Content-Type: application/json||1|--OUT--|"
    );
    // The same one level down, where the header makes the part be written item by item.
    let nested = |inner: Value| {
        api(
            "3.2.0",
            "multipart/mixed",
            json!({"prefixEncoding": [inner, {
                "contentType": "multipart/mixed",
                "itemEncoding": {"contentType": "application/json", "headers": {"X-K": {"schema": {}}}}
            }]}),
        )
    };
    let fields = json!({"contentType": "multipart/form-data", "encoding": {"a": json, "b": json}});
    let input = json!({
        "body": [{"a": null, "b": [null, 1]}, [null, 1]],
        "partHeaders": {"/1/1": {"X-K": "k"}}
    });
    assert_eq!(
        send(&nested(fields), &none, &input).await.unwrap(),
        "--OUT|Content-Type: multipart/form-data||--IN|Content-Disposition: form-data; name=\"b\"|Content-Type: application/json||1|--IN--||--OUT|Content-Type: multipart/mixed||--IN|Content-Type: application/json||null|--IN|Content-Type: application/json|X-K: k||1|--IN--||--OUT--|"
    );
}

#[tokio::test]
async fn part_headers_are_no_member_of_an_earlier_kind() {
    let api = api("3.1.2", "multipart/form-data", json!({}));
    let source = wire::source(KIND_31, &api, None);
    let map = json!({"input": {"body": "b", "partHeaders": {"/0": "h"}}});
    for (more, input, class) in [
        (map, json!({"b": {}}), RefusalClass::NotValid),
        (
            json!({}),
            json!({"body": {"a": 1}, "partHeaders": {}}),
            RefusalClass::CannotBeSent,
        ),
    ] {
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let request = sdk::request(KIND_31, &source.data, &data(&more), None);
        let (_, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
        let why = why.unwrap();
        let why = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(why.class(), Some(class), "{why:?}");
        assert!(seen.borrow().is_empty());
    }
}

#[tokio::test]
async fn a_pull_describes_a_list_as_an_array() {
    let api = api(
        "3.2.0",
        "multipart/mixed",
        json!({
            "schema": {"prefixItems": [{"type": "object"}]},
            "itemSchema": {"type": ["object", "string"]},
            "prefixEncoding": [{}, {"contentType": "image/png, image/gif"}, {"contentType": "image/*"}]
        }),
    );
    let source = sdk::source_data(&api, None);
    let pulled = sdk::pulled(&OpenApi::default(), KIND_32, &source).await;
    let pulled = sdk::result_json(&pulled);
    let binding = &pulled["additions"]["bindings"]["send.api"]["data"];
    assert_eq!(binding["partMedia"], json!({"1": "image/png"}), "{pulled}");
    assert_eq!(binding["input"], json!({"body": "payload"}));
    let payload = &pulled["additions"]["operations"]["send"]["input"]["properties"]["payload"];
    assert_eq!(
        *payload,
        json!({
            "type": "array",
            "prefixItems": [{"type": "object"}],
            "minItems": 1,
            "allOf": [{"items": {"type": ["object", "string"]}}]
        })
    );
    let text = pulled["report"].to_string();
    assert!(text.contains("part-media-chosen"), "{text}");
    assert!(text.contains("part-media-required"), "{text}");
    let input = json!({"payload": [{}, "YWI="]});
    let more = json!({"partMedia": binding["partMedia"], "input": binding["input"]});
    assert_eq!(
        send(&api, &more, &input).await.unwrap(),
        "--OUT|Content-Type: application/json||{}|--OUT|Content-Type: image/png||ab|--OUT--|"
    );
}

#[tokio::test]
async fn a_required_transfer_coding_that_is_left_open_is_not_sent() {
    let open = json!({"enum": ["base64", "quoted-printable"]});
    let none = json!({});
    let input = json!({"body": [1]});
    for (schema, required, sent) in [
        (open.clone(), true, false),
        (json!({"$ref": "#/components/schemas/Open"}), true, false),
        (
            json!({"anyOf": [{"const": "base64"}, {"const": "8bit"}]}),
            true,
            false,
        ),
        (open.clone(), false, true),
        (json!({"enum": ["base64", "7BIT"]}), true, true),
        (json!({"type": "string"}), true, true),
    ] {
        let header = json!({"required": required, "schema": schema});
        for header in [
            json!({"$ref": "#/components/headers/Coding"}),
            header.clone(),
        ] {
            let mut api = api(
                "3.2.0",
                "multipart/mixed",
                json!({"itemEncoding": {"headers": {"content-transfer-Encoding": header}}}),
            );
            api["components"] = json!({
                "schemas": {"Open": open},
                "headers": {"Coding": {"required": required, "schema": schema}}
            });
            let made = send(&api, &none, &input).await;
            if sent {
                let body = "--OUT|Content-Type: text/plain||1|--OUT--|";
                assert_eq!(made.unwrap(), body, "{schema}");
                continue;
            }
            let (class, code, at) = made.unwrap_err();
            assert_eq!(class, RefusalClass::Excluded, "{schema}");
            assert_eq!(code, "body-unsendable");
            assert!(
                at.ends_with("/itemEncoding/headers/content-transfer-Encoding"),
                "{at}"
            );
        }
    }
}

/// Corpus vectors Q32-225 and Q32-267, with the quotes that their media type key lacks.
#[tokio::test]
async fn a_web_page_and_its_resources_are_sent_as_related_parts() {
    let media = "multipart/related; type=\"text/html\"";
    let content = json!({
        "prefixEncoding": [{"contentType": "text/html"}],
        "itemEncoding": {"contentType": "text/css,text/javascript"}
    });
    let more = json!({"partMedia": {"1": "text/javascript", "*": "text/css"}});
    let input = json!({"body": ["<p>", "f()", "p{}"]});
    assert_eq!(
        send(&api("3.2.1", media, content), &more, &input)
            .await
            .unwrap(),
        "--OUT|Content-Type: text/html||<p>|--OUT|Content-Type: text/javascript||f()|--OUT|Content-Type: text/css||p{}|--OUT--|"
    );
    let location = json!({
        "Content-Location": {"required": true, "schema": {"type": "string"}}
    });
    let content = json!({
        "prefixEncoding": [{"contentType": "text/html", "headers": location}],
        "itemEncoding": {"contentType": "text/css", "headers": location}
    });
    let input = json!({
        "body": ["<p>", "p{}"],
        "partHeaders": {
            "/0": {"Content-Location": "https://a.example/"},
            "/1": {"content-location": "https://a.example/s.css"}
        }
    });
    assert_eq!(
        send(&api("3.2.1", media, content), &json!({}), &input)
            .await
            .unwrap(),
        "--OUT|Content-Type: text/html|Content-Location: https://a.example/||<p>|--OUT|Content-Type: text/css|Content-Location: https://a.example/s.css||p{}|--OUT--|"
    );
}

#[tokio::test]
async fn a_named_part_holds_a_form_whether_or_not_it_declares_encodings() {
    let form = "application/x-www-form-urlencoded";
    let none = json!({});
    let nested = |entry: Value| {
        api(
            "3.2.0",
            "multipart/form-data",
            json!({"encoding": {"v": entry}}),
        )
    };
    let plain = nested(json!({"contentType": form}));
    let input = json!({"body": {"v": {"a": 1, "b": ["x", "y"], "c": "a&b"}}});
    assert_eq!(
        send(&plain, &none, &input).await.unwrap(),
        "--OUT|Content-Disposition: form-data; name=\"v\"|Content-Type: application/x-www-form-urlencoded||a=1&b=x&b=y&c=a%26b|--OUT--|"
    );
    let input = json!({"body": {"v": [{"a": 1}, {"a": 2}]}});
    let part = |n: u8| {
        format!(
            "--OUT|Content-Disposition: form-data; name=\"v\"|Content-Type: application/x-www-form-urlencoded||a={n}|"
        )
    };
    assert_eq!(
        send(&plain, &none, &input).await.unwrap(),
        format!("{}{}--OUT--|", part(1), part(2))
    );
    // A sequence inside it takes an array too, as everywhere (OA32-041).
    let events = nested(json!({
        "contentType": form, "encoding": {"a": {"contentType": "text/event-stream"}}
    }));
    for (api, value) in [(&plain, json!("a=1")), (&events, json!({"a": ""}))] {
        assert_eq!(
            send(api, &none, &json!({"body": {"v": value}}))
                .await
                .unwrap_err(),
            refused(RefusalClass::CannotBeSent, "body-unsendable", "/body/v"),
            "{value}"
        );
    }
}
