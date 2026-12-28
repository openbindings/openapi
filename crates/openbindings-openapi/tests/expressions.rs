//! Bindings whose `input`, `output` or `failure` is a JSONata expression: what each one
//! sees, what its result becomes, when it runs, and what a person reads when it does not
//! give one.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::{
    BindingInvokerExt, CancellationToken, InvocationError, OperationRequest, OutputEvent,
};
use openbindings_openapi::{
    CODE_RESPONSE, CODE_STATUS, KIND_30, KIND_31, KIND_32, MessageSpan, OpenApi, Preflight,
};
use serde_json_compat::{Value, json};
use std::{cell::RefCell, rc::Rc};

const KINDS: [(&str, &str); 3] = [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")];
const ORIGIN: &str = "https://orders.example.test";

fn source(version: &str) -> String {
    let json_body = json!({"application/json": {}});
    let document = json!({
        "openapi": version,
        "info": {"title": "Orders", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}},
        "paths": {
            "/orders": {
                "get": {
                    "parameters": [{"name": "q", "in": "query", "schema": {"type": "string"}}],
                    "responses": {"200": {"description": "ok", "content": json_body}}
                },
                "post": {
                    "requestBody": {"required": true, "content": json_body},
                    "responses": {"200": {"description": "ok", "content": json_body}}
                }
            },
            "/secured": {"get": {
                "security": [{"Token": []}],
                "parameters": [{"name": "q", "in": "query", "schema": {"type": "string"}}],
                "responses": {"200": {"description": "ok", "content": json_body}}
            }}
        }
    });
    json!({"document": document.to_string()}).to_string()
}

