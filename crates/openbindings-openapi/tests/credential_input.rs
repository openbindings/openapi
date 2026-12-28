//! User input that supplies an effective API key stays private wherever its value is placed.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;

use openbindings_openapi::{KIND_31, OpenApi};
use serde_json_compat::{Value, json};

const SECRET: &str = "Vault/marker!";
const ESCAPED: &str = "Vault%2Fmarker%21";
const ORIGIN: &str = "https://keys.example";

fn description(location: &str, path: &str) -> Value {
    let mut parameters = vec![json!({"in":location,"name":"Key","schema":{}})];
    if path.contains("{id}") {
        parameters.push(json!({"in":"path","name":"id","required":true,"schema":{}}));
    }
    json!({"openapi":"3.1.2","info":{"title":"Keys","version":"1"},"servers":[{"url":ORIGIN}],
        "components":{"securitySchemes":{"Access":{"type":"apiKey","in":location,"name":"Key"}}},
        "security":[{"Access":[]}],"paths":{path:{"post":{"parameters":parameters,
            "requestBody":{"content":{"application/json":{}}},"responses":{"204":{"description":"empty"}}}}}})
}

fn private(text: &str) {
    for spelling in [SECRET, ESCAPED, "Vault%2fmarker%21", "Vault~1marker!"] {
        assert!(
            !text.contains(spelling),
            "credential spelling in diagnostic"
        );
    }
}

async fn refusal(doc: &Value, binding: &Value, input: &str, code: &str) -> String {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let req = sdk::request(KIND_31, &sdk::source_data(doc, None), binding, None);
    let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
    let error = result.unwrap_err();
    assert_eq!(error.code(), "ERR_REFUSED");
    private(&format!("{error} {error:?}"));
    assert!(error.data().is_none());
    let why = why.unwrap();
    let typed = sdk::openapi(&why);
    let refusal = typed.refusal().unwrap();
    assert_eq!(refusal.code(), code, "{why}");
    private(&format!(
        "{why} {why:?} {refusal} {refusal:?} {}",
        refusal.remedy().target()
    ));
    assert!(seen.borrow().is_empty());
    refusal.message().unwrap().to_owned()
}

