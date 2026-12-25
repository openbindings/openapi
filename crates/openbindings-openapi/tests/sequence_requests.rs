//! Request content that is a sequence of items under the 3.2 kind (OA32-041), in a body and in a
//! `content` parameter.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_31, KIND_32, OpenApi, RefusalClass};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire, host};

const LINES: &str = "application/jsonl";
const EVENTS: &str = "text/event-stream";

/// An operation with `media` as a body, and as a parameter in each location it can stand in.
fn api(version: &str, media: &str, object: Value) -> Value {
    let parameter = |place: &str| json!({"name": "s", "in": place, "required": place == "path", "content": {media: object}});
    let get = |place: &str| json!({"get": {"parameters": [parameter(place)], "responses": {"204": {"description": "Empty"}}}});
    let mut api = json!({
        "openapi": version,
        "info": {"title": "Sequences", "version": "1"},
        "servers": [{"url": "https://example.test"}],
        "paths": {
            "/body": {"post": {
                "operationId": "add",
                "requestBody": {"required": true, "content": {media: object}},
                "responses": {"204": {"description": "Empty"}}
            }},
            "/path/{s}": get("path"),
            "/query": get("query"),
            "/header": get("header"),
            "/cookie": get("cookie")
        }
    });
    if version.starts_with("3.2") {
        api["paths"]["/whole"] = get("querystring");
    }
    api
}

type Refused = (Option<RefusalClass>, String, String);

/// The one request that a call sends, or the class, code and text of its refusal.
async fn call(kind: &str, api: &Value, path: &str, input: Value) -> Result<Wire, Refused> {
    let method = if path == "/body" { "post" } else { "get" };
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let data = json!({"path": path, "method": method});
    let request = sdk::request(kind, &sdk::source_data(api, None), &data, None);
    let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    let sent = seen.borrow_mut().pop();
    if result.is_ok() {
        return Ok(sent.unwrap());
    }
    assert!(sent.is_none(), "a refused call was sent");
    let why = why.unwrap();
    let refusal = sdk::openapi(&why).refusal().unwrap();
    Err((
        refusal.class(),
        refusal.code().to_owned(),
        refusal.to_string(),
    ))
}

#[tokio::test]
async fn a_body_holds_its_items_in_order_each_framed_by_the_media_type() {
    for (media, value, body) in [
        (
            LINES,
            json!([{"b": 1.50, "a": "x\ny"}, null, [2]]),
            "{\"a\":\"x\\ny\",\"b\":1.5}\nnull\n[2]\n",
        ),
        (LINES, json!([]), ""),
        (
            "Application/JSONL; charset=UTF-8",
            json!(["\u{e9}"]),
            "\"\u{e9}\"\n",
        ),
        ("application/x-ndjson", json!([1]), "1\n"),
        (
            "application/json-seq",
            json!([1, {}]),
            "\u{1e}1\n\u{1e}{}\n",
        ),
        ("text/vendor+json-seq", json!(["a"]), "\u{1e}\"a\"\n"),
        (
            EVENTS,
            json!([{"retry": 1e3, "id": "7", "data": "a\nb\n", "event": "\u{e9}"}, {"data": ""}]),
            "event: \u{e9}\ndata: a\ndata: b\ndata: \nid: 7\nretry: 1000\n\ndata: \n\n",
        ),
        (EVENTS, json!([]), ""),
    ] {
        let api = api("3.2.0", media, json!({}));
        let wire = (call(KIND_32, &api, "/body", json!({"body": value})).await).unwrap();
        assert_eq!(wire.body.as_deref().unwrap_or_default(), body, "{media}");
        assert_eq!(wire.header("content-type"), Some(media));
    }
}

