//! An author's request `media` across a refresh, a preflight and a call, where the other
//! suites do not look: a body of a method other than PATCH, POST and PUT, held under the
//! author's own slot name, under pull's or as native input, and a wildcard declared beside
//! a concrete key. Every call drives a real provider over the recording host, so nothing
//! leaves the process.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings::ConformantDocument;
use openbindings_invocation::BindingRequest;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Preflight};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire, host};

const JSON: &str = "application/json";
/// The author's choice. It is JSON, so the Swagger preview can send it too.
const VENDOR: &str = "application/vnd.notes+json";
const OTHER: &str = "application/vnd.other+json";
const DOC: &str = r#"{"a":1.50}"#;

/// How the binding places the body: its own member name, the name pull writes, or no
/// member map at all.
#[derive(Clone, Copy, Debug)]
enum Shape {
    Slot,
    Generated,
    Native,
}
impl Shape {
    fn member(self) -> Option<&'static str> {
        match self {
            Shape::Slot => Some("change"),
            Shape::Generated => Some("payload"),
            Shape::Native => None,
        }
    }
    fn input(self) -> String {
        format!(r#"{{"{}":{DOC}}}"#, self.member().unwrap_or("body"))
    }
}

/// The methods whose body each edition reads. OpenAPI 3.0 gives a DELETE body no meaning
/// (OA30-013), so it is held to POST. `COPY` is an additional method (OA32-013), and a
/// QUERY body is always required (OA32-012).
fn methods(kind: &str, required: bool) -> &'static [&'static str] {
    match kind {
        KIND_30 => &["post"],
        KIND_32 if required => &["delete", "COPY", "query"],
        KIND_32 => &["delete", "COPY"],
        _ => &["delete"],
    }
}

fn description(version: &str, method: &str, media: &[&str], required: bool) -> Value {
    let responses = json!({"204": {"description": "done"}});
    if version == "2.0" {
        return json!({
            "swagger": "2.0",
            "info": {"title": "Media choice", "version": "1"},
            "host": "media.example.test",
            "schemes": ["https"],
            "paths": {"/items": {method: {
                "operationId": "item",
                "consumes": media,
                "parameters": [
                    {"name": "body", "in": "body", "required": required, "schema": {}}
                ],
                "responses": responses
            }}}
        });
    }
    let content: serde_json_compat::Map<String, Value> =
        media.iter().map(|m| ((*m).to_owned(), json!({}))).collect();
    let operation = json!({
        "operationId": "item",
        "requestBody": {"required": required, "content": content},
        "responses": responses
    });
    let item = if method == "COPY" {
        json!({"additionalOperations": {method: operation}})
    } else {
        json!({method: operation})
    };
    json!({
        "openapi": version,
        "info": {"title": "Media choice", "version": "1"},
        "servers": [{"url": "https://media.example.test"}],
        "paths": {"/items": item}
    })
}

/// Declare a new required query parameter `to` on the description's one operation.
fn require_to(version: &str, method: &str, api: &mut Value) {
    let item = &mut api["paths"]["/items"];
    let operation = if method == "COPY" {
        &mut item["additionalOperations"][method]
    } else {
        &mut item[method]
    };
    if version == "2.0" {
        let parameters = operation["parameters"].as_array_mut().unwrap();
        parameters.push(json!({"name": "to", "in": "query", "required": true, "type": "string"}));
    } else {
        operation["parameters"] = json!([
            {"name": "to", "in": "query", "required": true, "schema": {"type": "string"}}
        ]);
    }
}

fn binding(method: &str, media: &str, shape: Shape) -> Value {
    let name = if method == "COPY" {
        "additionalMethod"
    } else {
        "method"
    };
    let mut data = json!({"path": "/items", name: method, "media": media});
    if let Some(member) = shape.member() {
        data["input"] = json!({"body": member});
    }
    data
}

/// A document whose one binding is `data`. The operation declares an input, so a pull
/// repairs a native binding rather than writing it anew.
fn document(kind: &str, api: &Value, data: &Value) -> ConformantDocument {
    sdk::conformant(
        &json!({
            "openbindings": "0.2.0",
            "operations": {sdk::BINDING: {"input": {"type": "object"}}},
            "sources": {sdk::SOURCE: {"kind": kind, "data": {"document": api}}},
            "bindings": {sdk::BINDING: {
                "operation": sdk::BINDING, "source": sdk::SOURCE, "data": data
            }}
        })
        .to_string(),
    )
}

