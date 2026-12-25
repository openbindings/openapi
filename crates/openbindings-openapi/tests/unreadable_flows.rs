//! An OAuth flow the description leaves broken, or an OpenID Connect login without its URL,
//! disables nothing: either is a bearer token to a call (OA31-101), and what the call does not read is not judged (OA31-023, OA20-039).
//! A given token is sent once. Without one nothing is sent, and the question for it, and a
//! pull, name the flow and what it lacks.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Options, ResourceInput};
use sdk::{alternatives, selected};
use serde_json_compat::{Value, json};
use wire::{Seen, call, challenge, host, source};

const ORIGIN: &str = "https://api.example.test";
const TOKEN: &str = "fixture-token";
const NOTE: &str = "openbindings.openapi.oauth-flow-unreadable";
const OPENID_NOTE: &str = "openbindings.openapi.openid-url-unreadable";

/// One GET at `/things`, whose only alternatives are `security`.
fn description(version: &str, schemes: Value, security: Value) -> Value {
    let paths = json!({"/things": {"get": {"security": security,
        "responses": {"204": {"description": "empty"}}}}});
    let info = json!({"title": "Things", "version": "1"});
    if version == "2.0" {
        json!({"swagger": "2.0", "info": info, "host": "api.example.test",
            "schemes": ["https"], "securityDefinitions": schemes, "paths": paths})
    } else {
        json!({"openapi": version, "info": info, "servers": [{"url": ORIGIN}],
            "components": {"securitySchemes": schemes}, "paths": paths})
    }
}