#[tokio::test]
async fn a_body_that_is_no_sequence_or_holds_an_unreadable_event_is_not_sent() {
    let event = |more: Value| {
        let mut event = json!({"data": "a"});
        for (name, value) in more.as_object().unwrap() {
            event[name.as_str()] = value.clone();
        }
        json!([{"data": "good"}, event])
    };
    for (media, value, why) in [
        (LINES, json!({"n": 1}), "from an array"),
        (LINES, json!("1\n"), "from an array"),
        (
            "application/jsonl; charset=us-ascii",
            json!(["\u{e9}"]),
            "charset=us-ascii",
        ),
        (EVENTS, json!("data: \u{e9}\n\n"), "from an array"),
        (
            EVENTS,
            json!([1]),
            "item 0 cannot be sent: an event is an object",
        ),
        (EVENTS, json!([{"event": "ping"}]), "without data"),
        (EVENTS, event(json!({"comment": "a"})), "no \"comment\""),
        (EVENTS, event(json!({"data": 1})), "data is a string"),
        (
            EVENTS,
            event(json!({"data": "a\rb"})),
            "data cannot hold a CR",
        ),
        (
            EVENTS,
            event(json!({"event": "a\nb"})),
            "event cannot hold a LF",
        ),
        (EVENTS, event(json!({"id": "a\nb"})), "id cannot hold a LF"),
        (EVENTS, event(json!({"id": "a\0"})), "id cannot hold U+0000"),
        (EVENTS, event(json!({"retry": -1})), "retry is an integer"),
        (EVENTS, event(json!({"retry": 1.5})), "retry is an integer"),
        (EVENTS, event(json!({"retry": "5"})), "retry is an integer"),
        (
            EVENTS,
            event(json!({"retry": null})),
            "item 1 cannot be sent: an event's retry",
        ),
    ] {
        let api = api("3.2.0", media, json!({}));
        let (class, code, text) = call(KIND_32, &api, "/body", json!({"body": value}))
            .await
            .unwrap_err();
        assert_eq!(class, Some(RefusalClass::CannotBeSent), "{media} {value}");
        assert_eq!(code, "body-unsendable");
        assert!(text.contains(why), "{value}: {text}");
        assert!(!text.contains("Set the binding's media"), "{text}");
    }
    let latin = api("3.2.0", "application/jsonl; charset=iso-8859-1", json!({}));
    let refused = call(KIND_32, &latin, "/body", json!({"body": [1]})).await;
    assert_eq!(refused.unwrap_err().0, Some(RefusalClass::Excluded));
}

#[tokio::test]
async fn a_sequence_past_a_limit_is_refused_before_it_is_sent() {
    let seen = Seen::default();
    // The description itself is read within `limits.depth`.
    let deep = |levels| (0..levels).fold(json!(1), |value, _| json!([value]));
    for (body_bytes, media, value, limit) in [
        (6, LINES, json!([1, 2, 3]), None),
        (6, LINES, json!([1, 2, 3, 4]), Some("limits.body_bytes")),
        (99, LINES, deep(12), None),
        (99, LINES, deep(24), Some("limits.depth")),
        (6, EVENTS, json!([{"data": "a"}]), Some("limits.body_bytes")),
    ] {
        let mut options = openbindings_openapi::Options::default();
        options.limits.body_bytes = body_bytes;
        options.limits.depth = 16;
        let provider = OpenApi::new(options)
            .unwrap()
            .with_transport(host(seen.clone()));
        let data = json!({"path": "/body", "method": "post"});
        let source = sdk::source_data(&api("3.2.0", media, json!({})), None);
        let request = sdk::request(KIND_32, &source, &data, None);
        let input = json!({"body": value}).to_string();
        let (result, why) = sdk::diagnosed(&provider, request, &[&input]).await;
        assert_eq!(
            seen.borrow_mut().pop().is_some(),
            limit.is_none(),
            "{value}"
        );
        assert_eq!(result.is_ok(), limit.is_none());
        if let Some(limit) = limit {
            let why = why.unwrap().to_string();
            assert!(why.contains(limit), "{why}");
        }
    }
}

#[tokio::test]
async fn a_parameter_holds_its_items_where_its_location_can_carry_them() {
    let lines = api("3.2.0", LINES, json!({}));
    for (path, place, target) in [
        ("/path/{s}", "path", "/path/1%0A%22a%20b%22%0A"),
        ("/query", "query", "/query?s=1%0A%22a+b%22%0A"),
        ("/whole", "querystring", "/whole?1%0A%22a%20b%22%0A"),
    ] {
        let input = json!({place: {"s": [1, "a b"]}});
        let wire = call(KIND_32, &lines, path, input).await.unwrap();
        assert_eq!(wire.target, format!("https://example.test{target}"));
        let (class, ..) =
            (call(KIND_32, &lines, path, json!({place: {"s": 1}})).await).unwrap_err();
        assert_eq!(class, Some(RefusalClass::CannotBeSent), "{path}");
    }
    for (path, place) in [("/header", "header"), ("/cookie", "cookie")] {
        let refused = call(KIND_32, &lines, path, json!({place: {"s": [1]}})).await;
        let (class, ..) = refused.unwrap_err();
        assert_eq!(class, Some(RefusalClass::CannotBeSent), "{path}");
    }
}