#[tokio::test]
async fn a_supplied_cookie_header_is_masked_whole_at_any_length() {
    let mut doc = description("header", "/x");
    doc["security"] = json!([]);
    doc["paths"]["/x"]["post"]["parameters"] = json!([{"in":"header","name":"Cookie","schema":{}}]);
    let mapped = json!({"method":"post","path":"/x","input":{"header":{"Cookie":"provided"}}});
    let native = json!({"method":"post","path":"/x"});
    for secret in ["7", "a=1; b=2", SECRET] {
        let name = json!(secret);
        let input = format!(r#"{{"provided":{name},"other":{{{name}:1,{name}:2}}}}"#);
        let message = refusal(&doc, &mapped, &input, "input-duplicate-name").await;
        assert!(message.contains("[redacted]"), "{message}");
        let mut input = json!({"header":{"cookie":secret}});
        input["query"][secret] = json!(0);
        let message = refusal(&doc, &native, &input.to_string(), "parameter-undeclared").await;
        assert!(message.contains("[redacted]"), "{message}");
    }
}

#[tokio::test]
async fn supplied_keys_keep_their_values_off_every_diagnostic_surface() {
    for (location, path) in [
        ("header", "/x/{id}"),
        ("query", "/x"),
        ("header", "/x"),
        ("cookie", "/x"),
        ("query", "/x?placed=pre-{Key}"),
        ("query", "/gather"),
    ] {
        let doc = description(location, path);
        let mut map = json!({location:{"Key":"provided"}});
        if path.contains("{id}") {
            map["path"] = json!({"id":"provided"});
        }
        let clean = json!({"provided":SECRET});
        let binding = json!({"method":"post","path":path,"input":map});
        let report = sdk::pulled(&OpenApi::default(), KIND_31, &sdk::source_data(&doc, None)).await;
        let report = sdk::result_json(&report);
        private(&report.to_string());
        assert!(
            report
                .to_string()
                .contains("openbindings.openapi.parameter-credential")
        );
        // A member no slot takes can have the same secret as its name. It goes nowhere.
        let sent = |input: Value| {
            let request = sdk::request(KIND_31, &sdk::source_data(&doc, None), &binding, None);
            async move {
                let seen = wire::Seen::default();
                let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
                let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
                assert!(result.is_ok() && why.is_none(), "{why:?}");
                seen.take()
            }
        };
        let expected = sent(clean.clone()).await;
        assert_eq!(expected.len(), 1);
        for spelling in [SECRET, ESCAPED, "Vault%2fmarker%21"] {
            let mut input = clean.clone();
            input[spelling] = json!(0);
            assert_eq!(sent(input).await, expected);
        }
        let duplicate = r#"{"provided":{"Vault/marker!":1,"Vault/marker!":2}}"#;
        refusal(&doc, &binding, duplicate, "input-duplicate-name").await;
        let mut native = json!({location:{"Key":SECRET}});
        native["query"][ESCAPED] = json!("value");
        if path.contains("{id}") {
            native["path"] = json!({"id":SECRET})
        }
        refusal(
            &doc,
            &json!({"path":path,"method":"post"}),
            &native.to_string(),
            "parameter-undeclared",
        )
        .await;

        // Ordinary input really reaches each placement, including a body made by the rest slot.
        let mut successful = binding.clone();
        let mut input = clean.clone();
        if path == "/gather" {
            successful["input"]["body"] = json!("*");
            input["inside"] = json!({"value":SECRET});
        }
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let req = sdk::request(KIND_31, &sdk::source_data(&doc, None), &successful, None);
        let (result, why) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
        assert!(
            result.is_ok() && why.is_none(),
            "{location} {path}: {why:?}"
        );
        let recorded = seen.borrow();
        assert_eq!(recorded.len(), 1);
        let wire = &recorded[0];
        match (location, path) {
            ("header", "/x/{id}") => {
                assert_eq!(wire.target, format!("{ORIGIN}/x/{ESCAPED}"));
                assert_eq!(wire.header("key"), Some(SECRET));
            }
            ("header", _) => assert_eq!(wire.header("key"), Some(SECRET)),
            ("cookie", _) => assert_eq!(wire.header("cookie"), Some("Key=Vault%2Fmarker%21")),
            ("query", "/gather") => assert_eq!(
                wire.body.as_deref(),
                Some(r#"{"inside":{"value":"Vault/marker!"}}"#)
            ),
            ("query", "/x") => assert_eq!(wire.target, format!("{ORIGIN}/x?Key={ESCAPED}")),
            _ => assert_eq!(wire.target, format!("{ORIGIN}/x?placed=pre-{ESCAPED}")),
        }
    }
}

#[tokio::test]
async fn a_concrete_key_and_a_gathered_member_cannot_disclose_a_parameter_credential() {
    let path = "/x/{id}";
    let mut doc = description("header", path);
    doc["paths"][format!("/x/{ESCAPED}")] =
        json!({"post":{"responses":{"204":{"description":"empty"}}}});
    let binding = json!({"path":path,"method":"post","input":{"header":{"Key":"token"},"path":{"id":"token"}}});
    refusal(
        &doc,
        &binding,
        &json!({"token":SECRET}).to_string(),
        "path-concrete-collision",
    )
    .await;

    let mut doc = description("header", "/gather");
    doc["paths"]["/gather"]["post"]["requestBody"] = json!({"content":{"multipart/form-data":{"schema":{"type":"object","properties":{"v":{"type":"string","contentEncoding":"base64"}}}}}});
    let binding =
        json!({"path":"/gather","method":"post","input":{"header":{"Key":"token"},"body":"*"}});
    let input = json!({"token":SECRET,"v":{"nested":{ESCAPED:SECRET}}});
    refusal(&doc, &binding, &input.to_string(), "body-unsendable").await;
}

#[tokio::test]
async fn validation_and_serialization_errors_keep_only_the_credential_location() {
    let path = "/x";
    let mut doc = description("header", path);
    let binding = json!({"method":"post","path":path});
    let mut native = json!({"header":{"Key":SECRET}});
    native[ESCAPED] = json!(true);
    refusal(&doc, &binding, &native.to_string(), "input-not-native").await;
    let two = json!({"header":{"Key":SECRET,"KEY":ESCAPED}});
    refusal(
        &doc,
        &binding,
        &two.to_string(),
        "header-parameter-repeated",
    )
    .await;
    let invalid = json!({"header":{"Key":format!("{SECRET}\n")}});
    refusal(
        &doc,
        &binding,
        &invalid.to_string(),
        "parameter-value-unsendable",
    )
    .await;
    doc["paths"][path]["post"]["parameters"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"list","in":"query","style":"deepObject","schema":{}}));
    let nested = json!({"header":{"Key":SECRET},"query":{"list":[{ESCAPED:SECRET}]}});
    refusal(&doc, &binding, &nested.to_string(), "array-format-required").await;
    // The sensitive parameter itself can be an object. Its keys have the same
    // protection as its values if another member's diagnostic contains them.
    let map = json!({"method":"post","path":path,
        "input":{"header":{"Key":"object"},"query":{"list":"list"}}});
    let obj = json!({"object":{SECRET:"private"},"list":[{ESCAPED:SECRET}]});
    refusal(&doc, &map, &obj.to_string(), "array-format-required").await;
}

