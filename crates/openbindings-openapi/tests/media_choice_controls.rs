//! What `media_choice_refresh` leaves out of a held request `media`: a tie between two
//! declared keys, an operation that moved, a second pull of the same document, and the
//! controls that a declared choice and a lost body still get their repairs. A held row is
//! always pulled twice.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings::ConformantDocument;
use openbindings_invocation::BindingRequest;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi};
use serde_json_compat::{Map, Value, json};
use wire::{Seen, host};

/// Every type here is JSON, so the Swagger preview can send it too.
const JSON: &str = "application/json";
const OTHER: &str = "application/vnd.other+json";
/// The author's choice.
const VENDOR: &str = "application/vnd.notes+json";
/// Two keys that match [`TIED`] equally specifically.
const TIE: [&str; 2] = [
    "application/vnd.notes+json; a=1",
    "application/vnd.notes+json; b=2",
];
const TIED: &str = "application/vnd.notes+json; a=1; b=2";

/// The operation's key and `operationId`, and the key pull gives its binding, which lets a
/// refresh follow the operation to another path.
const OPERATION: &str = "target";
const BINDING: &str = "target.api";
const HERE: &str = "/items";
const MOVED: &str = "/things";

/// The author's own member map, the one pull writes, and native input.
const SHAPES: [Option<&str>; 3] = [Some("change"), Some("payload"), None];

/// Methods whose body each edition reads. OpenAPI 3.0 gives a DELETE or OPTIONS body no
/// meaning, so its cases are controls. A QUERY body is always required.
fn methods(kind: &str, required: bool) -> &'static [&'static str] {
    match kind {
        KIND_20 => &["delete"],
        KIND_30 => &["post", "put"],
        KIND_32 if required => &["delete", "options", "COPY", "query"],
        KIND_32 => &["delete", "options", "COPY"],
        _ => &["delete", "options"],
    }
}

/// One operation, whose body declares `media`, or no body when `media` is empty. `to` adds a
/// required query parameter.
fn description(
    version: &str,
    path: &str,
    method: &str,
    media: &[&str],
    required: bool,
    to: bool,
) -> Value {
    let swagger = version == "2.0";
    let mut parameters = vec![];
    if to {
        parameters.push(if swagger {
            json!({"name": "to", "in": "query", "required": true, "type": "string"})
        } else {
            json!({"name": "to", "in": "query", "required": true, "schema": {"type": "string"}})
        });
    }
    let mut operation = json!({
        "operationId": OPERATION,
        "responses": {"204": {"description": "done"}}
    });
    if swagger && !media.is_empty() {
        operation["consumes"] = json!(media);
        parameters.push(json!({"name": "body", "in": "body", "required": required, "schema": {}}));
    } else if !media.is_empty() {
        let content: Map<String, Value> =
            media.iter().map(|m| ((*m).to_owned(), json!({}))).collect();
        operation["requestBody"] = json!({"required": required, "content": content});
    }
    operation["parameters"] = json!(parameters);
    let item = if method == "COPY" {
        json!({"additionalOperations": {method: operation}})
    } else {
        json!({method: operation})
    };
    if swagger {
        json!({
            "swagger": "2.0",
            "info": {"title": "Media controls", "version": "1"},
            "host": "media.example.test",
            "schemes": ["https"],
            "paths": {path: item}
        })
    } else {
        json!({
            "openapi": version,
            "info": {"title": "Media controls", "version": "1"},
            "servers": [{"url": "https://media.example.test"}],
            "paths": {path: item}
        })
    }
}

fn binding(method: &str, media: &str, member: Option<&str>) -> Value {
    let name = if method == "COPY" {
        "additionalMethod"
    } else {
        "method"
    };
    let mut data = json!({"path": HERE, name: method, "media": media});
    if let Some(member) = member {
        data["input"] = json!({"body": member});
    }
    data
}

fn document(kind: &str, api: &Value, data: &Value) -> ConformantDocument {
    sdk::conformant(
        &json!({
            "openbindings": "0.2.0",
            "operations": {OPERATION: {"input": {"type": "object"}}},
            "sources": {sdk::SOURCE: {"kind": kind, "data": {"document": api}}},
            "bindings": {BINDING: {
                "operation": OPERATION, "source": sdk::SOURCE, "data": data
            }}
        })
        .to_string(),
    )
}