/// A QUERY, whose type decides what it asks, takes a sequence as its only type.
#[tokio::test]
async fn a_query_is_sent_with_a_sequence() {
    let mut api = api("3.2.0", LINES, json!({}));
    let operation = api["paths"]["/body"]["post"].take();
    api["paths"] = json!({"/body": {"query": operation}});
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let data = json!({"path": "/body", "method": "query"});
    let request = sdk::request(KIND_32, &sdk::source_data(&api, None), &data, None);
    let (result, _) = sdk::diagnosed(&provider, request, &[r#"{"body":[1]}"#]).await;
    assert!(result.is_ok());
    let sent = seen.borrow_mut().pop().unwrap();
    assert_eq!(
        (&*sent.method, sent.body.as_deref()),
        ("QUERY", Some("1\n"))
    );
}

/// The other kinds frame no request content, so a sequence type is one of octets or text.
#[tokio::test]
async fn only_3_2_frames_the_items() {
    let lines = api("3.1.2", LINES, json!({}));
    let wire = call(KIND_31, &lines, "/body", json!({"body": "MQo="})).await;
    assert_eq!(wire.unwrap().body.as_deref(), Some("1\n"));
    let refused = call(KIND_31, &lines, "/body", json!({"body": [1]})).await;
    assert_eq!(refused.unwrap_err().0, Some(RefusalClass::CannotBeSent));
}

/// `schema` holds of the whole array and `itemSchema` of each item (OA32-036).
#[tokio::test]
async fn a_pull_offers_an_array_of_the_items() {
    let number = json!({"type": "integer"});
    let event = json!({
        "type": "object",
        "properties": {
            "event": {"type": "string"},
            "data": {"type": "string"},
            "id": {"type": "string"},
            "retry": {"type": "integer", "minimum": 0}
        },
        "required": ["data"],
        "additionalProperties": false
    });
    for (media, object, offered) in [
        (LINES, json!({}), json!({"type": "array"})),
        (
            LINES,
            json!({"itemSchema": number}),
            json!({"type": "array", "items": number}),
        ),
        (
            LINES,
            json!({"schema": {"type": "array", "maxItems": 9}, "itemSchema": number}),
            json!({"type": "array", "maxItems": 9, "items": number}),
        ),
        (
            LINES,
            json!({"schema": {"type": "array", "items": {"minimum": 1}}, "itemSchema": number}),
            json!({"type": "array", "items": {"minimum": 1}, "allOf": [{"items": number}]}),
        ),
        // A schema that admits no array says nothing of what is sent.
        (
            LINES,
            json!({"schema": {"type": "object"}}),
            json!({"type": "array"}),
        ),
        (EVENTS, json!({}), json!({"type": "array", "items": event})),
    ] {
        let api = api("3.2.0", media, object.clone());
        let data = sdk::source_data(&api, None);
        let pulled = sdk::result_json(&sdk::pulled(&OpenApi::default(), KIND_32, &data).await);
        let operations = pulled["additions"]["operations"].as_object().unwrap();
        // The body and the parameter in each location.
        assert_eq!(operations.len(), 6, "{media} {pulled}");
        for (key, operation) in operations {
            let members = operation["input"]["properties"].as_object().unwrap();
            assert_eq!(members.len(), 1);
            let schema = members.values().next().unwrap();
            assert_eq!(schema, &offered, "{media} {key} {object}");
        }
    }
}

/// Each field of a named member with a sequence type is written from an array (OA32-041), which
/// this implementation does not send. Any other value is refused before a request too. Only a string whose schema declares a
/// `contentEncoding` is its own text.
#[tokio::test]
async fn a_named_field_of_a_sequence_type_takes_nothing_but_encoded_text() {
    let url = "application/x-www-form-urlencoded";
    let coded = json!({"type": "string", "contentEncoding": "base64"});
    for form in ["multipart/form-data", url, "querystring"] {
        for media in [LINES, "application/json-seq", EVENTS] {
            let api = |schema: Value, declared: &str| {
                let object = json!({
                    "schema": {"type": "object", "properties": {"f": schema}},
                    "encoding": {"f": {"contentType": declared}}
                });
                let mut api = api("3.2.0", "application/json", json!({}));
                if form == "querystring" {
                    let content = json!({url: object});
                    api["paths"]["/whole"]["get"]["parameters"][0]["content"] = content;
                } else {
                    let content = json!({form: object});
                    api["paths"]["/body"]["post"]["requestBody"]["content"] = content;
                }
                api
            };
            let send = async |api: &Value, value: &Value| match form {
                "querystring" => {
                    let input = json!({"querystring": {"s": {"f": value, "g": "x"}}});
                    call(KIND_32, api, "/whole", input).await
                }
                _ => {
                    let input = json!({"body": {"f": value, "g": "x"}});
                    call(KIND_32, api, "/body", input).await
                }
            };
            for schema in [
                json!({}),
                json!({"type": "string"}),
                json!({"type": "array"}),
            ] {
                let api = api(schema, media);
                for value in [
                    json!("YWI="),
                    json!("a"),
                    json!(1),
                    json!(true),
                    json!({"data": "a"}),
                    json!(["YWI="]),
                    json!([1]),
                    json!([null, {"data": "a"}]),
                    json!([[1]]),
                ] {
                    let (class, code, text) = send(&api, &value).await.unwrap_err();
                    let expected = match value == json!([[1]]) {
                        true => RefusalClass::NotSupported,
                        false => RefusalClass::CannotBeSent,
                    };
                    assert_eq!(class, Some(expected), "{text}");
                    assert_eq!(code, "body-unsendable");
                    // It asks for no value that the next call would be refused for.
                    let why = "its media type is a sequence of items, which this implementation does not send in a named field (OA32-041). Leave the member out. An operation that requires it cannot be called here.";
                    assert!(text.ends_with(why), "{form} {text}");
                }
                // A null makes no field, nor does an array without items.
                for value in [json!(null), json!([]), json!([null])] {
                    let sent = send(&api, &value).await.unwrap();
                    let content = sent.body.unwrap_or(sent.target);
                    assert!(!content.contains("f=") && !content.contains("\"f\""));
                }
            }
            let list = json!({"type": "array", "items": coded});
            for (schema, value) in [(coded.clone(), json!("YWI=")), (list, json!(["YWI="]))] {
                let sent = send(&api(schema, media), &value).await.unwrap();
                let content = sent.body.unwrap_or(sent.target);
                assert!(content.contains("YWI"), "{form} {media} {content}");
            }
        }
    }
}

/// A type that `partMedia` chooses for a field is the field's own.
#[tokio::test]
async fn a_chosen_sequence_type_takes_nothing_but_an_array() {
    let form = json!({"multipart/form-data": {
        "schema": {"type": "object", "properties": {"f": {"type": "string"}}},
        "encoding": {"f": {"contentType": "text/*"}}
    }});
    let mut api = api("3.2.0", "application/json", json!({}));
    api["paths"]["/body"]["post"]["requestBody"]["content"] = form;
    let source = sdk::source_data(&api, None);
    for (media, sent) in [("text/plain", true), (EVENTS, false)] {
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let data = json!({"path": "/body", "method": "post", "partMedia": {"f": media}});
        let request = sdk::request(KIND_32, &source, &data, None);
        let input = r#"{"body": {"f": "a"}}"#;
        let (result, _) = sdk::diagnosed(&provider, request, &[input]).await;
        assert_eq!(result.is_ok(), sent, "{media}");
        assert_eq!(seen.borrow().len(), usize::from(sent), "{media}");
    }
}

/// A pull offers no field that no call could send: an optional one is left out and reported, and
/// a required one leaves the operation out.
#[tokio::test]
async fn a_pull_offers_no_named_field_of_a_sequence_type() {
    let coded = json!({"type": "string", "contentEncoding": "base64"});
    for form in ["multipart/form-data", "application/x-www-form-urlencoded"] {
        for media in [LINES, EVENTS] {
            for schema in [json!({}), json!({"type": "string"}), coded.clone()] {
                for required in [json!([]), json!(["f"])] {
                    let mut api = api("3.2.0", "application/json", json!({}));
                    api["paths"]["/body"]["post"]["requestBody"]["content"] = json!({form: {
                        "schema": {"type": "object", "required": required, "properties": {
                            "f": schema, "g": {"type": "string"}
                        }},
                        "encoding": {"f": {"contentType": media}}
                    }});
                    let data = sdk::source_data(&api, None);
                    let pulled = sdk::pulled(&OpenApi::default(), KIND_32, &data).await;
                    let pulled = sdk::result_json(&pulled);
                    let operation = &pulled["additions"]["operations"]["add"];
                    let own = schema == coded;
                    let label = format!("{form} {media} {schema} {required} {pulled}");
                    if required == json!(["f"]) && !own {
                        assert!(operation.is_null(), "{label}");
                        continue;
                    }
                    let members = &operation["input"]["properties"]["payload"]["properties"];
                    assert_eq!(members["f"].is_null(), !own, "{label}");
                    assert!(!members["g"].is_null(), "{label}");
                    let said = pulled["report"]
                        .to_string()
                        .contains("in a named field (OA32-041)");
                    assert_eq!(said, !own, "{label}");
                }
            }
        }
    }
}
