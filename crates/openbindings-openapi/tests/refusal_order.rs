//! Refusals the kinds decide before any context is asked for (OA31-057): a defect of the
//! binding, the target or the input ends a call `ERR_REFUSED` before a server or credential
//! challenge, whatever the context lacks. A defect
//! that holds whatever the input also makes a preflight refuse, and a pull leave the target
//! out. Each case runs twice: with two effective servers and no `server` in context, and
//! with a credentialed security alternative and no credential.
#[path = "support/sdk.rs"]
mod sdk;
use sdk::{Call, TestCall};
#[path = "support/wire.rs"]
mod wire;
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvokerExt, CancellationToken};
use openbindings_openapi::{KIND_31, OpenApi};
use serde_json_compat::{Value, json};
use wire::{Seen, host};

const ORIGIN: &str = "https://order.example.test";

/// What a call would ask for if nothing refused first.
#[derive(Clone, Copy, Debug)]
enum Ask {
    /// Two effective servers and no `server` in context.
    Server,
    /// One server, a bearer alternative and no credential in context.
    Credential,
}
const ASKS: [Ask; 2] = [Ask::Server, Ask::Credential];

/// A document with one target, `method` at `path`, that asks for `ask` when nothing refuses
/// first. `security`, when given, is the document's security in place of the bearer one.
fn document(
    ask: Ask,
    path: &str,
    method: &str,
    operation: Value,
    security: Option<Value>,
) -> Value {
    let mut document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Order", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {
            "Token": {"type": "http", "scheme": "bearer"},
            "Key": {"type": "apiKey", "in": "query", "name": "api_key"}
        }},
        "paths": {path: {method: operation}}
    });
    if let Some(security) = security {
        document["security"] = security;
    }
    match ask {
        Ask::Server => {
            document["servers"] = json!([{"url": ORIGIN}, {"url": "https://other.example.test"}]);
        }
        Ask::Credential if document.get("security").is_none() => {
            document["security"] = json!([{"Token": []}]);
        }
        Ask::Credential => {}
    }
    document
}

/// One case: a document, a binding, the context, an input the call refuses, and an input it
/// would not, which meets the challenge instead.
struct Case<'a> {
    name: &'a str,
    document: Value,
    binding: Value,
    context: Option<Value>,
    refused: Option<&'a str>,
    challenged: Option<&'a str>,
    reason: &'a str,
    /// Whether the defect holds whatever the input, so a preflight refuses too.
    every_input: bool,
}

async fn check(case: Case<'_>) {
    let Case {
        name,
        document,
        binding,
        context,
        refused,
        challenged,
        reason,
        every_input,
    } = case;
    let data = sdk::source_data(&document, None);
    let kind = kind_of(&document);
    let request = || sdk::request(kind, &data, &binding, context.as_ref());
    let parse = |text: Option<&str>| text.map(|t| JsonValue::parse(t).unwrap());
    let provider = OpenApi::default();
    // The reason outside the portable record.
    let value = parse(refused);
    let decided = provider.call_result(&request(), value.as_ref()).await;
    assert!(
        matches!(decided, Ok(Call::Refused(ref r)) if r.code() == reason),
        "{name}: {decided:?}"
    );
    // The call completes with the portable record alone and sends nothing.
    let seen = Seen::default();
    let calling = OpenApi::default().with_transport(host(seen.clone()));
    let inputs: Vec<&str> = refused.into_iter().collect();
    let (_, terminal) = sdk::drive(&calling, request(), &inputs).await;
    let error = terminal.unwrap_err();
    assert_eq!(error.code(), "ERR_REFUSED", "{name}");
    assert!(error.data().is_none(), "{name}");
    assert!(seen.borrow().is_empty(), "{name}");
    // Without the defect, the same call meets the challenge, so the refusal came first.
    if let Some(challenged) = challenged {
        let value = parse(Some(challenged));
        let decided = provider.call_result(&request(), value.as_ref()).await;
        assert!(
            matches!(decided, Ok(Call::Challenge(_))),
            "{name}: without the defect, {decided:?}"
        );
    }
    // A preflight reads no input: it refuses when every call does, and otherwise predicts the
    // challenge.
    let predicted = calling
        .preflight(request(), CancellationToken::new())
        .unwrap()
        .await;
    if every_input {
        assert_eq!(
            predicted.map(|_| ()).unwrap_err().code(),
            "ERR_REFUSED",
            "{name}"
        );
    } else {
        assert!(matches!(predicted, Ok(Some(_))), "{name}: {predicted:?}");
    }
}

/// Supply the context that the ordering test withholds and inspect the request that is sent.
async fn recorded(doc: &Value, binding: &Value, input: &str) -> wire::Wire {
    let seen = Seen::default();
    let host = OpenApi::default().with_transport(host(seen.clone()));
    let context =
        json!({"server":{"baseUrl":ORIGIN},"credentials":{ORIGIN:{"Token":"test-token"}}});
    wire::call_bound(
        &host,
        &wire::source(kind_of(doc), doc, None),
        binding,
        &[input],
        Some(&context),
    )
    .await
    .unwrap();
    assert_eq!(seen.borrow().len(), 1);
    seen.borrow_mut().pop().unwrap()
}

async fn encoded_part(doc: &Value, input: &str, media_branch: bool) {
    let wire = recorded(doc, &json!({"path":"/upload","method":"post"}), input).await;
    let boundary = wire
        .header("content-type")
        .unwrap()
        .split_once("boundary=")
        .unwrap()
        .1;
    let media_headers = if media_branch {
        "; filename=\"blob\"\r\nContent-Type: application/octet-stream"
    } else {
        ""
    };
    assert_eq!(
        wire.body.as_deref().unwrap(),
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"v\"{media_headers}\r\nContent-Transfer-Encoding: base64\r\n\r\nAAE=\r\n--{boundary}--\r\n"
        )
    );
}
/// The kind a document's `openapi` version names.
fn kind_of(document: &Value) -> &'static str {
    match document["openapi"].as_str().and_then(|v| v.get(..3)) {
        Some("3.0") => openbindings_openapi::KIND_30,
        Some("3.2") => openbindings_openapi::KIND_32,
        _ => KIND_31,
    }
}