/// The binding's row, its data in the pulled document, and that document.
async fn pull(document: ConformantDocument) -> (Value, Value, ConformantDocument) {
    let pulled = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE).await;
    let pulled = pulled.unwrap_or_else(|_| panic!("the pull completes"));
    let result = sdk::result_json(&pulled.result);
    let rows = result["report"]["existing"].as_array().unwrap();
    let row = rows.iter().find(|row| row["binding"] == BINDING);
    let row = row.expect("an existing entry for the binding").clone();
    let after: Value = serde_json_compat::from_str(&pulled.text()).unwrap();
    let data = after["bindings"][BINDING]["data"].clone();
    (row, data, pulled.document)
}

/// The row, and the binding data once its proposal is applied.
async fn refreshed(kind: &str, api: &Value, data: &Value) -> (Value, Value) {
    let (row, _, _) = pull(document(kind, api, data)).await;
    let applied = row["proposal"].get("data").unwrap_or(data).clone();
    (row, applied)
}

/// The choice is reported at `/media` with no proposal and the binding stays as written,
/// and a pull of the resulting document says the same. Gives the row's message.
async fn held(case: &str, kind: &str, api: &Value, data: &Value) -> String {
    let (row, kept, again) = pull(document(kind, api, data)).await;
    assert_eq!(row["status"], "unassessed", "{case}: {row}");
    assert_eq!(
        row["reasonCode"], "openbindings.openapi.media-unmatched",
        "{case}: {row}"
    );
    assert_eq!(
        row["details"]["remedy"]["target"], "/media",
        "{case}: {row}"
    );
    assert!(row.get("proposal").is_none(), "{case}: {row}");
    assert_eq!(&kept, data, "{case}");
    let (second, kept, _) = pull(again).await;
    assert_eq!(second, row, "{case}: a second pull");
    assert_eq!(&kept, data, "{case}: a second pull");
    row["message"].as_str().unwrap_or_default().to_owned()
}

