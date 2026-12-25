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
