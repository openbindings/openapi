//! OA32-030: the object that chooses inside nested content, and what makes it unusable.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_31, KIND_32, OpenApi, RefusalClass};
use serde_json_compat::{Value, json};

const FORM: &str = "application/x-www-form-urlencoded";

/// A form whose member `one` is a nested form, `any` a nested form or text, and `text` neither.
fn api(media: &str) -> Value {
    json!({
        "openapi": "3.2.0",
        "info": {"title":"Nested","version":"1"},
        "servers": [{"url":"https://example.test"}],
        "paths": {"/items":{"post":{
            "requestBody":{"content":{media:{
                "schema":{"type":"object"},
                "encoding":{
                    "one":{"contentType":FORM,"encoding":{"a":{"contentType":"text/plain, text/csv"}}},
                    "any":{"contentType":(FORM.to_owned() + ", text/plain"),
                        "encoding":{"a":{"contentType":"text/plain, text/csv"}}},
                    "text":{"contentType":"text/plain, text/csv"}
                }
            }}},
            "responses":{"204":{"description":"Empty"}}
        }}}
    })
}

/// Why a call with these choices is refused before a request: its class, code and remedy.
async fn refusal(
    api: &Value,
    kind: &str,
    parts: &Value,
    body: Value,
) -> Option<(RefusalClass, String, String)> {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/items","method":"post","partMedia":parts});
    let input = json!({"body": body}).to_string();
    let source = wire::source(kind, api, None);
    let request = sdk::request(kind, &source.data, &data, None);
    let (_, why) = sdk::diagnosed(&provider, request, &[&input]).await;
    assert_eq!(seen.borrow().is_empty(), why.is_some(), "{parts}");
    let why = sdk::openapi(&why?).refusal().unwrap().clone();
    let at = why.remedy().target().to_owned();
    Some((why.class().unwrap(), why.code().to_owned(), at))
}

#[tokio::test]
async fn a_nested_choice_stands_only_for_nested_content() {
    let choose = json!({"a":"text/csv"});
    for media in ["multipart/form-data", FORM] {
        let api = api(media);
        for (parts, at) in [
            (
                json!({"one":{"media":FORM,"partMedia":choose}}),
                "/partMedia/one",
            ),
            (
                json!({"text":{"media":"text/csv","partMedia":choose}}),
                "/partMedia/text",
            ),
            (json!({"text":{"partMedia":choose}}), "/partMedia/text"),
            (
                json!({"any":{"media":"text/plain","partMedia":choose}}),
                "/partMedia/any",
            ),
            (
                json!({"any":{"media":"image/png","partMedia":choose}}),
                "/partMedia/any",
            ),
            (
                json!({"one":{"partMedia":{"a":"image/png"}}}),
                "/partMedia/one",
            ),
            (
                json!({"one":{"partMedia":{"b":"text/csv"}}}),
                "/partMedia/one",
            ),
            (json!({"one":{"partMedia":{}}}), "/partMedia/one"),
            (json!({"one":{"arrayFormat":{}}}), "/partMedia/one"),
            (json!({"any":{"media":FORM}}), "/partMedia"),
            (
                json!({"one":{"partMedia":{"a":{"partMedia":choose}}}}),
                "/partMedia",
            ),
        ] {
            // No member is supplied, so the binding alone is at fault.
            let (class, code, target) = refusal(&api, KIND_32, &parts, json!({"other":"x"}))
                .await
                .unwrap_or_else(|| panic!("{parts}"));
            let expected = match at {
                "/partMedia" => (RefusalClass::NotValid, "binding-data-invalid"),
                _ => (RefusalClass::Unusable, "part-media-unmatched"),
            };
            assert_eq!(((class, &*code), &*target), (expected, at), "{parts}");
        }
        for parts in [
            json!({"one":{"partMedia":choose}}),
            json!({"any":{"partMedia":choose}}),
            json!({"any":{"media":FORM,"arrayFormat":{"a":"repeat"}}}),
        ] {
            assert_eq!(
                refusal(&api, KIND_32, &parts, json!({"other":"x"})).await,
                None,
                "{parts}"
            );
        }
    }
}

#[tokio::test]
async fn an_earlier_kind_takes_only_strings() {
    let mut api = api("multipart/form-data");
    api["openapi"] = json!("3.1.1");
    let parts = json!({"one":{"partMedia":{"a":"text/csv"}}});
    let (class, _, target) = refusal(&api, KIND_31, &parts, json!({"other":"x"}))
        .await
        .unwrap();
    assert_eq!((class, &*target), (RefusalClass::NotValid, "/partMedia"));
}
