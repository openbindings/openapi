//! Swagger 2.0 arrays in a path, query or header under each `collectionFormat`. A recording
//! host shows the exact target and field each call reaches, and that a refusal sends nothing.
//! A pull offers the operation with its arrays, and the pulled binding sends them.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_invocation::BindingRequest;
use openbindings_openapi::{KIND_20, KIND_31, OpenApi, Preflight};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire};

const ORIGIN: &str = "https://legacy.example";
const UNSENDABLE: &str = "parameter-value-unsendable";
const EMPTY_SEGMENT: &str = "path-segment-empty";

/// One GET at `path` with `parameters`.
fn api(path: &str, parameters: Value) -> Value {
    json!({
        "swagger": "2.0",
        "info": {"title": "Lists", "version": "1"},
        "host": "legacy.example",
        "schemes": ["https"],
        "paths": {path: {"get": {
            "operationId": "listItems",
            "parameters": parameters,
            "responses": {"204": {"description": "empty"}}
        }}}
    })
}

/// The Paths key of [`single`] for `location`.
fn path(location: &str) -> &'static str {
    if location == "path" {
        "/items/{v}"
    } else {
        "/items"
    }
}

/// An operation declaring the array `v` of strings at `location` under `format`, or the
/// default for `None`, with the members of `keys` added or replaced.
fn single(location: &str, format: Option<&str>, keys: &Value) -> Value {
    let mut parameter = json!({"in": location, "name": "v", "type": "array",
        "items": {"type": "string"}});
    if location == "path" {
        parameter["required"] = json!(true);
    }
    if let Some(format) = format {
        parameter["collectionFormat"] = json!(format);
    }
    for (key, value) in keys.as_object().unwrap() {
        parameter[key.as_str()] = value.clone();
    }
    api(path(location), json!([parameter]))
}

/// Send the JSON text `input` through an authored binding: the refusal's code and message,
/// if any, and every request the host saw.
async fn send(api: &Value, path: &str, input: &str) -> (Option<(String, String)>, Vec<Wire>) {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let kind = if api.get("swagger").is_some() {
        KIND_20
    } else {
        KIND_31
    };
    let binding = json!({"path": path, "method": "get"});
    let request = sdk::request(kind, &sdk::source_data(api, None), &binding, None);
    let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
    let refusal = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal())
        .map(|r| {
            (
                r.code().to_owned(),
                r.message().unwrap_or_default().to_owned(),
            )
        });
    let shown = why.map(|why| why.to_string()).unwrap_or_default();
    assert_eq!(result.is_err(), refusal.is_some(), "{input}: {shown}");
    let sent = seen.borrow().clone();
    (refusal, sent)
}

/// What the one request sent carried for `v`: its field in a header, and otherwise the
/// target after the origin.
fn observed(location: &str, sent: &[Wire]) -> Option<String> {
    let [wire] = sent else { return None };
    let target = wire.target.strip_prefix(ORIGIN)?;
    if location == "header" {
        assert_eq!(target, "/items");
        return wire.header("v").map(str::to_owned);
    }
    Some(target.to_owned())
}

