//! G1: an OpenAPI 3.2 form refusal states no `arrayFormat` line that the field's declared shapes
//! forbid. It names the value instead. Applying OA31-059 to 3.2 is an assumption of these tests.
//!
//! `whole_query_advice.rs` covers which location a stated line names.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use dynamic_openapi_client::{ArrayFormat, Document, Limits};
use openbindings_openapi::{KIND_32, OpenApi, Refusal, RefusalClass};
use serde_json_compat::{Value, json};

const FORM: &str = "application/x-www-form-urlencoded";

/// Send `value` as the `deepObject` form member `v`, declared as `schema`, in the form at this
/// `arrayFormat` location. Gives the refusal if there was one, and what was sent.
async fn call(
    location: &str,
    schema: &Value,
    value: &Value,
    format: Option<&Value>,
) -> (Option<Refusal>, Vec<wire::Wire>) {
    let content = json!({(FORM): {
        "schema": {"type": "object", "properties": {"v": schema}},
        "encoding": {"v": {"style": "deepObject", "explode": true}}
    }});
    call_form(location, &content, &json!({"v": value}), format).await
}

/// [`call`] with the whole form declaration and the whole form given.
async fn call_form(
    location: &str,
    content: &Value,
    form: &Value,
    format: Option<&Value>,
) -> (Option<Refusal>, Vec<wire::Wire>) {
    let input = if location == "querystring" {
        json!({"querystring": {"filter": form}})
    } else {
        json!({"body": form})
    };
    call_input(location, content, &input, None, format).await
}

/// [`call_form`] with the whole input given, and the binding's `input` if it has one: an
/// expression or a member map.
async fn call_input(
    location: &str,
    content: &Value,
    input: &Value,
    mapping: Option<&Value>,
    format: Option<&Value>,
) -> (Option<Refusal>, Vec<wire::Wire>) {
    let mut operation = json!({"responses": {"204": {"description": "empty"}}});
    let method = if location == "querystring" {
        operation["parameters"] =
            json!([{"name": "filter", "in": "querystring", "content": content}]);
        "get"
    } else {
        operation["requestBody"] = json!({"content": content});
        "post"
    };
    let api = json!({
        "openapi": "3.2.1",
        "info": {"title": "Remedy", "version": "1"},
        "servers": [{"url": "https://example.test"}],
        "paths": {"/items": {(method): operation}}
    });
    let mut binding = json!({"path": "/items", "method": method});
    if let Some(format) = format {
        binding["arrayFormat"] = format.clone();
    }
    if let Some(mapping) = mapping {
        binding["input"] = mapping.clone();
    }
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let request = sdk::request(KIND_32, &sdk::source_data(&api, None), &binding, None);
    let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    let refusal = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal())
        .cloned();
    assert_eq!(result.is_err(), refusal.is_some(), "{result:?}");
    let sent = seen.borrow().clone();
    (refusal, sent)
}

/// `v` declares its only member a string, which `deepObject` writes without an entry, so the
/// declaration allows none. A nested object there cannot be written with or without one.
async fn names_the_value(location: &str, value_at: &str, target: &str, body: Option<&str>) {
    let schema = json!({"type": "object", "properties": {"a": {"type": "string"}}});
    let nested = json!({"a": {"b": "x"}});

    // Control: the line is unusable here, so stating it would send the caller to a dead end.
    let line = json!({(location): {"v": "brackets"}});
    let (refusal, sent) = call(location, &schema, &nested, Some(&line)).await;
    let refusal = refusal.expect("the entry is refused");
    assert!(sent.is_empty(), "{sent:?}");
    assert_eq!(refusal.code(), "array-format-unusable", "{refusal}");

    // Without it, the refusal names the value and no entry.
    let (refusal, sent) = call(location, &schema, &nested, None).await;
    let refusal = refusal.expect("the nested value is refused");
    assert!(sent.is_empty(), "{sent:?}");
    assert_eq!(refusal.code(), "body-unsendable", "{refusal}");
    assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
    assert_eq!(refusal.remedy().kind(), "input");
    assert_eq!(refusal.remedy().target(), value_at);
    let message = refusal.message().unwrap();
    assert!(!message.contains("arrayFormat"), "{message}");

    // A declared value in that place is sent by the same binding.
    let (refusal, sent) = call(location, &schema, &json!({"a": "x"}), None).await;
    assert!(refusal.is_none(), "{refusal:?}");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].target, target);
    assert_eq!(sent[0].body.as_deref(), body);
}

