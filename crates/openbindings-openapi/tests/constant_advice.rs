//! What a document preflight and an invocation each say of an OpenAPI 3.2 form that a member map
//! supplies as a constant, in the `body` slot and in the `querystring` slot.
//!
//! The constant is the map's only slot and the server is declared, so a preflight can have the
//! client write the form. In these cases it gives the refusal every call meets, and is ready, or
//! asks for the credential, where a call goes on. A form taken from the input is not known to a
//! preflight, which stays ready. The README says which constants a preflight cannot judge.
//! Run with `--nocapture` to read the record of the constant forms.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_32, OpenApi, Preflight, Refusal, RefusalClass};
use serde_json_compat::{Value, json};

const FORM: &str = "application/x-www-form-urlencoded";

/// The form `{"v": value}`, whose `deepObject` member `v` is declared as `schema`.
struct Case {
    name: &'static str,
    schema: Value,
    value: Value,
    /// Whether the binding holds the `brackets` entry for `v`.
    entry: bool,
    /// The form an invocation sends, or the code it refuses with.
    invoked: Result<&'static str, &'static str>,
}

const DELIMITER: &str = "member name holds a delimiter";

/// Where the refusal of a constant with `code` sends the author: the entry to set or remove, or
/// the refused member of the constant. It is always in the binding data.
fn place(location: &str, code: &str) -> String {
    match (code, location) {
        ("body-unsendable", "querystring") => "/input/querystring/filter/const/v".to_owned(),
        ("body-unsendable", _) => "/input/body/const/v".to_owned(),
        _ => format!("/arrayFormat/{location}/v"),
    }
}

/// The refusal of a constant names its place in the binding data, and quotes neither the caller's
/// input nor the client's count of sources.
fn assert_names_the_binding(location: &str, case: &str, refusal: &Refusal, label: &str) {
    let remedy = refusal.remedy();
    let place = place(location, refusal.code());
    assert_eq!(
        (remedy.kind(), remedy.target()),
        ("bindingData", &*place),
        "{label}"
    );
    let message = refusal.message().unwrap();
    assert!(!message.contains("invocation input"), "{label}: {message}");
    assert!(!message.contains(" source "), "{label}: {message}");
    if case == DELIMITER {
        assert!(
            message.contains("holds a delimiter of its style (OA31-067)"),
            "{label}: {message}"
        );
    }
}

fn cases() -> [Case; 8] {
    let open = json!({"type": "object"});
    let declared = json!({"type": "object", "properties": {"a": {"type": "string"}}});
    let list = json!({"a": ["x", "y"]});
    let nested = json!({"a": {"b": "x"}});
    [
        Case {
            name: "control: ordinary value",
            schema: declared.clone(),
            value: json!({"a": "x"}),
            entry: false,
            invoked: Ok("v%5Ba%5D=x"),
        },
        Case {
            name: "line missing",
            schema: open.clone(),
            value: list.clone(),
            entry: false,
            invoked: Err("array-format-required"),
        },
        Case {
            name: "control: line added",
            schema: open,
            value: list,
            entry: true,
            invoked: Ok("v%5Ba%5D%5B%5D=x&v%5Ba%5D%5B%5D=y"),
        },
        Case {
            name: "entry impossible",
            schema: declared.clone(),
            value: nested.clone(),
            entry: false,
            invoked: Err("body-unsendable"),
        },
        Case {
            name: "control: impossible entry held",
            schema: declared,
            value: nested,
            entry: true,
            invoked: Err("array-format-unusable"),
        },
        // The client refuses the next two for reasons other than a style or an array format.
        Case {
            name: "array item is not one pair",
            schema: json!({"type": "array"}),
            value: json!([{"a": "x", "b": "y"}]),
            entry: false,
            invoked: Err("body-unsendable"),
        },
        Case {
            name: DELIMITER,
            schema: json!({"type": "object"}),
            value: json!({"a[b": "x"}),
            entry: false,
            invoked: Err("body-unsendable"),
        },
        Case {
            name: "control: each array item is one pair",
            schema: json!({"type": "array"}),
            value: json!(["x", "y"]),
            entry: false,
            invoked: Ok("v=x&v=y"),
        },
    ]
}

