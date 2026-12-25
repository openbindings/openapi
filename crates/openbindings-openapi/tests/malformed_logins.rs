//! A security scheme that lacks what a request needs of it disables the alternatives that name
//! it, and no other (OA31-023, OA31-098, OA20-037). What is said of it names the scheme, its
//! place and what it lacks, and never what the description holds instead.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi};
use sdk::{alternatives, selected};
use serde_json_compat::{Value, json};
use wire::{Seen, call, challenge, host, source};

const ORIGIN: &str = "https://api.example.test";
/// A secret somebody put in the wrong member.
const MISPLACED: &str = "sk-misplaced-secret";
const KINDS: [(&str, &str); 4] = [
    (KIND_20, "2.0"),
    (KIND_30, "3.0.4"),
    (KIND_31, "3.1.2"),
    (KIND_32, "3.2.0"),
];

/// `/mixed` takes the broken scheme or a sound key, and `/alone` only the broken one.
fn description(version: &str, name: &str, scheme: &Value) -> Value {
    let key = json!({"type": "apiKey", "in": "header", "name": "X-Key"});
    let bad = json!({(name): []});
    let get = |security: Value| {
        json!({"get": {"security": security,
            "responses": {"204": {"description": "empty"}}}})
    };
    let paths =
        json!({"/mixed": get(json!([bad.clone(), {"Key": []}])), "/alone": get(json!([bad]))});
    let info = json!({"title": "Things", "version": "1"});
    let schemes = json!({(name): scheme, "Key": key});
    if version == "2.0" {
        json!({"swagger": "2.0", "info": info, "host": "api.example.test",
            "schemes": ["https"], "securityDefinitions": schemes, "paths": paths})
    } else {
        json!({"openapi": version, "info": info, "servers": [{"url": ORIGIN}],
            "components": {"securitySchemes": schemes}, "paths": paths})
    }
}