/// Each edition's broken schemes, with the text that says what is wrong and where.
fn broken() -> Vec<(&'static str, &'static str, Value, Vec<&'static str>)> {
    let mut cases = vec![
        // A login as published, without `scopes`.
        (
            KIND_20,
            "2.0",
            json!({"type": "oauth2", "flow": "implicit",
                "authorizationUrl": "https://login.example.test/authorize"}),
            vec![r#"/securityDefinitions/Login": it has no valid "scopes"."#],
        ),
        (
            KIND_20,
            "2.0",
            json!({"type": "oauth2"}),
            vec![r#"/securityDefinitions/Login": it has no valid "flow" or "scopes"."#],
        ),
        (
            KIND_20,
            "2.0",
            json!({"type": "oauth2", "flow": "authorizationCode", "scopes": {}}),
            vec![
                r#"/securityDefinitions/Login": "authorizationCode" is no flow that the version of this description defines."#,
            ],
        ),
    ];
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        // The names of other editions, one of them without `scopes` too.
        cases.push((
            kind,
            version,
            json!({"type": "oauth2", "flows": {
                "accessCode": {"scopes": {}}, "application": {"tokenUrl": "x"}
            }}),
            vec![
                r#"/components/securitySchemes/Login/flows/accessCode": "accessCode" is no flow that the version of this description defines."#,
                r#"/components/securitySchemes/Login/flows/application": "application" is no flow that the version of this description defines, and it has no valid "scopes"."#,
            ],
        ));
        if kind != KIND_32 {
            cases.push((
                kind,
                version,
                json!({"type": "oauth2", "flows": {"deviceAuthorization": {
                    "deviceAuthorizationUrl": "https://login.example.test/device",
                    "tokenUrl": "https://login.example.test/token", "scopes": {}
                }}}),
                vec![r#"/flows/deviceAuthorization": "deviceAuthorization" is no flow that"#],
            ));
        }
        for scheme in [
            json!({"type": "openIdConnect"}),
            json!({"type": "openIdConnect", "openIdConnectUrl": 5}),
        ] {
            cases.push((
                kind,
                version,
                scheme,
                vec![
                    r#"OpenID Connect login at "/components/securitySchemes/Login": it has no valid "openIdConnectUrl"."#,
                ],
            ));
        }
        cases.extend([
            (
                kind,
                version,
                json!({"type": "oauth2"}),
                vec![r#"/components/securitySchemes/Login": it has no valid "flows"."#],
            ),
            (
                kind,
                version,
                json!({"type": "oauth2", "flows": {
                    "implicit": {"scopes": {}},
                    "clientCredentials": {"tokenUrl": 5}
                }}),
                vec![
                    r#"/components/securitySchemes/Login/flows/implicit": it has no valid "authorizationUrl"."#,
                    r#"/components/securitySchemes/Login/flows/clientCredentials": it has no valid "tokenUrl" or "scopes"."#,
                ],
            ),
            (
                kind,
                version,
                json!({"type": "oauth2", "flows": {"password": {
                    "tokenUrl": "https://login.example.test/token",
                    "refreshUrl": 5, "scopes": {}
                }}}),
                vec![r#"the value at "/components/securitySchemes/Login/flows/password/refreshUrl" is not valid."#],
            ),
        ]);
    }
    cases
}

fn token() -> Value {
    json!({"credentials": {ORIGIN: {"Login": TOKEN}}})
}

#[tokio::test]
async fn a_given_token_is_sent_once_and_none_asks_for_it() {
    for (kind, version, scheme, said) in broken() {
        let api = description(version, json!({"Login": scheme}), json!([{"Login": []}]));
        let src = source(kind, &api, None);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let result = call(&provider, &src, "/things", "get", &["{}"], Some(&token())).await;
        assert!(result.is_ok(), "{version} {scheme}: {result:?}");
        {
            let sent = seen.borrow();
            assert_eq!(sent.len(), 1, "{version} {scheme}");
            let tokens: Vec<_> = (sent[0].headers.iter())
                .filter(|(name, _)| name == "authorization")
                .map(|(_, value)| value.as_str())
                .collect();
            assert_eq!(tokens, [format!("Bearer {TOKEN}")], "{version} {scheme}");
        }
        for context in [None, Some(json!({"security": ["Login"]}))] {
            seen.borrow_mut().clear();
            let error = call(&provider, &src, "/things", "get", &["{}"], context.as_ref())
                .await
                .unwrap_err();
            assert!(seen.borrow().is_empty(), "{version} {scheme}: sent");
            assert_eq!(error.code(), "CONTEXT_REQUIRED", "{version} {scheme}");
            let question = challenge(&error);
            let names: Vec<_> = alternatives(&question).iter().map(selected).collect();
            assert_eq!(names, [vec!["Login".to_owned()]], "{version} {scheme}");
            let text = strings(&question);
            for said in &said {
                assert!(text.contains(said), "{version} {said}: {text}");
            }
            assert!(
                text.contains("Supply a token obtained another way."),
                "{text}"
            );
            assert!(!text.contains("login.example.test"), "{text}");
        }
    }
}

/// Every string a value holds, one per line.
fn strings(value: &Value) -> String {
    match value {
        Value::String(text) => format!("{text}\n"),
        Value::Array(items) => items.iter().map(strings).collect(),
        Value::Object(members) => members.values().map(strings).collect(),
        _ => String::new(),
    }
}

#[tokio::test]
async fn a_pull_offers_the_operation_and_names_the_flow() {
    for (kind, version, scheme, said) in broken() {
        let api = description(version, json!({"Login": scheme}), json!([{"Login": []}]));
        let pulled = sdk::pull_new(&OpenApi::default(), kind, &sdk::source_data(&api, None))
            .await
            .ok()
            .unwrap();
        assert!(pulled.complete(), "{version} {scheme}");
        assert!(sdk::binding_for(&pulled.result, "/things", "get").is_some());
        let report = sdk::result_json(&pulled.result)["report"].clone();
        assert!(
            report["omitted"].as_array().is_none_or(Vec::is_empty),
            "{report}"
        );
        let code = match scheme["type"].as_str() {
            Some("openIdConnect") => OPENID_NOTE,
            _ => NOTE,
        };
        let added = report["added"].as_array().unwrap();
        assert_eq!(added.len(), 1, "{report}");
        let notes: Vec<_> = added[0]["lossy"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|note| note["reasonCode"] == code)
            .map(|note| note["message"].as_str().unwrap())
            .collect();
        assert_eq!(notes.len(), said.len(), "{version} {scheme}: {report}");
        // A report sorts its notes, so each flow has one, in any order.
        for said in said {
            let naming = notes.iter().filter(|note| note.contains(said)).count();
            assert_eq!(naming, 1, "{version} {said}: {notes:?}");
        }
    }
}

/// A sound flow beside a broken one still offers its sign-in, and another alternative, or
/// none, needs no word of either.
#[tokio::test]
async fn a_broken_flow_leaves_a_sound_one_and_other_alternatives_alone() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let schemes = json!({
            "Login": {"type": "oauth2", "flows": {
                "implicit": {"scopes": {}},
                "clientCredentials": {
                    "tokenUrl": "https://login.example.test/token", "scopes": {}
                }
            }},
            "Key": {"type": "apiKey", "in": "header", "name": "X-Key"}
        });
        let api = description(version, schemes, json!([{"Login": []}, {"Key": []}]));
        let src = source(kind, &api, None);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let error = call(&provider, &src, "/things", "get", &["{}"], None)
            .await
            .unwrap_err();
        assert!(seen.borrow().is_empty());
        let text = strings(&challenge(&error));
        assert!(text.contains("https://login.example.test/token"), "{text}");
        assert!(text.contains("/flows/implicit"), "{text}");
        assert!(!text.contains("obtained another way"), "{text}");
        let key = json!({"security": ["Key"], "credentials": {ORIGIN: {"Key": "fixture-key"}}});
        call(&provider, &src, "/things", "get", &["{}"], Some(&key))
            .await
            .unwrap();
        let sent = seen.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].header("x-key"), Some("fixture-key"));
        assert_eq!(sent[0].header("authorization"), None);
    }
}