/// A reply, as a status, headers and octets.
type Reply = (u16, Vec<(&'static str, &'static str)>, &'static str);
/// Each request sent: its target and content.
type Sent = Rc<RefCell<Vec<(String, String)>>>;

fn json_reply(status: u16, body: &'static str) -> Reply {
    (status, vec![("Content-Type", "application/json")], body)
}

fn answering(reply: Reply, sent: &Sent) -> OpenApi<impl openbindings_openapi::Transport + use<>> {
    let sent = sent.clone();
    OpenApi::default().with_transport(move |request: PreparedRequest, cancel: Cancellation| {
        let ((status, headers, body), sent) = (reply.clone(), sent.clone());
        async move {
            let host = HostCapabilities::programmable();
            request
                .invoke(cancel, &host, move |wire, _| async move {
                    let content = wire.body().map(|b| b.to_vec()).unwrap_or_default();
                    sent.borrow_mut().push((
                        wire.target().to_owned(),
                        String::from_utf8(content).unwrap(),
                    ));
                    let headers = headers
                        .into_iter()
                        .map(|(name, value)| Header::new(name, value.as_bytes()))
                        .collect();
                    let (body, whole) = (body.as_bytes().into(), BodyState::Complete);
                    let mut response =
                        ResponseInput::new(status, headers, body, whole, Provenance::Wire);
                    response.header_delivery = HeaderDelivery::Complete;
                    TransportResult {
                        response: Some(response),
                        upload: UploadState::Complete,
                        error_detail: None,
                    }
                })
                .await
        }
    })
}

struct Called {
    result: Result<Vec<String>, InvocationError>,
    /// The sentence for people, and its reason code.
    said: Option<(String, String)>,
    class: Option<&'static str>,
    /// The diagnostic as `Debug` prints it, and its remedy's target.
    debug: String,
    target: Option<String>,
    sent: Vec<(String, String)>,
}
impl Called {
    /// The terminal code, reason, refusal class and sentence of a call with no result.
    fn stopped(&self) -> (&str, &str, Option<&str>, &str) {
        let (code, sentence) = self.said.as_ref().expect("a diagnostic");
        let terminal = self.result.as_ref().unwrap_err().code();
        (terminal, code, self.class, sentence)
    }
}

async fn call((kind, version): (&str, &str), data: Value, inputs: &[&str], reply: Reply) -> Called {
    let sent = Sent::default();
    let request = sdk::request(kind, &source(version), &data, None);
    let (result, why) = sdk::diagnosed(&answering(reply, &sent), request, inputs).await;
    let why = why.as_ref().map(sdk::openapi);
    Called {
        result,
        said: why.and_then(|why| {
            let refused = why.refusal().map(|refusal| refusal.code());
            let code = refused.or_else(|| why.response_reason().map(|reason| reason.code()))?;
            Some((code.to_owned(), why.to_string()))
        }),
        class: why.and_then(|why| why.class()).map(|class| class.as_str()),
        debug: format!("{why:?}"),
        target: why
            .and_then(|why| why.refusal())
            .map(|refusal| refusal.remedy().target().to_owned()),
        sent: sent.take(),
    }
}
fn orders(method: &str, member: &str, expression: &str) -> Value {
    let mut data = json!({"path": "/orders", "method": method});
    data[member] = json!(expression);
    data
}

#[tokio::test]
async fn the_guide_example_reshapes_a_flat_input_into_a_nested_body() {
    let guide = include_str!("../README.md");
    let shown = |start: &str| {
        let text = &guide[guide.find(start).expect("the guide shows the example")..];
        text[..text.find("\n```").unwrap()].to_owned()
    };
    let data: Value =
        serde_json_compat::from_str(&shown(r#"{"path": "/orders", "method": "post""#)).unwrap();
    let input = shown(r#"{"sku": "A-1""#);
    let body: Value = serde_json_compat::from_str(&shown(r#"{"item": {"sku": "A-1""#)).unwrap();
    for kind in KINDS {
        let called = call(
            kind,
            data.clone(),
            &[&input],
            json_reply(200, r#"{"id":"o-1"}"#),
        )
        .await;
        assert_eq!(called.result.unwrap(), [r#"{"id":"o-1"}"#]);
        let [(target, content)] = &called.sent[..] else {
            panic!("one request")
        };
        assert_eq!(target, &format!("{ORIGIN}/orders"));
        assert_eq!(serde_json_compat::from_str::<Value>(content).unwrap(), body);
    }
}

#[tokio::test]
async fn a_response_expression_sees_the_value_the_status_and_the_headers() {
    let view = r#"{"id": id, "status": $status, "type": $headers."content-type"}"#;
    for kind in KINDS {
        for (member, status) in [("output", 201), ("failure", 404)] {
            let reply = json_reply(status, r#"{"id":"o-1"}"#);
            let called = call(kind, orders("get", member, view), &["{}"], reply).await;
            let expected = format!(r#"{{"id":"o-1","status":{status},"type":"application/json"}}"#);
            assert_eq!(called.result.unwrap(), [expected], "{member}");
        }
    }
}

#[tokio::test]
async fn an_undefined_result_has_its_own_meaning_in_each_member() {
    for kind in KINDS {
        // No native input, no value, and a status the binding does not map.
        let called = call(
            kind,
            orders("get", "input", "none"),
            &["{}"],
            json_reply(200, "1"),
        )
        .await;
        assert_eq!(called.result.unwrap(), ["1"]);
        assert_eq!(called.sent[0].0, format!("{ORIGIN}/orders"));
        let called = call(
            kind,
            orders("get", "output", "none"),
            &["{}"],
            json_reply(200, "1"),
        )
        .await;
        assert_eq!(called.result.unwrap(), [""; 0]);
        let called = call(
            kind,
            orders("get", "failure", "none"),
            &["{}"],
            json_reply(404, "1"),
        )
        .await;
        assert_eq!(called.result.unwrap_err().code(), CODE_STATUS);
        // Null and false are values.
        for value in ["null", "false"] {
            for (member, status) in [("output", 200), ("failure", 500)] {
                let reply = json_reply(status, "1");
                let called = call(kind, orders("get", member, value), &["{}"], reply).await;
                assert_eq!(called.result.unwrap(), [value], "{member}");
            }
        }
    }
}

#[tokio::test]
async fn a_failure_expression_can_map_a_response_whose_content_cannot_be_read() {
    let data = orders("get", "failure", "$exists($) ? 'read' : $status");
    for kind in KINDS {
        for body in ["{", ""] {
            let called = call(kind, data.clone(), &["{}"], json_reply(502, body)).await;
            assert_eq!(called.result.unwrap(), ["502"], "{body:?}");
        }
        // A 407 comes from the proxy, so the expression never sees it.
        let called = call(kind, data.clone(), &["{}"], json_reply(407, "1")).await;
        assert_eq!(called.result.unwrap_err().code(), CODE_STATUS);
    }
}

#[tokio::test]
async fn a_text_that_is_no_expression_refuses_before_the_input_is_read() {
    for (kind, version) in KINDS {
        for member in ["input", "output", "failure"] {
            let data = orders("get", member, "$.secret +");
            let sent = Sent::default();
            let provider = answering(json_reply(200, "1"), &sent);
            let request = sdk::request(kind, &source(version), &data, None);
            let Preflight::Refused(refusal) = provider
                .preflight_details(&request, &CancellationToken::new())
                .unwrap()
            else {
                panic!("a preflight refuses the binding")
            };
            let sentence = format!(
                "The binding data is not valid: {member} is not a JSONata expression (OA31-024). Correct binding data at \"/{member}\"."
            );
            assert_eq!(refusal.code(), "binding-data-invalid");
            assert_eq!(refusal.message(), Some(sentence.as_str()));
            // The call ends while its input is still open and nothing has been supplied.
            let call = provider.invoke(request, CancellationToken::new()).unwrap();
            let control = call.control();
            let (_open, mut output) = call.split();
            let Some(OutputEvent::Error(error)) = output.next().await else {
                panic!("the call ends")
            };
            assert_eq!(error.code(), "ERR_REFUSED");
            let why = control.diagnostic().unwrap();
            assert_eq!(sdk::openapi(&why).to_string(), sentence);
            assert!(sent.borrow().is_empty());
        }
    }
}

#[tokio::test]
async fn an_input_expression_runs_before_a_challenge() {
    let data = |expression| json!({"path": "/secured", "method": "get", "input": expression});
    for kind in KINDS {
        let called = call(
            kind,
            data("{'query': {'q': word}}"),
            &["{}"],
            json_reply(200, "1"),
        )
        .await;
        assert_eq!(called.result.unwrap_err().code(), "CONTEXT_REQUIRED");
        assert!(called.sent.is_empty());
        let called = call(kind, data("$error('no')"), &["{}"], json_reply(200, "1")).await;
        assert_eq!(called.stopped().1, "expression-failed");
        assert!(called.sent.is_empty());
    }
}

#[tokio::test]
async fn a_failed_expression_is_said_by_member_and_never_shows_a_value() {
    const SECRET: &str = "hunter2-9";
    let input = format!(r#"{{"word": "{SECRET}"}}"#);
    for kind in KINDS {
        let failing = orders("get", "input", "$error(word)");
        let called = call(kind, failing, &[&input], json_reply(200, "1")).await;
        assert_eq!(
            called.stopped(),
            (
                "ERR_REFUSED",
                "expression-failed",
                Some("cannotBeSent"),
                "The call cannot be sent because the binding's input expression failed (OA31-052). Correct the expression at /input, or the value it reads."
            )
        );
        assert!(called.sent.is_empty());
        for (member, status) in [("output", 200), ("failure", 404)] {
            let reply = json_reply(status, r#"{"word": "hunter2-9"}"#);
            let called = call(kind, orders("get", member, "$error(word)"), &["{}"], reply).await;
            let (terminal, code, class, sentence) = called.stopped();
            assert_eq!(
                (terminal, code, class),
                (CODE_RESPONSE, "expression-failed", None)
            );
            assert!(sentence.contains(&format!("the binding's {member} expression failed (OA31-052). Correct the expression at /{member}, or the value it reads.")), "{sentence}");
            assert!(!sentence.contains(SECRET), "{sentence}");
        }
        // A name the expression takes from a value is a value.
        let computed = orders("get", "input", "{'query': {word: 1}}");
        let called = call(kind, computed, &[&input], json_reply(200, "1")).await;
        let (_, code, _, sentence) = called.stopped();
        assert_eq!(code, "parameter-undeclared");
        assert!(
            sentence.starts_with(
                "The binding's input expression makes a request that cannot be sent. "
            ),
            "{sentence}"
        );
        assert!(
            sentence.ends_with("Correct the expression at /input, or the value it reads."),
            "{sentence}"
        );
        assert!(!sentence.contains(SECRET), "{sentence}");
        // However short, and whatever else the expression holds.
        let computed = orders("get", "input", "{'query': {word: 'for'}}");
        let short = call(kind, computed, &[r#"{"word": "or"}"#], json_reply(200, "1")).await;
        assert!(
            !short.stopped().3.contains("\"or\""),
            "{}",
            short.stopped().3
        );
        // Where a name came from is not told by its spelling: one the expression writes,
        // one the input holds and one the description declares are all masked.
        for (expression, input) in [
            ("{'query': {'nope': word}}", input.as_str()),
            ("{'query': {$keys($)[0]: 1}}", r#"{"zz-name": 1}"#),
            (
                "{'query': {$keys(deep)[0]: 1}}",
                r#"{"deep": {"zz-name": 1}, "zz-name": 2}"#,
            ),
        ] {
            let data = orders("get", "input", expression);
            let called = call(kind, data, &[input], json_reply(200, "1")).await;
            for shown in [called.stopped().3, &called.debug] {
                for name in ["nope", "zz-name", SECRET] {
                    assert!(!shown.contains(name), "{expression}: {shown}");
                }
            }
        }
    }
}

#[tokio::test]
async fn the_words_of_an_expression_refusal_are_fixed() {
    let request = sdk::request(
        KIND_31,
        &source("3.1.2"),
        &orders("get", "input", "$error('no')"),
        None,
    );
    let provider = answering(json_reply(200, "1"), &Sent::default());
    let (_, why) = sdk::diagnosed(&provider, request, &["{}"]).await;
    let why = why.unwrap();
    let spans = sdk::openapi(&why).message_spans().unwrap();
    assert!(
        spans
            .iter()
            .all(|span| matches!(span, MessageSpan::Fixed(_)))
    );
}

#[tokio::test]
async fn an_output_that_fails_the_operation_schema_is_delivered_unchanged() {
    for (kind, version) in KINDS {
        let sent = Sent::default();
        let invoker = sdk::operations(answering(json_reply(200, r#"{"id":"o-1"}"#), &sent));
        let source: Value = serde_json_compat::from_str(&source(version)).unwrap();
        let document = json!({
            "openbindings": "0.2.0",
            "operations": {"read": {"output": {"type": "integer"}}},
            "sources": {"api": {"kind": kind, "data": source}},
            "bindings": {"read.api": {
                "operation": "read", "source": "api", "data": orders("get", "output", "id")
            }}
        });
        let request = OperationRequest::operation(sdk::conformant(&document.to_string()), "read");
        let (values, outcome) = sdk::operate(&invoker, request, &[]).await;
        outcome.unwrap();
        assert_eq!(values, [r#""o-1""#]);
    }
}

#[tokio::test]
async fn a_repeated_member_is_said_without_a_name_of_the_input() {
    for kind in KINDS {
        let data = orders("get", "input", "$");
        let repeated = r#"{"query": {"q": 1}, "zz-name": {"zz-name": 1, "zz-name": 2}}"#;
        let called = call(kind, data, &[repeated], json_reply(200, "1")).await;
        let (_, code, _, sentence) = called.stopped();
        assert_eq!(code, "input-duplicate-name");
        assert!(!sentence.contains("zz-name"), "{sentence}");
        assert!(!called.debug.contains("zz-name"), "{}", called.debug);
        assert_eq!(called.target.as_deref(), Some(""));
    }
}

#[tokio::test]
async fn querystring_is_a_member_of_the_native_request_only_in_3_2() {
    for kind in KINDS {
        let data = orders("get", "input", "{'querystring': {}}");
        let called = call(kind, data, &["{}"], json_reply(200, "1")).await;
        if kind.0 == KIND_32 {
            assert!(called.result.is_ok(), "{}", kind.0);
        } else {
            assert_eq!(called.stopped().1, "input-not-native", "{}", kind.0);
            assert!(called.sent.is_empty());
        }
    }
}

#[tokio::test]
async fn a_response_that_is_only_informational_never_reaches_an_expression() {
    for kind in KINDS {
        for member in ["output", "failure"] {
            let data = orders("get", member, "$status");
            let called = call(kind, data, &["{}"], (103, vec![], "")).await;
            assert!(called.said.is_none(), "{member}");
            let error = called.result.unwrap_err();
            assert_eq!(error.code(), InvocationError::execution_failed().code());
        }
    }
}

#[tokio::test]
async fn static_declines_prevent_dispatch_but_response_values_are_known_only_afterwards() {
    for kind in KINDS {
        let known = call(
            kind,
            orders("get", "output", "$count(?)(1)"),
            &["{}"],
            json_reply(200, "{}"),
        )
        .await;
        assert!(known.sent.is_empty());
        assert_eq!(known.stopped().0, "ERR_REFUSED");
        assert_eq!(known.stopped().1, "expression-declined");
        assert_eq!(known.target.as_deref(), Some("/output"));

        for (member, status) in [("output", 200), ("failure", 400)] {
            let late = call(
                kind,
                orders("get", member, "$average(values)"),
                &["{}"],
                json_reply(status, r#"{"values":[1e308,1e308]}"#),
            )
            .await;
            assert_eq!(late.sent.len(), 1);
            assert_eq!(late.stopped().0, CODE_RESPONSE);
            assert_eq!(late.stopped().1, "expression-declined");
            assert!(!late.stopped().3.contains("1e308"));
        }
    }
}

#[tokio::test]
async fn runtime_limits_and_declines_stop_at_the_transform_that_uses_them() {
    for kind in KINDS {
        for (expr, reason) in [
            (
                "($down:=function($n){$n=0 ? 0 : $down($n - 1)};$down(10000000))",
                "expression-limit",
            ),
            (
                "($x:=1;$read:=function(){$x};[$x:=2,$read()][1])",
                "expression-declined",
            ),
            (
                "($o:={'a':1};$clone:=function($v){$v};$o ~> |$|{'b':2}|)",
                "expression-declined",
            ),
        ] {
            for (member, status) in [("input", 200), ("output", 200), ("failure", 429)] {
                let called = call(
                    kind,
                    orders("get", member, expr),
                    if member == "input" {
                        &[r#"{"secret":"private-marker"}"#]
                    } else {
                        &["{}"]
                    },
                    json_reply(status, r#"{"q":"private-marker"}"#),
                )
                .await;
                let before = member == "input";
                assert_eq!(called.sent.len(), usize::from(!before), "{member} {reason}");
                let (code, cause, _, sentence) = called.stopped();
                assert_eq!(code, if before { "ERR_REFUSED" } else { CODE_RESPONSE });
                assert_eq!(cause, reason, "{member}");
                assert!(sentence.contains(member));
                assert!(!sentence.contains("private-marker"));
                assert!(!called.debug.contains("private-marker"));
            }
        }
    }
}

#[tokio::test]
async fn only_an_explicit_transform_discards_a_value_with_a_false_schema() {
    for (kind, version) in KINDS {
        let source: Value = serde_json_compat::from_str(&source(version)).unwrap();
        for (reply, operation, transform, expected, error) in [
            (
                (200, vec![("Content-Type", "text/plain")], ""),
                json!({}),
                None,
                Some(r#""""#),
                None,
            ),
            (
                (200, vec![("Content-Type", "text/plain")], ""),
                json!({"output":false}),
                None,
                Some(r#""""#),
                None,
            ),
            (
                (200, vec![("Content-Type", "text/plain")], ""),
                json!({"output":false}),
                Some("()"),
                None,
                None,
            ),
            (
                json_reply(200, r#"{"discard":true}"#),
                json!({"output":false}),
                Some("()"),
                None,
                None,
            ),
            (
                json_reply(200, "null"),
                json!({"output":false}),
                Some("()"),
                None,
                None,
            ),
            (
                json_reply(204, ""),
                json!({"output":false}),
                None,
                None,
                None,
            ),
            (
                json_reply(200, ""),
                json!({"output":false}),
                Some("()"),
                None,
                Some(CODE_RESPONSE),
            ),
            (
                json_reply(500, "1"),
                json!({"output":false}),
                Some("()"),
                None,
                Some(CODE_STATUS),
            ),
        ] {
            let sent = Sent::default();
            let invoker = sdk::operations(answering(reply.clone(), &sent));
            let mut data = json!({"path":"/orders","method":"get"});
            if let Some(expression) = transform {
                data["output"] = json!(expression);
            }
            let document = json!({
                "openbindings":"0.2.0",
                "operations":{"read":operation},
                "sources":{"api":{"kind":kind,"data":source}},
                "bindings":{"read.api":{"operation":"read","source":"api","data":data}}
            });
            let request =
                OperationRequest::operation(sdk::conformant(&document.to_string()), "read");
            let (values, outcome) = sdk::operate(&invoker, request, &[]).await;
            assert_eq!(
                outcome.as_ref().err().map(|e| e.code()),
                error,
                "{kind} {reply:?} {transform:?} {outcome:?}"
            );
            assert_eq!(
                values,
                expected.into_iter().collect::<Vec<_>>(),
                "{kind} {reply:?} {transform:?}"
            );
            assert_eq!(sent.borrow().len(), 1);
        }
    }
}

#[tokio::test]
async fn a_fixed_writer_feature_survives_a_matching_expression_member() {
    use openbindings_openapi::RefusalClass;
    let forms = ["multipart/form-data", "application/x-www-form-urlencoded"];
    let binding = json!({"path":"/accept","method":"post","input":"{'body': parcel}"});
    for member in ["field", "form", "content"] {
        let input = json!({"parcel":{(member):{"note":"example"}}}).to_string();
        for outer in forms {
            for inner in forms {
                let api = json!({
                    "openapi":"3.1.2", "info":{"title":"Forms","version":"1"},
                    "servers":[{"url": ORIGIN}],
                    "paths":{"/accept":{"post":{
                        "requestBody":{"required":true,"content":{(outer):{
                            "schema":{"type":"object","properties":{(member):{"type":"object","properties":{"note":{"type":"string"}}}}},
                            "encoding":{(member):{"contentType":inner}}
                        }}},
                        "responses":{"200":{"description":"Received"}}
                    }}}
                });
                let sent = Sent::default();
                let request = sdk::request(KIND_31, &sdk::source_data(&api, None), &binding, None);
                let (result, why) =
                    sdk::diagnosed(&answering(json_reply(200, "{}"), &sent), request, &[&input])
                        .await;
                assert!(sent.borrow().is_empty(), "{member} {outer} {inner}");
                assert!(result.is_err(), "{member} {outer} {inner}");
                let refusal = sdk::openapi(why.as_ref().unwrap()).refusal().unwrap();
                assert_eq!(refusal.code(), "body-unsendable");
                assert_eq!(refusal.class(), Some(RefusalClass::NotSupported));
                assert_eq!(refusal.remedy().kind(), "implementation");
                let message = refusal.message().unwrap();
                assert!(message.contains("member at [redacted]"), "{message}");
                assert!(!message.contains(&format!("/body/{member}")), "{message}");
                assert!(!message.contains("example"), "{message}");
                assert_eq!(
                    refusal.remedy().target(),
                    "nested form content",
                    "{member} {outer} {inner}"
                );
            }
        }
    }
}