struct Observed {
    preflight: String,
    /// The refusal the preflight gives, if it gives one.
    foreseen: Option<Refusal>,
    preflight_sent: usize,
    /// The code the call ended with, if it did not complete.
    ended: Option<String>,
    refusal: Option<Refusal>,
    sent: Vec<wire::Wire>,
}

fn described(refusal: &Refusal) -> String {
    let remedy = refusal.remedy();
    format!(
        "refused {} ({:?}) at {} {}",
        refusal.code(),
        refusal.class(),
        remedy.kind(),
        remedy.target()
    )
}

/// Preflight one request, then invoke the same request with `inputs`, on one capturing host. The
/// map's one slot is `slot`.
async fn observe(location: &str, case: &Case, slot: &Value, inputs: &[&str]) -> Observed {
    let observed = observe_secured(location, case, slot, inputs, &json!([]), None).await;
    assert_eq!(observed.ended.is_some(), observed.refusal.is_some());
    observed
}

/// [`observe`] with the operation's `security` and the request's context.
async fn observe_secured(
    location: &str,
    case: &Case,
    slot: &Value,
    inputs: &[&str],
    security: &Value,
    context: Option<&Value>,
) -> Observed {
    let content = json!({(FORM): {
        "schema": {"type": "object", "properties": {"v": case.schema}},
        "encoding": {"v": {"style": "deepObject", "explode": true}}
    }});
    let mut operation = json!({
        "security": security,
        "responses": {"204": {"description": "empty"}}
    });
    let (method, map) = if location == "querystring" {
        operation["parameters"] =
            json!([{"name": "filter", "in": "querystring", "content": content}]);
        ("get", json!({"querystring": {"filter": slot}}))
    } else {
        operation["requestBody"] = json!({"content": content});
        ("post", json!({"body": slot}))
    };
    let api = json!({
        "openapi": "3.2.1",
        "info": {"title": "Constant", "version": "1"},
        "servers": [{"url": "https://example.test"}],
        "components": {"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}},
        "paths": {"/items": {(method): operation}}
    });
    let mut binding = json!({"path": "/items", "method": method, "input": map});
    if case.entry {
        binding["arrayFormat"] = json!({(location): {"v": "brackets"}});
    }

    observe_call(&api, &binding, inputs, context).await
}

/// Preflight one binding of `api`, then invoke it with `inputs`.
async fn observe_call(
    api: &Value,
    binding: &Value,
    inputs: &[&str],
    context: Option<&Value>,
) -> Observed {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let request = sdk::request(KIND_32, &sdk::source_data(api, None), binding, context);
    let (preflight, foreseen) = match sdk::checked_preflight(&provider, &request) {
        Ok(Preflight::Ready) => ("ready".to_owned(), None),
        Ok(Preflight::Refused(refusal)) => (described(&refusal), Some(refusal)),
        Ok(Preflight::Challenge(_)) => ("challenge".to_owned(), None),
        other => (format!("{other:?}"), None),
    };
    let preflight_sent = seen.borrow().len();

    let (result, why) = sdk::diagnosed(&provider, request, inputs).await;
    let ended = result.err().map(|error| error.code().to_string());
    let refusal = why
        .as_ref()
        .filter(|_| ended.as_deref() == Some("ERR_REFUSED"))
        .and_then(|why| sdk::openapi(why).refusal())
        .cloned();
    let sent = seen.borrow()[preflight_sent..].to_vec();
    Observed {
        preflight,
        foreseen,
        preflight_sent,
        ended,
        refusal,
        sent,
    }
}

/// Each map holds one constant and no other slot, so an empty object and no value at all are the
/// only inputs it takes.
#[tokio::test]
async fn a_preflight_of_a_constant_form_says_what_every_call_meets() {
    let mut rows = Vec::new();
    for location in ["body", "querystring"] {
        for case in cases() {
            let constant = json!({"const": {"v": case.value}});
            for inputs in [&["{}"][..], &[]] {
                let observed = observe(location, &case, &constant, inputs).await;
                let invoked = match &observed.refusal {
                    Some(refusal) => described(refusal),
                    None => "completed".to_owned(),
                };
                let label = format!("{location} | {} | input {inputs:?}", case.name);
                println!(
                    "{label} | preflight: {}, {} sent | invocation: {invoked}, {} sent",
                    observed.preflight,
                    observed.preflight_sent,
                    observed.sent.len()
                );
                rows.push((label, location, case.name, case.invoked, observed));
            }
        }
    }

    // Checked only once every row is printed, so a failure here does not cut the record short.
    for (label, location, case, invoked, observed) in rows {
        assert_eq!(observed.preflight_sent, 0, "{label}");
        let code = observed.refusal.as_ref().map(Refusal::code);
        assert_eq!(code, invoked.err(), "{label}");
        // The whole refusal: its code, class, message and remedy.
        assert_eq!(observed.foreseen, observed.refusal, "{label}");
        if let Some(refusal) = &observed.refusal {
            assert_names_the_binding(location, case, refusal, &label);
        }
        let Ok(form) = invoked else {
            assert!(observed.sent.is_empty(), "{label}: {:?}", observed.sent);
            continue;
        };
        assert_eq!(observed.preflight, "ready", "{label}");
        assert_eq!(observed.sent.len(), 1, "{label}: {:?}", observed.sent);
        let (target, body) = if location == "querystring" {
            (format!("https://example.test/items?{form}"), None)
        } else {
            ("https://example.test/items".to_owned(), Some(form))
        };
        assert_eq!(observed.sent[0].target, target, "{label}");
        assert_eq!(observed.sent[0].body.as_deref(), body, "{label}");
    }
}

/// Control: the same forms, taken from an input member. Another input could be sent, so only the
/// call refuses. A held entry that is impossible refuses whatever the value, so it is left out. A
/// member the caller supplied with a delimiter in it keeps the client's own text and code, and the
/// refusal sends the caller to the input.
#[tokio::test]
async fn a_preflight_of_a_form_taken_from_the_input_stays_ready() {
    for location in ["body", "querystring"] {
        for case in cases().iter().filter(|case| !case.entry) {
            let label = format!("{location} | {}", case.name);
            let input = json!({"form": {"v": case.value}}).to_string();
            let observed = observe(location, case, &json!("form"), &[&input]).await;
            assert_eq!(observed.preflight, "ready", "{label}");
            assert_eq!(observed.preflight_sent, 0, "{label}");
            let code = observed.refusal.as_ref().map(Refusal::code);
            let expected = match case.name {
                DELIMITER => Some("request-unbuildable"),
                _ => case.invoked.err(),
            };
            assert_eq!(code, expected, "{label}");
            if case.name == DELIMITER {
                let refusal = observed.refusal.as_ref().unwrap();
                assert_eq!(refusal.remedy().kind(), "input", "{label}");
                let message = refusal.message().unwrap();
                assert!(
                    message.starts_with("Request preparation stopped: ")
                        && message.contains("AmbiguousStyleDelimiter")
                        && message.contains("Correct the invocation input at "),
                    "{label}: {message}"
                );
            }
            let sent = usize::from(case.invoked.is_ok());
            assert_eq!(observed.sent.len(), sent, "{label}");
        }
    }
}

/// A credential cannot repair the form, so a preflight refuses it before asking for one, as a
/// call does. A form the client can write still leaves the preflight asking.
#[tokio::test]
async fn a_constant_form_is_refused_before_a_credential_is_asked_for() {
    let security = json!([{"Token": []}]);
    let held = json!({"credentials": {"https://example.test": {"Token": "fixture-token"}}});
    for location in ["body", "querystring"] {
        for case in cases() {
            let constant = json!({"const": {"v": case.value}});
            for context in [None, Some(&held)] {
                let label = format!("{location} | {} | held {}", case.name, context.is_some());
                let observed =
                    observe_secured(location, &case, &constant, &["{}"], &security, context).await;
                assert_eq!(observed.preflight_sent, 0, "{label}");
                assert_eq!(observed.foreseen, observed.refusal, "{label}");
                if let Some(refusal) = &observed.refusal {
                    assert_names_the_binding(location, case.name, refusal, &label);
                }
                let code = observed.refusal.as_ref().map(Refusal::code);
                assert_eq!(code, case.invoked.err(), "{label}");
                let (preflight, ended, sent) = match (case.invoked, context) {
                    (Err(_), _) => (None, Some("ERR_REFUSED"), 0),
                    (Ok(_), None) => (Some("challenge"), Some("CONTEXT_REQUIRED"), 0),
                    (Ok(_), Some(_)) => (Some("ready"), None, 1),
                };
                if let Some(preflight) = preflight {
                    assert_eq!(observed.preflight, preflight, "{label}");
                }
                assert_eq!(observed.ended.as_deref(), ended, "{label}");
                assert_eq!(observed.sent.len(), sent, "{label}");
            }
        }
    }
}

/// An operation at `/items` with the whole query `filter`, a form of `query`, and the form body
/// `body` if there is one. Its optional `security` is the API key `key`, sent in the query.
fn document(query: Value, body: Option<Value>, security: Value) -> Value {
    let mut operation = json!({
        "parameters": [{"name": "filter", "in": "querystring", "content": {(FORM): query}}],
        "security": security,
        "responses": {"204": {"description": "empty"}}
    });
    if let Some(body) = body {
        operation["requestBody"] = json!({"content": {(FORM): body}});
    }
    json!({
        "openapi": "3.2.1",
        "info": {"title": "Constant", "version": "1"},
        "servers": [{"url": "https://example.test"}],
        "components": {
            "schemas": {},
            "securitySchemes": {"Key": {"type": "apiKey", "in": "query", "name": "key"}}
        },
        "paths": {"/items": {"post": operation}}
    })
}

/// No constant could be sent under a member schema whose reference is broken, so the refusal
/// names the description and not the constant.
#[tokio::test]
async fn a_broken_member_reference_is_a_fault_of_the_description() {
    let query = json!({"schema": {
        "type": "object",
        "properties": {"v": {"$ref": "#/components/schemas/Absent"}}
    }});
    let api = document(query, None, json!([]));
    let map = json!({"querystring": {"filter": {"const": {"v": "x"}}}});
    let binding = json!({"path": "/items", "method": "post", "input": map});
    let observed = observe_call(&api, &binding, &["{}"], None).await;
    assert_eq!(observed.foreseen, observed.refusal);
    let refusal = observed.refusal.expect("a refusal");
    let message = refusal.message().unwrap();
    assert_eq!(refusal.code(), "request-unbuildable");
    assert_eq!(refusal.class(), Some(RefusalClass::Unusable));
    assert_eq!(refusal.remedy().kind(), "description", "{message}");
    let member = "/paths/~1items/post/parameters/0/content/application~1x-www-form-urlencoded\
                  /schema/properties/v";
    let target = refusal.remedy().target();
    assert!(target.starts_with(member), "{target}");
    let said = "The description of the form member \"v\" holds a reference that does not resolve.";
    assert!(message.starts_with(said), "{message}");
    assert!(message.contains(target), "{message}");
    assert!(!message.contains(" source "), "{message}");
    assert!(observed.sent.is_empty());
}

/// Two schemas claim the identity a member refers to. The client's reason holds a source number
/// that differs between a preflight and a call, so the refusal leaves it out.
#[tokio::test]
async fn a_duplicated_member_identity_reads_the_same_in_a_preflight_and_a_call() {
    let identity = "https://example.test/s";
    let query = json!({"schema": {
        "type": "object",
        "properties": {"v": {"$ref": identity}}
    }});
    let mut api = document(query, None, json!([]));
    api["components"]["schemas"] = json!({
        "A": {"$id": identity, "type": "string"},
        "B": {"$id": identity, "type": "integer"}
    });
    let map = json!({"querystring": {"filter": {"const": {"v": "x"}}}});
    let binding = json!({"path": "/items", "method": "post", "input": map});
    let observed = observe_call(&api, &binding, &["{}"], None).await;
    assert_eq!(observed.foreseen, observed.refusal);
    let refusal = observed.refusal.expect("a refusal");
    let message = refusal.message().unwrap();
    assert_eq!(refusal.code(), "request-unbuildable", "{message}");
    assert_eq!(refusal.remedy().kind(), "description", "{message}");
    assert!(message.contains("form member \"v\""), "{message}");
    assert!(message.contains("IdentityCollision"), "{message}");
    assert!(!message.contains("SourceContext"), "{message}");
    assert!(observed.sent.is_empty());
}

/// A member a credential supplies is not the constant's, though it is sent in the same query. Its
/// refusals keep the code, words and place they had, and a preflight does not foresee them.
#[tokio::test]
async fn a_refused_credential_member_is_not_one_of_the_constant() {
    let held = json!({"credentials": {"https://example.test": {"Key": "fixture-key"}}});
    let map = json!({"querystring": {"filter": {"const": {"v": "x"}}}});
    let binding = json!({"path": "/items", "method": "post", "input": map});
    for (key, encoding, code, place, said) in [
        (
            json!({"type": "string"}),
            json!({"style": "spaceDelimited", "explode": false}),
            "body-unsendable",
            ("context", "/credentials"),
            "The form member \"key\" cannot be written in its style and array format (OA31-059).",
        ),
        (
            json!({"$ref": "#/components/schemas/Absent"}),
            json!({}),
            "request-unbuildable",
            ("bindingData", "/input/querystring/filter/const"),
            "Request preparation stopped: the referenced value does not exist: MissingReference",
        ),
    ] {
        let query = json!({
            "schema": {"type": "object", "properties": {"v": {"type": "string"}, "key": key}},
            "encoding": {"key": encoding}
        });
        let api = document(query, None, json!([{"Key": []}]));
        let observed = observe_call(&api, &binding, &["{}"], Some(&held)).await;
        assert_eq!(observed.preflight, "ready", "{code}");
        let refusal = observed.refusal.expect("a refusal");
        let message = refusal.message().unwrap();
        assert_eq!(refusal.code(), code, "{message}");
        let remedy = refusal.remedy();
        assert_eq!((remedy.kind(), remedy.target()), place, "{message}");
        assert!(message.starts_with(said), "{message}");
        assert!(observed.sent.is_empty(), "{message}");
    }
}

/// One form is a constant and the other is the caller's. Whichever holds the delimiter is the one
/// its refusal names, and a preflight foresees only the constant's.
#[tokio::test]
async fn a_constant_form_beside_a_form_of_the_caller_is_told_apart() {
    let form = json!({
        "schema": {"type": "object", "properties": {"v": {"type": "object"}}},
        "encoding": {"v": {"style": "deepObject", "explode": true}}
    });
    let api = document(form.clone(), Some(form), json!([]));
    let good = json!({"v": {"a": "x"}});
    let bad = json!({"v": {"a[b": "x"}});
    for location in ["body", "querystring"] {
        for constant_is_bad in [true, false] {
            let label = format!("constant {location} | constant is bad: {constant_is_bad}");
            let (constant, supplied) = if constant_is_bad {
                (&bad, &good)
            } else {
                (&good, &bad)
            };
            let map = if location == "body" {
                json!({"body": {"const": constant}, "querystring": {"filter": "form"}})
            } else {
                json!({"body": "form", "querystring": {"filter": {"const": constant}}})
            };
            let binding = json!({"path": "/items", "method": "post", "input": map});
            let input = json!({"form": supplied}).to_string();
            let observed = observe_call(&api, &binding, &[&input], None).await;
            assert!(observed.sent.is_empty(), "{label}");
            let refusal = observed.refusal.as_ref().expect("a refusal");
            if constant_is_bad {
                assert_eq!(observed.foreseen, observed.refusal, "{label}");
                assert_eq!(refusal.code(), "body-unsendable", "{label}");
                assert_names_the_binding(location, DELIMITER, refusal, &label);
            } else {
                assert_eq!(observed.preflight, "ready", "{label}");
                assert_eq!(refusal.code(), "request-unbuildable", "{label}");
                assert_eq!(refusal.remedy().kind(), "input", "{label}");
            }
        }
    }
}