/// A supplied field replaces what would go on the wire (OA31-098).
/// The credential at the destination still has to be in its declared form (OA31-127).
#[tokio::test]
async fn a_supplied_field_replaces_the_wire_value_but_does_not_change_credential_types() {
    use openbindings_openapi::{KIND_20, Preflight};
    let basic = json!({
        "swagger":"2.0","info":{"title":"Keys","version":"1"},
        "host":"keys.example","schemes":["https"],
        "securityDefinitions":{"Access":{"type":"basic"}},"security":[{"Access":[]}],
        "paths":{"/items":{"post":{"parameters":[{"in":"header","name":"Authorization","type":"string"}],
            "responses":{"204":{"description":"empty"}}}}}
    });
    for (kind, api, field, held, valid) in [
        (
            KIND_31,
            description("header", "/items"),
            "Key",
            json!(" not a field value "),
            true,
        ),
        (
            KIND_20,
            basic.clone(),
            "Authorization",
            json!({"username":"a:b", "password":SECRET}),
            true,
        ),
        (
            KIND_31,
            description("header", "/items"),
            "Key",
            json!(7),
            false,
        ),
        (
            KIND_20,
            basic.clone(),
            "Authorization",
            json!(SECRET),
            false,
        ),
        (
            KIND_20,
            basic,
            "Authorization",
            json!({"username":7,"password":SECRET}),
            false,
        ),
    ] {
        let context = json!({"credentials":{ORIGIN:{"Access":held}}});
        let source = sdk::source_data(&api, None);
        for literal in [false, true] {
            let mut binding = json!({"method":"post","path":"/items"});
            let mut input = json!({"header":{field:"provided"}});
            if literal {
                binding["input"] = json!({"header":{field:{"const":"provided"}}});
                input = json!({});
            }
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let req = sdk::request(kind, &source, &binding, Some(&context));
            let preflight = sdk::checked_preflight(&provider, &req).unwrap();
            assert!(seen.borrow().is_empty());
            let (end, diagnostic) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
            let wire = seen.borrow();
            if valid {
                assert!(
                    matches!(preflight, Preflight::Ready),
                    "{kind}, literal={literal}"
                );
                assert!(end.is_ok(), "{kind}, literal={literal}");
                assert_eq!(wire.len(), 1);
                assert_eq!(wire[0].headers.len(), 1);
                assert_eq!(
                    wire[0].header(&field.to_ascii_lowercase()),
                    Some("provided")
                );
                continue;
            }
            assert!(
                wire.is_empty(),
                "{kind}, literal={literal} dispatched despite wrong credential type"
            );
            assert_eq!(end.unwrap_err().code(), "ERR_REFUSED");
            let Preflight::Refused(before) = preflight else {
                panic!("expected preflight refusal")
            };
            let detail = diagnostic.unwrap();
            let actual = sdk::openapi(&detail).refusal().unwrap();
            for reason in [&before, actual] {
                assert_eq!(reason.code(), "credential-form-invalid");
                assert_eq!(reason.remedy().kind(), "context");
                assert_eq!(
                    reason.remedy().target(),
                    "/credentials/https:~1~1keys.example/Access"
                );
                private(reason.message().unwrap());
            }
        }
    }
}
