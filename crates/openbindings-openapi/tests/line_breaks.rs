//! What a line break in a value becomes. 3.0 and 3.1 make each CR LF, CR or LF in text a CR LF
//! where the form serializer writes it (OA31-081). 3.2 sends it as given (OA32-018). No other
//! place changes one.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_30, KIND_31, KIND_32, OpenApi};
use serde_json_compat::{Value, json};

const FORM: &str = "application/x-www-form-urlencoded";
const PARTS: &str = "multipart/form-data";
/// An LF, a CR and a CR LF.
const VALUE: &str = "a\nb\rc\r\nd";
const GIVEN: &str = "a%0Ab%0Dc%0D%0Ad";
const CONVERTED: &str = "a%0D%0Ab%0D%0Ac%0D%0Ad";
/// Each kind, a version of it, and [`VALUE`] as its form serializer writes it.
const KINDS: [(&str, &str, &str); 3] = [
    (KIND_30, "3.0.4", CONVERTED),
    (KIND_31, "3.1.2", CONVERTED),
    (KIND_32, "3.2.0", GIVEN),
];

fn api(version: &str) -> Value {
    let text = json!({"type": "string"});
    let content = |name: &str, place: &str, media: &str| {
        json!({"name": name, "in": place, "required": place == "path",
            "content": {media: {"schema": text}}})
    };
    let form = |encoding: Value| {
        json!({
            "schema": {"type": "object", "properties": {
                "filter": {"type": "object"},
                "json": {"type": "object"},
                "lines": {"type": "array", "items": text},
                "note": text,
                "styled": text
            }},
            "encoding": encoding
        })
    };
    let styles = json!({
        "filter": {"style": "deepObject", "explode": true},
        "styled": {"style": "form"}
    });
    let empty = json!({"204": {"description": "Empty"}});
    json!({
        "openapi": version,
        "info": {"title": "Lines", "version": "1"},
        "servers": [{"url": "https://example.test"}],
        "paths": {
            "/query": {"get": {"responses": empty, "parameters": [
                content("csv", "query", "text/csv"),
                content("plain", "query", "text/plain"),
                {"name": "styled", "in": "query", "schema": text}
            ]}},
            "/path/{p}": {"get": {
                "responses": empty,
                "parameters": [content("p", "path", "text/plain")]
            }},
            "/header": {"get": {
                "responses": empty,
                "parameters": [content("x-text", "header", "text/plain")]
            }},
            "/cookie": {"get": {
                "responses": empty,
                "parameters": [content("c", "cookie", "text/plain")]
            }},
            "/body": {"post": {"responses": empty, "requestBody": {"content": {
                "text/plain": {"schema": text},
                FORM: form(styles),
                PARTS: form(json!({}))
            }}}}
        }
    })
}

/// The request that a call sends, or the code of its refusal.
async fn call(
    (kind, version): (&str, &str),
    path: &str,
    more: Value,
    input: Value,
) -> Result<wire::Wire, String> {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let method = if path == "/body" { "post" } else { "get" };
    let mut binding = json!({"path": path, "method": method});
    for (name, value) in more.as_object().unwrap() {
        binding[name.as_str()] = value.clone();
    }
    let source = sdk::source_data(&api(version), None);
    let request = sdk::request(kind, &source, &binding, None);
    let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    let sent = seen.borrow_mut().pop();
    if result.is_ok() {
        return Ok(sent.unwrap());
    }
    assert!(sent.is_none(), "a refused call was sent");
    Err(sdk::openapi(&why.unwrap()).to_string())
}

#[tokio::test]
async fn a_line_break_in_a_content_parameter_follows_the_edition_in_a_query() {
    for (kind, version, form) in KINDS {
        let api = (kind, version);
        let input = json!({"query": {"csv": VALUE, "plain": VALUE, "styled": VALUE}});
        let sent = call(api, "/query", json!({}), input).await.unwrap();
        assert_eq!(
            sent.target,
            format!("https://example.test/query?csv={form}&plain={form}&styled={GIVEN}"),
            "{version}"
        );
        let sent = call(api, "/path/{p}", json!({}), json!({"path": {"p": VALUE}})).await;
        let target = format!("https://example.test/path/{GIVEN}");
        assert_eq!(sent.unwrap().target, target, "{version}");
        // A header or cookie carries no line break at all.
        for (path, input) in [
            ("/header", json!({"header": {"x-text": VALUE}})),
            ("/cookie", json!({"cookie": {"c": VALUE}})),
        ] {
            let refused = call(api, path, json!({}), input).await;
            assert!(refused.is_err(), "{version} {path}");
        }
    }
}

#[tokio::test]
async fn a_line_break_in_a_body_follows_the_edition_in_a_url_encoded_field_alone() {
    let body = json!({"body": {"lines": [VALUE], "note": VALUE, "styled": VALUE}});
    for (kind, version, form) in KINDS {
        let api = (kind, version);
        let sent = call(api, "/body", json!({"media": FORM}), body.clone()).await;
        assert_eq!(
            sent.unwrap().body.unwrap(),
            format!("lines={form}&note={form}&styled={GIVEN}"),
            "{version}"
        );
        let sent = call(api, "/body", json!({"media": PARTS}), body.clone()).await;
        let sent = sent.unwrap().body.unwrap();
        let parts = sent.matches(&format!("\r\n\r\n{VALUE}\r\n--")).count();
        assert_eq!(parts, 3, "{version} {sent}");
        let text = json!({"media": "text/plain"});
        let sent = call(api, "/body", text, json!({"body": VALUE})).await;
        assert_eq!(sent.unwrap().body.as_deref(), Some(VALUE), "{version}");
    }
}

/// With `arrayFormat` the client writes the form, and gives the same octets.
#[tokio::test]
async fn an_array_format_leaves_the_line_breaks_of_a_form_as_they_were() {
    let input = json!({"body": {
        "filter": {"ids": [1]},
        "json": {"t": "a\nb"},
        "lines": [VALUE, "e", null],
        "note": VALUE,
        "styled": VALUE
    }});
    let binding = json!({"media": FORM, "arrayFormat": {"body": {"filter": "brackets"}}});
    for (kind, version, form) in KINDS {
        let sent = call((kind, version), "/body", binding.clone(), input.clone()).await;
        assert_eq!(
            sent.unwrap().body.unwrap(),
            format!(
                "filter%5Bids%5D%5B%5D=1&json=%7B%22t%22%3A%22a%5Cnb%22%7D\
                 &lines={form}&lines=e&note={form}&styled={GIVEN}"
            ),
            "{version}"
        );
    }
}

/// A member that no property declares follows its value, so a string is text and an object is
/// JSON (OA30-016, OA31-078).
#[tokio::test]
async fn an_undeclared_member_of_a_form_is_text_when_its_value_is() {
    let input = json!({"body": {"filter": {"ids": [1]}, "open": VALUE, "other": {"t": "\n"}}});
    let binding = json!({"media": FORM, "arrayFormat": {"body": {"filter": "brackets"}}});
    for (kind, version, form) in KINDS {
        let sent = call((kind, version), "/body", binding.clone(), input.clone()).await;
        assert_eq!(
            sent.unwrap().body.unwrap(),
            format!("filter%5Bids%5D%5B%5D=1&open={form}&other=%7B%22t%22%3A%22%5Cn%22%7D"),
            "{version}"
        );
    }
}