#[tokio::test]
async fn g1_a_body_form_names_the_value_where_no_entry_is_allowed() {
    let target = "https://example.test/items";
    names_the_value("body", "/body/v", target, Some("v%5Ba%5D=x")).await;
}

#[tokio::test]
async fn g1_a_whole_query_form_names_the_value_where_no_entry_is_allowed() {
    let target = "https://example.test/items?v%5Ba%5D=x";
    names_the_value("querystring", "/querystring/filter/v", target, None).await;
}

#[tokio::test]
async fn g1_control_an_open_body_field_is_still_told_its_line() {
    // Only the declaration differs, so withholding the line from every form would fail here.
    let nested = json!({"a": {"b": "x"}});
    let (refusal, sent) = call("body", &json!({"type": "object"}), &nested, None).await;
    let refusal = refusal.expect("the entry is missing");
    assert!(sent.is_empty(), "{sent:?}");
    assert_eq!(refusal.code(), "array-format-required", "{refusal}");
    assert_eq!(refusal.remedy().target(), "/arrayFormat/body/v");
}

/// A form of two `deepObject` members: `v`, declared as `schema`, and `second`, an object whose
/// own member `list` is a list of strings. The nested list is what needs an entry. A member that
/// is itself a list needs none in 3.2, where each of its items makes its own pair.
fn two_fields(second: &str, schema: &Value) -> Value {
    let style = json!({"style": "deepObject", "explode": true});
    let list = json!({"type": "array", "items": {"type": "string"}});
    let nested = json!({"type": "object", "properties": {"list": list}});
    json!({(FORM): {
        "schema": {"type": "object", "properties": {"v": schema, (second): nested}},
        "encoding": {"v": style, (second): style}
    }})
}

/// Observe on the client itself, without the adapter, that the declaration of `second` needs an
/// entry and allows `brackets`, and that `v` needs none and allows `brackets` only if `v_admits`.
fn assert_second_needs_an_entry(location: &str, second: &str, schema: &Value, v_admits: bool) {
    let content = two_fields(second, schema);
    let mut operation = json!({"responses": {"204": {"description": "empty"}}});
    let method = if location == "querystring" {
        operation["parameters"] =
            json!([{"name": "filter", "in": "querystring", "content": content}]);
        "get"
    } else {
        operation["requestBody"] = json!({"content": content});
        "post"
    };
    let api = json!({
        "openapi": "3.2.1",
        "info": {"title": "Remedy", "version": "1"},
        "servers": [{"url": "https://example.test"}],
        "paths": {"/items": {(method): operation}}
    });
    let document = Document::parse(api.to_string().as_bytes(), None, Limits::default()).unwrap();
    let operation = document.operations().next().unwrap();
    let inspect = |field: &str| {
        let formats = if location == "querystring" {
            operation.querystring_array_formats("filter", field)
        } else {
            operation
                .describe_form_field(FORM, field)
                .map(|described| described.array_formats)
        };
        formats.unwrap()
    };

    let needs = inspect(second);
    assert!(needs.required, "{location} {second}: {needs:?}");
    assert!(
        !needs.item_unrepresentable,
        "{location} {second}: {needs:?}"
    );
    let brackets = needs.formats.contains(&ArrayFormat::Brackets);
    assert!(brackets, "{location} {second}: {needs:?}");

    let v = inspect("v");
    assert!(!v.required, "{location} v: {v:?}");
    let brackets = v.formats.contains(&ArrayFormat::Brackets);
    assert_eq!(brackets, v_admits, "{location} v: {v:?}");
}

/// [`call`] with the second member of [`two_fields`], given a declared value.
async fn call_two(
    location: &str,
    second: &str,
    schema: &Value,
    value: &Value,
    format: Option<&Value>,
) -> (Option<Refusal>, Vec<wire::Wire>) {
    let content = two_fields(second, schema);
    let form = json!({"v": value, (second): {"list": ["red", "blue"]}});
    call_form(location, &content, &form, format).await
}

