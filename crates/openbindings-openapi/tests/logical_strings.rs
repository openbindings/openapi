//! Logical strings under the caller-owned `Cow` API: names and values are compared by what
//! they decode to, never by their JSON spelling, and nothing a `Cow` can hold is skipped.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings::JsonValue;
use openbindings_invocation::{BindingRequest, CancellationToken, CarrierErrorKind, Context};
use openbindings_openapi::{KIND_31, OpenApi, Preflight};
use std::collections::BTreeSet;

const ORIGIN: &str = "https://api.example.test";
const BACKSLASH: u8 = 0x5C;

/// `template` with each `%` turned into a backslash, so `%u006e` is the JSON escape for
/// `n`. Built at run time so no step that writes this file can collapse an escape.
fn escaped(template: &str) -> String {
    template.replace('%', &char::from(BACKSLASH).to_string())
}

/// The bytes of `text` really hold a `\u` escape, and the plain control holds none.
fn assert_escaped(text: &str, plain: &str) {
    let has_escape = |text: &str| {
        text.as_bytes()
            .windows(2)
            .any(|pair| pair == [BACKSLASH, b'u'])
    };
    assert!(has_escape(text), "no escape in {text}");
    assert!(!has_escape(plain), "an escape in {plain}");
    assert_ne!(text, plain);
}