/// Two schemes one token satisfies offer a sign-in only where every flow of both shows the
/// same authority. A flow that cannot be read shows none, so no address is offered.
#[tokio::test]
async fn a_broken_flow_of_a_shared_credential_establishes_no_sign_in() {
    let sound = json!({
        "authorizationUrl": "https://login.example.test/authorize",
        "tokenUrl": "https://login.example.test/token",
        "scopes": {"read": "Read", "write": "Write"}
    });
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        for broken in [false, true] {
            let mut other = json!({"authorizationCode": sound.clone()});
            if broken {
                other["implicit"] = json!({"scopes": {}});
            }
            let schemes = json!({
                "Login": {"type": "oauth2", "flows": {"authorizationCode": sound.clone()}},
                "Other": {"type": "oauth2", "flows": other}
            });
            let security = json!([{"Login": ["read"], "Other": ["write"]}]);
            let src = source(kind, &description(version, schemes, security), None);
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let error = call(&provider, &src, "/things", "get", &["{}"], None)
                .await
                .unwrap_err();
            assert!(seen.borrow().is_empty());
            let text = strings(&challenge(&error));
            assert_eq!(text.contains("https://login"), !broken, "{version}: {text}");
            assert_eq!(
                text.contains("Other/flows/implicit"),
                broken,
                "{version}: {text}"
            );
            assert_eq!(
                text.contains("No single sign-in is established"),
                broken,
                "{text}"
            );
        }
    }
}

/// Holding the token of a broken login chooses no more than any credential does, also where a
/// required parameter shares its field: the call asks which login is meant (OA31-100).
#[tokio::test]
async fn a_held_token_of_a_broken_login_does_not_choose_it() {
    for (kind, version, shared) in [
        (KIND_20, "2.0", false),
        // Only Swagger 2.0 lets a declared `Authorization` parameter share the login's field.
        (KIND_20, "2.0", true),
        (KIND_30, "3.0.4", false),
        (KIND_31, "3.1.2", false),
        (KIND_32, "3.2.0", false),
    ] {
        let basic = if kind == KIND_20 {
            json!({"type": "basic"})
        } else {
            json!({"type": "http", "scheme": "basic"})
        };
        let schemes = json!({"Login": {"type": "oauth2"}, "Basic": basic});
        let mut api = description(version, schemes, json!([{"Login": []}, {"Basic": []}]));
        if shared {
            api["paths"]["/things"]["get"]["parameters"] = json!([{"name": "Authorization",
                "in": "header", "type": "string", "required": true}]);
        }
        let src = source(kind, &api, None);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let case = format!("{version}, shared {shared}");
        let error = call(&provider, &src, "/things", "get", &["{}"], Some(&token()))
            .await
            .unwrap_err();
        assert!(seen.borrow().is_empty(), "{case}");
        assert_eq!(error.code(), "CONTEXT_REQUIRED", "{case}");
        let mut names: Vec<_> = (alternatives(&challenge(&error)).iter())
            .flat_map(selected)
            .collect();
        names.sort();
        assert_eq!(names, ["Basic", "Login"], "{case}");
        let mut chosen = token();
        chosen["security"] = json!(["Login"]);
        call(&provider, &src, "/things", "get", &["{}"], Some(&chosen))
            .await
            .unwrap();
        let sent = seen.borrow();
        assert_eq!(sent.len(), 1, "{case}");
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(
            sent[0].header("authorization"),
            Some(bearer.as_str()),
            "{case}"
        );
    }
}