/// Each edition's broken schemes, with what they lack.
fn broken(version: &str) -> Vec<(Value, &'static str)> {
    let mut cases = vec![
        (json!({}), r#""type""#),
        (json!(42), r#""type""#),
        (json!({"type": 5, "x": MISPLACED}), r#""type""#),
        (json!({"type": "apiKey", "in": "header"}), r#""name""#),
        (
            json!({"type": "apiKey", "in": "query", "name": [MISPLACED]}),
            r#""name""#,
        ),
        (json!({"type": "apiKey", "name": MISPLACED}), r#""in""#),
        (
            json!({"type": "apiKey", "name": "X-Key", "in": MISPLACED}),
            r#""in""#,
        ),
        (
            json!({"type": "apiKey", "name": "X-Key", "in": "path"}),
            r#""in""#,
        ),
        (json!({"type": "apiKey"}), r#""name" or "in""#),
    ];
    if version == "2.0" {
        cases.extend([
            (json!({"type": MISPLACED}), r#""type""#),
            (json!({"type": "http", "scheme": MISPLACED}), r#""type""#),
            (
                json!({"type": "openIdConnect", "openIdConnectUrl": MISPLACED}),
                r#""type""#,
            ),
        ]);
    } else {
        cases.push((
            json!({"type": "http", "bearerFormat": MISPLACED}),
            r#""scheme""#,
        ));
    }
    cases
}

fn place(version: &str, name: &str) -> String {
    match version {
        "2.0" => format!("/securityDefinitions/{name}"),
        _ => format!("/components/securitySchemes/{name}"),
    }
}

#[tokio::test]
async fn a_malformed_scheme_leaves_the_other_alternatives_to_a_call() {
    for (kind, version) in KINDS {
        let mut cases = broken(version);
        if version != "2.0" {
            cases.push((json!({"type": MISPLACED}), ""));
        }
        for (scheme, _) in cases {
            let case = format!("{version} {scheme}");
            let src = source(kind, &description(version, "Bad", &scheme), None);
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let both =
                json!({"credentials": {ORIGIN: {"Key": "fixture-key", "Bad": "fixture-bad"}}});

            let error = call(&provider, &src, "/mixed", "get", &["{}"], None)
                .await
                .unwrap_err();
            assert_eq!(error.code(), "CONTEXT_REQUIRED", "{case}");
            let names: Vec<_> = alternatives(&challenge(&error))
                .iter()
                .map(selected)
                .collect();
            assert_eq!(names, [vec!["Key".to_owned()]], "{case}");
            assert!(seen.borrow().is_empty(), "{case}");

            let mut chosen = both.clone();
            chosen["security"] = json!(["Bad"]);
            for (path, context) in [("/mixed", &chosen), ("/alone", &both), ("/alone", &chosen)] {
                let error = call(&provider, &src, path, "get", &["{}"], Some(context))
                    .await
                    .unwrap_err();
                assert!(seen.borrow().is_empty(), "{case} {path}: sent");
                let shown = format!("{error} {error:?}");
                assert!(!shown.contains(MISPLACED), "{case} {path}: {shown}");
                assert!(!shown.contains("fixture-bad"), "{case} {path}: {shown}");
            }

            let mut chosen = both;
            chosen["security"] = json!(["Key"]);
            let sent = call(&provider, &src, "/mixed", "get", &["{}"], Some(&chosen)).await;
            assert!(sent.is_ok(), "{case}: {sent:?}");
            let seen = seen.borrow();
            assert_eq!(seen.len(), 1, "{case}");
            assert_eq!(seen[0].header("x-key"), Some("fixture-key"), "{case}");
            assert!(
                !seen[0]
                    .headers
                    .iter()
                    .any(|(_, value)| value.contains("fixture-bad")),
                "{case}"
            );
        }
    }
}

#[tokio::test]
async fn a_pull_offers_what_is_left_and_names_what_the_scheme_lacks() {
    for (kind, version) in KINDS {
        for (scheme, lacks) in broken(version) {
            // The author chooses the name, so a line break in it stays inside its quotes.
            for (name, shown) in [("Bad", "Bad"), ("Ba\nd", r"Ba\nd")] {
                let case = format!("{version} {scheme}");
                let api = description(version, name, &scheme);
                let pulled =
                    sdk::pull_new(&OpenApi::default(), kind, &sdk::source_data(&api, None))
                        .await
                        .ok()
                        .unwrap();
                assert!(pulled.complete(), "{case}");
                let report = sdk::result_json(&pulled.result)["report"].clone();
                let said =
                    format!(r#"the security scheme "{shown}" has no valid {lacks} (OA31-023)"#);
                let correct = format!(r#"Correct the description at "{}"."#, place(version, shown));

                let added = report["added"].as_array().unwrap();
                assert_eq!(added.len(), 1, "{case}: {report}");
                let notes: Vec<_> = (added[0]["lossy"].as_array().into_iter().flatten())
                    .filter(|note| {
                        note["reasonCode"]
                            == "openbindings.openapi.security-alternative-unavailable"
                    })
                    .collect();
                assert_eq!(notes.len(), 1, "{case}: {report}");
                let omitted = report["omitted"].as_array().unwrap();
                assert_eq!(omitted.len(), 1, "{case}: {report}");
                let omitted = &omitted[0];
                assert_eq!(omitted["details"]["target"], "/paths/~1alone/get", "{case}");
                assert_eq!(omitted["status"], "excluded", "{case}");
                assert_eq!(
                    omitted["reasonCode"], "openbindings.openapi.security-alternative-unusable",
                    "{case}"
                );
                for entry in [notes[0], omitted] {
                    let message = entry["message"].as_str().unwrap();
                    assert!(message.contains(&said), "{case}: {message}");
                    assert!(message.ends_with(&correct), "{case}: {message}");
                    assert!(!message.contains('\n'), "{case}: {message}");
                }
                assert!(!report.to_string().contains(MISPLACED), "{case}: {report}");
            }
        }
    }
}

/// A later 3.x can define a `type` this implementation does not know, so such a scheme is not
/// called malformed.
#[tokio::test]
async fn an_unknown_type_is_this_implementations_limit() {
    for (kind, version) in &KINDS[1..] {
        let api = description(version, "Bad", &json!({"type": MISPLACED}));
        let pulled = sdk::pull_new(&OpenApi::default(), kind, &sdk::source_data(&api, None))
            .await
            .ok()
            .unwrap();
        let report = sdk::result_json(&pulled.result)["report"].clone();
        let omitted = &report["omitted"][0];
        assert_eq!(omitted["status"], "implementation-unsupported", "{report}");
        assert_eq!(omitted["details"]["class"], "notSupported", "{report}");
        assert_eq!(
            omitted["reasonCode"], "openbindings.openapi.security-unimplemented",
            "{report}"
        );
        let said = r#"the security scheme "Bad" has a type this implementation does not know"#;
        assert!(
            omitted["message"].as_str().unwrap().contains(said),
            "{report}"
        );
        let notes = report["added"][0]["lossy"].as_array().unwrap();
        assert!(
            notes
                .iter()
                .any(|note| note["message"].as_str().unwrap().contains(said)),
            "{report}"
        );
        assert!(!report.to_string().contains(MISPLACED), "{report}");
    }
}