/// The pull's report entry omitting the target at `pointer`.
async fn omission(document: &Value, pointer: &str) -> Value {
    let data = sdk::source_data(document, None);
    let result = sdk::pulled(&OpenApi::default(), kind_of(document), &data).await;
    sdk::result_json(&result)["report"]["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["details"]["target"] == pointer)
        .cloned()
        .unwrap()
}

/// The pull's omissions for a document: each target pointer with its reason code.
async fn omitted(document: &Value) -> Vec<(String, String)> {
    let data = sdk::source_data(document, None);
    let result = sdk::pulled(&OpenApi::default(), kind_of(document), &data).await;
    sdk::omissions(&result)
        .into_iter()
        .map(|(target, _, code)| (target, code))
        .collect()
}

fn query(parameters: Value) -> Value {
    json!({"parameters": parameters, "responses": {"204": {"description": "empty"}}})
}

#[tokio::test]
async fn a_query_style_combination_oas_marks_not_applicable_is_refused_before_any_challenge() {
    // Undefined delimiter styles need a binding election before context (OA31-059).
    let styles = [
        json!({"style": "deepObject"}),
        json!({"style": "deepObject", "explode": false}),
        json!({"style": "spaceDelimited", "explode": true}),
        json!({"style": "pipeDelimited", "explode": true}),
    ];
    for ask in ASKS {
        for style in &styles {
            let parameter = |name: &str, required: bool| {
                let mut p = json!({"name": name, "in": "query", "required": required, "schema": {"type": "object"}});
                for (k, v) in style.as_object().unwrap() {
                    p[k] = v.clone();
                }
                p
            };
            let required = document(
                ask,
                "/items",
                "get",
                query(json!([parameter("f", true)])),
                None,
            );
            if style["style"] == "deepObject" {
                let binding = json!({"path":"/items","method":"get"});
                let wire = recorded(&required, &binding, r#"{"query":{"f":{"a":"1"}}}"#).await;
                assert_eq!(wire.target, format!("{ORIGIN}/items?f%5Ba%5D=1"));
                check(Case {
                    name: "missing required deepObject",
                    document: required,
                    binding,
                    context: None,
                    refused: Some("{}"),
                    challenged: Some(r#"{"query":{"f":"one"}}"#),
                    reason: "parameter-required-absent",
                    every_input: false,
                })
                .await;
                continue;
            }
            for needed in [true, false] {
                let doc = document(
                    ask,
                    "/items",
                    "get",
                    query(json!([parameter("f", needed)])),
                    None,
                );
                let mut binding = json!({"path":"/items","method":"get"});
                let input = r#"{"query":{"f":["a","b"]}}"#;
                check(Case {
                    name: "missing delimiter election",
                    document: doc.clone(),
                    binding: binding.clone(),
                    context: None,
                    refused: Some(input),
                    challenged: None,
                    reason: "array-format-required",
                    every_input: false,
                })
                .await;
                binding["arrayFormat"] = json!({"query":{"f":"brackets"}});
                assert_eq!(
                    recorded(&doc, &binding, input).await.target,
                    format!("{ORIGIN}/items?f%5B%5D=a&f%5B%5D=b")
                );
                let pulled = sdk::pulled(
                    &OpenApi::default(),
                    kind_of(&doc),
                    &sdk::source_data(&doc, None),
                )
                .await;
                let result = sdk::result_json(&pulled);
                let key = sdk::binding_for(&pulled, "/items", "get").unwrap();
                assert_eq!(
                    result["additions"]["bindings"][&key]["data"]["input"],
                    json!({"query":{"f":"f"}})
                );
                assert_eq!(
                    result["additions"]["bindings"][&key]["data"]["arrayFormat"],
                    json!({"query":{"f":"brackets"}})
                );
            }
        }
        // A bracket in a `deepObject` parameter's own name.
        let bracketed = document(
            ask,
            "/items",
            "get",
            query(
                json!([{"name": "f[x]", "in": "query", "required": true, "style": "deepObject", "explode": true, "schema": {"type": "object"}}]),
            ),
            None,
        );
        check(Case {
            name: &format!("{ask:?} a bracketed deepObject name"),
            document: bracketed.clone(),
            binding: json!({"path": "/items", "method": "get"}),
            context: None,
            refused: Some(r#"{"query":{"f[x]":{"a":"1"}}}"#),
            challenged: None,
            reason: "parameter-name-unusable",
            every_input: true,
        })
        .await;
        let entry = omission(&bracketed, "/paths/~1items/get").await;
        assert_eq!(entry["status"], "excluded", "{ask:?}");
        assert_eq!(entry["rule"], "OA31-067", "{ask:?}");
        assert_eq!(
            entry["reasonCode"], "openbindings.openapi.parameter-name-unusable",
            "{ask:?}"
        );
        // Its message names the rule, never claiming that no kind rule applies.
        let message = entry["message"].as_str().unwrap();
        assert!(message.contains("OA31-067"), "{ask:?}: {message}");
    }
}

#[tokio::test]
async fn query_styles_send_defined_pairs_and_refuse_unserializable_values_before_context() {
    // OA31-059: a `deepObject` value that is not an object, and a `spaceDelimited` or
    // `pipeDelimited` value that is a scalar, have no row in OAS's style table.
    for ask in ASKS {
        let target = document(
            ask,
            "/items",
            "get",
            query(json!([
                {"name": "d", "in": "query", "style": "deepObject", "explode": true, "schema": {}},
                {"name": "s", "in": "query", "style": "spaceDelimited", "schema": {}},
                {"name": "p", "in": "query", "style": "pipeDelimited", "schema": {}}
            ])),
            None,
        );
        let binding = json!({"path":"/items","method":"get"});
        for (input, query) in [
            (r#"{"query":{"d":"a"}}"#, "d=a"),
            (r#"{"query":{"d":1}}"#, "d=1"),
        ] {
            assert_eq!(
                recorded(&target, &binding, input).await.target,
                format!("{ORIGIN}/items?{query}")
            );
        }
        for refused in [
            r#"{"query":{"d":["a","b"]}}"#,
            r#"{"query":{"s":"a"}}"#,
            r#"{"query":{"s":true}}"#,
            r#"{"query":{"p":"a"}}"#,
            r#"{"query":{"p":2}}"#,
        ] {
            check(Case {
                name: &format!("{ask:?} {refused}"),
                document: target.clone(),
                binding: json!({"path": "/items", "method": "get"}),
                context: None,
                refused: Some(refused),
                challenged: Some(r#"{"query":{"d":{"a":"1"},"s":["a","b"],"p":{"k":"v"}}}"#),
                reason: if refused.contains(r#""d""#) {
                    "array-format-required"
                } else {
                    "parameter-value-unsendable"
                },
                every_input: false,
            })
            .await;
        }
    }
}

#[tokio::test]
async fn paths_key_literals_are_encoded_and_unmatched_expressions_refuse_first() {
    // OA31-027 and OA31-091 preserve the literal path and query, drop the fragment,
    // and refuse unmatched template braces before server or credential selection.
    for ask in ASKS {
        for (key, expected) in [
            ("/report \"q\"", "/report%20%22q%22"),
            ("/my files", "/my%20files"),
            ("/a<b>", "/a%3Cb%3E"),
            ("/a^b", "/a%5Eb"),
            ("/a`b", "/a%60b"),
            ("/a|b", "/a%7Cb"),
            ("/a[b]", "/a%5Bb%5D"),
            ("/a#b", "/a"),
            ("/a?b", "/a?b"),
            ("/a%zz", "/a%25zz"),
            ("/a%2", "/a%252"),
            ("/a\u{7f}", "/a%7F"),
        ] {
            let target = document(
                ask,
                key,
                "get",
                json!({"responses":{"204":{"description":"empty"}}}),
                None,
            );
            assert_eq!(
                recorded(&target, &json!({"path":key,"method":"get"}), "{}")
                    .await
                    .target,
                format!("{ORIGIN}{expected}")
            );
            assert_eq!(omitted(&target).await, []);
        }
        for key in ["/a{b", "/a}b"] {
            let target = document(
                ask,
                key,
                "get",
                json!({"responses":{"204":{"description":"empty"}}}),
                None,
            );
            check(Case {
                name: &format!("{ask:?} {key:?}"),
                document: target.clone(),
                binding: json!({"path": key, "method": "get"}),
                context: None,
                refused: Some("{}"),
                challenged: None,
                reason: "path-key-unusable",
                every_input: true,
            })
            .await;
            let pointer = format!("/paths/{}/get", key.replace('~', "~0").replace('/', "~1"));
            assert_eq!(
                omitted(&target).await,
                [(
                    pointer.clone(),
                    "openbindings.openapi.path-key-unusable".to_owned()
                )],
                "{ask:?} {key:?}"
            );
            let message = omission(&target, &pointer).await["message"].clone();
            assert!(
                message.as_str().unwrap().contains("OA31-091"),
                "{ask:?} {key:?}: {message}"
            );
        }
    }
    // Every character an RFC 3986 path segment holds is kept, and so is a template.
    let target = document(
        Ask::Credential,
        "/a-z.A_Z~09!$&'()*+,;=:@%2F/{id}",
        "get",
        json!({
            "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
            "responses": {"204": {"description": "empty"}}
        }),
        None,
    );
    assert_eq!(omitted(&target).await, []);
}

#[tokio::test]
async fn openapi_32_paths_key_defects_point_to_the_key() {
    for (path, cause) in [
        ("/a/{id}/{id}", "the repeated expression \"id\""),
        ("/one//two", "an empty path segment"),
    ] {
        let mut target = document(
            Ask::Credential,
            path,
            "get",
            json!({"responses":{"204":{"description":"empty"}}}),
            None,
        );
        target["openapi"] = json!("3.2.1");
        let pointer = format!("/paths/{}", path.replace('/', "~1"));
        let entry = omission(&target, &format!("{pointer}/get")).await;
        assert_eq!(entry["rule"], "OA32-024");
        assert_eq!(entry["details"]["remedy"]["target"], pointer);
        assert!(entry["message"].as_str().unwrap().contains(cause));
    }
}

#[tokio::test]
async fn a_multipart_member_whose_item_holds_its_delimiter_is_refused_before_any_challenge() {
    // OA31-067 and OA31-077: nothing in a multipart part is percent-encoded, so a style-branch
    // item or member name holding its delimiter as written cannot be told from it, with or
    // without `allowReserved`, which does not apply to a part.
    let encodings = [
        (json!({"style": "form", "explode": false}), "a,b", ","),
        (
            json!({"style": "form", "explode": false, "allowReserved": true}),
            "a,b",
            ",",
        ),
        (json!({"style": "spaceDelimited"}), "a b", " "),
        (json!({"style": "pipeDelimited"}), "a|b", "|"),
    ];
    for ask in ASKS {
        for (encoding, item, delimiter) in &encodings {
            let target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"content": {"multipart/form-data": {
                        "schema": {"type": "object"},
                        "encoding": {"tags": encoding}
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            for refused in [
                json!({"body": {"tags": [item, "c"]}}),
                json!({"body": {"tags": {*item: "c"}}}),
                json!({"body": {"tags": {"c": item}}}),
            ] {
                check(Case {
                    name: &format!("{ask:?} {encoding} {refused} ({delimiter:?})"),
                    document: target.clone(),
                    binding: json!({"path": "/upload", "method": "post"}),
                    context: None,
                    refused: Some(&refused.to_string()),
                    challenged: Some(r#"{"body":{"tags":["a","c"]}}"#),
                    reason: "body-unsendable",
                    every_input: false,
                })
                .await;
            }
        }
        // A percent-encoded triple is data in a part, where nothing is percent-encoded.
        let target = document(
            ask,
            "/upload",
            "post",
            json!({
                "requestBody": {"content": {"multipart/form-data": {
                    "schema": {"type": "object"},
                    "encoding": {"tags": {"style": "spaceDelimited", "allowReserved": true}}
                }}},
                "responses": {"204": {"description": "empty"}}
            }),
            None,
        );
        let data = sdk::source_data(&target, None);
        let request = sdk::request(
            KIND_31,
            &data,
            &json!({"path": "/upload", "method": "post"}),
            None,
        );
        let value = JsonValue::parse(r#"{"body":{"tags":["a%20b","c"]}}"#).unwrap();
        assert!(
            matches!(
                OpenApi::default().call_result(&request, Some(&value)).await,
                Ok(Call::Challenge(_))
            ),
            "{ask:?}"
        );
    }
}

#[tokio::test]
async fn nulls_that_an_array_format_would_have_to_write_are_refused() {
    for style in ["deepObject", "spaceDelimited", "pipeDelimited"] {
        let mut target = document(
            Ask::Credential,
            "/items",
            "get",
            query(json!([
                {"in":"query","name":"c","style":style,"explode":true,"schema":{}}
            ])),
            Some(json!([])),
        );
        target["openapi"] = json!("3.2.1");
        let data = sdk::source_data(&target, None);
        for format in ["brackets", "indices", "repeat", "comma"] {
            let binding =
                json!({"path":"/items","method":"get","arrayFormat":{"query":{"c":format}}});
            for field in [json!(["x", null]), json!([null]), json!({"a":null})] {
                let input = JsonValue::parse(json!({"query":{"c":field}}).to_string()).unwrap();
                let result = OpenApi::default()
                    .call_result(
                        &sdk::request(kind_of(&target), &data, &binding, None),
                        Some(&input),
                    )
                    .await
                    .unwrap();
                assert!(
                    matches!(result, Call::Refused(ref refused)
                    if refused.class() == Some(openbindings_openapi::RefusalClass::CannotBeSent)
                    && refused.message().is_some_and(|text| text.contains("OA31-059") && text.contains("\"c\""))),
                    "{style} {format} {field}: {result:?}"
                );
            }
        }
    }
}

/// The refusals of one OpenAPI 3.2 form with `members`: as a body in both form media types
/// and as a whole query.
async fn form_refusals(
    schema: &Value,
    members: &Value,
    form_parts: usize,
) -> Vec<(openbindings_openapi::RefusalClass, String)> {
    let body = |media: &str| {
        let mut operation = query(json!([]));
        operation["requestBody"] = json!({"content": {media: {"schema": schema}}});
        operation
    };
    let urlencoded = "application/x-www-form-urlencoded";
    let filter = json!([{"name": "filter", "in": "querystring",
        "content": {urlencoded: {"schema": schema}}}]);
    let mut refusals = vec![];
    for (operation, input) in [
        (body(urlencoded), json!({"body": members})),
        (body("multipart/form-data"), json!({"body": members})),
        (query(filter), json!({"querystring": {"filter": members}})),
    ] {
        let mut target = document(
            Ask::Credential,
            "/items",
            "post",
            operation,
            Some(json!([])),
        );
        target["openapi"] = json!("3.2.1");
        let data = sdk::source_data(&target, None);
        let binding = json!({"path": "/items", "method": "post"});
        let request = sdk::request(kind_of(&target), &data, &binding, None);
        let input = JsonValue::parse(input.to_string()).unwrap();
        let mut options = openbindings_openapi::Options::default();
        options.limits.form_parts = form_parts;
        match OpenApi::new(options)
            .unwrap()
            .call_result(&request, Some(&input))
            .await
        {
            Ok(Call::Refused(why)) => {
                refusals.push((why.class().unwrap(), why.message().unwrap().to_owned()))
            }
            other => panic!("{other:?}"),
        }
    }
    refusals
}

#[tokio::test]
async fn forms_in_bodies_and_whole_queries_name_the_member_they_cannot_send() {
    use openbindings_openapi::RefusalClass::{CannotBeSent, NotSupported};
    let wide = (200..232).map(|most| {
        (
            format!(r"^[\p{{L}}\p{{N}}_.-]{{1,{most}}}$"),
            json!({"type": "string"}),
        )
    });
    for (schema, class, message) in [
        (
            json!({"patternProperties": {"^a": {"type": "string"}, "a$": {"type": "number"}}}),
            CannotBeSent,
            "The form member \"a\" has schemas with no type in common (OA32-020).",
        ),
        (
            json!({"patternProperties": {"[": {"type": "string"}}}),
            CannotBeSent,
            "A pattern needed to read the form member \"a\" cannot be evaluated (OA32-020).",
        ),
        (
            json!({"patternProperties": {"^(?!x-)": {"type": "string"}}}),
            NotSupported,
            "A pattern needed to read the form member \"a\" needs a lookaround or a backreference.",
        ),
        (
            json!({"patternProperties": Value::Object(wide.collect())}),
            NotSupported,
            "The form member \"a\" cannot be sent: it passes the client's limits.schema_fact_work, 500000.",
        ),
    ] {
        for refusal in form_refusals(&schema, &json!({"a": "x"}), 1024).await {
            assert_eq!(refusal.0, class, "{refusal:?}");
            assert!(refusal.1.starts_with(message), "{refusal:?}");
        }
    }
    for refusal in form_refusals(&json!({}), &json!({"a": "1", "b": "2", "c": "3"}), 2).await {
        assert_eq!(refusal, (NotSupported, "The form member \"c\" cannot be sent: it passes the client's limits.form_parts, 2. Send fewer or smaller form members.".to_owned()));
    }
}

#[tokio::test]
async fn trace_refuses_a_whole_query_member_that_is_also_an_api_key() {
    let form = json!({"application/x-www-form-urlencoded": {
        "schema": {"properties": {"api_key": {"type": "string"}}}}});
    let mut target = document(
        Ask::Server,
        "/items",
        "trace",
        query(json!([{"name": "filter", "in": "querystring", "content": form}])),
        Some(json!([{"Key": []}, {}])),
    );
    target["openapi"] = json!("3.2.1");
    check(Case {
        name: "a key in a whole query",
        document: target,
        binding: json!({"path": "/items", "method": "trace"}),
        context: Some(json!({"security": []})),
        refused: Some(r#"{"querystring":{"filter":{"api_key":"in"}}}"#),
        challenged: Some(r#"{"querystring":{"filter":{"b":"in"}}}"#),
        reason: "trace-unsendable",
        every_input: false,
    })
    .await;
}

#[tokio::test]
async fn a_whole_query_supplies_only_the_keys_its_members_name() {
    let held = json!({"credentials": {ORIGIN: {"Key": "held"}}});
    for (name, members, optional, context, sent) in [
        // A member with the key's name supplies it, and no credential is needed (OA31-098).
        (
            "filters",
            json!({"api_key": ["in"]}),
            false,
            None,
            "?api_key=in",
        ),
        // The parameter's own name supplies nothing.
        (
            "api_key",
            json!({"z": "1", "b": "2"}),
            false,
            Some(&held),
            "?api_key=held&b=2&z=1",
        ),
        ("api_key", json!({"b": "2"}), true, None, "?b=2"),
        // Neither does a member whose items are all undefined.
        (
            "filters",
            json!({"api_key": [[null]]}),
            false,
            Some(&held),
            "?api_key=held",
        ),
        (
            "filters",
            json!({"deep": "1", "api_key": [[]]}),
            true,
            None,
            "?deep=1",
        ),
    ] {
        let form = json!({"application/x-www-form-urlencoded": {
            "schema": {"properties": {"api_key": {"type": "array", "items": {"type": "array"}}}},
            "encoding": {"api_key": {"style": "form", "explode": false}}
        }});
        let security = if optional {
            json!([{"Key": []}, {}])
        } else {
            json!([{"Key": []}])
        };
        let mut target = document(
            Ask::Credential,
            "/items",
            "get",
            query(json!([{"name": name, "in": "querystring", "content": form}])),
            Some(security),
        );
        target["openapi"] = json!("3.2.1");
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let input = json!({"querystring": {name: members}}).to_string();
        let source = wire::source(kind_of(&target), &target, None);
        wire::call(&provider, &source, "/items", "get", &[&input], context)
            .await
            .unwrap();
        assert_eq!(seen.borrow()[0].target, format!("{ORIGIN}/items{sent}"));
    }
}

#[tokio::test]
async fn a_credential_sharing_a_name_only_the_input_emits_still_needs_election() {
    let operation = query(json!([
        {"name": "filters", "in": "query", "schema": {"type": "object"}}
    ]));
    for ask in ASKS {
        let target = document(
            ask,
            "/items",
            "get",
            operation.clone(),
            Some(json!([{"Key": []}])),
        );
        let context = json!({"server":{"baseUrl":ORIGIN}, "security":["Key"],
            "credentials":{ORIGIN:{"Key":"held"}}});
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        wire::call(
            &provider,
            &wire::source(KIND_31, &target, None),
            "/items",
            "get",
            &[r#"{"query":{"filters":{"api_key":"input"}}}"#],
            Some(&context),
        )
        .await
        .unwrap();
        assert_eq!(
            seen.borrow()[0].target,
            format!("{ORIGIN}/items?api_key=input&api_key=held")
        );
    }
}

#[tokio::test]
async fn a_member_map_that_can_fill_no_required_value_makes_the_binding_unusable() {
    // A member map with no slot for a required parameter, or no `body` slot for a required
    // request body, can never fill it: every call of the binding is refused, so the binding
    // is unusable, as a call, a preflight and a pull's repair judge it alike.
    for ask in ASKS {
        let target = document(
            ask,
            "/items/{id}",
            "post",
            json!({
                "parameters": [
                    {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}},
                    {"name": "q", "in": "query", "required": true, "schema": {"type": "string"}},
                    {"name": "X-Trace", "in": "header", "required": true, "schema": {"type": "string"}},
                    {"name": "o", "in": "query", "schema": {"type": "string"}}
                ],
                "requestBody": {"required": true, "content": {"application/json": {}}},
                "responses": {"204": {"description": "empty"}}
            }),
            None,
        );
        let full = json!({
            "path": {"id": "id"},
            "query": {"q": "q"},
            "header": {"x-trace": "trace"},
            "body": "payload"
        });
        let without = |location: &str, slot: Option<&str>| {
            let mut map = full.clone();
            match slot {
                Some(slot) => {
                    map[location].as_object_mut().unwrap().remove(slot);
                }
                None => {
                    map.as_object_mut().unwrap().remove(location);
                }
            }
            map
        };
        for (missing, map) in [
            ("path id", without("path", Some("id"))),
            ("query q", without("query", Some("q"))),
            ("header", without("header", None)),
            ("body", without("body", None)),
        ] {
            check(Case {
                name: &format!("{ask:?} no slot for {missing}"),
                document: target.clone(),
                binding: json!({"path": "/items/{id}", "method": "post", "input": map}),
                context: None,
                refused: Some(r#"{"id":"a","q":"b","trace":"c","payload":{}}"#),
                challenged: None,
                reason: "member-map-unusable",
                every_input: true,
            })
            .await;
        }
        // Every required slot present, an optional one left out: the call goes on to its
        // challenge.
        let data = sdk::source_data(&target, None);
        let request = sdk::request(
            KIND_31,
            &data,
            &json!({"path": "/items/{id}", "method": "post", "input": full}),
            None,
        );
        let value = JsonValue::parse(r#"{"id":"a","q":"b","trace":"c","payload":{}}"#).unwrap();
        assert!(
            matches!(
                OpenApi::default().call_result(&request, Some(&value)).await,
                Ok(Call::Challenge(_))
            ),
            "{ask:?}"
        );
    }
}

#[tokio::test]
async fn an_openapi_30_multipart_member_takes_the_media_branch_whatever_its_encoding() {
    // OA30-015: in OpenAPI 3.0 an Encoding Object's `style`, `explode` and `allowReserved`
    // are ignored in `multipart/form-data`, so every member takes the media branch. A member
    // with no schema at all takes its part's media type from its value (OA30-016): an array
    // is one text part per item, not the one part `a,b` the style would make. Nothing
    // refuses it, so the call goes on to its challenge.
    let target = |ask: Ask| {
        let mut target = document(
            ask,
            "/upload",
            "post",
            json!({
                "requestBody": {"content": {"multipart/form-data": {
                    "encoding": {"tags": {"style": "form", "explode": false}}
                }}},
                "responses": {"204": {"description": "empty"}}
            }),
            None,
        );
        target["openapi"] = json!("3.0.4");
        target
    };
    let binding = json!({"path": "/upload", "method": "post"});
    let value = JsonValue::parse(r#"{"body":{"tags":["a","b"]}}"#).unwrap();
    for ask in ASKS {
        let data = sdk::source_data(&target(ask), None);
        let request = sdk::request(openbindings_openapi::KIND_30, &data, &binding, None);
        let decided = OpenApi::default().call_result(&request, Some(&value)).await;
        assert!(
            matches!(decided, Ok(Call::Challenge(_))),
            "{ask:?}: {decided:?}"
        );
    }
    // With one server and no security, the parts are sent.
    let mut open = target(Ask::Credential);
    open.as_object_mut().unwrap().remove("security");
    let data = sdk::source_data(&open, None);
    let request = sdk::request(openbindings_openapi::KIND_30, &data, &binding, None);
    let seen = Seen::default();
    let calling = OpenApi::default().with_transport(host(seen.clone()));
    let (_, terminal) = sdk::drive(&calling, request, &[value.text()]).await;
    assert!(terminal.is_ok(), "{terminal:?}");
    let seen = seen.borrow();
    let wire = &seen[0];
    let boundary = wire
        .header("content-type")
        .unwrap()
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap()
        .to_owned();
    let part = |content: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"tags\"\r\nContent-Type: text/plain\r\n\r\n{content}\r\n"
        )
    };
    assert_eq!(
        wire.body.as_deref(),
        Some(
            [part("a"), part("b"), format!("--{boundary}--\r\n")]
                .concat()
                .as_str()
        )
    );
}

#[tokio::test]
async fn a_multipart_part_whose_media_names_a_charset_the_client_refuses_is_refused_first() {
    // The kinds send ASCII text under `charset=us-ascii` (OA31-074), but the client takes a
    // part only in UTF-8, so such a part waits on the client: it is refused before any
    // challenge, never after one.
    for ask in ASKS {
        let target = document(
            ask,
            "/upload",
            "post",
            json!({
                "requestBody": {"content": {"multipart/form-data": {
                    "schema": {"type": "object", "properties": {"v": {"type": "string"}, "w": {"type": "string"}}},
                    "encoding": {"v": {"contentType": "text/plain; charset=us-ascii"}}
                }}},
                "responses": {"204": {"description": "empty"}}
            }),
            None,
        );
        check(Case {
            name: &format!("{ask:?} a us-ascii part"),
            document: target,
            binding: json!({"path": "/upload", "method": "post"}),
            context: None,
            refused: Some(r#"{"body":{"v":"abc"}}"#),
            challenged: Some(r#"{"body":{"w":"abc"}}"#),
            reason: "body-unsendable",
            every_input: false,
        })
        .await;
    }
}

#[tokio::test]
async fn a_coded_media_part_sends_text_and_refuses_nontext_before_context() {
    // OA31-084 and OA30-019, as ruling R3-10 reads them: a `multipart/form-data` part whose
    // schema declares `contentEncoding` (3.1) or `format: byte` (3.0) cannot be sent, the
    // schema being the member's property schema or, for an array member, its `items`,
    // whatever `type` it declares. Such a part is refused before any challenge, and a pull
    // offers no body holding one.
    for (version, coded) in [
        (
            "3.1.2",
            json!({"type": "array", "items": {"type": "string", "contentEncoding": "base64"}}),
        ),
        ("3.1.2", json!({"contentEncoding": "base64"})),
        (
            "3.1.2",
            json!({"type": "integer", "contentEncoding": "base64"}),
        ),
        (
            "3.0.4",
            json!({"type": "array", "items": {"type": "string", "format": "byte"}}),
        ),
        ("3.0.4", json!({"format": "byte"})),
    ] {
        for ask in ASKS {
            let mut target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {"multipart/form-data": {
                        "schema": {"type": "object", "properties": {"v": coded, "w": {"type": "string"}}}
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            target["openapi"] = json!(version);
            let value = if coded["type"] == "array" {
                r#"{"body":{"v":["AAE="]}}"#
            } else {
                r#"{"body":{"v":"AAE="}}"#
            };
            encoded_part(&target, value, true).await;
            check(Case {
                name: &format!("{ask:?} {version} {coded}"),
                document: target.clone(),
                binding: json!({"path": "/upload", "method": "post"}),
                context: None,
                refused: Some(if value.contains('[') {
                    r#"{"body":{"v":[7]}}"#
                } else {
                    r#"{"body":{"v":7}}"#
                }),
                challenged: Some(r#"{"body":{"w":"abc"}}"#),
                reason: "body-unsendable",
                every_input: false,
            })
            .await;
            assert!(offered_with_body(&target).await);
        }
    }
}

#[tokio::test]
async fn a_coded_style_part_sends_text_and_refuses_nontext_before_context() {
    // OA31-084, as ruling R3-11 reads it: the exclusion holds in either branch, so a
    // style-branch part (OA31-076, OA31-077) whose member schema, or an array member's
    // `items`, declares `contentEncoding` cannot be sent either. Such a part is refused
    // before any challenge, and a pull offers no body holding one.
    for (coded, encoding, value) in [
        (
            json!({"type": "string", "contentEncoding": "base64"}),
            json!({"style": "form"}),
            r#"{"body":{"v":"AAE="}}"#,
        ),
        (
            json!({"type": "array", "items": {"type": "string", "contentEncoding": "base64"}}),
            json!({"style": "form", "explode": true}),
            r#"{"body":{"v":["AAE="]}}"#,
        ),
        (
            json!({"contentEncoding": "base64"}),
            json!({"explode": false}),
            r#"{"body":{"v":"AAE="}}"#,
        ),
    ] {
        for ask in ASKS {
            let target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {"multipart/form-data": {
                        "schema": {"type": "object", "properties": {"v": coded, "w": {"type": "string"}}},
                        "encoding": {"v": encoding}
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            encoded_part(&target, value, false).await;
            check(Case {
                name: &format!("{ask:?} {coded} {encoding}"),
                document: target.clone(),
                binding: json!({"path": "/upload", "method": "post"}),
                context: None,
                refused: Some(if value.contains('[') {
                    r#"{"body":{"v":[7]}}"#
                } else {
                    r#"{"body":{"v":7}}"#
                }),
                challenged: Some(r#"{"body":{"w":"abc"}}"#),
                reason: "body-unsendable",
                every_input: false,
            })
            .await;
            assert!(offered_with_body(&target).await);
        }
    }
}

/// Whether a pull offers the one target of `document` without its request body, and
/// discloses that the body could not be sent.
async fn offered_without_body(document: &Value) -> bool {
    let data = sdk::source_data(document, None);
    let result = sdk::pulled(&OpenApi::default(), kind_of(document), &data).await;
    let json = sdk::result_json(&result);
    let Some((_, operation)) = json["additions"]["operations"]
        .as_object()
        .and_then(|o| o.iter().next())
    else {
        return false;
    };
    let lossy = sdk::added(&result)[0]["lossy"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|l| l["reasonCode"] == "openbindings.openapi.request-body-not-sendable");
    sdk::omissions(&result).is_empty()
        && operation["input"]["properties"].get("payload").is_none()
        && lossy
}

#[tokio::test]
async fn a_multipart_schema_the_client_cannot_read_is_refused_first() {
    // Conditional and negative schemas still use the client's part writer.
    let string = json!({"type":"string"});
    let mut cases = Vec::new();
    for (version, schema) in [
        ("3.1.2", json!({"not":{"type":"object"}})),
        ("3.1.2", json!({"if":string,"then":{"minLength":1}})),
        ("3.1.2", json!({"type":"string","else":{}})),
        ("3.0.4", json!({"type":"string","not":{"enum":["x"]}})),
    ] {
        let media = json!({"schema":{"type":"object","properties":{"v":schema,"w":string}}});
        cases.push((
            version,
            media,
            r#"{"body":{"v":"AAE="}}"#,
            r#"{"body":{"w":"abc"}}"#,
        ));
    }
    // The body schema itself, read for every media-branch member, whether `properties` names
    // it or `additionalProperties` gives its schema. A style-branch member reads no schema, so
    // one is still sent beside it.
    cases.push((
        "3.1.2",
        json!({
            "schema": {"allOf": [{"type": "object"}], "properties": {"v": string}},
            "encoding": {"s": {"style": "form"}}
        }),
        r#"{"body":{"v":"a"}}"#,
        r#"{"body":{"s":["a","b"]}}"#,
    ));
    for (version, schema) in [
        ("3.1.2", json!(false)),
        (
            "3.1.2",
            json!({"type": "object", "additionalProperties": {"anyOf": [string]}}),
        ),
        (
            "3.0.4",
            json!({"type":"object","properties":{"v":{"$ref":"#/components/schemas/Missing"}}}),
        ),
        (
            "3.0.4",
            json!({"type": "object", "additionalProperties": {"not": {"type": "object"}}}),
        ),
    ] {
        cases.push((
            version,
            json!({"schema": schema}),
            r#"{"body":{"v":"a"}}"#,
            r#"{}"#,
        ));
    }
    for (version, media, refused, challenged) in cases {
        for ask in ASKS {
            let mut target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {"multipart/form-data": media}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            target["openapi"] = json!(version);
            if media["schema"].get("allOf").is_some() {
                let wire =
                    recorded(&target, &json!({"path":"/upload","method":"post"}), refused).await;
                let boundary = wire
                    .header("content-type")
                    .unwrap()
                    .split_once("boundary=")
                    .unwrap()
                    .1;
                assert_eq!(
                    wire.body.as_deref().unwrap(),
                    format!(
                        "--{boundary}\r\nContent-Disposition: form-data; name=\"v\"\r\nContent-Type: text/plain\r\n\r\na\r\n--{boundary}--\r\n"
                    )
                );
                assert!(offered_with_body(&target).await);
                check(Case {
                    name: &format!("{ask:?} {version} {media}"),
                    document: target,
                    binding: json!({"path":"/upload","method":"post"}),
                    context: None,
                    refused: Some(r#"{"body":false}"#),
                    challenged: Some(refused),
                    reason: "body-unsendable",
                    every_input: false,
                })
                .await;
                continue;
            }
            check(Case {
                name: &format!("{ask:?} {version} {media}"),
                document: {
                    let mut control = target.clone();
                    control["paths"]["/upload"]["post"]["requestBody"]["required"] = json!(false);
                    control
                },
                binding: json!({"path": "/upload", "method": "post"}),
                context: None,
                refused: Some(refused),
                challenged: Some(challenged),
                reason: "body-unsendable",
                every_input: false,
            })
            .await;
            let reason = if media["schema"] == false {
                "openbindings.openapi.form-body-non-object"
            } else {
                "openbindings.openapi.form-body-unimplemented"
            };
            assert_eq!(
                omitted(&target).await,
                [("/paths/~1upload/post".to_owned(), reason.to_owned())],
                "{version} {media}"
            );
            target["paths"]["/upload"]["post"]["requestBody"]["required"] = json!(false);
            assert!(offered_without_body(&target).await, "{version} {media}");
        }
    }
}

#[tokio::test]
async fn a_multipart_part_the_client_reads_otherwise_is_refused_first() {
    // Where the client reads a part's declarations otherwise than the adapter, and refuses:
    // a 3.0 `format` that is not a string, which its coding fact reads for any part, and a
    // part `contentType` its media parser rejects, which names a parameter twice or holds a
    // `*` in its subtype. Such a part is refused before any challenge, a pull does not offer
    // a required body holding one, and offers an optional one without its body.
    let string = json!({"type": "string"});
    let cases = [
        (
            "3.0.4",
            json!({"type": "integer", "format": 32}),
            None,
            r#"{"body":{"v":5}}"#,
        ),
        (
            "3.0.4",
            json!({"type": "array", "items": {"type": "string", "format": 1}}),
            None,
            r#"{"body":{"v":["a"]}}"#,
        ),
        (
            "3.0.4",
            json!({"type": "string", "format": true}),
            Some("text/plain"),
            r#"{"body":{"v":"a"}}"#,
        ),
        (
            "3.1.2",
            string.clone(),
            Some("text/plain; charset=utf-8; charset=utf-8"),
            r#"{"body":{"v":"a"}}"#,
        ),
        (
            "3.0.4",
            string.clone(),
            Some("text/plain; a=1; A=2"),
            r#"{"body":{"v":"a"}}"#,
        ),
        (
            "3.1.2",
            string.clone(),
            Some("text/pl*in"),
            r#"{"body":{"v":"a"}}"#,
        ),
    ];
    for (version, schema, content_type, refused) in cases {
        let mut media =
            json!({"schema": {"type": "object", "properties": {"v": schema, "w": string}}});
        if let Some(content_type) = content_type {
            media["encoding"] = json!({"v": {"contentType": content_type}});
        }
        for ask in ASKS {
            let mut target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {"multipart/form-data": media}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            target["openapi"] = json!(version);
            check(Case {
                name: &format!("{ask:?} {version} {media}"),
                document: target.clone(),
                binding: json!({"path": "/upload", "method": "post"}),
                context: None,
                refused: Some(refused),
                challenged: Some(r#"{"body":{"w":"abc"}}"#),
                reason: "body-unsendable",
                every_input: false,
            })
            .await;
            assert_eq!(
                omitted(&target).await,
                [(
                    "/paths/~1upload/post".to_owned(),
                    "openbindings.openapi.form-body-unimplemented".to_owned()
                )],
                "{version} {media}"
            );
            target["paths"]["/upload"]["post"]["requestBody"]["required"] = json!(false);
            assert!(offered_without_body(&target).await, "{version} {media}");
        }
    }
}

#[tokio::test]
async fn a_media_type_with_a_control_character_in_a_parameter_value_is_none() {
    // RFC 9110 section 5.6.4: a quoted string holds no control character but a tab, written
    // or escaped. A part `contentType` holding one is not a media type, which makes the
    // request body unusable (OA31-078), whatever members are sent.
    for content_type in ["text/plain; a=\"x\u{1}y\"", "text/plain; a=\"x\\\u{7f}y\""] {
        for ask in ASKS {
            let target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {"multipart/form-data": {
                        "schema": {"type": "object", "properties": {"v": {"type": "string"}, "w": {"type": "string"}}},
                        "encoding": {"v": {"contentType": content_type}}
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            check(Case {
                name: &format!("{ask:?} {content_type:?}"),
                document: target.clone(),
                binding: json!({"path": "/upload", "method": "post"}),
                context: None,
                refused: Some(r#"{"body":{"w":"abc"}}"#),
                challenged: None,
                reason: "body-unsendable",
                every_input: false,
            })
            .await;
            // A kind rule leaves the target out, and the pull names it.
            assert_eq!(
                omitted(&target).await,
                [(
                    "/paths/~1upload/post".to_owned(),
                    "openbindings.openapi.form-content-type-unusable".to_owned()
                )],
                "{content_type:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_form_body_schema_whose_properties_is_not_an_object_is_never_described() {
    // The client refuses to describe an operation whose form body schema has a `properties`
    // that is not an object, for every input and before any challenge, so a call never
    // reaches its member and a pull omits the target.
    for version in ["3.1.2", "3.0.4"] {
        for ask in ASKS {
            let mut target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {"multipart/form-data": {
                        "schema": {"type": "object", "properties": ["v"]}
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            target["openapi"] = json!(version);
            check(Case {
                name: &format!("{ask:?} {version}"),
                document: target.clone(),
                binding: json!({"path": "/upload", "method": "post"}),
                context: None,
                refused: Some(r#"{"body":{"v":"a"}}"#),
                challenged: None,
                reason: "operation-description-unavailable",
                every_input: true,
            })
            .await;
            assert_eq!(
                omitted(&target).await,
                [(
                    "/paths/~1upload/post".to_owned(),
                    "openbindings.openapi.operation-description-unavailable".to_owned()
                )],
                "{version}"
            );
        }
    }
}

#[tokio::test]
async fn multipart_header_lines_follow_the_part_limit() {
    // Each multipart part carries its own framing headers. The part count bounds them.
    let items = |n: usize| (0..n).map(|i| json!(i.to_string())).collect::<Vec<_>>();
    for (body, fits) in [
        (json!({"v": items(129)}), true),
        (json!({"s": items(257)}), true),
        (json!({"v": items(1023), "s": items(1)}), true),
        (json!({"v": items(1023), "s": items(2)}), false),
    ] {
        for ask in ASKS {
            let target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {"multipart/form-data": {
                        "schema": {"type": "object", "properties": {
                            "v": {"type": "array", "items": {"type": "string"}},
                            "s": {"type": "array", "items": {"type": "string"}}
                        }},
                        "encoding": {"s": {"style": "form", "explode": true}}
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            let value = json!({"body": body}).to_string();
            let name = format!(
                "{ask:?} {} {} parts",
                body["v"].as_array().map_or(0, Vec::len),
                body["s"].as_array().map_or(0, Vec::len)
            );
            if fits {
                let data = sdk::source_data(&target, None);
                let request = sdk::request(
                    KIND_31,
                    &data,
                    &json!({"path": "/upload", "method": "post"}),
                    None,
                );
                let decided = OpenApi::default()
                    .call_result(&request, Some(&JsonValue::parse(&value).unwrap()))
                    .await;
                assert!(
                    matches!(decided, Ok(Call::Challenge(_))),
                    "{name}: {decided:?}"
                );
            } else {
                check(Case {
                    name: &name,
                    document: target,
                    binding: json!({"path": "/upload", "method": "post"}),
                    context: None,
                    refused: Some(&value),
                    challenged: Some(r#"{"body":{"v":["a"]}}"#),
                    reason: "body-unsendable",
                    every_input: false,
                })
                .await;
            }
        }
    }
    // With one server and no security, 129 media-branch parts are sent.
    let mut open = document(
        Ask::Credential,
        "/upload",
        "post",
        json!({
            "requestBody": {"required": true, "content": {"multipart/form-data": {
                "schema": {"type": "object", "properties": {"v": {"type": "array", "items": {"type": "string"}}}}
            }}},
            "responses": {"204": {"description": "empty"}}
        }),
        None,
    );
    open.as_object_mut().unwrap().remove("security");
    let data = sdk::source_data(&open, None);
    let request = sdk::request(
        KIND_31,
        &data,
        &json!({"path": "/upload", "method": "post"}),
        None,
    );
    let seen = Seen::default();
    let calling = OpenApi::default().with_transport(host(seen.clone()));
    let value = json!({"body": {"v": items(129)}}).to_string();
    let (_, terminal) = sdk::drive(&calling, request, &[value.as_str()]).await;
    assert!(terminal.is_ok(), "{terminal:?}");
    assert_eq!(seen.borrow().len(), 1);
}

#[tokio::test]
async fn a_multipart_body_whose_media_names_a_charset_the_client_refuses_is_refused_first() {
    // The client frames `multipart/form-data` content only in UTF-8, refusing a body media
    // type that names another charset, and `charset` there names no charset the kinds send
    // parts in other than UTF-8 or US-ASCII (OA31-074). Such a body is refused before any
    // challenge, whether a declared key or the binding's `media` names the charset, and a
    // pull offers no body under it.
    for charset in ["us-ascii", "iso-8859-1"] {
        for ask in ASKS {
            let media = format!("multipart/form-data; charset={charset}");
            for (key, binding) in [
                (media.clone(), json!({"path": "/upload", "method": "post"})),
                (
                    "multipart/form-data".to_owned(),
                    json!({"path": "/upload", "method": "post", "media": media}),
                ),
            ] {
                let target = document(
                    ask,
                    "/upload",
                    "post",
                    json!({
                        "requestBody": {"required": true, "content": {key.as_str(): {
                            "schema": {"type": "object", "properties": {"v": {"type": "string"}}}
                        }}},
                        "responses": {"204": {"description": "empty"}}
                    }),
                    None,
                );
                check(Case {
                    name: &format!("{ask:?} {key} {binding}"),
                    document: target.clone(),
                    binding,
                    context: None,
                    refused: Some(r#"{"body":{"v":"abc"}}"#),
                    challenged: None,
                    reason: "body-unsendable",
                    every_input: false,
                })
                .await;
                if key != "multipart/form-data" {
                    assert_eq!(
                        omitted(&target).await,
                        [(
                            "/paths/~1upload/post".to_owned(),
                            "openbindings.openapi.form-body-unimplemented".to_owned()
                        )],
                        "{key}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn a_constant_slot_that_can_never_be_sent_makes_a_preflight_refuse() {
    // A member map's constant is in every call of its binding, so one that a call refuses
    // at step 3 refuses every call: a header value with a control character (OA31-071), a
    // null for a required parameter, which is undefined (OA31-061), and an object for an
    // optional query parameter whose style combination OAS marks `n/a` (OA31-059). A
    // preflight refuses too, and a constant that can be sent leaves it predicting the
    // challenge.
    for ask in ASKS {
        let target = document(
            ask,
            "/items",
            "get",
            query(json!([
                {"name": "X-Tag", "in": "header", "schema": {"type": "string"}},
                {"name": "q", "in": "query", "required": true, "schema": {"type": "string"}},
                {"name": "filter", "in": "query", "style": "deepObject", "explode": false, "schema": {"type": "object"}}
            ])),
            None,
        );
        for (map, reason) in [
            (
                json!({"header": {"X-Tag": {"const": "a\u{1}b"}}, "query": {"q": "q"}}),
                "parameter-value-unsendable",
            ),
            (
                json!({"query": {"q": {"const": null}}}),
                "parameter-required-absent",
            ),
            (
                json!({"query": {"q": "q", "filter": {"const": {"a[": 1}}}}),
                "parameter-value-unsendable",
            ),
        ] {
            check(Case {
                name: &format!("{ask:?} {map}"),
                document: target.clone(),
                binding: json!({"path": "/items", "method": "get", "input": map}),
                context: None,
                refused: Some(if reason == "parameter-required-absent" {
                    "{}"
                } else {
                    r#"{"q":"x"}"#
                }),
                challenged: None,
                reason,
                every_input: true,
            })
            .await;
        }
        check(Case {
            name: &format!("{ask:?} a constant that can be sent"),
            document: target.clone(),
            binding: json!({"path": "/items", "method": "get", "input": {
                "header": {"X-Tag": {"const": "a b"}},
                "query": {"q": "q", "filter": {"const": null}}
            }}),
            context: None,
            refused: Some("{}"),
            challenged: Some(r#"{"q":"x"}"#),
            reason: "parameter-required-absent",
            every_input: false,
        })
        .await;
    }
}

#[tokio::test]
async fn a_deep_object_pair_name_never_shares_a_usable_api_keys_name() {
    // OA31-099 refuses a credential sharing a name only the input emits. A `deepObject`
    // parameter emits `name[member]`, which holds `[` and `]`; an API key whose name is not
    // a token makes its alternative unusable (OA31-098), so no usable query API key can share
    // such a name: an alternative naming one is never elected, and the call asks for a usable
    // one instead, its input notwithstanding.
    let operation = query(json!([
        {"name": "filter", "in": "query", "style": "deepObject", "explode": true, "schema": {"type": "object"}}
    ]));
    let mut target = document(
        Ask::Credential,
        "/items",
        "get",
        operation,
        Some(json!([{"Key": []}, {"Token": []}])),
    );
    target["components"]["securitySchemes"]["Key"]["name"] = json!("filter[a]");
    let data = sdk::source_data(&target, None);
    let value = JsonValue::parse(r#"{"query":{"filter":{"a":"1"}}}"#).unwrap();
    for context in [
        json!({"security": ["Key"]}),
        json!({"security": ["Key"], "credentials": {ORIGIN: {"Key": "k"}}}),
    ] {
        let request = sdk::request(
            KIND_31,
            &data,
            &json!({"path": "/items", "method": "get"}),
            Some(&context),
        );
        let decided = OpenApi::default().call_result(&request, Some(&value)).await;
        let Ok(Call::Challenge(challenge)) = decided else {
            panic!("{context}: {decided:?}");
        };
        let challenge: Value =
            serde_json_compat::from_str(challenge.value().value().text()).unwrap();
        let offered: Vec<Vec<String>> = sdk::alternatives(&challenge)
            .iter()
            .map(sdk::selected)
            .collect();
        assert_eq!(offered, [vec!["Token".to_owned()]], "{context}");
    }
}

/// Whether a pull offers the one target of `document` with its request body.
async fn offered_with_body(document: &Value) -> bool {
    let data = sdk::source_data(document, None);
    let result = sdk::pulled(&OpenApi::default(), kind_of(document), &data).await;
    let json = sdk::result_json(&result);
    sdk::omissions(&result).is_empty()
        && json["additions"]["operations"]
            .as_object()
            .and_then(|o| o.values().next())
            .is_some_and(|operation| operation["input"]["properties"].get("payload").is_some())
}

#[tokio::test]
async fn an_array_value_reads_its_items_coding_whatever_the_property_type() {
    // Ruling R3-12: OA31-084's and OA30-019's array member is a member whose value is an
    // array, whatever its property schema's `type`, so its `items` is the schema of each
    // part it makes, in either branch. An array value whose `items` declares
    // `contentEncoding` (3.1) or `format: byte` (3.0) is refused before any challenge, and a
    // value that is not an array is sent under its property schema alone. A pull still
    // offers a body whose property is not typed `array`, since such a member can be sent.
    let coded31 = json!({"type": "string", "contentEncoding": "base64"});
    let coded30 = json!({"type": "string", "format": "byte"});
    for (version, property, encoding, challenged) in [
        // Q296's shape: the style branch, a property with no `type`.
        (
            "3.1.2",
            json!({"items": coded31}),
            Some(json!({"style": "form", "explode": true})),
            r#"{"body":{"v":"AAE="}}"#,
        ),
        // A `type` that names no array.
        (
            "3.1.2",
            json!({"type": ["string", "array"], "items": coded31}),
            Some(json!({"style": "form", "explode": true})),
            r#"{"body":{"v":"AAE="}}"#,
        ),
        // The media branch, which the client mirror already refused.
        (
            "3.1.2",
            json!({"items": coded31}),
            None,
            r#"{"body":{"w":"abc"}}"#,
        ),
        // Q30-044's shape: 3.0, whose multipart parts take the media branch.
        (
            "3.0.4",
            json!({"items": coded30}),
            None,
            r#"{"body":{"w":"abc"}}"#,
        ),
    ] {
        let mut media = json!({"schema": {"type": "object", "properties": {"v": property, "w": {"type": "string"}}}});
        if let Some(encoding) = &encoding {
            media["encoding"] = json!({"v": encoding});
        }
        for ask in ASKS {
            let mut target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {"multipart/form-data": media}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            target["openapi"] = json!(version);
            encoded_part(&target, r#"{"body":{"v":["AAE="]}}"#, encoding.is_none()).await;
            check(Case {
                name: &format!("{ask:?} {version} {media}"),
                document: target.clone(),
                binding: json!({"path": "/upload", "method": "post"}),
                context: None,
                refused: Some(r#"{"body":{"v":[7]}}"#),
                challenged: Some(challenged),
                reason: "body-unsendable",
                every_input: false,
            })
            .await;
            assert!(offered_with_body(&target).await, "{version} {media}");
        }
    }
    // A property typed `array` whose `items` declares a coding: a value that is not an
    // array is sent under the property schema, which declares none; a pull still offers no
    // body, since every value its input schema admits is an array.
    for ask in ASKS {
        let target = document(
            ask,
            "/upload",
            "post",
            json!({
                "requestBody": {"required": true, "content": {"multipart/form-data": {
                    "schema": {"type": "object", "properties": {"v": {"type": "array", "items": coded31}}},
                    "encoding": {"v": {"style": "form", "explode": true}}
                }}},
                "responses": {"204": {"description": "empty"}}
            }),
            None,
        );
        check(Case {
            name: &format!("{ask:?} typed array"),
            document: target.clone(),
            binding: json!({"path": "/upload", "method": "post"}),
            context: None,
            refused: Some(r#"{"body":{"v":[7]}}"#),
            challenged: Some(r#"{"body":{"v":"AAE="}}"#),
            reason: "body-unsendable",
            every_input: false,
        })
        .await;
        assert!(offered_with_body(&target).await);
    }
}

#[tokio::test]
async fn a_key_with_a_star_inside_a_token_is_not_concrete() {
    // A key containing a star cannot be elected as a concrete type (OA31-033).
    // An explicit binding media containing a star is invalid (OA31-024).
    let body = |required: bool, keys: &[&str]| {
        let content: serde_json_compat::Map<String, Value> =
            keys.iter().map(|k| ((*k).to_owned(), json!({}))).collect();
        json!({
            "requestBody": {"required": required, "content": content},
            "responses": {"204": {"description": "empty"}}
        })
    };
    for ask in ASKS {
        // A binding `media` holding `*` under a range key: every call refuses, whatever its
        // input (OA31-024).
        for (key, media) in [("application/*", "application/x*y"), ("*/*", "ap*p/json")] {
            check(Case {
                name: &format!("{ask:?} {key} {media}"),
                document: document(ask, "/upload", "post", body(false, &[key]), None),
                binding: json!({"path": "/upload", "method": "post", "media": media}),
                context: None,
                refused: Some(r#"{"body":"AAE="}"#),
                challenged: None,
                reason: "binding-data-invalid",
                every_input: true,
            })
            .await;
        }
        // The lone key is neither concrete nor eligible for the wildcard default.
        let target = document(
            ask,
            "/upload",
            "post",
            body(true, &["application/x*y"]),
            None,
        );
        check(Case {
            name: &format!("{ask:?} declared"),
            document: target.clone(),
            binding: json!({"path": "/upload", "method": "post"}),
            context: None,
            refused: Some(r#"{"body":"AAE="}"#),
            challenged: None,
            reason: "request-media-unchosen",
            every_input: false,
        })
        .await;
        assert_eq!(
            omitted(&target).await,
            [(
                "/paths/~1upload/post".to_owned(),
                "openbindings.openapi.request-media-unimplemented".to_owned()
            )]
        );
        let optional = document(
            ask,
            "/upload",
            "post",
            body(false, &["application/x*y"]),
            None,
        );
        assert!(offered_without_body(&optional).await);
        // Beside it, another key is chosen and sent as usual.
        let beside = document(
            ask,
            "/upload",
            "post",
            body(true, &["application/json", "application/x*y"]),
            None,
        );
        let data = sdk::source_data(&beside, None);
        let request = sdk::request(
            KIND_31,
            &data,
            &json!({"path": "/upload", "method": "post"}),
            None,
        );
        let decided = OpenApi::default()
            .call_result(
                &request,
                Some(&JsonValue::parse(r#"{"body":{"a":1}}"#).unwrap()),
            )
            .await;
        assert!(
            matches!(decided, Ok(Call::Challenge(_))),
            "{ask:?} beside: {decided:?}"
        );
        assert!(offered_with_body(&beside).await, "{ask:?} beside");
        // And a pull writes `media` for a key it can send in place of one it cannot.
        let other = document(
            ask,
            "/upload",
            "post",
            body(true, &["application/x*y", "text/plain"]),
            None,
        );
        let data = sdk::source_data(&other, None);
        let result = sdk::pulled(&OpenApi::default(), KIND_31, &data).await;
        let bindings = sdk::result_json(&result)["additions"]["bindings"].clone();
        let written: Vec<&Value> = bindings
            .as_object()
            .unwrap()
            .values()
            .map(|b| &b["data"]["media"])
            .collect();
        assert_eq!(written, [&json!("text/plain")], "{ask:?}");
    }
}

/// A provider whose client limits are `limits` applied to the defaults.
fn limited(limits: impl Fn(&mut openbindings_openapi::Limits)) -> OpenApi {
    let mut options = openbindings_openapi::Options::default();
    limits(&mut options.limits);
    OpenApi::new(options).unwrap()
}

#[tokio::test]
async fn a_body_past_the_clients_body_limit_is_refused_first() {
    // The client holds a request body to `limits.body_bytes`: JSON text, text octets and
    // the octets a Base64 string encodes. A body one octet past it is refused before any
    // challenge, and one at it meets the challenge, or with nothing to ask for is sent.
    const LIMIT: usize = 64;
    use base64::Engine as _;
    let base64 = |n: usize| base64::engine::general_purpose::STANDARD.encode("A".repeat(n));
    for (key, at, past) in [
        (
            "application/octet-stream",
            json!(base64(LIMIT)),
            json!(base64(LIMIT + 1)),
        ),
        (
            "text/plain",
            json!("a".repeat(LIMIT)),
            json!("a".repeat(LIMIT + 1)),
        ),
        // A JSON string's text is its characters and two quotes.
        (
            "application/json",
            json!("a".repeat(LIMIT - 2)),
            json!("a".repeat(LIMIT - 1)),
        ),
    ] {
        let operation = json!({
            "requestBody": {"required": true, "content": {key: {}}},
            "responses": {"204": {"description": "empty"}}
        });
        let input = |body: &Value| JsonValue::parse(json!({"body": body}).to_string()).unwrap();
        let provider = limited(|l| l.body_bytes = LIMIT);
        for ask in ASKS {
            let target = document(ask, "/upload", "post", operation.clone(), None);
            let data = sdk::source_data(&target, None);
            let binding = json!({"path": "/upload", "method": "post"});
            let request = sdk::request(KIND_31, &data, &binding, None);
            let decided = provider.call_result(&request, Some(&input(&past))).await;
            assert!(
                matches!(decided, Ok(Call::Refused(ref refusal)) if refusal.code() == "body-unsendable"),
                "{ask:?} {key}: {decided:?}"
            );
            let decided = provider.call_result(&request, Some(&input(&at))).await;
            assert!(
                matches!(decided, Ok(Call::Challenge(_))),
                "{ask:?} {key}: {decided:?}"
            );
        }
        // With one server and no security, the body at the limit is sent whole.
        let mut open = document(Ask::Credential, "/upload", "post", operation, None);
        open.as_object_mut().unwrap().remove("security");
        let data = sdk::source_data(&open, None);
        let request = || {
            sdk::request(
                KIND_31,
                &data,
                &json!({"path": "/upload", "method": "post"}),
                None,
            )
        };
        let seen = Seen::default();
        let calling = limited(|l| l.body_bytes = LIMIT).with_transport(host(seen.clone()));
        let value = json!({"body": at}).to_string();
        let (_, terminal) = sdk::drive(&calling, request(), &[value.as_str()]).await;
        assert!(terminal.is_ok(), "{key}: {terminal:?}");
        assert_eq!(
            seen.borrow()[0].body.as_ref().map(String::len),
            Some(LIMIT),
            "{key}"
        );
        let value = json!({"body": past}).to_string();
        let (_, terminal) = sdk::drive(&calling, request(), &[value.as_str()]).await;
        assert_eq!(terminal.unwrap_err().code(), "ERR_REFUSED", "{key}");
        assert_eq!(seen.borrow().len(), 1, "{key}");
    }
}

#[tokio::test]
async fn multipart_framing_and_form_work_past_the_clients_limits_are_refused_first() {
    // The client charges a multipart body's boundary lines and part headers to
    // `body_bytes`, the work of planning, scanning and writing it to `form_work`, and
    // chooses a boundary the parts do not hold within `boundary_attempts`. A body past any
    // of them is refused before any challenge, and one within them meets the challenge.
    let operation = json!({
        "requestBody": {"required": true, "content": {"multipart/form-data": {
            "schema": {"type": "object", "properties": {
                "note": {"type": "string"},
                "tags": {"type": "array", "items": {"type": "string"}}
            }},
            "encoding": {"tags": {"style": "form", "explode": false}}
        }}},
        "responses": {"204": {"description": "empty"}}
    });
    let tags = |n: usize| json!({"body": {"tags": vec!["a"; n]}}).to_string();
    let boundaries: Vec<String> = (0..16)
        .map(|k| format!("openapi-boundary-{k:016x}"))
        .collect();
    // A note whose content fits 256 octets but whose framing does not; 51,000 one-octet
    // items in one part, about 100 KB, cost the client over 500,000 units of work where
    // 10,000 cost about 100,000; and a note holding every boundary leaves none to choose.
    let small = limited(|l| l.body_bytes = 256);
    let cases = [
        (
            &small,
            json!({"body": {"note": "a".repeat(200)}}).to_string(),
            json!({"body": {"note": "a".repeat(100)}}).to_string(),
        ),
        (&limited(|_| {}), tags(51_000), tags(10_000)),
        (
            &limited(|_| {}),
            json!({"body": {"note": boundaries.join(" ")}}).to_string(),
            json!({"body": {"note": boundaries[1..].join(" ")}}).to_string(),
        ),
    ];
    for (provider, refused, challenged) in cases {
        for ask in ASKS {
            let target = document(ask, "/upload", "post", operation.clone(), None);
            let data = sdk::source_data(&target, None);
            let request = sdk::request(
                KIND_31,
                &data,
                &json!({"path": "/upload", "method": "post"}),
                None,
            );
            let decided = provider
                .call_result(&request, Some(&JsonValue::parse(&refused).unwrap()))
                .await;
            assert!(
                matches!(decided, Ok(Call::Refused(ref refusal)) if refusal.code() == "body-unsendable"),
                "{ask:?} {}: {decided:?}",
                &refused[..60.min(refused.len())]
            );
            let decided = provider
                .call_result(&request, Some(&JsonValue::parse(&challenged).unwrap()))
                .await;
            assert!(
                matches!(decided, Ok(Call::Challenge(_))),
                "{ask:?} {}: {decided:?}",
                &challenged[..60.min(challenged.len())]
            );
        }
    }
}

#[tokio::test]
async fn a_property_schema_of_another_dialect_makes_a_form_body_unusable() {
    // OA31-079 reads a member's property schema under its effective dialect, and a dialect
    // other than OAS's own or JSON Schema 2020-12 makes the request body unusable. A
    // property schema, or its `items`, that is an embedded resource (`$id`) declaring
    // another dialect's `$schema` is one, and so is every property schema of a Media Type
    // schema of another dialect, in either form media type: a body is refused before any
    // challenge under a reason naming the rule, a pull does not offer a required body,
    // reporting the rule, and offers an optional one without it. A Media Type schema of
    // another dialect that declares no property is no case of the rule, and is this
    // implementation's limit. One declaring JSON Schema 2020-12 is read as usual, and under
    // the 3.0 kind `$id` and `$schema` carry no meaning (OA30-017).
    const DRAFT07: &str = "http://json-schema.org/draft-07/schema#";
    let draft07 = |schema: Value| {
        let mut schema = schema;
        schema["$id"] = json!("https://example.test/p");
        schema["$schema"] = json!(DRAFT07);
        schema
    };
    let string = json!({"type": "string"});
    let of =
        |property: Value| json!({"type": "object", "properties": {"p": property, "w": string}});
    const RULE: Option<&str> = Some("request-body-dialect-unusable");
    const LIMIT: Option<&str> = Some("form-body-unimplemented");
    let urlencoded = "application/x-www-form-urlencoded";
    let multipart = "multipart/form-data";
    let cases = [
        ("3.1.2", urlencoded, of(draft07(string.clone())), RULE),
        ("3.1.2", multipart, of(draft07(string.clone())), RULE),
        (
            "3.1.2",
            urlencoded,
            of(json!({"type": "array", "items": draft07(string.clone())})),
            RULE,
        ),
        (
            "3.1.2",
            multipart,
            of(json!({"type": "array", "items": draft07(string.clone())})),
            RULE,
        ),
        (
            "3.1.2",
            urlencoded,
            json!({"$schema": DRAFT07, "type": "object", "properties": {"p": string, "w": string}}),
            RULE,
        ),
        (
            "3.1.2",
            multipart,
            json!({"$schema": DRAFT07, "type": "object", "properties": {"p": string, "w": string}}),
            RULE,
        ),
        (
            "3.1.2",
            urlencoded,
            json!({"$schema": DRAFT07, "type": "object"}),
            LIMIT,
        ),
        (
            "3.1.2",
            urlencoded,
            of(
                json!({"$id": "https://example.test/p", "$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string"}),
            ),
            None,
        ),
        ("3.0.4", urlencoded, of(draft07(string.clone())), None),
    ];
    for (version, key, schema, unusable) in cases {
        let array = schema["properties"]["p"]["type"] == "array";
        let value = if array {
            r#"{"body":{"p":["a b"]}}"#
        } else {
            r#"{"body":{"p":"a b"}}"#
        };
        for ask in ASKS {
            let mut target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"content": {key: {"schema": schema}}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            target["openapi"] = json!(version);
            let name = format!("{ask:?} {version} {key} {schema}");
            if let Some(reason) = unusable {
                check(Case {
                    name: &name,
                    document: target.clone(),
                    binding: json!({"path": "/upload", "method": "post"}),
                    context: None,
                    refused: Some(r#"{"body":{"w":"x"}}"#),
                    challenged: Some("{}"),
                    reason: if reason == "form-body-unimplemented" {
                        "body-unsendable"
                    } else {
                        reason
                    },
                    every_input: false,
                })
                .await;
                assert!(offered_without_body(&target).await, "{name}");
                target["paths"]["/upload"]["post"]["requestBody"]["required"] = json!(true);
                let entry = omission(&target, "/paths/~1upload/post").await;
                // OA31-079 leaves the target out; a form this implementation offers no
                // body under is its own limit.
                let status = if reason == "request-body-dialect-unusable" {
                    "excluded"
                } else {
                    "implementation-unsupported"
                };
                assert_eq!(entry["status"], status, "{name}");
                assert_eq!(
                    entry["reasonCode"],
                    format!("openbindings.openapi.{reason}"),
                    "{name}: {entry}"
                );
                let message = entry["message"].as_str().unwrap();
                assert_eq!(
                    message.contains("(OA31-079)"),
                    unusable == RULE,
                    "{name}: {entry}"
                );
            } else {
                let data = sdk::source_data(&target, None);
                let request = sdk::request(
                    kind_of(&target),
                    &data,
                    &json!({"path": "/upload", "method": "post"}),
                    None,
                );
                let decided = OpenApi::default()
                    .call_result(&request, Some(&JsonValue::parse(value).unwrap()))
                    .await;
                assert!(
                    matches!(decided, Ok(Call::Challenge(_))),
                    "{name}: {decided:?}"
                );
                assert!(offered_with_body(&target).await, "{name}");
            }
        }
    }
}

#[tokio::test]
async fn unresolved_or_conflicting_form_references_refuse_before_any_challenge() {
    // OA31-079 makes a request body unusable when a member's property schema, read with its
    // references followed, is of another dialect or holds a `$ref` and a keyword beside it
    // that give different types, and OA31-023 makes a target depend on its request body
    // whenever content is sent: so every call that sends content is refused, even one whose
    // input omits the member at fault (Q300). An unresolved or dynamic reference
    // likewise leaves the 3.1 property facts unknown. In 3.0, siblings are ignored and
    // an unresolved property affects only a member whose serialization needs it.
    let string = json!({"type": "string"});
    let urlencoded = "application/x-www-form-urlencoded";
    let multipart = "multipart/form-data";
    let reference = json!({"$ref": "#/components/schemas/Missing"});
    let media = json!({});
    let styled = json!({"n": {"style": "form"}});
    for (key, n, encoding) in [
        // Q300's member: a `$ref` to a string beside `type: integer`.
        (
            multipart,
            json!({"$ref": "#/components/schemas/S", "type": "integer"}),
            &media,
        ),
        (
            urlencoded,
            json!({"$ref": "#/components/schemas/S", "type": "integer"}),
            &media,
        ),
        (urlencoded, reference.clone(), &media),
        (multipart, reference.clone(), &media),
        // A style-branch part's schema is read for its coding, which a reference may hold.
        (multipart, reference.clone(), &styled),
        (urlencoded, reference.clone(), &styled),
        (
            urlencoded,
            json!({"type": "array", "items": reference}),
            &media,
        ),
        // The client follows a `$dynamicRef` too.
        (
            urlencoded,
            json!({"$dynamicRef": "#/components/schemas/S"}),
            &media,
        ),
        (
            multipart,
            json!({"$dynamicRef": "#/components/schemas/S"}),
            &media,
        ),
    ] {
        for ask in ASKS {
            let mut target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"content": {key: {
                        "schema": {"type": "object", "properties": {"n": n, "m": string}},
                        "encoding": encoding
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            target["components"]["schemas"] = json!({"S": string});
            let name = format!("{ask:?} {key} {n} {encoding}");
            check(Case {
                name: &name,
                document: target.clone(),
                binding: json!({"path": "/upload", "method": "post"}),
                context: None,
                refused: Some(r#"{"body":{"m":"x"}}"#),
                challenged: Some("{}"),
                reason: "body-unsendable",
                every_input: false,
            })
            .await;
            assert!(offered_without_body(&target).await, "{name}");
            target["paths"]["/upload"]["post"]["requestBody"]["required"] = json!(true);
            let reason = if n.get("type").and_then(Value::as_str) == Some("integer") {
                "openbindings.openapi.form-property-schema-unusable"
            } else if n.get("$dynamicRef").is_some() {
                "openbindings.openapi.form-body-unimplemented"
            } else {
                "openbindings.openapi.form-schema-declaration-unusable"
            };
            assert_eq!(
                omitted(&target).await,
                [("/paths/~1upload/post".to_owned(), reason.to_owned())],
                "{name}"
            );
        }
    }
    // Under the 3.0 kind the member at fault refuses only when it is sent.
    for key in [urlencoded, multipart] {
        for ask in ASKS {
            let mut target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"content": {key: {"schema": {
                        "type": "object",
                        "properties": {"n": reference, "m": string}
                    }}}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            target["openapi"] = json!("3.0.4");
            target["components"]["schemas"] = json!({"S": string});
            let name = format!("{ask:?} 3.0 {key}");
            check(Case {
                name: &name,
                document: target,
                binding: json!({"path": "/upload", "method": "post"}),
                context: None,
                refused: Some(r#"{"body":{"n":"x"}}"#),
                challenged: Some(r#"{"body":{"m":"x"}}"#),
                reason: "body-unsendable",
                every_input: false,
            })
            .await;
        }
    }
}

#[tokio::test]
async fn a_body_whose_every_form_key_oa31_079_makes_unusable_names_the_rule_in_pull() {
    // A required body declaring both form media types, neither of which the kinds choose
    // without a binding's `media`, over a schema OA31-079 makes unusable under each: a pull
    // can offer neither, and reports the rule, not that no media could be chosen. A binding
    // naming either is refused under the same reason. When only one key is unusable by that
    // rule and the other for this implementation's own reason, no one rule is the reason.
    // Each key's embedded resource has its own `$id`, as two resources in one document must.
    const DRAFT07: &str = "http://json-schema.org/draft-07/schema#";
    let string = json!({"type": "string"});
    let embedded = |id: &str| {
        json!({"type": "object", "properties": {
            "p": {"$id": format!("https://example.test/{id}"), "$schema": DRAFT07, "type": "string"},
            "w": string
        }})
    };
    let root = json!({"$schema": DRAFT07, "type": "object", "properties": {"p": string}});
    let referenced =
        json!({"type": "object", "properties": {"p": {"$ref": "#/components/schemas/Missing"}}});
    let urlencoded = "application/x-www-form-urlencoded";
    let multipart = "multipart/form-data";
    for (form, parts, reason) in [
        (
            embedded("a"),
            embedded("b"),
            "request-body-dialect-unusable",
        ),
        (root.clone(), root.clone(), "request-body-dialect-unusable"),
        (embedded("a"), referenced.clone(), "request-media-unchosen"),
    ] {
        for ask in ASKS {
            let mut target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {
                        urlencoded: {"schema": form},
                        multipart: {"schema": parts}
                    }},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            target["components"]["schemas"] = json!({"S": string});
            let name = format!("{ask:?} {form} {parts}");
            let entry = omission(&target, "/paths/~1upload/post").await;
            let status = if reason == "request-body-dialect-unusable" {
                "excluded"
            } else {
                "implementation-unsupported"
            };
            assert_eq!(entry["status"], status, "{name}");
            assert_eq!(
                entry["reasonCode"],
                format!("openbindings.openapi.{reason}"),
                "{name}: {entry}"
            );
            assert_eq!(
                entry["message"].as_str().unwrap().contains("(OA31-079)"),
                reason == "request-body-dialect-unusable",
                "{name}: {entry}"
            );
            let data = sdk::source_data(&target, None);
            let request = sdk::request(
                KIND_31,
                &data,
                &json!({"path": "/upload", "method": "post", "media": urlencoded}),
                None,
            );
            let decided = OpenApi::default()
                .call_result(
                    &request,
                    Some(&JsonValue::parse(r#"{"body":{"w":"x"}}"#).unwrap()),
                )
                .await;
            assert!(
                matches!(
                    decided,
                    Ok(Call::Refused(ref refusal)) if refusal.code() == "request-body-dialect-unusable"
                ),
                "{name}: {decided:?}"
            );
        }
    }
}

#[tokio::test]
async fn the_oa31_079_pull_reason_counts_every_key_that_could_carry_the_body() {
    // A required body no media can be chosen for is omitted naming OA31-079 only when every
    // declared key that could carry it, a range a binding's `media` may apply included, is
    // one OA31-079 makes unusable. A `multipart/*` range over a schema of the form dialects
    // carries a `multipart/form-data` body, and `image/*` an `image/png` one, so beside them
    // no one rule is why nothing could be chosen (`request-media-unchosen`), and a binding
    // naming such a media type meets the challenge. A range OA31-079 makes unusable too
    // leaves the rule as the reason, and so does a `multipart` type the kinds exclude, which
    // carries no body. An `application/*` range is chosen as `application/json`, so a pull
    // offers the target and no reason arises.
    const DRAFT07: &str = "http://json-schema.org/draft-07/schema#";
    let string = json!({"type": "string"});
    let embedded = |id: &str| {
        json!({"type": "object", "properties": {
            "p": {"$id": format!("https://example.test/{id}"), "$schema": DRAFT07, "type": "string"},
            "w": string
        }})
    };
    let urlencoded = "application/x-www-form-urlencoded";
    let plain = json!({"type": "object", "properties": {"w": string}});
    for (other, schema, reason, carried) in [
        (
            "multipart/*",
            Some(plain.clone()),
            Some("request-media-unchosen"),
            Some(("multipart/form-data", r#"{"body":{"w":"x"}}"#)),
        ),
        (
            "image/*",
            None,
            Some("request-media-unchosen"),
            Some(("image/png", r#"{"body":"AAE="}"#)),
        ),
        (
            "multipart/*",
            Some(embedded("b")),
            Some("request-body-dialect-unusable"),
            None,
        ),
        (
            "multipart/mixed",
            Some(plain.clone()),
            Some("request-body-dialect-unusable"),
            None,
        ),
        ("application/*", None, None, None),
    ] {
        let mut media = json!({});
        if let Some(schema) = schema {
            media["schema"] = schema;
        }
        let target = document(
            Ask::Server,
            "/upload",
            "post",
            json!({
                "requestBody": {"required": true, "content": {
                    urlencoded: {"schema": embedded("a")},
                    other: media
                }},
                "responses": {"204": {"description": "empty"}}
            }),
            None,
        );
        let name = format!("{other} {reason:?}");
        let Some(reason) = reason else {
            assert!(omitted(&target).await.is_empty(), "{name}");
            continue;
        };
        let entry = omission(&target, "/paths/~1upload/post").await;
        assert_eq!(
            entry["reasonCode"],
            format!("openbindings.openapi.{reason}"),
            "{name}: {entry}"
        );
        assert_eq!(
            entry["message"].as_str().unwrap().contains("(OA31-079)"),
            reason == "request-body-dialect-unusable",
            "{name}: {entry}"
        );
        if let Some((media, input)) = carried {
            let data = sdk::source_data(&target, None);
            let request = sdk::request(
                KIND_31,
                &data,
                &json!({"path": "/upload", "method": "post", "media": media}),
                None,
            );
            let decided = OpenApi::default()
                .call_result(&request, Some(&JsonValue::parse(input).unwrap()))
                .await;
            assert!(
                matches!(decided, Ok(Call::Challenge(_))),
                "{name}: {decided:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_multipart_schema_or_encoding_the_client_refuses_is_refused_first() {
    // The client reads each schema it selects for a media-branch part through its schema
    // index, which refuses a node that is not a schema (an object, or in 3.1 a boolean), and
    // in 3.1 one holding `$schema` where no resource begins, an `$id` that is not a string
    // or names a fragment, or an `$anchor` or `$dynamicAnchor` that is not an anchor name.
    // It reads each Encoding Object it applies, and each Encoding header but `Content-Type`
    // as a Header Object. Each is refused before any challenge; a pull does not offer a
    // required body holding one and offers an optional one without it.
    let string = json!({"type": "string"});
    let dialect = "https://json-schema.org/draft/2020-12/schema";
    let body = |properties: Value, extra: Value| {
        let mut schema = json!({"type": "object", "properties": properties});
        for (k, v) in extra.as_object().unwrap() {
            schema[k] = v.clone();
        }
        schema
    };
    // The member's schema, the body schema's other members, its encoding, and an input the
    // client refuses.
    let mut cases = vec![
        (
            "3.1.2",
            json!({"p": {"$schema": dialect, "type": "string"}, "w": string}),
            json!({}),
            None,
            r#"{"body":{"p":"a"}}"#,
        ),
        (
            "3.1.2",
            json!({"p": {"$id": 5, "type": "string"}, "w": string}),
            json!({}),
            None,
            r#"{"body":{"p":"a"}}"#,
        ),
        (
            "3.1.2",
            json!({"p": {"$id": "https://example.test/p#part", "type": "string"}, "w": string}),
            json!({}),
            None,
            r#"{"body":{"p":"a"}}"#,
        ),
        (
            "3.1.2",
            json!({"p": {"$anchor": "1st", "type": "string"}, "w": string}),
            json!({}),
            None,
            r#"{"body":{"p":"a"}}"#,
        ),
        (
            "3.1.2",
            json!({"p": {"$dynamicAnchor": 5, "type": "string"}, "w": string}),
            json!({}),
            None,
            r#"{"body":{"p":"a"}}"#,
        ),
        (
            "3.1.2",
            json!({"p": 5, "w": string}),
            json!({}),
            None,
            r#"{"body":{"p":"AAE="}}"#,
        ),
        (
            "3.0.4",
            json!({"p": true, "w": string}),
            json!({}),
            None,
            r#"{"body":{"p":"a"}}"#,
        ),
        (
            "3.1.2",
            json!({"p": {"type": "array", "items": {"$schema": dialect, "type": "string"}}, "w": string}),
            json!({}),
            None,
            r#"{"body":{"p":["a"]}}"#,
        ),
        (
            "3.1.2",
            json!({"w": string}),
            json!({"additionalProperties": {"$schema": dialect, "type": "string"}}),
            None,
            r#"{"body":{"p":"a"}}"#,
        ),
        (
            "3.0.4",
            json!({"w": string}),
            json!({"additionalProperties": {"type": "array", "items": 5}}),
            None,
            r#"{"body":{"p":["a"]}}"#,
        ),
    ];
    // Encoding Objects and headers the client cannot read make the body unusable here,
    // whatever is sent.
    for encoding in [
        json!({"p": "text/plain"}),
        json!({"p": {"headers": {"X-Trace": 5}}}),
        json!({"p": {"headers": {"X-Trace": {"name": "X-Trace", "schema": string}}}}),
        json!({"p": {"headers": {"X-Trace": {"in": "header"}}}}),
    ] {
        cases.push((
            "3.1.2",
            json!({"p": string, "w": string}),
            json!({}),
            Some(encoding),
            r#"{"body":{"w":"a"}}"#,
        ));
    }
    for (version, properties, extra, encoding, refused) in cases {
        let mut media = json!({"schema": body(properties, extra)});
        if let Some(encoding) = encoding {
            media["encoding"] = encoding;
        }
        for ask in ASKS {
            let mut target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {"multipart/form-data": media}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            target["openapi"] = json!(version);
            let whole = media.get("encoding").is_some();
            check(Case {
                name: &format!("{ask:?} {version} {media}"),
                document: target.clone(),
                binding: json!({"path": "/upload", "method": "post"}),
                context: None,
                refused: Some(refused),
                challenged: (!whole).then_some(r#"{"body":{"w":"abc"}}"#),
                reason: "body-unsendable",
                every_input: false,
            })
            .await;
            // A member the schema does not declare is refused, but a body holding declared
            // members alone is sent, so a pull offers it.
            if media["schema"].get("additionalProperties").is_some() {
                assert!(offered_with_body(&target).await, "{version} {media}");
                continue;
            }
            let part = &media["schema"]["properties"]["p"];
            let omission =
                if part.get("$schema").is_some() || part["items"].get("$schema").is_some() {
                    "openbindings.openapi.request-body-dialect-unusable"
                } else if media["encoding"].get("p").is_some_and(|encoding| {
                    !encoding.is_object()
                        || encoding.get("headers").is_some_and(|headers| {
                            !headers.is_object()
                                || headers.get("X-Trace").is_some_and(|field| {
                                    !field.is_object()
                                        || field.get("name").is_some()
                                        || field.get("in").is_some()
                                        || field
                                            .get("$ref")
                                            .is_some_and(|reference| !reference.is_string())
                                        || field
                                            .get("required")
                                            .is_some_and(|required| !required.is_boolean())
                                })
                        })
                }) {
                    "openbindings.openapi.form-encoding-declaration-unusable"
                } else {
                    "openbindings.openapi.form-body-unimplemented"
                };
            assert_eq!(
                omitted(&target).await,
                [("/paths/~1upload/post".to_owned(), omission.to_owned())],
                "{version} {media}"
            );
            target["paths"]["/upload"]["post"]["requestBody"]["required"] = json!(false);
            assert!(offered_without_body(&target).await, "{version} {media}");
        }
    }
    // A body whose schema declares no member but leaves the client no schema it reads for
    // one is refused for every member: a pull offers none of it.
    for schema in [
        json!({"type": "object", "properties": {}, "oneOf": [{"required": ["a"]}]}),
        json!({"type": "object", "properties": {}, "additionalProperties": {"anyOf": [string]}}),
    ] {
        let target = document(
            Ask::Credential,
            "/upload",
            "post",
            json!({
                "requestBody": {"required": true, "content": {"multipart/form-data": {"schema": schema}}},
                "responses": {"204": {"description": "empty"}}
            }),
            None,
        );
        if schema.get("oneOf").is_some() {
            assert!(omitted(&target).await.is_empty());
            let wire = recorded(
                &target,
                &json!({"path":"/upload","method":"post"}),
                r#"{"body":{"a":"one"}}"#,
            )
            .await;
            assert!(
                wire.body
                    .as_deref()
                    .unwrap()
                    .contains("name=\"a\"\r\nContent-Type: text/plain\r\n\r\none\r\n")
            );
            continue;
        }
        assert_eq!(
            omitted(&target).await,
            [(
                "/paths/~1upload/post".to_owned(),
                "openbindings.openapi.form-body-unimplemented".to_owned()
            )],
            "{schema}"
        );
    }
    // Schemas the client reads are still sent: an embedded resource of JSON Schema 2020-12,
    // and an anchor.
    for property in [
        json!({"$id": "https://example.test/p", "$schema": dialect, "type": "string"}),
        json!({"$anchor": "part", "type": "string"}),
    ] {
        for ask in ASKS {
            let target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"required": true, "content": {"multipart/form-data": {
                        "schema": {"type": "object", "properties": {"p": property}}
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            let data = sdk::source_data(&target, None);
            let request = sdk::request(
                KIND_31,
                &data,
                &json!({"path": "/upload", "method": "post"}),
                None,
            );
            let decided = OpenApi::default()
                .call_result(
                    &request,
                    Some(&JsonValue::parse(r#"{"body":{"p":"a"}}"#).unwrap()),
                )
                .await;
            assert!(
                matches!(decided, Ok(Call::Challenge(_))),
                "{ask:?} {property}: {decided:?}"
            );
        }
    }
}

#[tokio::test]
async fn input_values_past_the_clients_request_totals_are_refused_first() {
    // The client sums every value a call hands it, with the parameter and form field names,
    // the media type and each header line: their source octets against
    // `limits.document_bytes` and their JSON values against `limits.nodes`. Values each
    // within those limits whose totals pass them are refused before any challenge, and
    // totals within them meet the challenge.
    let pre = async |provider: &OpenApi, document: &Value, input: &str, context: Option<&Value>| {
        let data = sdk::source_data(document, None);
        let request = sdk::request(
            KIND_31,
            &data,
            &json!({"path": "/upload", "method": "post"}),
            context,
        );
        provider
            .call_result(&request, Some(&JsonValue::parse(input).unwrap()))
            .await
    };
    // Two multipart JSON parts of 1,202 values each pass 2,000 values together, though each
    // is within it.
    let multipart = json!({
        "requestBody": {"required": true, "content": {"multipart/form-data": {
            "schema": {"type": "object", "properties": {
                "a": {"type": "object"}, "b": {"type": "object"}
            }}
        }}},
        "responses": {"204": {"description": "empty"}}
    });
    let parts = |n: usize| json!({"body": {"a": {"k": vec![0; n]}, "b": {"k": vec![0; n]}}});
    let few = limited(|l| l.nodes = 2000);
    // A header parameter's text and a JSON body each within 4,096 octets, which together,
    // with the parameter's name and the media type, pass it.
    let header = json!({
        "parameters": [{"name": "X-Note", "in": "header", "schema": {"type": "string"}}],
        "requestBody": {"required": true, "content": {"application/json": {}}},
        "responses": {"204": {"description": "empty"}}
    });
    let noted = |note: usize, body: usize| json!({"header": {"X-Note": "a".repeat(note)}, "body": "b".repeat(body)});
    let small = limited(|l| l.document_bytes = 4096);
    let cases = [
        (&few, &multipart, parts(1200), parts(900)),
        (&small, &header, noted(2500, 2000), noted(1500, 1500)),
    ];
    for (provider, operation, refused, challenged) in cases {
        for ask in ASKS {
            let target = document(ask, "/upload", "post", operation.clone(), None);
            let decided = pre(provider, &target, &refused.to_string(), None).await;
            assert!(
                matches!(decided, Ok(Call::Refused(ref refusal)) if refusal.code() == "input-limit"),
                "{ask:?} {operation}: {decided:?}"
            );
            let decided = pre(provider, &target, &challenged.to_string(), None).await;
            assert!(
                matches!(decided, Ok(Call::Challenge(_))),
                "{ask:?} {operation}: {decided:?}"
            );
        }
    }
    // The base URL counts too. Values ten octets short of the limit are within it until the
    // server's 27-octet base URL is added: once it is elected, before the credential
    // challenge, the call is refused. When context names the server, its answer adds the
    // base URL, and the refusal after it is inherent: those octets did not exist before.
    let close = noted(2060, 2000).to_string();
    let target = document(Ask::Credential, "/upload", "post", header.clone(), None);
    let decided = pre(&small, &target, &close, None).await;
    assert!(
        matches!(decided, Ok(Call::Refused(ref refusal)) if refusal.code() == "input-limit"),
        "{decided:?}"
    );
    let target = document(Ask::Server, "/upload", "post", header.clone(), None);
    let decided = pre(&small, &target, &close, None).await;
    assert!(matches!(decided, Ok(Call::Challenge(_))), "{decided:?}");
    let decided = pre(
        &small,
        &target,
        &close,
        Some(&json!({"server": {"url": ORIGIN}})),
    )
    .await;
    assert!(
        matches!(decided, Ok(Call::Refused(ref refusal)) if refusal.code() == "input-limit"),
        "{decided:?}"
    );
    // With nothing to ask for, values whose totals equal the limits are built and ready to
    // send, and one less refuses: two parts of 902 values each; and the name, the header
    // text with its quotes, the media type, the body's text and the base URL.
    let at = async |operation: &Value,
                    input: &Value,
                    limits: &dyn Fn(&mut openbindings_openapi::Limits, usize),
                    total: usize| {
        let mut open = document(Ask::Credential, "/upload", "post", operation.clone(), None);
        open.as_object_mut().unwrap().remove("security");
        for (limit, ready) in [(total, true), (total - 1, false)] {
            let provider = limited(|l| limits(l, limit));
            let decided = pre(&provider, &open, &input.to_string(), None).await;
            if ready {
                assert!(matches!(decided, Ok(Call::Sent)), "{limit}: {decided:?}");
            } else {
                assert!(
                    matches!(decided, Ok(Call::Refused(ref refusal)) if refusal.code() == "input-limit"),
                    "{limit}: {decided:?}"
                );
            }
        }
    };
    at(&multipart, &parts(900), &|l, n| l.nodes = n, 2 * 902).await;
    let base = format!("{ORIGIN}/").len();
    let bytes = "X-Note".len() + 1502 + "application/json".len() + 1502 + base;
    at(
        &header,
        &noted(1500, 1500),
        &|l, n| l.document_bytes = n,
        bytes,
    )
    .await;
    // A member map's constants are in every call, so constants past the totals make a
    // preflight refuse.
    let target = document(Ask::Credential, "/upload", "post", header, None);
    let data = sdk::source_data(&target, None);
    let binding = json!({"path": "/upload", "method": "post", "input": {
        "header": {"X-Note": {"const": "a".repeat(2500)}},
        "body": {"const": "b".repeat(2000)}
    }});
    let calling = limited(|l| l.document_bytes = 4096).with_transport(host(Seen::default()));
    let predicted = calling
        .preflight(
            sdk::request(KIND_31, &data, &binding, None),
            CancellationToken::new(),
        )
        .unwrap()
        .await;
    assert_eq!(predicted.map(|_| ()).unwrap_err().code(), "ERR_REFUSED");
}

/// The least value in `low..=high` at which `holds`, which holds at every greater value.
async fn least_at<F: std::future::Future<Output = bool>>(
    low: usize,
    high: usize,
    holds: impl Fn(usize) -> F,
) -> usize {
    assert!(holds(high).await && !holds(low).await, "{low}..={high}");
    let (mut low, mut high) = (low, high);
    while low + 1 < high {
        let middle = low + (high - low) / 2;
        if holds(middle).await {
            high = middle;
        } else {
            low = middle;
        }
    }
    high
}

#[tokio::test]
async fn credential_names_and_origins_count_before_the_challenge_and_in_preflight() {
    // The client counts each credential's scheme name and the origin it is released to
    // against `limits.document_bytes`, with the call's other values and its base URL. The
    // scheme names and the destination are known when a credential is asked for, so the
    // least limit at which a call is challenged is the least at which its answer is sent,
    // but for the credential's own value: here the one-octet `t` or `k`. With several
    // alternatives a challenge offers, the least any of them adds counts. A preflight adds
    // the elected server's base URL to a member map's constants as a call does, and so
    // predicts the challenge at the same least limit.
    let operation = json!({
        "parameters": [{"name": "X-Note", "in": "header", "schema": {"type": "string"}}],
        "requestBody": {"required": true, "content": {"application/json": {}}},
        "responses": {"204": {"description": "empty"}}
    });
    let binding = json!({"path": "/upload", "method": "post", "input": {
        "header": {"X-Note": {"const": "a".repeat(2000)}},
        "body": {"const": "b".repeat(2000)}
    }});
    for (security, asked, answer) in [
        (json!([{"Token": []}]), None, json!({"Token": "t"})),
        (
            json!([{"Token": []}]),
            Some(json!({"security": ["Token"]})),
            json!({"Token": "t"}),
        ),
        (
            json!([{"Token": []}, {"Key": []}]),
            None,
            json!({"Key": "k"}),
        ),
    ] {
        let target = document(
            Ask::Credential,
            "/upload",
            "post",
            operation.clone(),
            Some(security.clone()),
        );
        let data = sdk::source_data(&target, None);
        let chosen: Vec<&String> = answer.as_object().unwrap().keys().collect();
        let answered = json!({"security": chosen, "credentials": {ORIGIN: answer}});
        let pre = async |limit: usize, context: Option<Value>| {
            let request = sdk::request(KIND_31, &data, &binding, context.as_ref());
            limited(|l| l.document_bytes = limit)
                .call_result(&request, None)
                .await
        };
        let challenged = least_at(3000, 6000, |limit| {
            let decided = pre(limit, asked.clone());
            async move {
                let decided = decided.await;
                match decided {
                    Ok(Call::Challenge(_)) => true,
                    Ok(Call::Refused(ref refusal)) if refusal.code() == "input-limit" => false,
                    other => panic!("{limit}: {other:?}"),
                }
            }
        })
        .await;
        let sent = least_at(3000, 6000, |limit| {
            let decided = pre(limit, Some(answered.clone()));
            async move {
                let decided = decided.await;
                matches!(decided, Ok(Call::Sent))
            }
        })
        .await;
        assert_eq!(sent, challenged + 1, "{security} {asked:?}");
        let predicted = least_at(3000, 6000, |limit| {
            let request = sdk::request(KIND_31, &data, &binding, asked.as_ref());
            let calling =
                limited(|l| l.document_bytes = limit).with_transport(host(Seen::default()));
            async move {
                match calling
                    .preflight(request, CancellationToken::new())
                    .unwrap()
                    .await
                {
                    Ok(Some(_)) => true,
                    Err(error) if error.code() == "ERR_REFUSED" => false,
                    other => panic!("{limit}: {other:?}"),
                }
            }
        })
        .await;
        assert_eq!(predicted, challenged, "{security} {asked:?}");
    }
}

#[tokio::test]
async fn credential_values_context_holds_count_before_the_challenge_and_in_preflight() {
    // The client counts each credential's value with its scheme name and origin. A value
    // context already holds for the destination is known before any challenge, as the
    // names and origin are: a challenge for an alternative counts the values context holds
    // for it, a challenge choosing among alternatives context satisfies counts the least
    // any of them adds, and the elected alternative context satisfies is counted before its
    // credentials are handed to the client. So a call is challenged only where some answer
    // can be sent, here at one octet below the least limit at which the answer's one-octet
    // `k` is sent, or at that limit when the answer adds no value; and a call needing no
    // challenge is refused as `input-limit` below the least limit at which it is sent, where
    // a preflight refuses too. HTTP Basic counts its user name and password as the client is
    // given them, in Normalization Form C: `e` and a combining acute accent are one `é`.
    let operation = json!({
        "parameters": [{"name": "X-Note", "in": "header", "schema": {"type": "string"}}],
        "requestBody": {"required": true, "content": {"application/json": {}}},
        "responses": {"204": {"description": "empty"}}
    });
    let binding = json!({"path": "/upload", "method": "post", "input": {
        "header": {"X-Note": {"const": "a".repeat(2000)}},
        "body": {"const": "b".repeat(2000)}
    }});
    let token = "t".repeat(400);
    let key = "k".repeat(600);
    let basic = json!({"username": "u", "password": "e\u{301}".repeat(100)});
    for (security, held, answer, unknown) in [
        // One alternative of two schemes, context holding one: the challenge asks for both.
        (
            json!([{"Token": [], "Key": []}]),
            json!({"credentials": {ORIGIN: {"Token": token}}}),
            json!({"security": ["Key", "Token"], "credentials": {ORIGIN: {"Token": token, "Key": "k"}}}),
            1,
        ),
        // The same alternative, chosen by context.
        (
            json!([{"Token": [], "Key": []}]),
            json!({"security": ["Key", "Token"], "credentials": {ORIGIN: {"Token": token}}}),
            json!({"security": ["Key", "Token"], "credentials": {ORIGIN: {"Token": token, "Key": "k"}}}),
            1,
        ),
        (
            json!([{"Basic": [], "Key": []}]),
            json!({"credentials": {ORIGIN: {"Basic": basic}}}),
            json!({"security": ["Basic", "Key"], "credentials": {ORIGIN: {"Basic": basic, "Key": "k"}}}),
            1,
        ),
        // Two alternatives context satisfies: the least either adds, the token's.
        (
            json!([{"Token": []}, {"Key": []}]),
            json!({"credentials": {ORIGIN: {"Token": token, "Key": key}}}),
            json!({"security": ["Token"], "credentials": {ORIGIN: {"Token": token, "Key": key}}}),
            0,
        ),
    ] {
        let mut target = document(
            Ask::Credential,
            "/upload",
            "post",
            operation.clone(),
            Some(security.clone()),
        );
        target["components"]["securitySchemes"]["Basic"] =
            json!({"type": "http", "scheme": "basic"});
        let data = sdk::source_data(&target, None);
        let pre = async |limit: usize, context: &Value| {
            let request = sdk::request(KIND_31, &data, &binding, Some(context));
            limited(|l| l.document_bytes = limit)
                .call_result(&request, None)
                .await
        };
        let challenged = least_at(3000, 8000, |limit| {
            let decided = pre(limit, &held);
            async move {
                let decided = decided.await;
                match decided {
                    Ok(Call::Challenge(_)) => true,
                    Ok(Call::Refused(ref refusal)) if refusal.code() == "input-limit" => false,
                    other => panic!("{limit}: {other:?}"),
                }
            }
        })
        .await;
        let sent = least_at(3000, 8000, |limit| {
            let decided = pre(limit, &answer);
            async move {
                let decided = decided.await;
                matches!(decided, Ok(Call::Sent))
            }
        })
        .await;
        assert_eq!(sent, challenged + unknown, "{security} {held}");
        let predicted = least_at(3000, 8000, |limit| {
            let request = sdk::request(KIND_31, &data, &binding, Some(&held));
            let calling =
                limited(|l| l.document_bytes = limit).with_transport(host(Seen::default()));
            async move {
                match calling
                    .preflight(request, CancellationToken::new())
                    .unwrap()
                    .await
                {
                    Ok(Some(_)) => true,
                    Err(error) if error.code() == "ERR_REFUSED" => false,
                    other => panic!("{limit}: {other:?}"),
                }
            }
        })
        .await;
        assert_eq!(predicted, challenged, "{security} {held}");
    }
    // Context satisfying the one alternative: no challenge, and below the least limit at
    // which the call is sent it is refused as `input-limit` before the client is given the
    // credential, as a preflight predicts.
    for (scheme, value) in [("Token", json!(token)), ("Basic", basic.clone())] {
        let mut target = document(
            Ask::Credential,
            "/upload",
            "post",
            operation.clone(),
            Some(json!([{scheme: []}])),
        );
        target["components"]["securitySchemes"]["Basic"] =
            json!({"type": "http", "scheme": "basic"});
        let data = sdk::source_data(&target, None);
        let context = json!({"credentials": {ORIGIN: {scheme: value}}});
        let pre = async |limit: usize| {
            let request = sdk::request(KIND_31, &data, &binding, Some(&context));
            limited(|l| l.document_bytes = limit)
                .call_result(&request, None)
                .await
        };
        let sent = least_at(3000, 8000, |limit| {
            let decided = pre(limit);
            async move {
                let decided = decided.await;
                matches!(decided, Ok(Call::Sent))
            }
        })
        .await;
        assert!(
            matches!(pre(sent - 1).await, Ok(Call::Refused(ref refusal)) if refusal.code() == "input-limit"),
            "{scheme}: {:?}",
            pre(sent - 1).await
        );
        let predicted = least_at(3000, 8000, |limit| {
            let request = sdk::request(KIND_31, &data, &binding, Some(&context));
            let calling =
                limited(|l| l.document_bytes = limit).with_transport(host(Seen::default()));
            async move {
                match calling
                    .preflight(request, CancellationToken::new())
                    .unwrap()
                    .await
                {
                    Ok(None) => true,
                    Err(error) if error.code() == "ERR_REFUSED" => false,
                    other => panic!("{limit}: {other:?}"),
                }
            }
        })
        .await;
        assert_eq!(predicted, sent, "{scheme}");
    }
}

#[tokio::test]
async fn a_style_branch_value_is_held_only_to_what_the_client_charges_it() {
    // The client holds a style-branch member's content to `body_bytes`, as the adapter
    // charges it while framing the parts, and the member's value, the JSON text it is given
    // to serialize, only to the call's totals. A value whose JSON text is longer than
    // `body_bytes`, while its framed content is within it, is sent.
    let operation = json!({
        "requestBody": {"required": true, "content": {"multipart/form-data": {
            "schema": {"type": "object", "properties": {
                "tags": {"type": "array", "items": {"type": "string"}}
            }},
            "encoding": {"tags": {"style": "form", "explode": false}}
        }}},
        "responses": {"204": {"description": "empty"}}
    });
    // 150 items: the content `a,a,...` is 299 octets, framed in 424 with the boundary lines
    // and the part header, while the JSON text `["a","a",...]` is 601. 250 items frame 624.
    let tags = |n: usize| json!({"body": {"tags": vec!["a"; n]}}).to_string();
    let provider = limited(|l| l.body_bytes = 512);
    for ask in ASKS {
        let target = document(ask, "/upload", "post", operation.clone(), None);
        let data = sdk::source_data(&target, None);
        let request = sdk::request(
            KIND_31,
            &data,
            &json!({"path": "/upload", "method": "post"}),
            None,
        );
        let decided = provider
            .call_result(&request, Some(&JsonValue::parse(tags(150)).unwrap()))
            .await;
        assert!(
            matches!(decided, Ok(Call::Challenge(_))),
            "{ask:?}: {decided:?}"
        );
        let decided = provider
            .call_result(&request, Some(&JsonValue::parse(tags(250)).unwrap()))
            .await;
        assert!(
            matches!(decided, Ok(Call::Refused(ref refusal)) if refusal.code() == "body-unsendable"),
            "{ask:?}: {decided:?}"
        );
    }
    // With nothing to ask for, it is sent: one part holding the joined value.
    let mut open = document(Ask::Credential, "/upload", "post", operation, None);
    open.as_object_mut().unwrap().remove("security");
    let data = sdk::source_data(&open, None);
    let request = sdk::request(
        KIND_31,
        &data,
        &json!({"path": "/upload", "method": "post"}),
        None,
    );
    let seen = Seen::default();
    let calling = limited(|l| l.body_bytes = 512).with_transport(host(seen.clone()));
    let value = tags(150);
    let (_, terminal) = sdk::drive(&calling, request, &[value.as_str()]).await;
    assert!(terminal.is_ok(), "{terminal:?}");
    let sent = seen.borrow()[0].body.clone().unwrap();
    assert_eq!(sent.len(), 424);
    assert!(sent.contains(&vec!["a"; 150].join(",")));
}

#[tokio::test]
async fn a_body_or_additional_schema_the_client_cannot_index_is_refused_first() {
    // The client reads the Media Type schema for every media-branch member of a multipart
    // body, and the `additionalProperties` schema, or its `items`, for a member `properties`
    // does not name, through its schema index. At the Media Type schema `$schema` names the
    // dialect, which must be a string; an embedded resource there may declare only a
    // dialect the client reads (JSON Schema 2020-12, OAS 3.1's two and OAS 3.2's). Under a
    // concrete form key the client's description already refuses a bad body schema, so a
    // range key and a binding's `media` reach it. Each is refused before any challenge.
    let draft07 = "http://json-schema.org/draft-07/schema#";
    let string = json!({"type": "string"});
    let resource = |dialect: &str| json!({"$id": "https://example.test/a", "$schema": dialect, "type": "string"});
    let root = |extra: Value| {
        let mut schema = json!({"type": "object", "properties": {"a": string}});
        for (k, v) in extra.as_object().unwrap() {
            schema[k] = v.clone();
        }
        schema
    };
    // The key, the binding's `media`, the schema, an input refused and one challenged.
    let mut cases = Vec::new();
    for extra in [
        json!({"$anchor": "1st"}),
        json!({"$dynamicAnchor": 5}),
        json!({"$id": "https://example.test/b#x"}),
        json!({"$schema": 5}),
        json!({"$schema": "dialect"}),
    ] {
        cases.push((
            "*/*",
            Some("multipart/form-data"),
            root(extra),
            r#"{"body":{"a":"x"}}"#,
            r#"{}"#,
        ));
    }
    for additional in [
        resource(draft07),
        json!({"type": "array", "items": resource(draft07)}),
    ] {
        let array = additional["type"] == "array";
        cases.push((
            "multipart/form-data",
            None,
            json!({"type": "object", "properties": {"w": string}, "additionalProperties": additional}),
            if array {
                r#"{"body":{"note":["hi"]}}"#
            } else {
                r#"{"body":{"note":"hi"}}"#
            },
            r#"{"body":{"w":"hi"}}"#,
        ));
    }
    for (key, media, schema, refused, challenged) in cases {
        let mut binding = json!({"path": "/upload", "method": "post"});
        if let Some(media) = media {
            binding["media"] = json!(media);
        }
        for ask in ASKS {
            let target = document(
                ask,
                "/upload",
                "post",
                json!({
                    "requestBody": {"content": {key: {"schema": schema}}},
                    "responses": {"204": {"description": "empty"}}
                }),
                None,
            );
            check(Case {
                name: &format!("{ask:?} {key} {schema}"),
                document: target,
                binding: binding.clone(),
                context: None,
                refused: Some(refused),
                challenged: Some(challenged),
                reason: "body-unsendable",
                every_input: false,
            })
            .await;
        }
    }
    // A body declaring no member holds only members the client reads that schema for, so a
    // pull offers none of it.
    let target = document(
        Ask::Credential,
        "/upload",
        "post",
        json!({
            "requestBody": {"required": true, "content": {"multipart/form-data": {"schema":
                {"type": "object", "additionalProperties": resource(draft07)}
            }}},
            "responses": {"204": {"description": "empty"}}
        }),
        None,
    );
    assert_eq!(
        omitted(&target).await,
        [(
            "/paths/~1upload/post".to_owned(),
            "openbindings.openapi.form-body-unimplemented".to_owned()
        )]
    );
    // Dialects the client reads are sent: an `additionalProperties` resource of OAS 3.2's,
    // and a Media Type schema naming JSON Schema 2020-12.
    for (key, media, schema) in [
        (
            "multipart/form-data",
            None,
            json!({"type": "object", "properties": {"w": string}, "additionalProperties": resource("https://spec.openapis.org/oas/3.2/dialect/2026-02-26")}),
        ),
        (
            "*/*",
            Some("multipart/form-data"),
            root(json!({"$schema": "https://json-schema.org/draft/2020-12/schema"})),
        ),
    ] {
        let mut binding = json!({"path": "/upload", "method": "post"});
        if let Some(media) = media {
            binding["media"] = json!(media);
        }
        let target = document(
            Ask::Credential,
            "/upload",
            "post",
            json!({
                "requestBody": {"required": true, "content": {key: {"schema": schema}}},
                "responses": {"204": {"description": "empty"}}
            }),
            None,
        );
        let data = sdk::source_data(&target, None);
        let request = sdk::request(KIND_31, &data, &binding, None);
        let decided = OpenApi::default()
            .call_result(
                &request,
                Some(&JsonValue::parse(r#"{"body":{"a":"x","note":"hi"}}"#).unwrap()),
            )
            .await;
        assert!(
            matches!(decided, Ok(Call::Challenge(_))),
            "{schema}: {decided:?}"
        );
    }
}

#[tokio::test]
async fn a_part_content_type_past_the_clients_metadata_limit_untrimmed_is_refused_first() {
    // The client refuses a part's declared `contentType` longer than
    // `limits.form_metadata_bytes` as written, before it trims the spaces around it. A
    // padded one past it is refused before any challenge, and one within it is sent.
    let padded = |spaces: usize| format!("text/plain{}", " ".repeat(spaces));
    let operation = |content_type: &str| {
        json!({
            "requestBody": {"required": true, "content": {"multipart/form-data": {
                "schema": {"type": "object", "properties": {"p": {"type": "string"}}},
                "encoding": {"p": {"contentType": content_type}}
            }}},
            "responses": {"204": {"description": "empty"}}
        })
    };
    let limit = openbindings_openapi::Limits::default().form_metadata_bytes;
    for ask in ASKS {
        let target = document(
            ask,
            "/upload",
            "post",
            operation(&padded(limit + 1 - "text/plain".len())),
            None,
        );
        check(Case {
            name: &format!("{ask:?}"),
            document: target,
            binding: json!({"path": "/upload", "method": "post"}),
            context: None,
            refused: Some(r#"{"body":{"p":"x"}}"#),
            challenged: Some(r#"{"body":{"other":"ok"}}"#),
            reason: "body-unsendable",
            every_input: false,
        })
        .await;
    }
    let mut open = document(
        Ask::Credential,
        "/upload",
        "post",
        operation(&padded(limit - "text/plain".len())),
        None,
    );
    open.as_object_mut().unwrap().remove("security");
    let data = sdk::source_data(&open, None);
    let request = sdk::request(
        KIND_31,
        &data,
        &json!({"path": "/upload", "method": "post"}),
        None,
    );
    let decided = OpenApi::default()
        .call_result(
            &request,
            Some(&JsonValue::parse(r#"{"body":{"p":"x"}}"#).unwrap()),
        )
        .await;
    assert!(matches!(decided, Ok(Call::Sent)), "{decided:?}");
}