/// Call [`single`] with the JSON text `value`, and add a failure unless `Ok` holds what is
/// observed, or `Err` the code and a part of the message refusing it before any request.
async fn check(
    (location, format, keys): (&str, Option<&str>, Value),
    value: &str,
    expected: Result<&str, (&str, &str)>,
    failures: &mut Vec<String>,
) {
    let api = single(location, format, &keys);
    let input = format!(r#"{{"{location}":{{"v":{value}}}}}"#);
    let (refusal, sent) = send(&api, path(location), &input).await;
    let met = match (expected, &refusal) {
        (Ok(expected), None) => observed(location, &sent).as_deref() == Some(expected),
        (Err((code, part)), Some((found, message))) => {
            found == code && message.contains(part) && sent.is_empty()
        }
        _ => false,
    };
    if !met {
        failures.push(format!(
            "{location} {format:?} {keys} {value}: expected {expected:?}, refusal {refusal:?}, sent {sent:?}"
        ));
    }
}

#[tokio::test]
async fn each_format_joins_items_encoded_once() {
    let mut failures = Vec::new();
    for (location, format, value, expected) in [
        ("path", None, r#"["a","b"]"#, "/items/a,b"),
        ("path", Some("csv"), r#"["a","b"]"#, "/items/a,b"),
        ("path", Some("ssv"), r#"["a","b"]"#, "/items/a%20b"),
        ("path", Some("tsv"), r#"["a","b"]"#, "/items/a%09b"),
        ("path", Some("pipes"), r#"["a","b"]"#, "/items/a%7Cb"),
        (
            "path",
            None,
            r#"["a/b","é","%2F"]"#,
            "/items/a%2Fb,%C3%A9,%252F",
        ),
        // Two items make no dot segment.
        ("path", None, r#"[".","."]"#, "/items/.,."),
        ("query", None, r#"["a","b"]"#, "/items?v=a,b"),
        ("query", Some("csv"), r#"["a","b"]"#, "/items?v=a,b"),
        ("query", Some("ssv"), r#"["a","b"]"#, "/items?v=a%20b"),
        ("query", Some("tsv"), r#"["a","b"]"#, "/items?v=a%09b"),
        ("query", Some("pipes"), r#"["a","b"]"#, "/items?v=a%7Cb"),
        ("query", Some("multi"), r#"["a","b"]"#, "/items?v=a&v=b"),
        // Every other format's character is data, and nothing is encoded twice.
        (
            "query",
            None,
            r#"["a b\t|","&=%20"]"#,
            "/items?v=a%20b%09%7C,%26%3D%2520",
        ),
        ("query", Some("ssv"), r#"["a,b","c"]"#, "/items?v=a%2Cb%20c"),
        (
            "query",
            Some("multi"),
            r#"["a,b|c d"]"#,
            "/items?v=a%2Cb%7Cc%20d",
        ),
        // Joined empty items keep their places, and the pair is not empty.
        ("query", None, r#"["","x"]"#, "/items?v=,x"),
        ("query", Some("pipes"), r#"["x","",""]"#, "/items?v=x%7C%7C"),
        // Numbers keep their exact value, and no schema is evaluated.
        (
            "query",
            None,
            "[9007199254740993,1.5,-7,true]",
            "/items?v=9007199254740993,1.5,-7,true",
        ),
        (
            "path",
            Some("pipes"),
            "[12345678901234567890123,false]",
            "/items/12345678901234567890123%7Cfalse",
        ),
        // A header carries its items and delimiters as they are.
        ("header", None, r#"["a","b"]"#, "a,b"),
        ("header", Some("ssv"), r#"["a","b"]"#, "a b"),
        ("header", Some("tsv"), r#"["a","b"]"#, "a\tb"),
        ("header", Some("pipes"), r#"["a,b=%20","c"]"#, "a,b=%20|c"),
        (
            "header",
            None,
            r#"["a","",9007199254740993]"#,
            "a,,9007199254740993",
        ),
    ] {
        check(
            (location, format, json!({})),
            value,
            Ok(expected),
            &mut failures,
        )
        .await;
    }
    // An optional array left out stays out.
    for location in ["query", "header"] {
        let (refusal, sent) = send(&single(location, None, &json!({})), "/items", "{}").await;
        assert_eq!(refusal, None);
        assert_eq!(sent[0].target, "https://legacy.example/items");
        assert_eq!(sent[0].header("v"), None);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A string, number or boolean for an array parameter is one item, whatever the declared
/// `type`, and meets the rules of one (OA20-023 to OA20-025).
#[tokio::test]
async fn one_value_for_an_array_parameter_is_one_item() {
    let mut failures = Vec::new();
    for (location, format, value, expected) in [
        ("query", None, r#""a b""#, Ok("/items?v=a%20b")),
        ("query", Some("multi"), r#""a""#, Ok("/items?v=a")),
        ("query", Some("pipes"), "1.50", Ok("/items?v=1.5")),
        ("path", None, "true", Ok("/items/true")),
        ("header", Some("ssv"), r#""a,b""#, Ok("a,b")),
        ("query", None, r#""a,b""#, Err((UNSENDABLE, "a comma"))),
        ("path", None, r#""""#, Err((EMPTY_SEGMENT, ""))),
        ("path", None, r#""..""#, Err(("path-dot-segment", ""))),
        (
            "query",
            None,
            r#""""#,
            Err((UNSENDABLE, "allowEmptyValue: true")),
        ),
        (
            "query",
            Some("multi"),
            r#""""#,
            Err((UNSENDABLE, "allowEmptyValue: true")),
        ),
    ] {
        check(
            (location, format, json!({})),
            value,
            expected,
            &mut failures,
        )
        .await;
    }
    let open = json!({"allowEmptyValue": true});
    for format in [None, Some("multi")] {
        let expected = Ok("/items?v=");
        check(
            ("query", format, open.clone()),
            r#""""#,
            expected,
            &mut failures,
        )
        .await;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn an_item_holding_the_delimiter_is_never_sent() {
    let mut failures = Vec::new();
    for location in ["path", "query", "header"] {
        for (format, first, sole, held) in [
            (None, r#"["a,b","c"]"#, r#"["a,b"]"#, "a comma"),
            (Some("csv"), r#"["a,b","c"]"#, r#"[","]"#, "a comma"),
            (Some("ssv"), r#"["a b","c"]"#, r#"["a b"]"#, "a space"),
            (Some("tsv"), r#"["a\tb","c"]"#, r#"["a\tb"]"#, "a tab"),
            (Some("pipes"), r#"["a|b","c"]"#, r#"["a|b"]"#, "a pipe"),
        ] {
            for value in [first, sole] {
                let expected = Err((UNSENDABLE, held));
                check(
                    (location, format, json!({})),
                    value,
                    expected,
                    &mut failures,
                )
                .await;
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn an_empty_array_is_one_empty_value_except_under_multi() {
    let open = || json!({"allowEmptyValue": true});
    let mut failures = Vec::new();
    for format in [None, Some("ssv"), Some("tsv"), Some("pipes"), Some("multi")] {
        for value in ["[]", r#"[""]"#] {
            if (format, value) == (Some("multi"), "[]") {
                // No pair would tell it from an absent parameter, permitted or not (OA20-024).
                for keys in [open(), json!({})] {
                    let expected = Err((UNSENDABLE, "cannot tell from an absent parameter"));
                    check(("query", format, keys), value, expected, &mut failures).await;
                }
                continue;
            }
            check(
                ("query", format, open()),
                value,
                Ok("/items?v="),
                &mut failures,
            )
            .await;
            for keys in [json!({}), json!({"allowEmptyValue": false})] {
                let expected = Err((UNSENDABLE, "allowEmptyValue: true"));
                check(("query", format, keys), value, expected, &mut failures).await;
            }
        }
        if format != Some("multi") {
            for value in ["[]", r#"[""]"#] {
                // allowEmptyValue applies to neither a header nor a path.
                check(("header", format, json!({})), value, Ok(""), &mut failures).await;
                let expected = Err((EMPTY_SEGMENT, ""));
                check(("path", format, open()), value, expected, &mut failures).await;
            }
        }
    }
    // A required query array given [] is supplied, not absent.
    let required = json!({"allowEmptyValue": true, "required": true});
    check(
        ("query", None, required),
        "[]",
        Ok("/items?v="),
        &mut failures,
    )
    .await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn a_value_no_format_writes_is_refused() {
    let mut failures = Vec::new();
    for location in ["path", "query", "header"] {
        for value in [
            "null",
            "{}",
            "[null]",
            r#"["a",null]"#,
            r#"[["a"]]"#,
            "[{}]",
        ] {
            let expected = Err((UNSENDABLE, "needs an array of string"));
            check((location, None, json!({})), value, expected, &mut failures).await;
        }
    }
    for (location, format, value, code) in [
        ("path", None, r#"["."]"#, "path-dot-segment"),
        ("path", None, r#"[".."]"#, "path-dot-segment"),
        // The joined items are no field value.
        ("header", Some("ssv"), r#"["a",""]"#, UNSENDABLE),
        ("header", None, r#"[" a"]"#, UNSENDABLE),
        ("header", Some("pipes"), r#"["a\r\nb"]"#, UNSENDABLE),
    ] {
        let expected = Err((code, ""));
        check(
            (location, format, json!({})),
            value,
            expected,
            &mut failures,
        )
        .await;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn openapi_3_keys_change_no_joined_array() {
    let mut failures = Vec::new();
    for keys in [
        json!({"style": "deepObject", "explode": true}),
        json!({"allowReserved": true}),
        json!({"content": {"application/json": {}}}),
    ] {
        for (location, expected) in [
            ("path", "/items/a%26b,c"),
            ("query", "/items?v=a%26b,c"),
            ("header", "a&b,c"),
        ] {
            let case = (location, None, keys.clone());
            check(case, r#"["a&b","c"]"#, Ok(expected), &mut failures).await;
        }
        let expected = Err((EMPTY_SEGMENT, ""));
        check(("path", None, keys), "[]", expected, &mut failures).await;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn an_openapi_31_array_still_omits_an_empty_one() {
    let api = json!({
        "openapi": "3.1.0",
        "info": {"title": "Lists", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "paths": {"/items": {"get": {
            "parameters": [{"in": "query", "name": "v", "explode": false,
                "schema": {"type": "array", "items": {"type": "string"}}}],
            "responses": {"204": {"description": "empty"}}
        }}}
    });
    for (value, expected) in [
        (r#"["a,b","c"]"#, "/items?v=a%2Cb,c"),
        ("[]", "/items"),
        ("null", "/items"),
    ] {
        let input = format!(r#"{{"query":{{"v":{value}}}}}"#);
        let (refusal, sent) = send(&api, "/items", &input).await;
        assert_eq!(refusal, None, "{value}");
        assert_eq!(observed("query", &sent).as_deref(), Some(expected));
    }
}

#[tokio::test]
async fn a_constant_array_meets_the_same_rules_before_any_input() {
    let request = |keys: Value, constant: Value| {
        let binding = json!({"path": "/items", "method": "get",
            "input": {"query": {"v": {"const": constant}}}});
        let data = sdk::source_data(&single("query", None, &keys), None);
        sdk::request(KIND_20, &data, &binding, None)
    };
    let open = json!({"allowEmptyValue": true});
    for (keys, constant, held) in [
        (json!({}), json!(["a,b"]), "a comma"),
        (json!({}), json!([]), "allowEmptyValue: true"),
        (open.clone(), json!(null), "needs an array of string"),
    ] {
        let request = request(keys, constant.clone());
        let Ok(Preflight::Refused(why)) = sdk::checked_preflight(&OpenApi::default(), &request)
        else {
            panic!("{constant} must be refused before input");
        };
        assert_eq!(why.code(), UNSENDABLE, "{why}");
        assert!(why.message().unwrap_or_default().contains(held), "{why}");
        let found = (why.remedy().kind(), why.remedy().target());
        assert_eq!(found, ("bindingData", "/input/query/v/const"), "{why}");
    }
    for (constant, expected) in [
        (json!([]), "/items?v="),
        (json!(["a", "b"]), "/items?v=a,b"),
    ] {
        let request = request(open.clone(), constant);
        let preflight = sdk::checked_preflight(&OpenApi::default(), &request);
        assert!(matches!(preflight, Ok(Preflight::Ready)));
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let (result, _) = sdk::diagnosed(&provider, request, &["{}"]).await;
        assert!(result.is_ok());
        assert_eq!(observed("query", &seen.borrow()).as_deref(), Some(expected));
    }
}

/// An array whose text is empty names another resource, at whatever depth it holds nothing
/// (OA31-068), and so does a constant of the binding.
#[tokio::test]
async fn an_array_without_text_is_no_path_segment_at_any_depth() {
    let deep = json!({"items": {"type": "array", "collectionFormat": "pipes",
        "items": {"type": "array", "items": {"type": "string"}}}});
    let empty = Err((EMPTY_SEGMENT, "expands to an empty segment"));
    let mut failures = Vec::new();
    for (keys, value, expected) in [
        (json!({}), "[]", empty),
        (json!({}), r#"[""]"#, empty),
        (nested(None), "[]", empty),
        (nested(None), "[[]]", empty),
        (nested(None), r#"[[""]]"#, empty),
        (nested(Some("pipes")), r#"[""]"#, empty),
        (deep.clone(), "[[[]]]", empty),
        (deep, r#"[[["a"],[]]]"#, Ok("/items/a%7C")),
        (nested(None), r#"[["a"],[]]"#, Ok("/items/a,")),
        (nested(None), "[[],[]]", Ok("/items/,")),
    ] {
        check(("path", None, keys), value, expected, &mut failures).await;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    for constant in [json!([[]]), json!([[""]])] {
        let binding = json!({"path": path("path"), "method": "get",
            "input": {"path": {"v": {"const": constant}}}});
        let data = sdk::source_data(&single("path", None, &nested(None)), None);
        let request = sdk::request(KIND_20, &data, &binding, None);
        let Ok(Preflight::Refused(why)) = sdk::checked_preflight(&OpenApi::default(), &request)
        else {
            panic!("{constant} must be refused before input");
        };
        assert_eq!(why.code(), EMPTY_SEGMENT, "{why}");
        assert_eq!(why.remedy().target(), "/input/path/v/const", "{why}");
    }
}

/// A parameter that is only a part of its segment expands to nothing just as well, in every
/// edition, and as a constant of the binding.
#[tokio::test]
async fn an_empty_part_of_a_path_segment_is_not_sent() {
    let text = json!({"type": "string"});
    let list = json!({"type": "array", "items": text});
    let lists = json!({"type": "array", "items": list});
    let empty =
        "The path parameter \"v\" expands to nothing, which names another resource (OA31-068).";
    for template in ["/a/p{v}/x", "/a/{v}.json", "/a/{v}{w}"] {
        for (declared, values, legacy) in [
            (&text, &[r#""""#][..], false),
            (&list, &["[]", r#"[""]"#], false),
            (&lists, &["[]", "[[]]", r#"[""]"#, r#"[[""]]"#], true),
        ] {
            let parameters = |schema: bool| {
                let own = |name: &str, declared: &Value| {
                    let mut own = json!({"in": "path", "name": name, "required": true});
                    if schema {
                        own["schema"] = declared.clone();
                    } else {
                        let members = declared.as_object().unwrap();
                        own.as_object_mut().unwrap().extend(members.clone());
                    }
                    own
                };
                let mut all = vec![own("v", declared)];
                if template.contains("{w}") {
                    all.push(own("w", &text));
                }
                json!(all)
            };
            let swagger = api(template, parameters(false));
            let mut modern = swagger.clone();
            modern.as_object_mut().unwrap().remove("swagger");
            modern["openapi"] = json!("3.1.2");
            modern["servers"] = json!([{"url": ORIGIN}]);
            modern["paths"][template]["get"]["parameters"] = parameters(true);
            for value in values {
                let other = if template.contains("{w}") {
                    r#","w":"b""#
                } else {
                    ""
                };
                let input = format!(r#"{{"path":{{"v":{value}{other}}}}}"#);
                let mut found = vec![send(&swagger, template, &input).await];
                // In 3.1 an empty array is no value, which a required parameter refuses.
                if !legacy && *value != "[]" {
                    found.push(send(&modern, template, &input).await);
                }
                for (refusal, sent) in found {
                    let (code, why) = refusal.expect("an empty value is refused");
                    assert_eq!(code, EMPTY_SEGMENT, "{template} {value} {why}");
                    assert!(why.starts_with(empty), "{template} {value} {why}");
                    assert!(sent.is_empty(), "{template} {value}");
                }
                if template.contains("{w}") {
                    continue;
                }
                let constant: Value = serde_json_compat::from_str(value).unwrap();
                let binding = json!({"path": template, "method": "get",
                    "input": {"path": {"v": {"const": constant}}}});
                let request =
                    sdk::request(KIND_20, &sdk::source_data(&swagger, None), &binding, None);
                let Ok(Preflight::Refused(why)) =
                    sdk::checked_preflight(&OpenApi::default(), &request)
                else {
                    panic!("{template} {value} must be refused before input");
                };
                assert_eq!(why.code(), EMPTY_SEGMENT, "{why}");
            }
            let some = match (legacy, declared == &text) {
                (true, _) => r#"[["a"],[]]"#,
                (_, true) => r#""a""#,
                _ => r#"["a",""]"#,
            };
            let input = format!(r#"{{"path":{{"v":{some},"w":"b"}}}}"#);
            let input = if template.contains("{w}") {
                input
            } else {
                input.replace(r#","w":"b""#, "")
            };
            let (refusal, sent) = send(&swagger, template, &input).await;
            assert!(refusal.is_none() && sent.len() == 1, "{template} {some}");
        }
    }
}

/// The format of items that are no arrays is never read, so a wrong one costs nothing.
#[tokio::test]
async fn multi_in_items_that_are_no_arrays_is_ignored() {
    let items = json!({"items": {"type": "string", "collectionFormat": "multi"}});
    let mut failures = Vec::new();
    for (location, format, value, expected) in [
        ("query", Some("multi"), r#"["a","b"]"#, "/items?v=a&v=b"),
        ("query", None, r#"["a","b"]"#, "/items?v=a,b"),
        ("path", None, r#"["a","b"]"#, "/items/a,b"),
        ("header", None, r#"["a","b"]"#, "a,b"),
    ] {
        let place = (location, format, items.clone());
        check(place, value, Ok(expected), &mut failures).await;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // An absent optional one costs nothing either.
    let (refusal, sent) = send(&single("query", Some("multi"), &items), "/items", "{}").await;
    assert_eq!(refusal, None);
    assert_eq!(observed("query", &sent).as_deref(), Some("/items"));
}

/// The `items` of an array of arrays of strings, joined by `format` inside.
fn nested(format: Option<&str>) -> Value {
    let mut items = json!({"type": "array", "items": {"type": "string"}});
    if let Some(format) = format {
        items["collectionFormat"] = json!(format);
    }
    json!({"items": items})
}

/// Each array is joined by the format of the declaration at its depth (OA20-022, OA20-023).
#[tokio::test]
async fn an_array_inside_an_array_is_joined_by_its_own_format() {
    let two = r#"[["a","b"],["c"]]"#;
    let mut failures = Vec::new();
    for (location, format, inner, value, expected) in [
        ("query", None, Some("pipes"), two, "/items?v=a%7Cb,c"),
        ("path", None, Some("pipes"), two, "/items/a%7Cb,c"),
        ("header", None, Some("pipes"), two, "a|b,c"),
        ("query", Some("pipes"), None, two, "/items?v=a,b%7Cc"),
        ("query", Some("multi"), None, two, "/items?v=a,b&v=c"),
        (
            "query",
            Some("multi"),
            Some("tsv"),
            two,
            "/items?v=a%09b&v=c",
        ),
        (
            "query",
            Some("multi"),
            Some("ssv"),
            r#"[["a","b"]]"#,
            "/items?v=a%20b",
        ),
        // A value that is no array is one item at any depth.
        (
            "query",
            None,
            Some("ssv"),
            r#"["é",[1.50,true]]"#,
            "/items?v=%C3%A9,1.5%20true",
        ),
        ("query", None, Some("ssv"), r#""a""#, "/items?v=a"),
        // An array of one item writes no separator, and an empty one is an empty item.
        ("query", None, None, r#"[["a"],["b"]]"#, "/items?v=a,b"),
        (
            "query",
            None,
            Some("pipes"),
            r#"[[],["a"],[""]]"#,
            "/items?v=,a,",
        ),
    ] {
        let place = (location, format, nested(inner));
        check(place, value, Ok(expected), &mut failures).await;
    }
    // Three deep, each by its own.
    let deep = json!({"items": {"type": "array", "collectionFormat": "pipes",
        "items": {"type": "array", "collectionFormat": "ssv", "items": {"type": "string"}}}});
    let value = r#"[[["a","b"],["c"]],[["d"]]]"#;
    let place = ("query", None, deep);
    check(place, value, Ok("/items?v=a%20b%7Cc,d"), &mut failures).await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// No item holds the separator of its own array or of one around it (OA20-025), and the rules
/// for empty values and for undeclared arrays hold at every depth.
#[tokio::test]
async fn an_array_inside_an_array_meets_the_rules_of_an_array() {
    let mut failures = Vec::new();
    for (format, inner, value, held) in [
        (
            None,
            Some("pipes"),
            r#"[["a,b"]]"#,
            "its item 0/0 holds a comma, which collectionFormat csv",
        ),
        (
            None,
            Some("pipes"),
            r#"["a",["b","c|d"]]"#,
            "its item 1/1 holds a pipe, which collectionFormat pipes",
        ),
        (None, None, r#"[["a","b"]]"#, "its item 0 holds a comma"),
        (
            Some("ssv"),
            Some("ssv"),
            r#"[["a"],["b","c"]]"#,
            "its item 1 holds a space",
        ),
        (
            None,
            Some("pipes"),
            "[[]]",
            "is an array whose text is empty",
        ),
        (
            None,
            Some("pipes"),
            r#"[[""]]"#,
            "is an array whose text is empty",
        ),
        (
            Some("multi"),
            Some("pipes"),
            r#"[["a"],[]]"#,
            "is an array whose text is empty",
        ),
        (
            None,
            Some("pipes"),
            "[[null]]",
            "an array inside it only where",
        ),
        (
            None,
            Some("pipes"),
            "[[{}]]",
            "an array inside it only where",
        ),
        (
            None,
            Some("pipes"),
            r#"[[["a"]]]"#,
            "an array inside it only where",
        ),
    ] {
        let expected = Err((UNSENDABLE, held));
        check(
            ("query", format, nested(inner)),
            value,
            expected,
            &mut failures,
        )
        .await;
    }
    let mut open = nested(Some("pipes"));
    open["allowEmptyValue"] = json!(true);
    check(
        ("query", None, open),
        "[[]]",
        Ok("/items?v="),
        &mut failures,
    )
    .await;
    // Items of no declared type are strings, numbers or booleans too.
    let place = ("query", None, json!({"items": {}}));
    check(place, r#"["a",1]"#, Ok("/items?v=a,1"), &mut failures).await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Items that are arrays are declared as a parameter's array is, but for `multi` (OA20-018).
#[tokio::test]
async fn malformed_items_of_an_inner_array_make_the_target_unusable() {
    let string = json!({"type": "string"});
    for (items, cause) in [
        (json!(null), "not an object"),
        (json!({"type": "array"}), "without items of their own"),
        (
            json!({"type": "array", "items": null}),
            "without items of their own",
        ),
        (
            json!({"type": "array", "items": {"type": "array"}}),
            "without items of their own",
        ),
        (
            json!({"type": "array", "items": string, "collectionFormat": "multi"}),
            "\"multi\"",
        ),
        (
            json!({"type": "array", "items": string, "collectionFormat": "x"}),
            "does not define",
        ),
        (
            json!({"type": "array", "items": string, "collectionFormat": 1}),
            "does not define",
        ),
        (
            json!({"type": "array", "items":
                {"type": "array", "items": string, "collectionFormat": "multi"}}),
            "\"multi\"",
        ),
    ] {
        for format in [None, Some("multi")] {
            let api = single("query", format, &json!({"items": items}));
            let (refusal, sent) = send(&api, "/items", "{}").await;
            let (code, message) = refusal.unwrap();
            assert_eq!(code, "parameter-declaration-unusable", "{items}");
            assert!(message.contains(cause), "{items}: {message}");
            assert!(sent.is_empty(), "{sent:?}");
        }
    }
}

#[tokio::test]
async fn a_pull_projects_an_array_inside_an_array() {
    for format in [None, Some("multi")] {
        let data = sdk::source_data(&single("query", format, &nested(Some("pipes"))), None);
        let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &data)
            .await
            .unwrap_or_else(|_| panic!("the pull completes"));
        let report = sdk::result_json(&pulled.result);
        assert!(sdk::omissions(&pulled.result).is_empty(), "{report}");
        let mut inner = json!({"type": "array", "items": {"type": "string"}});
        if format.is_some() {
            // Each item is a pair of its own, whose text cannot be empty.
            inner["minItems"] = json!(1);
        }
        let input = &report["additions"]["operations"]["listItems"]["input"];
        assert_eq!(
            input["properties"]["v"],
            json!({"type": "array", "items": inner, "minItems": 1}),
            "{report}"
        );
        let key = sdk::binding_for(&pulled.result, "/items", "get").unwrap();
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let request = BindingRequest::new(pulled.document.clone(), key);
        let (result, _) = sdk::diagnosed(&provider, request, &[r#"{"v":[["a","b"]]}"#]).await;
        assert!(result.is_ok());
        let sent = observed("query", &seen.borrow());
        assert_eq!(sent.as_deref(), Some("/items?v=a%7Cb"));
    }
}

#[tokio::test]
async fn a_pull_projects_each_array_and_its_binding_sends_it() {
    let array = |location: &str, name: &str, items: Value, keys: Value| {
        let mut parameter = json!({"in": location, "name": name, "type": "array", "items": items});
        for (key, value) in keys.as_object().unwrap() {
            parameter[key.as_str()] = value.clone();
        }
        parameter
    };
    let string = json!({"type": "string"});
    let parameters = json!([
        array("path", "ids", string.clone(), json!({"required": true})),
        array("query", "names", string.clone(), json!({})),
        array(
            "query",
            "open",
            string.clone(),
            json!({"allowEmptyValue": true})
        ),
        array(
            "query",
            "pages",
            json!({"type": "integer"}),
            json!({"collectionFormat": "pipes", "minItems": 2, "uniqueItems": true})
        ),
        array(
            "query",
            "tags",
            string.clone(),
            json!({"collectionFormat": "multi"})
        ),
        array(
            "header",
            "codes",
            json!({"type": "boolean"}),
            json!({"collectionFormat": "ssv"})
        ),
    ]);
    let data = sdk::source_data(&api("/items/{ids}", parameters), None);
    let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &data)
        .await
        .unwrap_or_else(|_| panic!("the pull completes"));
    let report = sdk::result_json(&pulled.result);
    assert!(sdk::omissions(&pulled.result).is_empty(), "{report}");
    let input = &report["additions"]["operations"]["listItems"]["input"];
    // A query array without permission takes minItems. Its items take minLength only under
    // multi, since a joined ["", "x"] is sent.
    assert_eq!(
        input["properties"],
        json!({
            "ids": {"type": "array", "items": string},
            "names": {"type": "array", "items": string, "minItems": 1},
            "open": {"type": "array", "items": string},
            "pages": {"type": "array", "items": {"type": "integer"}, "minItems": 2,
                "uniqueItems": true},
            "tags": {"type": "array", "items": {"type": "string", "minLength": 1}, "minItems": 1},
            "codes": {"type": "array", "items": {"type": "boolean"}}
        }),
        "{report}"
    );
    assert_eq!(input["required"], json!(["ids"]));
    let key = sdk::binding_for(&pulled.result, "/items/{ids}", "get").unwrap();
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let request = BindingRequest::new(pulled.document.clone(), key);
    let value = r#"{"ids":["a b","é"],"names":["","x"],"open":[],"pages":[1,20],"tags":["y","z"],"codes":[true,false]}"#;
    assert!(sdk::satisfies(&sdk::value(input), value));
    let (result, why) = sdk::diagnosed(&provider, request, &[value]).await;
    let why = why.map(|why| why.to_string());
    assert!(result.is_ok(), "{why:?}");
    let sent = seen.borrow();
    let [wire] = sent.as_slice() else {
        panic!("one request: {sent:?}")
    };
    let mut pairs: Vec<&str> = wire.target.split(['?', '&']).collect();
    pairs[1..].sort();
    assert_eq!(
        pairs,
        [
            "https://legacy.example/items/a%20b,%C3%A9",
            "names=,x",
            "open=",
            "pages=1%7C20",
            "tags=y",
            "tags=z"
        ]
    );
    assert_eq!(wire.header("codes"), Some("true false"));
}

/// The Docker Engine API's `GET /images/get` as Moby's `api/swagger.yaml` declares it at
/// 1.47, with long descriptions left out: `names` has no `collectionFormat`, so it is `csv`.
fn moby() -> Value {
    json!({
        "swagger": "2.0",
        "schemes": ["http", "https"],
        "produces": ["application/json", "text/plain"],
        "consumes": ["application/json", "text/plain"],
        "basePath": "/v1.47",
        "info": {"title": "Docker Engine API", "version": "1.47"},
        "paths": {"/images/get": {"get": {
            "summary": "Export several images",
            "operationId": "ImageGetAll",
            "produces": ["application/x-tar"],
            "responses": {
                "200": {"description": "no error",
                    "schema": {"type": "string", "format": "binary"}},
                "500": {"description": "server error",
                    "schema": {"$ref": "#/definitions/ErrorResponse"}}
            },
            "parameters": [{"name": "names", "in": "query",
                "description": "Image names to filter by",
                "type": "array", "items": {"type": "string"}}],
            "tags": ["Image"]
        }}},
        "definitions": {"ErrorResponse": {"type": "object", "required": ["message"],
            "properties": {"message": {"type": "string", "x-nullable": false}}}}
    })
}

#[tokio::test]
async fn moby_exports_several_images_end_to_end() {
    let data = sdk::source_data(&moby(), Some("https://engine.example/swagger.json"));
    let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &data)
        .await
        .unwrap_or_else(|_| panic!("the pull completes"));
    let report = sdk::result_json(&pulled.result);
    let key = sdk::binding_for(&pulled.result, "/images/get", "get")
        .unwrap_or_else(|| panic!("the GET is offered: {report}"));
    let seen = Seen::default();
    let answer = wire::host_reply(seen.clone(), 200, Some("application/x-tar"), b"tar\0\xff");
    let provider = OpenApi::default().with_transport(answer);
    let call = async |input: &str| {
        let request = BindingRequest::new(pulled.document.clone(), key.clone());
        let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
        (result, why.map(|why| why.to_string()))
    };
    for (input, expected) in [
        (
            r#"{"names":["ubuntu:latest","example/app:1.0"]}"#,
            "/images/get?names=ubuntu%3Alatest,example%2Fapp%3A1.0",
        ),
        ("{}", "/images/get"),
    ] {
        let (values, why) = call(input).await;
        // The archive's octets, as Base64.
        assert_eq!(
            values.expect("a value"),
            [r#""dGFyAP8=""#],
            "{input}: {why:?}"
        );
        let wire = seen.borrow_mut().pop().unwrap();
        assert_eq!(wire.method, "GET");
        assert_eq!(
            wire.target,
            format!("https://engine.example/v1.47{expected}")
        );
        assert_eq!(wire.body, None);
    }
    for input in [r#"{"names":["a,b"]}"#, r#"{"names":[]}"#] {
        let (values, why) = call(input).await;
        assert_eq!(
            values.unwrap_err().code(),
            "ERR_REFUSED",
            "{input}: {why:?}"
        );
        assert!(seen.borrow().is_empty(), "{input}");
    }
}