fn basic_source() -> String {
    sdk::source_data(
        &serde_json_compat::json!({
            "openapi": "3.1.1",
            "info": {"title": "Basic", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "components": {"securitySchemes": {"basicAuth": {"type": "http", "scheme": "basic"}}},
            "security": [{"basicAuth": []}],
            "paths": {"/x": {"get": {"responses": {"204": {"description": "empty"}}}}}
        }),
        None,
    )
}

/// A context whose Basic credential object is written exactly as `credential`.
fn basic_context(credential: &str) -> JsonValue {
    JsonValue::parse(format!(
        r#"{{"credentials":{{"{ORIGIN}":{{"basicAuth":{credential}}}}}}}"#
    ))
    .unwrap()
}

/// The preflight of a Basic-secured binding under the admitted context of `credential`.
fn basic_preflight(credential: &str) -> Preflight {
    let document = sdk::document(
        KIND_31,
        Some(&basic_source()),
        Some(r#"{"path":"/x","method":"get"}"#),
    );
    let context = Context::try_from(basic_context(credential)).expect("admitted context");
    let request = BindingRequest::new(document, sdk::BINDING).with_context(context);
    sdk::checked_preflight(&OpenApi::default(), &request).unwrap()
}

/// A credential that repeats a member name, however spelled, is never admitted: the SDK
/// rejects its context as a duplicate member, so no preflight can see it.
fn unadmitted(credential: &str) {
    let parsed = basic_context(credential);
    assert!(parsed.has_duplicate_names(), "{credential}");
    match Context::try_from(parsed) {
        Err(error) => assert_eq!(
            error.kind(),
            CarrierErrorKind::DuplicateMember,
            "{credential}"
        ),
        Ok(_) => panic!("admitted a repeated member name in {credential}"),
    }
}

fn refused(preflight: Preflight) -> String {
    match preflight {
        Preflight::Refused(why) => why.code().to_owned(),
        other => panic!("expected a refusal, received {other:?}"),
    }
}

#[test]
fn a_basic_credential_is_judged_by_its_logical_member_names() {
    let plain = r#"{"username":"a","password":"b"}"#;
    let spelled = escaped(r#"{"user%u006eame":"a","password":"b"}"#);
    assert_escaped(&spelled, plain);
    let plain_twice = r#"{"username":"a","username":"b"}"#;
    let spelled_twice = escaped(r#"{"username":"a","user%u006eame":"b"}"#);
    assert_escaped(&spelled_twice, plain_twice);
    let spelled_first = escaped(r#"{"user%u006eame":"a","username":"b"}"#);
    assert_escaped(&spelled_first, plain_twice);
    assert!(matches!(basic_preflight(plain), Preflight::Ready));
    // The escape spells the same name, so this is the credential above.
    assert!(matches!(basic_preflight(&spelled), Preflight::Ready));
    // A user name without a password is in no form.
    assert_eq!(
        refused(basic_preflight(r#"{"username":"a"}"#)),
        "credential-form-invalid"
    );
    // The escape repeats the name it spells, whichever member holds it.
    unadmitted(plain_twice);
    unadmitted(&spelled_twice);
    unadmitted(&spelled_first);
}

fn parsed_and_native(text: &str) -> [JsonValue; 2] {
    let native: serde_json_compat::Value = serde_json_compat::from_str(text).unwrap();
    [
        JsonValue::parse(text).unwrap(),
        JsonValue::from_native(&native).unwrap(),
    ]
}

#[test]
fn an_escaped_or_native_header_name_still_warns() {
    let text = escaped(
        r#"{"output":{"body":"*","header":{"Set-%u0043ookie":"cookie","Co%u006enection":"c","X-Trace":"trace"}}}"#,
    );
    assert_escaped(
        &text,
        r#"{"output":{"body":"*","header":{"Set-Cookie":"cookie","Connection":"c","X-Trace":"trace"}}}"#,
    );
    for data in parsed_and_native(&text) {
        let warned: BTreeSet<_> = openbindings_openapi::unexposed_output_headers(data.view())
            .map(|(name, _)| name)
            .collect();
        assert_eq!(warned, BTreeSet::from(["Connection", "Set-Cookie"]));
    }
}

#[test]
fn input_members_are_logical_names() {
    let text = escaped(
        r#"{"input":{"query":{"q":"t%u0065st"},"header":{"X-A":{"const":"k"}},"b%u006fdy":"b%u006fdy"}}"#,
    );
    assert_escaped(
        &text,
        r#"{"input":{"query":{"q":"test"},"header":{"X-A":{"const":"k"}},"body":"body"}}"#,
    );
    for data in parsed_and_native(&text) {
        let places = openbindings_openapi::input_members(data.view()).unwrap();
        let names: BTreeSet<&str> = places.names.iter().map(|name| &**name).collect();
        assert_eq!(names, BTreeSet::from(["body", "test"]));
        assert!(!places.rest);
    }
}

/// One source `api`, one operation `health` and one binding `health.api` whose `source`,
/// `path` and `method` are spelled with escapes.
fn escaped_binding() -> openbindings::ConformantDocument {
    let data = sdk::source_data(
        &serde_json_compat::json!({
            "openapi": "3.1.1",
            "info": {"title": "Escaped", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "paths": {"/x": {"get": {"operationId": "health",
                "responses": {"204": {"description": "empty"}}}}}
        }),
        None,
    );
    let binding = escaped(
        r#"{"operation":"health","source":"%u0061pi","data":{"path":"/%u0078","method":"g%u0065t"}}"#,
    );
    assert_escaped(
        &binding,
        r#"{"operation":"health","source":"api","data":{"path":"/x","method":"get"}}"#,
    );
    sdk::conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{"health":{{}}}},"sources":{{"api":{{"kind":"{KIND_31}","data":{data}}}}},"bindings":{{"health.api":{binding}}}}}"#
    ))
}

#[test]
fn a_binding_names_its_source_and_target_by_logical_text() {
    let document = escaped_binding();
    let provider = OpenApi::default();
    let request = BindingRequest::new(document.clone(), "health.api");
    assert!(matches!(
        sdk::checked_preflight(&provider, &request).unwrap(),
        Preflight::Ready
    ));
    let control = CancellationToken::new();
    let source = provider.prepare_source(document.source("api").unwrap(), &control);
    assert!(matches!(
        source.preflight_details("health.api", &control).unwrap(),
        Preflight::Ready
    ));
}

#[tokio::test]
async fn pull_matches_a_binding_whose_source_is_escaped() {
    let provider = OpenApi::default();
    let (result, _) = sdk::pull(&provider, escaped_binding(), "api")
        .await
        .ok()
        .unwrap();
    // The held binding is the target's; pull adds no second binding for it.
    assert_eq!(sdk::binding_for(&result, "/x", "get"), None);
    let report = sdk::result_json(&result)["report"].clone();
    let existing: Vec<_> = report["existing"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["binding"].as_str())
        .collect();
    assert_eq!(existing, ["health.api"]);
}