/// How one call ended, with every request that reached the transport.
#[derive(Debug)]
struct Call {
    error: Option<String>,
    sent: Vec<Wire>,
}
impl Call {
    fn refused(&self) -> bool {
        self.error.as_deref() == Some("ERR_REFUSED") && self.sent.is_empty()
    }
    /// Whether the call completed after one request with this content type and body.
    fn sent(&self, media: Option<&str>, body: Option<&str>) -> bool {
        self.error.is_none()
            && matches!(self.sent.as_slice(), [wire]
                if wire.header("content-type") == media && wire.body.as_deref() == body)
    }
}

async fn call(kind: &str, api: &Value, data: &Value, input: &str) -> Call {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let request = BindingRequest::new(document(kind, api, data), sdk::BINDING);
    let (result, _) = sdk::diagnosed(&provider, request, &[input]).await;
    let sent = seen.borrow().clone();
    Call {
        error: result.err().map(|error| error.code().to_owned()),
        sent,
    }
}

fn ready(kind: &str, api: &Value, data: &Value) -> bool {
    let request = BindingRequest::new(document(kind, api, data), sdk::BINDING);
    let result = sdk::checked_preflight(&OpenApi::default(), &request).unwrap();
    matches!(result, Preflight::Ready)
}

/// The refresh's row for the binding, and the binding data once its proposal is applied.
async fn refreshed(kind: &str, api: &Value, data: &Value) -> (Value, Value) {
    let document = document(kind, api, data);
    let pulled = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE).await;
    let pulled = pulled.unwrap_or_else(|_| panic!("the pull completes"));
    let result = sdk::result_json(&pulled.result);
    let rows = result["report"]["existing"].as_array().unwrap();
    let row = rows.iter().find(|row| row["binding"] == sdk::BINDING);
    let row = row.expect("an existing entry for the binding").clone();
    let applied = row["proposal"].get("data").unwrap_or(data).clone();
    (row, applied)
}

