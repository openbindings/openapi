//! Which strings of a 3.2 form or list of parts are encoded text (OA31-084, OA31-085, OA32-020),
//! seen where the media type holds nested content or a sequence: such a string is sent as its own
//! text, and any other is refused.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_30, KIND_31, KIND_32, OpenApi, Options, RefusalClass};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire};

const LINES: &str = "application/jsonl";
const EVENTS: &str = "text/event-stream";
const URL: &str = "application/x-www-form-urlencoded";
const FORM: &str = "multipart/form-data";
const MIXED: &str = "multipart/mixed";
/// Where [`send`] puts a form that is no body.
const QUERY: &str = "querystring";

/// Send `value` under `content`, the Media Type Object of a body of type `place` or of a whole
/// query. `Err` holds the class and the text of the refusal, with nothing sent.
async fn send(place: &str, content: &Value, value: &Value) -> Result<Wire, (RefusalClass, String)> {
    send_as(KIND_32, "3.2.0", place, content, value).await
}
async fn send_as(
    kind: &str,
    version: &str,
    place: &str,
    content: &Value,
    value: &Value,
) -> Result<Wire, (RefusalClass, String)> {
    let api = api(version, place, content);
    let input = match place {
        QUERY => json!({"querystring": {"q": value}}),
        _ => json!({"body": value}),
    };
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path": "/x", "method": "post"});
    let request = sdk::request(kind, &sdk::source_data(&api, None), &data, None);
    let (_, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    let sent = seen.borrow_mut().pop();
    if let Some(why) = why {
        assert!(sent.is_none(), "a refused call was sent");
        let refusal = sdk::openapi(&why).refusal().unwrap();
        return Err((refusal.class().unwrap(), refusal.to_string()));
    }
    Ok(sent.unwrap())
}
fn api(version: &str, place: &str, content: &Value) -> Value {
    let operation = match place {
        QUERY => json!({"parameters": [{"name": "q", "in": QUERY, "content": {URL: content}}]}),
        _ => json!({"requestBody": {"content": {place: content}}}),
    };
    let mut api = json!({
        "openapi": version,
        "info": {"title": "Encoded", "version": "1"},
        "servers": [{"url": "https://example.test"}],
        "paths": {"/x": {"post": operation}},
        "components": {"schemas": {
            "Coded": coded(),
            "Coding": {"contentEncoding": "base64"},
            "List": {"type": "array", "items": {"$ref": "#/components/schemas/Coded"}},
            "Form": {"type": "object", "properties": {"f": {"$ref": "#/components/schemas/Coded"}}},
            // A cycle through an alternative, which says nothing when it is reached again.
            "Again": {"anyOf": [{"$ref": "#/components/schemas/Again"}, coded()]}
        }}
    });
    api["paths"]["/x"]["post"]["operationId"] = json!("send");
    api["paths"]["/x"]["post"]["responses"] = json!({"204": {"description": "Empty"}});
    api
}
fn coded() -> Value {
    json!({"type": "string", "contentEncoding": "base64"})
}
fn to(name: &str) -> Value {
    json!({"$ref": format!("#/components/schemas/{name}")})
}
fn object(members: Value) -> Value {
    json!({"type": "object", "properties": members})
}
fn list(items: Value) -> Value {
    json!({"type": "array", "items": items})
}

/// What went out in place of the string, or `None` where the call was refused as one that cannot
/// be sent.
async fn text(place: &str, content: &Value, value: &Value) -> Option<String> {
    match send(place, content, value).await {
        Ok(sent) => Some(sent.body.unwrap_or(sent.target)),
        Err((class, why)) => {
            assert_eq!(class, RefusalClass::CannotBeSent, "{content}: {why}");
            None
        }
    }
}

/// The schemas of one member `f` and whether they make its string encoded text.
fn members() -> Vec<(Value, bool)> {
    let open = json!({"maxLength": 9});
    vec![
        (object(json!({"f": coded()})), true),
        (to("Form"), true),
        (json!({"allOf": [to("Form")]}), true),
        (
            object(json!({"f": {"allOf": [to("Coding"), {"type": "string"}]}})),
            true,
        ),
        (
            object(json!({"f": {"oneOf": [to("Coded"), {"type": "null"}]}})),
            true,
        ),
        // An ambiguous keyword gives no coding, and neither does an entry that no value satisfies.
        (object(json!({"f": {"anyOf": [to("Coded"), open]}})), false),
        (object(json!({"f": {"anyOf": [to("Coded"), true]}})), false),
        (
            object(json!({"f": {"anyOf": [to("Coding"), {"type": "string"}]}})),
            false,
        ),
        (
            object(json!({"f": {"anyOf": [
                {"type": "string"}, {"type": "number", "allOf": [to("Coded")]}
            ]}})),
            false,
        ),
        // A form's own schema is not read through its alternatives.
        (json!({"anyOf": [to("Form"), {"type": "null"}]}), false),
        // Every pattern that matches counts beside an exact name, and additionalProperties only
        // where there is neither.
        (json!({"patternProperties": {"^f$": coded()}}), true),
        (
            json!({"properties": {"f": {"type": "string"}}, "patternProperties": {"^f": to("Coding")}}),
            true,
        ),
        (
            json!({"patternProperties": {"^g": {"type": "string"}}, "additionalProperties": coded()}),
            true,
        ),
        (
            json!({"patternProperties": {"^f": {"type": "string"}}, "additionalProperties": coded()}),
            false,
        ),
        (
            json!({"patternProperties": {"^f": true}, "additionalProperties": coded()}),
            false,
        ),
        (
            json!({"properties": {"f": {"type": "string"}}, "additionalProperties": coded()}),
            false,
        ),
        (json!({"patternProperties": {"^g": coded()}}), false),
        (json!({"properties": {"f": {"type": "string"}}}), false),
    ]
}

#[tokio::test]
async fn a_member_is_encoded_where_its_authored_schemas_say_so() {
    for (schema, encoded) in members() {
        // Another member with several types leaves its schema reduced everywhere else.
        for beside in [
            json!({"type": "string"}),
            json!({"type": ["string", "null"]}),
        ] {
            let mut whole = schema.clone();
            if whole.get("properties").is_some() {
                whole["properties"]["b"] = beside.clone();
            }
            for media in [LINES, EVENTS, URL] {
                let entry = json!({"contentType": media});
                let form = json!({"schema": whole, "encoding": {"f": entry}});
                let value = json!({"f": "YWI="});
                for (place, own) in [
                    (FORM, "Content-Transfer-Encoding: base64\r\n\r\nYWI=\r\n"),
                    (URL, "f=YWI%3D"),
                    (QUERY, "f=YWI%3D"),
                ] {
                    if (place, media) == (URL, URL) {
                        continue; // Not supported here, whatever the member holds.
                    }
                    let sent = text(place, &form, &value).await;
                    let label = format!("{place} {media} {whole}: {sent:?}");
                    assert_eq!(sent.is_some(), encoded, "{label}");
                    assert!(sent.is_none_or(|sent| sent.contains(own)), "{label}");
                }
                // The same form inside a part, and as the only member of a list's item.
                let nested = json!({
                    "schema": object(json!({"o": whole, "b": beside})),
                    "encoding": {"o": {"contentType": URL, "encoding": {"f": entry}}}
                });
                let sent = text(FORM, &nested, &json!({"o": value})).await;
                let own = sent
                    .as_ref()
                    .is_some_and(|sent| sent.contains("\r\n\r\nf=YWI%3D\r\n"));
                assert_eq!(own, encoded, "nested {media} {whole}: {sent:?}");
                let items = json!({"schema": list(whole.clone()), "itemEncoding": entry});
                let sent = text(FORM, &items, &json!([value])).await;
                assert_eq!(sent.is_some(), encoded, "list {media} {whole}: {sent:?}");
            }
        }
    }
}

#[tokio::test]
async fn an_item_is_encoded_where_its_authored_schemas_say_so() {
    let wide = json!({"type": "array", "prefixItems": [coded()], "items": {"type": "string"}});
    let cases = [
        (list(coded()), [true, true]),
        (to("List"), [true, true]),
        (json!({"allOf": [to("List")]}), [true, true]),
        (
            json!({"anyOf": [to("List"), {"type": "null"}]}),
            [true, true],
        ),
        (
            json!({"type": "array", "prefixItems": [coded()]}),
            [true, false],
        ),
        (
            json!({"type": "array", "prefixItems": [{}], "items": coded()}),
            [false, true],
        ),
        (wide.clone(), [true, false]),
        (
            json!({"allOf": [wide, {"items": {"minLength": 1}}]}),
            [true, false],
        ),
        // An entry that admits no array says nothing of its items. One that admits an array and
        // says nothing of them leaves the keyword none.
        (
            json!({"anyOf": [{"type": "string", "items": coded()}, {"type": "array"}]}),
            [false; 2],
        ),
        (
            json!({"anyOf": [to("List"), {"type": "array"}]}),
            [false; 2],
        ),
        (json!({"anyOf": [to("List"), {"minItems": 1}]}), [false; 2]),
    ];
    for (schema, encoded) in cases {
        for (index, encoded) in encoded.into_iter().enumerate() {
            let mut value = vec![json!(null); index];
            value.push(json!("YWI="));
            for media in [LINES, EVENTS, URL] {
                for beside in [
                    json!({"type": "string"}),
                    json!({"type": ["string", "null"]}),
                ] {
                    let entry = json!({"contentType": media});
                    let form = json!({
                        "schema": object(json!({"f": schema, "b": beside})),
                        "encoding": {"f": entry}
                    });
                    for place in [FORM, URL, QUERY] {
                        if (place, media) == (URL, URL) {
                            continue;
                        }
                        let sent = text(place, &form, &json!({"f": value})).await;
                        let label = format!("{place} {media} {index} {schema}: {sent:?}");
                        assert_eq!(sent.is_some(), encoded, "{label}");
                    }
                }
                // A position of a list takes no null, so there the first item is another string.
                if index == 0 {
                    let content = json!({"schema": schema, "itemEncoding": {"contentType": media}});
                    let sent = text(MIXED, &content, &json!(["YWI="])).await;
                    assert_eq!(sent.is_some(), encoded, "{media} {schema}: {sent:?}");
                    let content = json!({
                        "schema": object(json!({"f": list(schema.clone())})),
                        "encoding": {"f": {
                            "contentType": MIXED, "itemEncoding": {"contentType": media}
                        }}
                    });
                    let sent = text(FORM, &content, &json!({"f": [["YWI="]]})).await;
                    assert_eq!(sent.is_some(), encoded, "nested {media} {schema}: {sent:?}");
                }
            }
        }
    }
}

/// The one entry that admits an array gives the item's own schema, and so that of its members.
/// Several give alternatives, which a form's schema is not read through (OA32-020).
#[tokio::test]
async fn a_form_in_a_list_is_read_in_the_one_entry_that_admits_an_array() {
    let entry = json!({"contentType": LINES});
    let forms = list(object(json!({"f": coded()})));
    let more = json!({"type": "array", "items": {"minProperties": 1}});
    for (schema, encoded) in [
        (json!({"anyOf": [forms, {"type": "null"}]}), true),
        (json!({"anyOf": [forms, more]}), false),
    ] {
        let items = json!({"schema": schema, "itemEncoding": entry});
        let sent = text(FORM, &items, &json!([{"f": "YWI="}])).await;
        assert_eq!(sent.is_some(), encoded, "{schema}: {sent:?}");
        let nested = json!({
            "schema": object(json!({"o": schema})),
            "encoding": {"o": {"contentType": URL, "encoding": {"f": entry}}}
        });
        let sent = text(FORM, &nested, &json!({"o": [{"f": "YWI="}]})).await;
        assert_eq!(sent.is_some(), encoded, "nested {schema}: {sent:?}");
    }
}

/// A schema that is reached again while it is read adds nothing.
#[tokio::test]
async fn a_cycle_through_an_alternative_keeps_the_coding_beside_it() {
    let entry = json!({"contentType": LINES});
    let nested = json!({
        "schema": object(json!({"o": object(json!({"f": to("Again")}))})),
        "encoding": {"o": {"contentType": URL, "encoding": {"f": entry}}}
    });
    let sent = text(FORM, &nested, &json!({"o": {"f": "YWI="}})).await;
    assert!(sent.unwrap().contains("\r\n\r\nf=YWI%3D\r\n"));
    let items = json!({"itemSchema": to("Again"), "itemEncoding": entry});
    assert!(text(MIXED, &items, &json!(["YWI="])).await.is_some());
}

/// A header whose schema requires one coding declares it, required or not, and only in multipart.
#[tokio::test]
async fn a_transfer_coding_header_declares_the_coding_of_its_part() {
    let one = json!({"schema": {"enum": ["base64"]}});
    for (header, encoded) in [
        (one.clone(), true),
        (
            json!({"required": true, "schema": {"const": "base64"}}),
            true,
        ),
        (json!({"schema": {"allOf": [{"const": "base64"}]}}), true),
        (json!({"schema": {"enum": ["base64", "7bit"]}}), false),
        (json!({"schema": {"type": "string"}}), false),
        (json!({}), false),
    ] {
        for media in [LINES, EVENTS, URL] {
            let entry = json!({
                "contentType": media, "headers": {"content-transfer-encoding": header}
            });
            let named = json!({"encoding": {"f": entry}});
            let items = json!({"itemEncoding": entry});
            let nested = json!({"encoding": {"f": {"contentType": MIXED, "itemEncoding": entry}}});
            for (place, content, value) in [
                (FORM, &named, json!({"f": "YWI="})),
                (FORM, &named, json!({"f": ["YWI="]})),
                (MIXED, &items, json!(["YWI="])),
                (FORM, &items, json!([{"f": "YWI="}])),
                (FORM, &nested, json!({"f": [["YWI="]]})),
            ] {
                let sent = text(place, content, &value).await;
                let label = format!("{place} {content} {value}: {sent:?}");
                assert_eq!(sent.is_some(), encoded, "{label}");
                let own = "Transfer-Encoding: base64\r\n\r\nYWI=\r\n";
                assert!(sent.is_none_or(|sent| sent.contains(own)), "{label}");
            }
            for place in [URL, QUERY] {
                assert!(send(place, &named, &json!({"f": "YWI="})).await.is_err());
            }
            // Nor has a field of a nested URL-encoded form a header.
            let nested = json!({"encoding": {"f": {"contentType": URL, "encoding": {"g": entry}}}});
            assert_eq!(
                text(FORM, &nested, &json!({"f": {"g": "YWI="}})).await,
                None
            );
        }
    }
    // An identity coding takes Base64 and sends its octets.
    let header = json!({"content-transfer-encoding": {"schema": {"const": "8bit"}}});
    let named = json!({"encoding": {"f": {"contentType": LINES, "headers": header}}});
    let sent = text(FORM, &named, &json!({"f": "YWI="})).await.unwrap();
    assert!(sent.contains("application/jsonl\r\n\r\nab\r\n"), "{sent}");
}

/// Reading a name costs work by its length and the size of the pattern, before the client has
/// counted a part. A name that every string of a list has is read once.
#[tokio::test]
async fn reading_a_name_against_a_pattern_is_work() {
    let sent = async |length: usize, strings: usize, work: Option<usize>| {
        let name = "a".repeat(length);
        let content = json!({
            "schema": {"patternProperties": {"^(a?){2000}": list(coded())}},
            "encoding": {name.as_str(): {"contentType": LINES}}
        });
        let mut options = Options::default();
        if let Some(work) = work {
            options.limits.schema_fact_work = work;
        }
        let seen = Seen::default();
        let provider = OpenApi::new(options)
            .unwrap()
            .with_transport(wire::host(seen.clone()));
        let source = sdk::source_data(&api("3.2.0", FORM, &content), None);
        let data = json!({"path": "/x", "method": "post"});
        let request = sdk::request(KIND_32, &source, &data, None);
        let input = json!({"body": {name.as_str(): vec!["YWI="; strings]}});
        let (_, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
        let why = why.map(|why| why.to_string().replace(&name, "NAME"));
        (why, seen.borrow().len())
    };
    assert_eq!(sent(1, 1, Some(100_000)).await, (None, 1));
    assert_eq!(sent(1, 1024, Some(100_000)).await, (None, 1));
    let (why, sent) = sent(4000, 1, Some(100_000)).await;
    let why = why.unwrap();
    assert!(
        why.contains("which coding") && why.contains("limits.schema_fact_work"),
        "{why}"
    );
    assert_eq!(sent, 0);
}

/// The client says which patterns it does not read.
#[tokio::test]
async fn a_pattern_that_cannot_be_read_is_refused_as_what_it_is() {
    for (pattern, class) in [
        ("(?=f)f", RefusalClass::NotSupported),
        ("(", RefusalClass::CannotBeSent),
    ] {
        let form = json!({
            "schema": {"patternProperties": {pattern: coded()}},
            "encoding": {"f": {"contentType": LINES}}
        });
        for place in [FORM, URL, QUERY] {
            let (found, why) = send(place, &form, &json!({"f": "YWI="})).await.unwrap_err();
            assert_eq!(found, class, "{place} {why}");
            assert!(why.contains("pattern"), "{place} {why}");
        }
    }
}

/// A pull leaves out a field of a sequence type unless a string for it is encoded text.
#[tokio::test]
async fn a_pull_offers_a_sequence_field_whose_string_is_encoded() {
    let header = json!({"content-transfer-encoding": {"schema": {"const": "base64"}}});
    let first = json!({"type": "array", "prefixItems": [coded()]});
    let ambiguous = json!({"anyOf": [coded(), {"maxLength": 9}]});
    for (schema, headers, offered) in [
        (json!({"type": "string"}), json!({}), [false, false]),
        (json!({"type": "string"}), header, [true, false]),
        (first, json!({}), [true, true]),
        (to("Coded"), json!({}), [true, true]),
        (ambiguous, json!({}), [false, false]),
    ] {
        for (place, offered) in [FORM, URL].into_iter().zip(offered) {
            let content = json!({
                "schema": object(json!({"f": schema, "b": {"type": ["string", "null"]}})),
                "encoding": {"f": {"contentType": LINES, "headers": headers}}
            });
            let data = sdk::source_data(&api("3.2.0", place, &content), None);
            let pulled = sdk::pulled(&OpenApi::default(), KIND_32, &data).await;
            let pulled = sdk::result_json(&pulled);
            let input = &pulled["additions"]["operations"]["send"]["input"];
            let label = format!("{place} {schema} {headers}: {pulled}");
            assert!(input.to_string().contains("\"b\""), "{label}");
            assert_eq!(input.to_string().contains("\"f\""), offered, "{label}");
        }
    }
}

/// An operation `send` whose form field `f` takes more reading than the limits allow, and `other`,
/// which has no form.
fn costly(place: &str, required: bool) -> Value {
    let patterns = (0..600).map(|n| (format!("^x-{n}$"), json!({"type": "string"})));
    let mut schema = object(json!({"f": coded(), "b": {"type": "string"}}));
    schema["patternProperties"] = Value::Object(patterns.collect());
    if required {
        schema["required"] = json!(["f"]);
    }
    let content = json!({"schema": schema, "encoding": {"f": {"contentType": LINES}}});
    let mut api = api("3.2.0", place, &content);
    api["paths"]["/x"]["post"]["requestBody"]["required"] = json!(true);
    api["paths"]["/y"] = json!({"get": {
        "operationId": "other", "responses": {"204": {"description": "Empty"}}
    }});
    api
}

/// A field that takes too much reading is left out by the name of the limit, and nothing else is.
#[tokio::test]
async fn a_pull_leaves_out_only_the_field_that_takes_too_much_reading() {
    for (place, required) in [(FORM, false), (URL, false), (FORM, true), (URL, true)] {
        let data = sdk::source_data(&costly(place, required), None);
        let pulled = sdk::pulled(&OpenApi::default(), KIND_32, &data).await;
        let operations = sdk::added_operations(&pulled);
        let report = sdk::result_json(&pulled)["report"].to_string();
        let label = format!("{place} {required}: {report}");
        assert!(operations.contains_key("other"), "{label}");
        assert_eq!(operations.contains_key("send"), !required, "{label}");
        assert!(report.contains("raise limits.schema_fact_work"), "{label}");
        if !required {
            let input = operations["send"]["input"].to_string();
            assert!(input.contains("\"b\""), "{label} {input}");
            assert!(!input.contains("\"f\""), "{label} {input}");
            assert!(report.contains("form-member-not-sendable"), "{label}");
            assert!(!report.contains("part-transfer-encoding"), "{label}");
        }
    }
}

/// Only a call that gives the field is refused, since its coding is not known.
#[tokio::test]
async fn a_call_without_the_field_that_takes_too_much_reading_is_sent() {
    for place in [FORM, URL] {
        let mut api = costly(place, false);
        api["paths"]["/x"]["post"]["requestBody"]["content"]["application/json"] = json!({});
        let source = sdk::source_data(&api, None);
        let call = async |data: Value, input: &Value| {
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let request = sdk::request(KIND_32, &source, &data, None);
            let (_, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
            (why.map(|why| why.to_string()), seen.borrow_mut().pop())
        };
        let to = |media: &str| json!({"path": "/x", "method": "post", "media": media});
        let input = json!({"body": {"f": "YWI="}});
        let (why, sent) = call(to("application/json"), &input).await;
        let sent = sent.unwrap_or_else(|| panic!("{place} {why:?}"));
        assert_eq!(sent.body.as_deref(), Some(r#"{"f":"YWI="}"#));
        let (why, sent) = call(json!({"path": "/y", "method": "get"}), &json!({})).await;
        assert!(sent.is_some(), "{place} {why:?}");
        let (why, sent) = call(to(place), &input).await;
        assert!(sent.is_none(), "{place} {sent:?}");
        let why = why.unwrap();
        assert!(why.contains("which coding"), "{place} {why}");
        assert!(why.contains("limits.schema_fact_work"), "{place} {why}");
    }
}

/// 3.0 reads no `anyOf` for a coding or a type (OA30-017), so a contradiction there refuses no part.
#[tokio::test]
async fn a_3_0_part_is_sent_whatever_type_an_entry_beside_it_states() {
    let schema = json!({"type": "string", "format": "byte", "anyOf": [{"type": "integer"}]});
    let value = json!({"f": "YWI="});
    for declared in [None, Some("text/plain")] {
        let mut content = json!({"schema": object(json!({"f": schema}))});
        if let Some(media) = declared {
            content["encoding"] = json!({"f": {"contentType": media}});
        }
        let sent = send_as(KIND_30, "3.0.4", FORM, &content, &value).await;
        let part = format!(
            "Content-Type: {}\r\nContent-Transfer-Encoding: base64\r\n\r\nYWI=\r\n",
            declared.unwrap_or("application/octet-stream")
        );
        let sent = sent.unwrap().body.unwrap();
        assert!(sent.contains(&part), "{sent}");
    }
    // In 3.1 a schema that admits no type makes the body unusable (OA31-079).
    let schema = json!({
        "type": "string", "contentEncoding": "base64", "anyOf": [{"type": "integer"}]
    });
    let content = json!({"schema": object(json!({"f": schema}))});
    let (class, why) = (send_as(KIND_31, "3.1.2", FORM, &content, &value).await).unwrap_err();
    assert_eq!(class, RefusalClass::Unusable, "{why}");
    assert!(why.contains("OA31-079"), "{why}");
}

/// An `anyOf` or `oneOf` with an entry that states no type gives neither coding nor items
/// (OA32-020), so what its entries contradict refuses no field.
#[tokio::test]
async fn what_an_ambiguous_alternative_contradicts_refuses_no_field() {
    let base64url = json!({"contentEncoding": "base64url"});
    let none = json!({"type": "object", "allOf": [{"type": "string"}]});
    let beside = json!({
        "type": "string", "contentEncoding": "base64", "anyOf": [base64url, {"type": "string"}]
    });
    let own = "application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\nYWI=\r\n";
    let octets = "application/octet-stream\r\n\r\nab\r\n";
    let text = "text/plain\r\n\r\nYWI=\r\n";
    let one = json!("YWI=");
    for (schema, value, part) in [
        (beside.clone(), one.clone(), own),
        (list(beside), json!(["YWI="]), own),
        (json!({"anyOf": [coded(), base64url]}), one.clone(), octets),
        (
            json!({"type": "string", "oneOf": [coded(), base64url]}),
            one,
            text,
        ),
        (
            json!({"anyOf": [list(none), {"maxItems": 3}]}),
            json!(["YWI="]),
            text,
        ),
    ] {
        let content = json!({"schema": object(json!({"f": schema}))});
        for (place, written) in [(FORM, part), (URL, "f=YWI%3D")] {
            let sent = send(place, &content, &json!({"f": value})).await;
            let sent = sent.unwrap_or_else(|why| panic!("{place} {schema}: {why:?}"));
            let body = sent.body.unwrap();
            assert!(body.contains(written), "{place} {schema}: {body}");
        }
    }
    // Where each entry states a type, two codings still leave none.
    let url = json!({"type": "string", "contentEncoding": "base64url"});
    let content = json!({"schema": object(json!({"f": {"anyOf": [coded(), url]}}))});
    for place in [FORM, URL] {
        let sent = send(place, &content, &json!({"f": "YWI="})).await;
        assert!(sent.is_err(), "{place}: {sent:?}");
    }
}

/// A 3.2 field whose schema is `itself`, declared in `components`, for a body of type `place`.
fn recursive(place: &str, itself: &Value) -> Value {
    let content = json!({"schema": object(json!({"f": to("Self"), "b": {"type": "string"}}))});
    let mut api = api("3.2.0", place, &content);
    api["components"]["schemas"]["Self"] = itself.clone();
    api["paths"]["/other"] = json!({"get": {
        "operationId": "other", "responses": {"204": {"description": "Empty"}}
    }});
    api
}

/// Whether an `anyOf` with an entry that only refers back to it is ambiguous is not settled
/// (OA32-020), so such a field is refused. A cycle that no entry closes is sent.
#[tokio::test]
async fn a_field_whose_alternatives_refer_back_to_it_is_refused() {
    let text = json!({"type": "string"});
    let back = to("Self");
    let mut beside = back.clone();
    beside["maxLength"] = json!(9);
    let sent = "Content-Type: text/plain\r\n\r\na\r\n";
    let own = "Content-Transfer-Encoding: base64\r\n\r\nYWI=\r\n";
    let nested = json!({"type": "object", "additionalProperties": back});
    for (itself, value, part) in [
        (json!({"anyOf": [back, coded()]}), json!("YWI="), None),
        (json!({"anyOf": [back, text]}), json!("YWI="), None),
        (json!({"oneOf": [text, back]}), json!("YWI="), None),
        (json!({"anyOf": [beside, coded()]}), json!("YWI="), None),
        (
            json!({"anyOf": [{"allOf": [back]}, text]}),
            json!("a"),
            None,
        ),
        (
            json!({"anyOf": [{"anyOf": [back]}, text]}),
            json!("a"),
            None,
        ),
        // Another entry makes the keyword ambiguous either way.
        (
            json!({"type": "string", "anyOf": [back, {"maxLength": 9}]}),
            json!("a"),
            Some(sent),
        ),
        (json!({"allOf": [back, coded()]}), json!("YWI="), Some(own)),
        (
            json!({"anyOf": [text, list(back)]}),
            json!(["a"]),
            Some(sent),
        ),
        (json!({"anyOf": [text, nested]}), json!("a"), Some(sent)),
    ] {
        for place in [FORM, URL] {
            let case = format!("{place} {itself}");
            let source = sdk::source_data(&recursive(place, &itself), None);
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let data = json!({"path": "/x", "method": "post"});
            let request = sdk::request(KIND_32, &source, &data, None);
            let input = json!({"body": {"f": value}}).to_string();
            let (_, why) = sdk::diagnosed(&provider, request, &[&input]).await;
            let body = seen.borrow_mut().pop().map(|sent| sent.body.unwrap());
            let Some(part) = part else {
                assert!(body.is_none(), "{case}: {body:?}");
                let refusal = sdk::openapi(why.as_ref().unwrap()).refusal().unwrap();
                assert_eq!(refusal.class(), Some(RefusalClass::NotSupported), "{case}");
                continue;
            };
            let body = body.unwrap_or_else(|| panic!("{case}: {why:?}"));
            let part = if place == URL { "f=" } else { part };
            assert!(body.contains(part), "{case}: {body}");
        }
    }
}

/// Such a field ends no pull: the operations beside it are offered, and the report names it.
#[tokio::test]
async fn a_pull_goes_on_beside_a_field_whose_alternatives_refer_back_to_it() {
    for entry in [coded(), json!({"type": "string"})] {
        for place in [FORM, URL] {
            let api = recursive(place, &json!({"anyOf": [to("Self"), entry]}));
            let data = sdk::source_data(&api, None);
            let pulled = sdk::pulled(&OpenApi::default(), KIND_32, &data).await;
            let operations = sdk::added_operations(&pulled);
            let report = sdk::result_json(&pulled)["report"].to_string();
            assert!(operations.contains_key("other"), "{place}: {report}");
            assert!(operations.contains_key("send"), "{place}: {report}");
            assert!(
                report.contains("request-body-not-sendable"),
                "{place}: {report}"
            );
        }
    }
}