/// One request was sent, with exactly these form pairs at this location, in any field order.
fn assert_pairs(location: &str, sent: &[wire::Wire], mut expected: Vec<String>) {
    assert_eq!(sent.len(), 1, "{sent:?}");
    let base = "https://example.test/items";
    let form = if location == "querystring" {
        assert_eq!(sent[0].body, None);
        let (path, query) = sent[0].target.split_once('?').expect("a query");
        assert_eq!(path, base);
        query
    } else {
        assert_eq!(sent[0].target, base);
        sent[0].body.as_deref().expect("a body")
    };
    let mut pairs: Vec<_> = form.split('&').map(str::to_owned).collect();
    pairs.sort();
    expected.sort();
    assert_eq!(pairs, expected);
}

/// `v` allows no entry, and the binding already holds the one `second` needs. That need must not
/// hide that `v` allows none, whether `second` is named before `v` or after it.
async fn names_the_value_beside_a_held_entry(location: &str, value_at: &str) {
    let schema = json!({"type": "object", "properties": {"a": {"type": "string"}}});
    let nested = json!({"a": {"b": "x"}});
    let declared = json!({"a": "x"});
    for second in ["a", "z"] {
        let held = json!({(location): {(second): "brackets"}});
        assert_second_needs_an_entry(location, second, &schema, false);

        // Control: `second` needs its entry, even where every value is as declared.
        let (refusal, sent) = call_two(location, second, &schema, &declared, None).await;
        let refusal = refusal.expect("the entry of the second field is missing");
        assert!(sent.is_empty(), "{second}: {sent:?}");
        assert_eq!(refusal.code(), "array-format-unusable", "{refusal}");
        let entry = format!("/arrayFormat/{location}/{second}");
        assert_eq!(refusal.remedy().target(), entry);

        // Control: an entry for `v` is refused beside the held one, so stating it is no help.
        let both = json!({(location): {"v": "brackets", (second): "brackets"}});
        let (refusal, sent) = call_two(location, second, &schema, &nested, Some(&both)).await;
        let refusal = refusal.expect("the entry for v is refused");
        assert!(sent.is_empty(), "{second}: {sent:?}");
        assert_eq!(refusal.code(), "array-format-unusable", "{refusal}");
        let entry = format!("/arrayFormat/{location}/v");
        assert_eq!(refusal.remedy().target(), entry);

        // With only the held entry, the refusal names the value of `v` and no entry.
        let (refusal, sent) = call_two(location, second, &schema, &nested, Some(&held)).await;
        let refusal = refusal.expect("the nested value is refused");
        assert!(sent.is_empty(), "{second}: {sent:?}");
        assert_eq!(refusal.code(), "body-unsendable", "{refusal}");
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
        assert_eq!(refusal.remedy().kind(), "input");
        assert_eq!(refusal.remedy().target(), value_at);
        let message = refusal.message().unwrap();
        assert!(!message.contains("arrayFormat"), "{message}");
        assert!(message.contains(r#""v""#), "{message}");

        // Correcting the value named there is enough: the same binding sends both fields.
        let (refusal, sent) = call_two(location, second, &schema, &declared, Some(&held)).await;
        assert!(refusal.is_none(), "{second}: {refusal:?}");
        let expected = vec![
            "v%5Ba%5D=x".to_owned(),
            format!("{second}%5Blist%5D%5B%5D=red"),
            format!("{second}%5Blist%5D%5B%5D=blue"),
        ];
        assert_pairs(location, &sent, expected);
    }
}

#[tokio::test]
async fn f1_a_body_form_names_the_value_beside_a_field_whose_required_entry_is_held() {
    names_the_value_beside_a_held_entry("body", "/body/v").await;
}

#[tokio::test]
async fn f1_a_whole_query_form_names_the_value_beside_a_field_whose_required_entry_is_held() {
    names_the_value_beside_a_held_entry("querystring", "/querystring/filter/v").await;
}

#[tokio::test]
async fn f1_control_an_open_field_beside_a_held_entry_is_still_told_its_line() {
    // Only the declaration of `v` differs. The stated entry works once added to the held one.
    let schema = json!({"type": "object"});
    let value = json!({"a": ["x", "y"]});
    for location in ["body", "querystring"] {
        for second in ["a", "z"] {
            let held = json!({(location): {(second): "brackets"}});
            assert_second_needs_an_entry(location, second, &schema, true);
            let (refusal, sent) = call_two(location, second, &schema, &value, Some(&held)).await;
            let refusal = refusal.expect("the entry for v is missing");
            assert!(sent.is_empty(), "{second}: {sent:?}");
            assert_eq!(refusal.code(), "array-format-required", "{refusal}");
            let entry = format!("/arrayFormat/{location}/v");
            assert_eq!(refusal.remedy().target(), entry);
            let line = json!({(location): {"v": "brackets"}});
            let message = refusal.message().unwrap();
            let stated = format!(r#""arrayFormat": {line}"#);
            assert!(message.contains(&stated), "{message}");

            let both = json!({(location): {"v": "brackets", (second): "brackets"}});
            let (refusal, sent) = call_two(location, second, &schema, &value, Some(&both)).await;
            assert!(refusal.is_none(), "{location} {second}: {refusal:?}");
            let expected = vec![
                "v%5Ba%5D%5B%5D=x".to_owned(),
                "v%5Ba%5D%5B%5D=y".to_owned(),
                format!("{second}%5Blist%5D%5B%5D=red"),
                format!("{second}%5Blist%5D%5B%5D=blue"),
            ];
            assert_pairs(location, &sent, expected);
        }
    }
}

/// [`call`] where the binding's `input` expression makes `v` as `made` says, from `input`.
async fn call_made(
    location: &str,
    schema: &Value,
    made: &str,
    input: &Value,
    format: Option<&Value>,
) -> (Option<Refusal>, Vec<wire::Wire>) {
    let content = json!({(FORM): {
        "schema": {"type": "object", "properties": {"v": schema}},
        "encoding": {"v": {"style": "deepObject", "explode": true}}
    }});
    let expression = if location == "querystring" {
        format!("{{'querystring': {{'filter': {{'v': {made}}}}}}}")
    } else {
        format!("{{'body': {{'v': {made}}}}}")
    };
    call_input(location, &content, input, Some(&json!(expression)), format).await
}

#[tokio::test]
async fn an_expression_whose_made_value_allows_no_entry_is_told_to_correct_the_expression() {
    let schema = json!({"type": "object", "properties": {"a": {"type": "string"}}});
    let nested = json!({"given": {"a": {"b": "x"}}});
    for location in ["body", "querystring"] {
        // Control: an entry is unusable here too, so stating one would be a dead end.
        let line = json!({(location): {"v": "brackets"}});
        let (refusal, sent) = call_made(location, &schema, "given", &nested, Some(&line)).await;
        let refusal = refusal.expect("the entry is refused");
        assert!(sent.is_empty(), "{location}: {sent:?}");
        assert_eq!(refusal.code(), "array-format-unusable", "{refusal}");

        // `/body/v` is a place in the made request, not in the caller's input. The remedy is the
        // expression, and the message names neither that place nor an entry.
        let (refusal, sent) = call_made(location, &schema, "given", &nested, None).await;
        let refusal = refusal.expect("the made value is refused");
        assert!(sent.is_empty(), "{location}: {sent:?}");
        assert_eq!(refusal.code(), "body-unsendable", "{refusal}");
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
        assert_eq!(refusal.remedy().kind(), "bindingData");
        assert_eq!(refusal.remedy().target(), "/input");
        assert_eq!(
            refusal.message().unwrap(),
            "The binding's input expression makes a request that cannot be sent. The form member [redacted] cannot be written in its style and array format (OA31-059). Correct the expression at /input, or the value it reads."
        );

        // Either correction the message offers is enough: another expression over the same
        // input, or another input to the same expression.
        let declared = json!({"given": {"a": "x"}});
        for (made, input) in [("{'a': given.a.b}", &nested), ("given", &declared)] {
            let (refusal, sent) = call_made(location, &schema, made, input, None).await;
            assert!(refusal.is_none(), "{location} {made}: {refusal:?}");
            assert_pairs(location, &sent, vec!["v%5Ba%5D=x".to_owned()]);
        }
    }
}

/// Records what a caller is told today, and does not say that it is enough: every name of the
/// made request is masked, so the refusal no longer states the entry that would repair it.
#[tokio::test]
async fn an_expression_whose_made_value_needs_an_entry_is_refused_with_the_entry_masked() {
    let schema = json!({"type": "object"});
    let value = json!({"tags": ["x", "y"]});
    let input = json!({"given": value});
    for location in ["body", "querystring"] {
        // Control: the same form supplied without an expression is told the exact entry.
        let line = json!({(location): {"v": "brackets"}});
        let (refusal, sent) = call(location, &schema, &value, None).await;
        let refusal = refusal.expect("the entry is missing");
        assert!(sent.is_empty(), "{location}: {sent:?}");
        assert_eq!(refusal.code(), "array-format-required", "{refusal}");
        let entry = format!("/arrayFormat/{location}/v");
        assert_eq!(refusal.remedy().target(), entry);
        let message = refusal.message().unwrap();
        let stated = format!(r#""arrayFormat": {line}"#);
        assert!(message.contains(&stated), "{message}");

        // The remedy is still the binding's formats, not the expression or the caller's value,
        // but neither its target nor the message says which entry.
        let (refusal, sent) = call_made(location, &schema, "given", &input, None).await;
        let refusal = refusal.expect("the entry is missing");
        assert!(sent.is_empty(), "{location}: {sent:?}");
        assert_eq!(refusal.code(), "array-format-required", "{refusal}");
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
        assert_eq!(refusal.remedy().kind(), "bindingData");
        assert_eq!(refusal.remedy().target(), "/arrayFormat");
        assert_eq!(
            refusal.message().unwrap(),
            format!(
                "The {location} field [redacted] needs [redacted] in the binding data (OA31-059)."
            )
        );

        // The masked entry does repair the call: same expression, same input.
        let (refusal, sent) = call_made(location, &schema, "given", &input, Some(&line)).await;
        assert!(refusal.is_none(), "{location}: {refusal:?}");
        let expected = vec![
            "v%5Btags%5D%5B%5D=x".to_owned(),
            "v%5Btags%5D%5B%5D=y".to_owned(),
        ];
        assert_pairs(location, &sent, expected);
    }
}

// The tests below keep each refusal and its remedy in separate tests, so a remedy that does not
// work fails alone and leaves the refusal's own result readable.

/// A binding whose `input` is a member map, and the input that gives it the form `{"v": value}`.
struct Mapped {
    location: &'static str,
    map: Value,
    input: Value,
    /// The remedy that names `v` where this map takes it from.
    kind: &'static str,
    value_at: &'static str,
}

/// Every slot of a member map that can supply the form: a named member, the rest of the input
/// (`body` only) and a constant.
fn member_maps(value: &Value) -> [Mapped; 5] {
    let form = json!({"v": value});
    [
        Mapped {
            location: "body",
            map: json!({"body": "form"}),
            input: json!({"form": form}),
            kind: "input",
            value_at: "/form/v",
        },
        Mapped {
            location: "querystring",
            map: json!({"querystring": {"filter": "form"}}),
            input: json!({"form": form}),
            kind: "input",
            value_at: "/form/v",
        },
        Mapped {
            location: "body",
            map: json!({"body": "*"}),
            input: form.clone(),
            kind: "input",
            value_at: "/v",
        },
        Mapped {
            location: "body",
            map: json!({"body": {"const": form}}),
            input: json!({}),
            kind: "bindingData",
            value_at: "/input/body/const/v",
        },
        Mapped {
            location: "querystring",
            map: json!({"querystring": {"filter": {"const": form}}}),
            input: json!({}),
            kind: "bindingData",
            value_at: "/input/querystring/filter/const/v",
        },
    ]
}

/// [`call`] through a member map.
async fn call_mapped(
    mapped: &Mapped,
    schema: &Value,
    format: Option<&Value>,
) -> (Option<Refusal>, Vec<wire::Wire>) {
    let content = json!({(FORM): {
        "schema": {"type": "object", "properties": {"v": schema}},
        "encoding": {"v": {"style": "deepObject", "explode": true}}
    }});
    let Mapped {
        location,
        map,
        input,
        ..
    } = mapped;
    call_input(location, &content, input, Some(map), format).await
}

/// Refusal: where the value came from does not change which entry is missing.
#[tokio::test]
async fn a_member_map_is_told_the_same_entry_as_plain_input() {
    let schema = json!({"type": "object"});
    let value = json!({"a": ["x", "y"]});
    for mapped in member_maps(&value) {
        let (location, map) = (mapped.location, &mapped.map);
        let (plain, sent) = call(location, &schema, &value, None).await;
        let plain = plain.expect("the entry is missing");
        assert!(sent.is_empty(), "{location}: {sent:?}");

        let (refusal, sent) = call_mapped(&mapped, &schema, None).await;
        let refusal = refusal.expect("the entry is missing");
        assert!(sent.is_empty(), "{map}: {sent:?}");
        assert_eq!(refusal.code(), "array-format-required", "{map}: {refusal}");
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent), "{map}");
        assert_eq!(refusal.remedy().kind(), "bindingData", "{map}");
        let entry = format!("/arrayFormat/{location}/v");
        assert_eq!(refusal.remedy().target(), entry, "{map}");
        let line = json!({(location): {"v": "brackets"}});
        let stated = format!(r#""arrayFormat": {line}"#);
        let message = refusal.message().unwrap();
        assert!(message.contains(&stated), "{map}: {message}");
        assert_eq!(refusal.message(), plain.message(), "{map}");
    }
}

/// Remedy of [`a_member_map_is_told_the_same_entry_as_plain_input`]: only the entry is added.
#[tokio::test]
async fn a_member_map_is_sent_once_the_stated_entry_is_added() {
    let schema = json!({"type": "object"});
    for mapped in member_maps(&json!({"a": ["x", "y"]})) {
        let (location, map) = (mapped.location, &mapped.map);
        let line = json!({(location): {"v": "brackets"}});
        let (refusal, sent) = call_mapped(&mapped, &schema, Some(&line)).await;
        assert!(refusal.is_none(), "{map}: {refusal:?}");
        let expected = vec!["v%5Ba%5D%5B%5D=x".to_owned(), "v%5Ba%5D%5B%5D=y".to_owned()];
        assert_pairs(location, &sent, expected);
    }
}

/// Refusal: the cause is the one plain input is given, and the remedy names the value where the
/// map takes it from, which for a constant is the binding data.
#[tokio::test]
async fn a_member_map_names_its_own_value_where_no_entry_is_allowed() {
    let cause =
        r#"The form member "v" cannot be written in its style and array format (OA31-059)."#;
    let schema = json!({"type": "object", "properties": {"a": {"type": "string"}}});
    let nested = json!({"a": {"b": "x"}});
    for mapped in member_maps(&nested) {
        let (location, map) = (mapped.location, &mapped.map);
        let (plain, sent) = call(location, &schema, &nested, None).await;
        let plain = plain.expect("the nested value is refused");
        assert!(sent.is_empty(), "{location}: {sent:?}");
        assert!(plain.message().unwrap().starts_with(cause), "{plain}");

        let (refusal, sent) = call_mapped(&mapped, &schema, None).await;
        let refusal = refusal.expect("the nested value is refused");
        assert!(sent.is_empty(), "{map}: {sent:?}");
        assert_eq!(refusal.code(), "body-unsendable", "{map}: {refusal}");
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent), "{map}");
        assert_eq!(refusal.remedy().kind(), mapped.kind, "{map}");
        assert_eq!(refusal.remedy().target(), mapped.value_at, "{map}");
        let message = refusal.message().unwrap();
        assert!(message.starts_with(cause), "{map}: {message}");
        assert!(!message.contains("arrayFormat"), "{map}: {message}");
    }
}

/// Remedy of [`a_member_map_names_its_own_value_where_no_entry_is_allowed`]: only the value at
/// the named place is changed, to one its declaration describes.
#[tokio::test]
async fn a_member_map_is_sent_once_the_named_value_is_corrected() {
    let schema = json!({"type": "object", "properties": {"a": {"type": "string"}}});
    for mapped in member_maps(&json!({"a": "x"})) {
        let (refusal, sent) = call_mapped(&mapped, &schema, None).await;
        assert!(refusal.is_none(), "{}: {refusal:?}", mapped.map);
        assert_pairs(mapped.location, &sent, vec!["v%5Ba%5D=x".to_owned()]);
    }
}

/// Refusal: an object inside an open field is told the same line as a list there.
#[tokio::test]
async fn an_open_field_holding_an_object_is_told_its_line() {
    let schema = json!({"type": "object"});
    let nested = json!({"a": {"b": "x"}});
    for location in ["body", "querystring"] {
        let (refusal, sent) = call(location, &schema, &nested, None).await;
        let refusal = refusal.expect("the entry is missing");
        assert!(sent.is_empty(), "{location}: {sent:?}");
        assert_eq!(refusal.code(), "array-format-required", "{refusal}");
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
        assert_eq!(refusal.remedy().kind(), "bindingData");
        let entry = format!("/arrayFormat/{location}/v");
        assert_eq!(refusal.remedy().target(), entry);
        let line = json!({(location): {"v": "brackets"}});
        let stated = format!(r#""arrayFormat": {line}"#);
        let message = refusal.message().unwrap();
        assert!(message.contains(&stated), "{message}");
    }
}

/// Remedy of [`an_open_field_holding_an_object_is_told_its_line`]. The expected pair carries over
/// to 3.2 forms what conformance vector Q395 gives a 3.1 query parameter. A refusal here means the
/// stated line is a dead end for this value.
#[tokio::test]
async fn an_open_field_holding_an_object_is_sent_with_its_stated_line() {
    let schema = json!({"type": "object"});
    let nested = json!({"a": {"b": "x"}});
    for location in ["body", "querystring"] {
        let line = json!({(location): {"v": "brackets"}});
        let (refusal, sent) = call(location, &schema, &nested, Some(&line)).await;
        assert!(refusal.is_none(), "{location}: {refusal:?}");
        assert_pairs(location, &sent, vec!["v%5Ba%5D%5Bb%5D=x".to_owned()]);
    }
}

/// A record of what happens today, not of what should. Under an exploded `pipeDelimited` style
/// the client asks for an entry for any object, and allows none for one whose members are all
/// strings. Which of the two is wrong is an open question, so this value, which its schema
/// allows, cannot be sent, and the refusal names the value. A ruling that changes the client's
/// answer should change this test.
#[tokio::test]
async fn current_behavior_an_exploded_string_map_has_no_entry_to_state() {
    let schema = json!({"type": "object", "additionalProperties": {"type": "string"}});
    let map = json!({"a": "x", "b": "y"});
    let form = json!({"v": map});
    for (location, value_at) in [
        ("body", "/body/v"),
        ("querystring", "/querystring/filter/v"),
    ] {
        // Control: `deepObject` writes the same map, declared the same way.
        let (refusal, sent) = call(location, &schema, &map, None).await;
        assert!(refusal.is_none(), "{location}: {refusal:?}");
        let expected = vec!["v%5Ba%5D=x".to_owned(), "v%5Bb%5D=y".to_owned()];
        assert_pairs(location, &sent, expected);

        let content = json!({(FORM): {
            "schema": {"type": "object", "properties": {"v": schema}},
            "encoding": {"v": {"style": "pipeDelimited", "explode": true}}
        }});
        let (refusal, sent) = call_form(location, &content, &form, None).await;
        let refusal = refusal.expect("the map is refused");
        assert!(sent.is_empty(), "{location}: {sent:?}");
        assert_eq!(refusal.code(), "body-unsendable", "{refusal}");
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
        assert_eq!(refusal.remedy().target(), value_at);

        // The binding cannot hold the entry either.
        let line = json!({(location): {"v": "brackets"}});
        let (refusal, sent) = call_form(location, &content, &form, Some(&line)).await;
        let refusal = refusal.expect("the entry is refused");
        assert!(sent.is_empty(), "{location}: {sent:?}");
        assert_eq!(refusal.code(), "array-format-unusable", "{refusal}");
    }
}

#[tokio::test]
async fn a_url_field_has_no_place_to_declare_a_multipart_boundary() {
    for location in ["body", "querystring"] {
        for member in ["field", "form"] {
            let mut content = json!({(FORM): {
                "schema": {"type": "object", "properties": {(member): {"type": "object","properties":{"note":{"type":"string"}}}}},
                "encoding": {(member): {"contentType": "multipart/form-data"}}
            }});
            if member == "form" {
                content[FORM]["schema"]["additionalProperties"] = json!(false);
                content[FORM]["schema"]["properties"][member]["examples"] =
                    json!([{"note":"example"}]);
            }
            let form = json!({(member):{"note":"example"}});
            let (refusal, sent) = call_form(location, &content, &form, None).await;
            assert!(sent.is_empty(), "{location} {sent:?}");
            let refusal = refusal.expect("multipart cannot be a URL field");
            assert_eq!(refusal.code(), "body-unsendable", "{location} {refusal}");
            assert_eq!(
                refusal.class(),
                Some(RefusalClass::Excluded),
                "{location} {refusal}"
            );
            assert_eq!(
                refusal.remedy().kind(),
                "ruledLimit",
                "{location} {refusal}"
            );
            assert_eq!(
                refusal.remedy().target(),
                "OA32-026",
                "{location} {refusal}"
            );
            let message = refusal.message().unwrap();
            assert!(message.contains("boundary"), "{location} {message}");
            assert!(
                !message.contains("Use an implementation"),
                "{location} {message}"
            );

            // A nested URL form has a representation. A writer without that
            // feature must distinguish its own limitation from an exclusion.
            let mut allowed = content.clone();
            allowed[FORM]["encoding"][member]["contentType"] = json!(FORM);
            let (refusal, sent) = call_form(location, &allowed, &form, None).await;
            if let Some(refusal) = refusal {
                assert_eq!(location, "body", "{refusal}");
                assert!(sent.is_empty());
                assert_eq!(refusal.class(), Some(RefusalClass::NotSupported));
                assert_eq!(refusal.remedy().kind(), "implementation");
                assert_eq!(refusal.remedy().target(), "nested form content");
            } else {
                assert_pairs(location, &sent, vec![format!("{member}=note%3Dexample")]);
            }
        }
    }
}

/// The same client reason can refer to the contents of a nested URL form,
/// even when neither field declares multipart content.
#[tokio::test]
async fn deeper_url_fields_do_not_need_a_multipart_boundary() {
    let content = json!({(FORM): {
        "schema": {"type": "object", "properties": {"outer": {
            "type": "object", "properties": {"inner": {"type": "object"}}
        }}},
        "encoding": {"outer": {"contentType": FORM, "encoding": {"inner": {"contentType": FORM}}}}
    }});
    let value = json!({"outer": {"inner": {"note": "example"}}});
    let (refusal, sent) = call_form("querystring", &content, &value, None).await;
    assert!(sent.is_empty(), "{sent:?}");
    let refusal = refusal.expect("OA32-026 excludes nesting below the first level");
    assert!(refusal.class().is_none(), "{refusal}");
    assert_eq!(refusal.remedy().target(), "whole-query field encoding");
    let message = refusal.message().unwrap();
    assert!(message.contains("outer"), "{message}");
    for claim in ["boundary", "multipart", "Use an implementation"] {
        assert!(!message.contains(claim), "{message}");
    }
    assert!(
        !refusal.remedy().target().contains("multipart"),
        "{refusal}"
    );
}

#[tokio::test]
async fn a_multipart_declaration_alone_does_not_prevent_sending_other_fields() {
    let content = json!({(FORM): {
        "schema": {"type": "object", "properties": {
            "field": {"type": "object"}, "keep": {"type": "string"}
        }},
        "encoding": {"field": {"contentType": "multipart/form-data"}}
    }});
    for value in [json!({"keep":"yes"}), json!({"keep":"yes","field":null})] {
        let (refusal, sent) = call_form("querystring", &content, &value, None).await;
        assert!(refusal.is_none(), "{refusal:?}");
        assert_pairs("querystring", &sent, vec!["keep=yes".to_owned()]);
    }
}

#[tokio::test]
async fn a_mixed_url_field_needs_a_media_choice_in_either_order() {
    const MULTI: &str = "multipart/form-data";
    for types in [format!("{MULTI}, {FORM}"), format!("{FORM}, {MULTI}")] {
        let content = json!({(FORM): {
            "schema":{"type":"object","properties":{"v":{"type":"object","properties":{"note":{"type":"string"}}}}},
            "encoding":{"v":{"contentType":types}}
        }});
        let form = json!({"v":{"note":"x"}});
        let (refusal, sent) = call_form("body", &content, &form, None).await;
        assert!(sent.is_empty(), "{types} {sent:?}");
        let refusal = refusal.expect("no selection");
        assert_eq!(
            refusal.remedy().target(),
            "/partMedia/v",
            "expected to be asked for partMedia for {types}: {refusal}"
        );
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
        assert!(refusal.message().unwrap().contains("OA31-078"));

        // Omitting an optional member requires no choice.
        let (refusal, sent) = call_form("body", &content, &json!({}), None).await;
        assert!(refusal.is_none(), "{types} {refusal:?}");
        assert_eq!(sent.len(), 1);
    }
}