/// Two documents can each hold a broken login at the same pointer. A pull has a note for each,
/// says which document it means, and keeps the number of flows it does not name.
#[tokio::test]
async fn a_pull_tells_two_documents_with_the_same_place_apart() {
    const SHARED: &str = "https://schemes.example.test/shared.json";
    let place = "/components/securitySchemes/Login";
    let schemes = json!({
        "Login": {"type": "oauth2"},
        "Other": {"$ref": format!("{SHARED}#{place}")}
    });
    let api = description("3.1.2", schemes, json!([{"Login": []}, {"Other": []}]));
    let unknown: serde_json_compat::Map<_, _> = (0..10)
        .map(|n| (format!("x{n}"), json!({"scopes": {}})))
        .collect();
    for (flows, notes_there, more) in [(None, 1, None), (Some(unknown), 8, Some("2 more of its"))] {
        let mut login = json!({"type": "oauth2"});
        if let Some(flows) = flows {
            login["flows"] = flows.into();
        }
        let shared = json!({"openapi": "3.1.2", "info": {"title": "Shared", "version": "1"},
            "paths": {}, "components": {"securitySchemes": {"Login": login}}});
        let mut options = Options::default();
        options
            .resources
            .push(ResourceInput::at(SHARED, shared.to_string().into_bytes()).unwrap());
        let provider = OpenApi::new(options).unwrap();
        let pulled = sdk::pull_new(&provider, KIND_31, &sdk::source_data(&api, None))
            .await
            .ok()
            .unwrap();
        let report = sdk::result_json(&pulled.result)["report"].clone();
        let notes: Vec<_> = report["added"][0]["lossy"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|note| note["reasonCode"] == NOTE)
            .map(|note| note["message"].as_str().unwrap())
            .collect();
        let (there, here): (Vec<&str>, Vec<&str>) = notes
            .iter()
            .copied()
            .partition(|note| note.contains(SHARED));
        assert_eq!((here.len(), there.len()), (1, notes_there), "{report}");
        assert!(here[0].contains(place), "{report}");
        assert!(there.iter().all(|note| note.contains(place)), "{report}");
        if let Some(more) = more {
            assert!(there.iter().any(|note| note.contains(more)), "{report}");
        }
    }
}

/// The author chooses the names in a place, so a line break in one stays inside its quotes. The
/// question for a token can reach a remote caller, so it says that the login stands in another
/// document, and never that document's address, which only the pull's note says.
#[tokio::test]
async fn a_place_is_quoted_and_the_question_keeps_the_address_of_a_document() {
    const SHARED: &str = "https://internal.example.test/private/shared.json";
    let place = r#""/components/securitySchemes/Lo\ngin""#;
    let broken = json!({"Lo\ngin": {"type": "oauth2"}});
    let shared = json!({"openapi": "3.1.2", "info": {"title": "Shared", "version": "1"},
        "paths": {}, "components": {"securitySchemes": broken.clone()}});
    let mut options = Options::default();
    options
        .resources
        .push(ResourceInput::at(SHARED, shared.to_string().into_bytes()).unwrap());
    let provider = OpenApi::new(options).unwrap();
    let elsewhere = json!({"Login": {
        "$ref": format!("{SHARED}#/components/securitySchemes/Lo%0Agin")
    }});
    for (name, schemes, outside) in [("Lo\ngin", broken, false), ("Login", elsewhere, true)] {
        let mut requirement = serde_json_compat::Map::new();
        requirement.insert(name.to_owned(), json!([]));
        let api = description("3.1.2", schemes, json!([requirement]));

        let pulled = sdk::pull_new(&provider, KIND_31, &sdk::source_data(&api, None))
            .await
            .ok()
            .unwrap();
        let report = sdk::result_json(&pulled.result)["report"].clone();
        let notes = report["added"][0]["lossy"].as_array().unwrap();
        let note = notes
            .iter()
            .find(|note| note["reasonCode"] == NOTE)
            .unwrap();
        let note = note["message"].as_str().unwrap();
        assert!(note.contains(place), "{note}");
        assert!(!note.contains('\n'), "{note}");
        assert_eq!(note.contains(SHARED), outside, "{note}");
        let whose = if outside {
            format!(" in \"{SHARED}\".")
        } else {
            ".".to_owned()
        };
        let correct = format!("Correct the description at {place}{whose}");
        assert!(note.ends_with(&correct), "{note}");

        let seen = Seen::default();
        let host = OpenApi::new({
            let mut options = Options::default();
            let bytes = shared.to_string().into_bytes();
            options
                .resources
                .push(ResourceInput::at(SHARED, bytes).unwrap());
            options
        })
        .unwrap()
        .with_transport(host(seen.clone()));
        let error = call(
            &host,
            &source(KIND_31, &api, None),
            "/things",
            "get",
            &["{}"],
            None,
        )
        .await
        .unwrap_err();
        assert!(seen.borrow().is_empty());
        let question = challenge(&error);
        let text = strings(&question);
        let line = text
            .lines()
            .find(|line| line.contains("Nobody can sign in"))
            .unwrap();
        assert!(line.contains(place), "{line}");
        assert_eq!(
            line.contains("in another supplied document: "),
            outside,
            "{line}"
        );
        for shown in [
            question.to_string(),
            format!("{error:?}"),
            error.to_string(),
        ] {
            assert!(!shown.contains("internal.example.test"), "{shown}");
        }
    }
}