/// Two keys match the choice equally specifically. The row says so, and a supplied body is
/// refused before any request.
async fn tied(kind: &str, version: &str) {
    for required in [false, true] {
        for &method in methods(kind, required) {
            for member in SHAPES {
                let case = format!("{version} {method} {member:?} required={required}");
                let data = binding(method, TIED, member);
                let api = description(version, HERE, method, &TIE, required, false);
                let said = held(&case, kind, &api, &data).await;
                assert!(
                    said.contains("several declared types alike"),
                    "{case}: {said}"
                );

                let seen = Seen::default();
                let provider = OpenApi::default().with_transport(host(seen.clone()));
                let request = BindingRequest::new(document(kind, &api, &data), BINDING);
                let input = format!(r#"{{"{}":{{"a":1}}}}"#, member.unwrap_or("body"));
                let (result, _) = sdk::diagnosed(&provider, request, &[&input]).await;
                let error = result.err().map(|error| error.code().to_owned());
                assert_eq!(error.as_deref(), Some("ERR_REFUSED"), "{case}");
                assert!(seen.borrow().is_empty(), "{case}");
            }
        }
    }
}

/// The operation moved and the choice no longer applies. A native binding would otherwise be
/// written anew at the new path with pull's own type.
async fn moved_and_held(kind: &str, version: &str) {
    for &method in methods(kind, false) {
        for (media, declared) in [(TIED, TIE), (VENDOR, [JSON, OTHER])] {
            let case = format!("{version} {method} {media} under {declared:?}");
            let data = binding(method, media, None);
            let api = description(version, MOVED, method, &declared, false, false);
            held(&case, kind, &api, &data).await;
        }
    }
}

/// The same move with the choice still declared is proposed, and keeps the choice.
async fn moved_and_kept(kind: &str, version: &str) {
    for &method in methods(kind, false) {
        let case = format!("{version} {method}");
        let data = binding(method, VENDOR, None);
        let api = description(version, MOVED, method, &[JSON, VENDOR], false, false);
        let (row, applied) = refreshed(kind, &api, &data).await;
        assert_eq!(row["status"], "stale", "{case}: {row}");
        assert_eq!(applied["path"], MOVED, "{case}: {row}");
        assert_eq!(applied["media"], VENDOR, "{case}: {row}");
    }
}

/// A held choice settles when the description declares it again, or when the author names a
/// declared type. Either way the type stays the one the author wrote.
async fn settled(kind: &str, version: &str) {
    for &method in methods(kind, false) {
        for member in [Some("change"), None] {
            let data = binding(method, VENDOR, member);
            let withdrawn = description(version, HERE, method, &[JSON, OTHER], false, false);
            let case = format!("{version} {method} {member:?}");
            held(&case, kind, &withdrawn, &data).await;

            let restored = description(version, HERE, method, &[JSON, VENDOR], false, false);
            let renamed = binding(method, OTHER, member);
            for (api, data) in [(&restored, &data), (&withdrawn, &renamed)] {
                let (row, applied) = refreshed(kind, api, data).await;
                assert_ne!(
                    row["reasonCode"], "openbindings.openapi.media-unmatched",
                    "{case}: {row}"
                );
                assert_eq!(applied["media"], data["media"], "{case}: {row}");
            }
        }
    }
}

/// A choice a sole `*/*` admits is matched, so another repair goes ahead beside it.
async fn ranged(kind: &str, version: &str) {
    for &method in methods(kind, false) {
        let case = format!("{version} {method}");
        let data = binding(method, VENDOR, Some("change"));
        let api = description(version, HERE, method, &["*/*"], false, true);
        let (row, applied) = refreshed(kind, &api, &data).await;
        assert_eq!(row["status"], "stale", "{case}: {row}");
        assert_eq!(applied["media"], VENDOR, "{case}: {row}");
        assert_eq!(
            applied["input"],
            json!({"query": {"to": "to"}, "body": "change"}),
            "{case}: {row}"
        );
    }
}

/// A member map with no body slot sends no body, yet its unmatched choice still holds back
/// a new required parameter, as it does for POST and PUT.
async fn slotless(kind: &str, version: &str) {
    for &method in methods(kind, false) {
        let case = format!("{version} {method}");
        let mut data = binding(method, VENDOR, None);
        data["input"] = json!({});
        let api = description(version, HERE, method, &[JSON], false, true);
        held(&case, kind, &api, &data).await;
    }
}

/// An operation that takes no body leaves no format to choose, so a refresh proposes
/// removing the slot and `media`. OpenAPI 3.0 ignores the body a DELETE declares.
async fn bodiless(kind: &str, version: &str) {
    let (methods, declared): (&[&str], &[&str]) = match kind {
        KIND_30 => (&["delete"], &[JSON]),
        _ => (methods(kind, false), &[]),
    };
    for &method in methods {
        let case = format!("{version} {method}");
        let data = binding(method, VENDOR, Some("change"));
        let api = description(version, HERE, method, declared, false, false);
        let (row, applied) = refreshed(kind, &api, &data).await;
        assert_eq!(row["status"], "stale", "{case}: {row}");
        assert!(row["proposal"].get("data").is_some(), "{case}: {row}");
        assert!(applied.get("media").is_none(), "{case}: {row}");
        assert!(applied["input"].get("body").is_none(), "{case}: {row}");
    }
}

/// One test per check and kind.
macro_rules! kinds {
    ($($module:ident: $kind:expr, $version:literal;)*) => {$(
        mod $module {
            use super::*;

            #[tokio::test]
            async fn a_tied_choice_is_held_and_never_sent() {
                tied($kind, $version).await;
            }

            #[tokio::test]
            async fn a_move_does_not_replace_an_unmatched_choice() {
                moved_and_held($kind, $version).await;
            }

            #[tokio::test]
            async fn a_move_keeps_a_declared_choice() {
                moved_and_kept($kind, $version).await;
            }

            #[tokio::test]
            async fn a_held_choice_settles_only_as_the_author_wrote_it() {
                settled($kind, $version).await;
            }

            #[tokio::test]
            async fn a_choice_under_a_sole_range_does_not_hold_back_another_repair() {
                ranged($kind, $version).await;
            }

            #[tokio::test]
            async fn an_unmatched_choice_without_a_body_slot_is_held() {
                slotless($kind, $version).await;
            }

            #[tokio::test]
            async fn a_lost_body_still_takes_its_choice_with_it() {
                bodiless($kind, $version).await;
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