/// The description replaces the author's type by one or two others. Taking what the refresh
/// proposes must not send the author's body under a new type.
async fn withdrawn(kind: &str, version: &str, shape: Shape, required: bool) {
    let mut failures = vec![];
    for &method in methods(kind, required) {
        let data = binding(method, VENDOR, shape);
        let before = description(version, method, &[VENDOR], required);
        let sent = call(kind, &before, &data, &shape.input()).await;
        let case = format!("{version} {method} {shape:?} required={required}");
        assert!(sent.sent(Some(VENDOR), Some(DOC)), "{case}: {sent:?}");

        for declared in [&[JSON][..], &[JSON, OTHER][..]] {
            let case = format!("{case} now {declared:?}");
            let after = description(version, method, declared, required);
            let (row, applied) = refreshed(kind, &after, &data).await;
            assert_ne!(row["status"], "current", "{case}: {row}");
            let result = call(kind, &after, &applied, &shape.input()).await;
            if applied["media"] != VENDOR || !result.refused() {
                failures.push(format!("{case}: {row} then {result:?}"));
                continue;
            }
            // The report names the recorded type and every type now declared.
            let said = row["message"].as_str().unwrap_or_default();
            if !said.contains(VENDOR) || !declared.iter().all(|media| said.contains(media)) {
                failures.push(format!("{case}: {row}"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The same withdrawal with the binding left as held. The optional body stays omissible,
/// and a supplied one is refused before any request. That refusal is allowed.
async fn held(kind: &str, version: &str) {
    for &method in methods(kind, false) {
        for shape in [Shape::Slot, Shape::Native] {
            let case = format!("{version} {method} {shape:?}");
            let data = binding(method, VENDOR, shape);
            let api = description(version, method, &[JSON], false);
            assert!(ready(kind, &api, &data), "{case}");
            let omitted = call(kind, &api, &data, "{}").await;
            assert!(omitted.sent(None, None), "{case}: {omitted:?}");
            let supplied = call(kind, &api, &data, &shape.input()).await;
            assert!(supplied.refused(), "{case}: {supplied:?}");
        }
    }
}

/// A choice still declared beside another type does not hold back an unrelated repair. The
/// refresh maps a new required parameter, keeps the choice, and the result sends under it.
async fn repaired(kind: &str, version: &str) {
    for required in [false, true] {
        for &method in methods(kind, required) {
            for shape in [Shape::Slot, Shape::Generated] {
                let case = format!("{version} {method} {shape:?} required={required}");
                let data = binding(method, VENDOR, shape);
                let mut api = description(version, method, &[JSON, VENDOR], required);
                require_to(version, method, &mut api);
                let (row, applied) = refreshed(kind, &api, &data).await;
                assert_eq!(row["status"], "stale", "{case}: {row}");
                assert_eq!(applied["media"], VENDOR, "{case}: {row}");
                let map = json!({"query": {"to": "to"}, "body": shape.member().unwrap()});
                assert_eq!(applied["input"], map, "{case}: {row}");
                let input = format!(r#"{{"to":"x",{}"#, &shape.input()[1..]);
                let sent = call(kind, &api, &applied, &input).await;
                assert!(sent.sent(Some(VENDOR), Some(DOC)), "{case}: {sent:?}");
                assert!(sent.sent[0].target.ends_with("?to=x"), "{case}: {sent:?}");
            }
        }
    }
}

/// A PUT's choice comes under `*/*` while another concrete key stands beside it. The
/// concrete key does not take over. The Swagger preview has no profile for the pair, so it
/// may refuse instead, before any request.
async fn wildcard(kind: &str, version: &str) {
    for (media, other) in [(VENDOR, JSON), (JSON, VENDOR)] {
        for declared in [["*/*", other], [other, "*/*"]] {
            for required in [false, true] {
                let case = format!("{version} {media} under {declared:?} required={required}");
                let data = binding("put", media, Shape::Slot);
                let api = description(version, "put", &declared, required);
                let (row, applied) = refreshed(kind, &api, &data).await;
                assert_eq!(applied["media"], media, "{case}: {row}");
                let sent = call(kind, &api, &applied, &Shape::Slot.input()).await;
                if kind == KIND_20 && sent.refused() {
                    continue;
                }
                assert!(ready(kind, &api, &applied), "{case}");
                assert!(sent.sent(Some(media), Some(DOC)), "{case}: {sent:?}");
                if !required {
                    let omitted = call(kind, &api, &applied, "{}").await;
                    assert!(omitted.sent(None, None), "{case}: {omitted:?}");
                }
            }
        }
    }
}

/// One test per check and kind.
macro_rules! kinds {
    ($($module:ident: $kind:expr, $version:literal;)*) => {$(
        mod $module {
            use super::*;

            #[tokio::test]
            async fn a_refresh_keeps_a_withdrawn_choice_for_an_authored_slot() {
                withdrawn($kind, $version, Shape::Slot, false).await;
            }

            #[tokio::test]
            async fn a_refresh_keeps_a_withdrawn_choice_for_native_input() {
                withdrawn($kind, $version, Shape::Native, false).await;
            }

            #[tokio::test]
            async fn a_refresh_keeps_a_withdrawn_choice_for_the_slot_pull_writes() {
                withdrawn($kind, $version, Shape::Generated, false).await;
            }

            #[tokio::test]
            async fn a_refresh_keeps_a_withdrawn_choice_for_a_required_body() {
                for shape in [Shape::Slot, Shape::Generated, Shape::Native] {
                    withdrawn($kind, $version, shape, true).await;
                }
            }

            #[tokio::test]
            async fn a_held_withdrawn_choice_only_refuses_a_supplied_body() {
                held($kind, $version).await;
            }

            #[tokio::test]
            async fn a_choice_still_declared_does_not_hold_back_another_repair() {
                repaired($kind, $version).await;
            }

            #[tokio::test]
            async fn a_choice_under_a_wildcard_outlives_another_concrete_key() {
                wildcard($kind, $version).await;
            }
        }
    )*};
}

kinds! {
    swagger_20: KIND_20, "2.0";
    openapi_30: KIND_30, "3.0.4";
    openapi_31: KIND_31, "3.1.2";
    openapi_32: KIND_32, "3.2.0";
}
