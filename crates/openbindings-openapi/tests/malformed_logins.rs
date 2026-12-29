//! A security scheme that lacks what a request needs of it disables the alternatives that name
//! it, and no other (OA31-023, OA31-098, OA20-037). What is said of it names the scheme, its
//! place and what it lacks, and never what the description holds instead.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use dynamic_openapi_client::{graph::ReferenceKind, inspect::Edition};
use openbindings_openapi::{
    KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Options, Preflight, RefusalClass, ResourceInput,
    ResourceLayout,
};
use sdk::{alternatives, selected};
use serde_json_compat::{Value, json};
use wire::{Seen, call, challenge, host, no_host, source};

const ORIGIN: &str = "https://api.example.test";
/// A secret somebody put in the wrong member.
const MISPLACED: &str = "sk-misplaced-secret";
const KINDS: [(&str, &str); 4] = [
    (KIND_20, "2.0"),
    (KIND_30, "3.0.4"),
    (KIND_31, "3.1.2"),
    (KIND_32, "3.2.0"),
];

/// `/mixed` takes the broken scheme or a sound key, `/optional` the broken one or no login, and
/// `/alone` only the broken one.
fn description(version: &str, name: &str, scheme: &Value) -> Value {
    let key = json!({"type": "apiKey", "in": "header", "name": "X-Key"});
    let bad = json!({(name): []});
    let get = |security: Value| {
        json!({"get": {"security": security,
            "responses": {"204": {"description": "empty"}}}})
    };
    let paths = json!({"/mixed": get(json!([bad.clone(), {"Key": []}])), "/optional": get(json!([bad.clone(), {}])),
        "/alone": get(json!([bad]))});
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
        (json!({}), r#"has no valid "type""#),
        (json!(42), r#"has no valid "type""#),
        (json!({"type": 5, "x": MISPLACED}), r#"has no valid "type""#),
        (
            json!({"type": "apiKey", "in": "header"}),
            r#"has no valid "name""#,
        ),
        (
            json!({"type": "apiKey", "in": "query", "name": [MISPLACED]}),
            r#"has no valid "name""#,
        ),
        (
            json!({"type": "apiKey", "name": MISPLACED}),
            r#"has no valid "in""#,
        ),
        (
            json!({"type": "apiKey", "name": "X-Key", "in": MISPLACED}),
            r#"has no valid "in""#,
        ),
        (
            json!({"type": "apiKey", "name": "X-Key", "in": "path"}),
            r#"has no valid "in""#,
        ),
        (json!({"type": "apiKey"}), r#"has no valid "name" or "in""#),
    ];
    let map = place(version, "");
    for to in ["nowhere", "Key/name"] {
        cases.push((
            json!({"$ref": format!("#{map}{to}")}),
            "is a reference that cannot be resolved to a security scheme",
        ));
    }
    if version != "3.2.0" {
        cases.push((json!({"type": MISPLACED}), r#"has no valid "type""#));
    }
    if version == "2.0" {
        cases.extend([
            (
                json!({"type": "http", "scheme": MISPLACED}),
                r#"has no valid "type""#,
            ),
            (
                json!({"type": "openIdConnect", "openIdConnectUrl": MISPLACED}),
                r#"has no valid "type""#,
            ),
        ]);
    } else {
        cases.push((
            json!({"type": "http", "bearerFormat": MISPLACED}),
            r#"has no valid "scheme""#,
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
        if version == "3.2.0" {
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
                let said = format!(r#"the security scheme "{shown}" {lacks} (OA31-023)"#);
                let correct = format!(r#"Correct the description at "{}"."#, place(version, shown));

                let added = report["added"].as_array().unwrap();
                assert_eq!(added.len(), 2, "{case}: {report}");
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
                assert_eq!(omitted["details"]["class"], "unusable", "{case}");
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

/// Beside no login at all, a credential held for the broken scheme shows that one was meant, so the
/// call asks and never goes out without it (OA31-100, step 4). With none held it goes out.
#[tokio::test]
async fn a_credential_held_for_a_malformed_scheme_stops_an_anonymous_call() {
    for (kind, version) in KINDS {
        let mut cases = broken(version);
        if version == "3.2.0" {
            cases.push((json!({"type": MISPLACED}), ""));
        }
        for (scheme, _) in cases {
            let case = format!("{version} {scheme}");
            let src = source(kind, &description(version, "Bad", &scheme), None);
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let held = json!({"credentials": {ORIGIN: {"Bad": "fixture-bad"}}});
            let error = call(&provider, &src, "/optional", "get", &["{}"], Some(&held))
                .await
                .unwrap_err();
            assert!(seen.borrow().is_empty(), "{case}: sent");
            assert_eq!(error.code(), "CONTEXT_REQUIRED", "{case}");
            let offered = alternatives(&challenge(&error))
                .iter()
                .map(selected)
                .collect::<Vec<_>>();
            assert_eq!(offered, [Vec::<String>::new()], "{case}");
            assert!(
                !format!("{error} {error:?}").contains("fixture-bad"),
                "{case}"
            );

            let elsewhere =
                json!({"credentials": {"https://other.example.test": {"Bad": "fixture-bad"}}});
            for context in [None, Some(&elsewhere)] {
                seen.borrow_mut().clear();
                let sent = call(&provider, &src, "/optional", "get", &["{}"], context).await;
                assert!(sent.is_ok(), "{case}: {sent:?}");
                let seen = seen.borrow();
                assert_eq!(seen.len(), 1, "{case}");
                assert_eq!(seen[0].header("authorization"), None, "{case}");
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
}

/// A later 3.2 can define a `type` this implementation does not know, so such a scheme is not
/// called malformed.
#[tokio::test]
async fn an_unknown_type_is_this_implementations_limit() {
    for (kind, version) in &KINDS[3..] {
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

/// A description whose alternatives name the login `name` beside a sound key, beside no login and
/// alone. `scheme` declares it, or nothing does.
fn referring(version: &str, name: &str, scheme: Option<Value>) -> Value {
    let mut api = description(version, name, &json!({}));
    let schemes = &mut api["components"]["securitySchemes"];
    match scheme {
        Some(scheme) => schemes[name] = scheme,
        None => drop(schemes.as_object_mut().unwrap().remove(name)),
    }
    api
}

/// OpenAPI 3.2 logins that a reference names without a base to resolve it, or with two targets,
/// each with the start of what is said.
fn undetermined() -> Vec<(&'static str, Value, &'static str)> {
    let base = "needs a base URI, and its document has none";
    let relative = || Some(json!({"$ref": "auth.json#/Key"}));
    let mut through = referring(
        "3.2.0",
        "Bad",
        Some(json!({"$ref": "#/components/securitySchemes/Via"})),
    );
    through["components"]["securitySchemes"]["Via"] = json!({"$ref": "auth.json#/Key"});
    let mut own = referring("3.2.0", "Bad", relative());
    own["$self"] = json!("descriptions/api.json");
    let mut ambiguous = referring(
        "3.2.0",
        "Bad",
        Some(json!({"$ref": "https://ids.example.test/auth.json#/Key"})),
    );
    // Two schemas claim the URI, which OA32-010 also looks for among schema identifiers, and a
    // key could be read at that place in either.
    let claim = |header: &str| {
        json!({
            "$id": "https://ids.example.test/auth.json",
            "Key": {"type": "apiKey", "in": "header", "name": header}
        })
    };
    ambiguous["components"]["schemas"] = json!({"One": claim("X-One"), "Two": claim("X-Two")});
    vec![
        ("Bad", referring("3.2.0", "Bad", relative()), base),
        ("Bad", through, base),
        ("Bad", own, base),
        // A name that no scheme has is a reference in 3.2 (OA32-022).
        (
            "auth.json#/Key",
            referring("3.2.0", "auth.json#/Key", None),
            base,
        ),
        ("Keyy", referring("3.2.0", "Keyy", None), base),
        ("Bad", ambiguous, "has more than one target"),
    ]
}

/// Nothing says which login such a reference means, so no other one is used, whatever context
/// holds or names (OA32-033).
#[tokio::test]
async fn a_login_without_a_base_or_with_two_targets_stops_the_whole_call_in_3_2() {
    for (name, api, says) in undetermined() {
        let src = source(KIND_32, &api, None);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let held = |names: &[&str]| {
            let held = names
                .iter()
                .map(|name| ((*name).to_owned(), json!("fixture-secret")));
            json!({"credentials": {ORIGIN: Value::Object(held.collect())}})
        };
        let chosen = |choice: Value| {
            let mut context = held(&["Key", name]);
            context["security"] = choice;
            context
        };
        let contexts = [
            None,
            Some(held(&["Key"])),
            Some(held(&["Key", name])),
            Some(chosen(json!(["Key"]))),
            Some(chosen(json!([name]))),
            Some(chosen(json!([]))),
        ];
        for path in ["/mixed", "/optional", "/alone"] {
            for context in &contexts {
                let case = format!("{name} {path} {context:?}: {api}");
                let binding = json!({"path": path, "method": "get"});
                let request = || sdk::request(KIND_32, &src.data, &binding, context.as_ref());
                assert!(
                    matches!(
                        sdk::checked_preflight(&provider, &request()).unwrap(),
                        Preflight::Refused(_)
                    ),
                    "{case}"
                );
                let (result, why) = sdk::diagnosed(&provider, request(), &["{}"]).await;
                assert!(seen.borrow().is_empty(), "{case}: sent");
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{case}");
                let why = why.unwrap();
                let why = sdk::openapi(&why);
                assert_eq!(
                    why.class().map(|c| c.as_str()),
                    Some("unusable"),
                    "{case}: {why}"
                );
                let said = why.to_string();
                assert!(
                    said.contains(says) && said.contains("(OA32-033)"),
                    "{case}: {said}"
                );
                assert!(said.contains(&format!("{name:?}")), "{case}: {said}");
                assert!(!said.contains("fixture-secret"), "{case}: {said}");
            }
        }
        let pulled = sdk::pull_new(&OpenApi::default(), KIND_32, &src.data)
            .await
            .ok()
            .unwrap();
        let report = sdk::result_json(&pulled.result)["report"].clone();
        let omitted = report["omitted"].as_array().unwrap();
        assert_eq!(omitted.len(), 3, "{report}");
        for entry in omitted {
            assert_eq!(entry["status"], "excluded", "{entry}");
            assert_eq!(entry["rule"], "OA32-033", "{entry}");
            assert_eq!(
                entry["reasonCode"], "openbindings.openapi.security-declaration-unusable",
                "{entry}"
            );
        }
    }
}

/// Two supplied documents give one identity in `$self`, each with a key at the place the login
/// refers to, so nothing says which is meant (OA32-010, OA32-033). Only what refers to that
/// identity is refused: a call that uses neither document goes out, and a pull offers it. With an
/// identity each, the login context names is used.
#[tokio::test]
async fn two_documents_of_one_identity_stop_only_what_refers_to_it() {
    let at = |name: &str| format!("https://docs.example.test/{name}.json");
    let part = |identity: &str, item: Value, header: &str| {
        let key = json!({"type": "apiKey", "in": "header", "name": header});
        json!({"openapi": "3.2.0", "$self": at(identity), "info": {"title": "Part", "version": "1"},
            "components": {"pathItems": {"things": item}, "securitySchemes": {"key": key},
                "parameters": {"page": {"in": "query", "name": "page", "schema": {}}},
                "schemas": {"size": {"type": "integer"}}}})
    };
    let item = |name: &str| json!({"$ref": format!("{}#/components/pathItems/things", at(name))});
    let login = json!({"$ref": format!("{}#/components/securitySchemes/key", at("auth"))});
    let mut api = referring("3.2.0", "Bad", Some(login));
    let operation = api["paths"]["/mixed"].take();
    let page = json!({"$ref": format!("{}#/components/parameters/page", at("auth"))});
    let plain = |id: &str, parameters: Value| {
        json!({"get": {"operationId": id, "parameters": parameters, "security": [{"Key": []}],
            "responses": {"204": {"description": "empty"}}}})
    };
    let named = format!("{}#/components/securitySchemes/key", at("auth"));
    let mut by_name = plain("named", json!([]));
    by_name["get"]["security"] = json!([{"Key": []}, {(named): []}]);
    let size = json!({"$ref": format!("{}#/components/schemas/size", at("auth"))});
    let mut typed = plain("typed", json!([]));
    typed["get"]["requestBody"] = json!({"content": {"application/x-www-form-urlencoded":
        {"schema": {"type": "object", "properties": {"size": size, "color": {"type": "string"}}}}}});
    api["paths"] = json!({"/things": item("one"), "/shared": item("auth"), "/named": by_name,
        "/typed": typed, "/page": plain("page", json!([page])), "/plain": plain("plain", json!([]))});
    let adapter = |second: &str| {
        let mut options = Options::default();
        options.resources = [
            ("one", part("auth", item("two"), "X-One")),
            ("two", part(second, operation.clone(), "X-Two")),
        ]
        .map(|(name, part)| ResourceInput::at(&at(name), part.to_string().into_bytes()).unwrap())
        .into();
        OpenApi::new(options).unwrap()
    };
    let src = source(KIND_32, &api, None);
    let context = json!({"security": ["Key"], "credentials": {ORIGIN: {"Key": "fixture-key"}}});
    let seen = Seen::default();
    let provider = adapter("auth").with_transport(host(seen.clone()));
    for (path, says) in [
        ("/things", "has more than one target (OA32-010)"),
        (
            "/named",
            "as a reference it has more than one target (OA32-010)",
        ),
        ("/page", "names two documents (OA32-010)"),
        ("/shared", "names two documents (OA32-010)"),
        ("/typed", "names two documents (OA32-010)"),
    ] {
        let binding = json!({"path": path, "method": "get"});
        let request = sdk::request(KIND_32, &src.data, &binding, Some(&context));
        let input = match path {
            "/typed" => r#"{"body": {"size": 3}}"#,
            _ => "{}",
        };
        let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
        assert!(seen.borrow().is_empty(), "{path}: sent");
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{path}");
        let why = why.unwrap();
        let why = sdk::openapi(&why);
        assert_eq!(why.class(), Some(RefusalClass::Unusable), "{path}: {why}");
        assert!(why.to_string().contains(says), "{path}: {why}");
    }
    let sent = call(&provider, &src, "/plain", "get", &["{}"], Some(&context)).await;
    assert!(sent.is_ok(), "{sent:?}");
    // The field whose schema is ambiguous is the only one that cannot be sent (OA31-023).
    let color = &[r#"{"body": {"color": "red"}}"#];
    let sent = call(&provider, &src, "/typed", "get", color, Some(&context)).await;
    assert!(sent.is_ok(), "{sent:?}");
    {
        let seen = seen.borrow();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].target, format!("{ORIGIN}/plain"));
        assert_eq!(seen[0].header("x-key"), Some("fixture-key"));
        assert_eq!(seen[1].target, format!("{ORIGIN}/typed"));
        assert_eq!(seen[1].body.as_deref(), Some("color=red"));
    }
    let pulled = sdk::pull_new(&adapter("auth"), KIND_32, &src.data)
        .await
        .ok()
        .unwrap();
    let offered = sdk::added_operations(&pulled.result);
    assert_eq!(offered.keys().collect::<Vec<_>>(), ["plain", "typed"]);
    // The operation does not offer that field, and the report says why.
    let typed = offered["typed"].to_string();
    assert!(
        typed.contains("color") && !typed.contains("size"),
        "{typed}"
    );
    let report = sdk::result_json(&pulled.result)["report"].clone();
    let omitted = r#"The form member \"size\" was omitted."#;
    assert!(report["added"].to_string().contains(omitted), "{report}");
    assert!(
        report["added"].to_string().contains("(OA32-010)"),
        "{report}"
    );

    // An OBI from before the second document came keeps what it holds: nothing says that a binding
    // which cannot be judged is wrong.
    let before = sdk::pull_new(&adapter("other"), KIND_32, &src.data)
        .await
        .ok()
        .unwrap();
    let held: Value = serde_json_compat::from_str(&before.text()).unwrap();
    let ids = ["named", "page", "plain", "shared", "things", "typed"];
    let after = sdk::pull_document(
        &adapter("auth"),
        sdk::conformant(&before.text()),
        sdk::SOURCE,
    )
    .await
    .ok()
    .unwrap();
    let kept: Value = serde_json_compat::from_str(&after.text()).unwrap();
    for part in ["operations", "bindings"] {
        assert_eq!(held[part].as_object().unwrap().len(), ids.len(), "{held}");
        assert_eq!(held[part], kept[part], "{part}");
    }
    let report = sdk::result_json(&after.result)["report"].clone();
    let entries = report["existing"].as_array().unwrap();
    for id in ["shared", "page", "named", "things", "typed"] {
        let (key, _) = (held["bindings"].as_object().unwrap().iter())
            .find(|(_, binding)| binding["data"]["path"] == format!("/{id}"))
            .unwrap();
        let entry = (entries.iter())
            .find(|entry| entry["binding"] == key.as_str())
            .unwrap_or_else(|| panic!("no entry for {id}: {report}"));
        assert_eq!(entry["status"], "unassessed", "{entry}");
        // Of the body, pull says that it leaves out a constraint.
        let says = entry.to_string().contains("(OA32-010)");
        assert!(says || id == "typed", "{entry}");
    }

    let seen = Seen::default();
    let provider = adapter("other").with_transport(host(seen.clone()));
    let sent = call(&provider, &src, "/things", "get", &["{}"], Some(&context)).await;
    assert!(sent.is_ok(), "{sent:?}");
    let seen = seen.borrow();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].header("x-key"), Some("fixture-key"));
}

/// In OpenAPI 3.2 a security requirement can name its scheme by a URI (OA32-022), and that URI can
/// hold userinfo. No text shows it: no refusal, no title and no pointer, neither in a call nor in a
/// pull. What a host needs to act stays exact: the names the challenge asks for, and the pointer
/// where the credential goes.
#[tokio::test]
async fn a_login_named_by_a_uri_shows_no_userinfo() {
    const SECRET: &str = "hunter2";
    let place = "#/components/securitySchemes/key";
    let file = format!("https://user:{SECRET}@docs.example.test/auth.json");
    let shown = format!("https://docs.example.test/auth.json{place}");
    let name = format!("{file}{place}");
    let key = json!({"type": "apiKey", "in": "header", "name": "X-One"});
    let api = |version: &str| {
        let mut api = description(version, &name, &json!({}));
        let schemes = api["components"]["securitySchemes"].as_object_mut();
        schemes.unwrap().remove(&name);
        api
    };
    let provider = |schemes: &[&Value]| {
        let mut options = Options::default();
        for (at, scheme) in schemes.iter().enumerate() {
            let part = json!({"openapi": "3.2.0", "$self": file,
                "info": {"title": "Part", "version": "1"},
                "components": {"securitySchemes": {"key": scheme}}});
            let uri = format!("https://files.example.test/{at}.json");
            let part = ResourceInput::at(&uri, part.to_string().into_bytes()).unwrap();
            options.resources.push(part);
        }
        OpenApi::new(options).unwrap()
    };
    let context = |credential: Value| json!({"security": [name], "credentials": {ORIGIN: {(name.clone()): credential}}});

    // The scheme is sound: the challenge names it exactly in its data alone.
    let src = source(KIND_32, &api("3.2.0"), None);
    let seen = Seen::default();
    let sound = provider(&[&key]).with_transport(host(seen.clone()));
    for asked in [None, Some(json!({"security": [name]}))] {
        let error = call(&sound, &src, "/mixed", "get", &["{}"], asked.as_ref()).await;
        let asks = challenge(&error.unwrap_err());
        assert!(
            !asks["message"].as_str().unwrap().contains(SECRET),
            "{asks}"
        );
        let branches = alternatives(&asks);
        let branch = &branches[0];
        assert_eq!(branch["title"], shown.as_str(), "{asks}");
        let wants = &branch["properties"];
        assert_eq!(wants["security"]["items"]["enum"], json!([name]), "{asks}");
        let held = &wants["credentials"]["properties"][ORIGIN]["properties"];
        assert!(held.get(&name).is_some(), "{asks}");
    }
    let binding = json!({"path": "/mixed", "method": "get"});
    let wrong = context(json!(5));
    let request = sdk::request(KIND_32, &src.data, &binding, Some(&wrong));
    let (result, why) = sdk::diagnosed(&sound, request, &["{}"]).await;
    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
    let why = why.unwrap();
    let refusal = sdk::openapi(&why).refusal().unwrap();
    assert_eq!(refusal.code(), "credential-form-invalid");
    let said = refusal.to_string();
    assert!(said.contains(&shown) && !said.contains(SECRET), "{said}");
    let token = |text: &str| text.replace('~', "~0").replace('/', "~1");
    let target = format!("/credentials/{}/{}", token(ORIGIN), token(&name));
    assert_eq!(refusal.remedy().target(), target);
    assert!(seen.borrow().is_empty());
    let right = context(json!("fixture-key"));
    let sent = call(&sound, &src, "/mixed", "get", &["{}"], Some(&right));
    assert!(sent.await.is_ok());
    assert_eq!(seen.borrow()[0].header("x-one"), Some("fixture-key"));

    // It lacks something, two documents claim the URI, or nothing answers to it, which every
    // edition refuses.
    let lacking = json!({"type": "apiKey", "in": "header"});
    let query = json!({"type": "apiKey", "in": "header", "name": "no token"});
    for (kind, version, schemes) in [
        (KIND_32, "3.2.0", vec![&key]),
        (KIND_32, "3.2.0", vec![&lacking]),
        (KIND_32, "3.2.0", vec![&query]),
        (KIND_32, "3.2.0", vec![&key, &lacking]),
        (KIND_32, "3.2.0", vec![]),
        (KIND_31, "3.1.2", vec![]),
        (KIND_30, "3.0.4", vec![]),
    ] {
        let case = format!("{version} {schemes:?}");
        let src = source(kind, &api(version), None);
        let provider = provider(&schemes);
        let pulled = sdk::pull_new(&provider, kind, &src.data)
            .await
            .ok()
            .unwrap();
        let result = sdk::result_json(&pulled.result);
        assert!(!result.to_string().contains(SECRET), "{case}: {result}");
        if schemes != [&key] {
            assert!(result.to_string().contains(&shown), "{case}: {result}");
            let provider = provider.with_transport(no_host());
            let binding = json!({"path": "/alone", "method": "get"});
            for context in [None, Some(context(json!("fixture-key")))] {
                let request = sdk::request(kind, &src.data, &binding, context.as_ref());
                let (result, why) = sdk::diagnosed(&provider, request, &["{}"]).await;
                let error = result.unwrap_err();
                let said = match why {
                    Some(why) => {
                        let refusal = sdk::openapi(&why).refusal().unwrap();
                        assert!(!refusal.remedy().target().contains(SECRET), "{case}");
                        refusal.to_string()
                    }
                    None => challenge(&error).to_string(),
                };
                assert!(said.contains(&shown), "{case}: {said}");
                assert!(!said.contains(SECRET), "{case}: {said}");
            }
        }
    }
}

/// A description can also declare a scheme under a key that is a URI, in every edition. What is wrong
/// with its flow is said without the userinfo of that key.
#[tokio::test]
async fn a_login_declared_under_a_uri_shows_no_userinfo() {
    const SECRET: &str = "hunter2";
    let name = format!("https://user:{SECRET}@docs.example.test/login?key={SECRET}#oauth");
    let shown = "https://docs.example.test/login?key=<masked>#oauth";
    let place = shown.replace('/', "~1");
    for (kind, version) in [
        (KIND_20, "2.0"),
        (KIND_30, "3.0.4"),
        (KIND_31, "3.1.2"),
        (KIND_32, "3.2.0"),
    ] {
        let scheme = if version == "2.0" {
            json!({"type": "oauth2", "flow": "application", "scopes": {}})
        } else {
            json!({"type": "oauth2", "flows": {"clientCredentials": {"scopes": {}}}})
        };
        let src = source(kind, &description(version, &name, &scheme), None);
        let pulled = sdk::pull_new(&OpenApi::default(), kind, &src.data).await;
        let result = sdk::result_json(&pulled.ok().unwrap().result).to_string();
        assert!(
            result.contains("oauth-flow-unreadable"),
            "{version}: {result}"
        );
        assert!(result.contains(&place), "{version}: {result}");
        assert!(!result.contains(SECRET), "{version}: {result}");

        let provider = OpenApi::default().with_transport(no_host());
        let error = call(&provider, &src, "/alone", "get", &["{}"], None).await;
        let asks = challenge(&error.unwrap_err());
        let branches = alternatives(&asks);
        assert_eq!(branches[0]["title"], shown, "{version}: {asks}");
        let credentials = &branches[0]["properties"]["credentials"];
        let held = &credentials["properties"][ORIGIN]["properties"][&name];
        assert!(held.is_object(), "{version}: {asks}");
        let texts = [&asks["message"], &held["title"], &held["description"]];
        for text in texts.into_iter().filter_map(Value::as_str) {
            assert!(!text.contains(SECRET), "{version}: {text}");
        }
        assert!(held.to_string().contains(&place), "{version}: {asks}");
        if version == "2.0" {
            continue;
        }

        // The scheme can also refer to a file nobody supplied, which the message names with its place.
        let file = "https://files.example.test/absent.json#/Key";
        let src = source(
            kind,
            &description(version, &name, &json!({"$ref": file})),
            None,
        );
        let pulled = sdk::pull_new(&OpenApi::default(), kind, &src.data).await;
        let report = sdk::result_json(&pulled.ok().unwrap().result)["report"].to_string();
        let binding = json!({"path": "/alone", "method": "get"});
        let request = sdk::request(kind, &src.data, &binding, None);
        let (result, why) = sdk::diagnosed(&provider, request, &["{}"]).await;
        assert!(result.is_err(), "{version}");
        let refused = why.unwrap().to_string();
        for said in [report, refused] {
            assert!(said.contains(file), "{version}: {said}");
            assert!(said.contains(&place), "{version}: {said}");
            assert!(!said.contains(SECRET), "{version}: {said}");
        }
    }
}

/// The rule is OpenAPI 3.2's own, and only for those two causes: elsewhere such a login disables
/// its own alternatives (OA31-023), and one whose document is only missing leaves a choice.
#[tokio::test]
async fn another_unresolved_login_leaves_the_call_to_the_login_context_names() {
    let relative = || Some(json!({"$ref": "auth.json#/Key"}));
    let mut own = referring("3.2.0", "Bad", Some(json!({"$ref": "api.json#/nowhere"})));
    own["$self"] = json!("api.json");
    let located = Some("https://docs.example.test/api.json");
    let cases = [
        (KIND_30, referring("3.0.4", "Bad", relative()), None),
        (KIND_31, referring("3.1.2", "Bad", relative()), None),
        // The private base serves references into the document itself (OA32-009).
        (KIND_32, own, None),
        (KIND_32, referring("3.2.0", "Bad", relative()), located),
        (KIND_32, referring("3.2.0", "#/nowhere", None), None),
    ];
    let context = json!({"security": ["Key"], "credentials": {ORIGIN: {"Key": "fixture-key"}}});
    for (kind, api, location) in cases {
        let src = source(kind, &api, location);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let sent = call(&provider, &src, "/mixed", "get", &["{}"], Some(&context)).await;
        assert!(sent.is_ok(), "{api}: {sent:?}");
        let seen = seen.borrow();
        assert_eq!(seen.len(), 1, "{api}");
        assert_eq!(seen[0].header("x-key"), Some("fixture-key"), "{api}");
    }
}

/// A name of OpenAPI 3.2 that no scheme has, and that leads nowhere as a reference, is not called
/// a scheme.
#[tokio::test]
async fn an_unresolved_name_is_said_to_name_no_scheme() {
    let api = referring("3.2.0", "#/nowhere", None);
    let data = sdk::source_data(&api, None);
    let pulled = sdk::pull_new(&OpenApi::default(), KIND_32, &data)
        .await
        .ok()
        .unwrap();
    let report = sdk::result_json(&pulled.result)["report"].clone();
    let omitted = &report["omitted"][0];
    let said = r##""#/nowhere" names no security scheme the document declares, and cannot be resolved as a reference (OA32-022, OA31-023)"##;
    assert!(
        omitted["message"].as_str().unwrap().contains(said),
        "{report}"
    );
}

/// An object that nothing says is a security scheme is not read as one, which is this adapter's
/// own limit and never a defect of the description. That is so in a separate file whose layout the
/// host does not give, and in the description itself once `result_bytes` leaves no room.
#[tokio::test]
async fn a_login_in_an_object_nothing_typed_is_this_implementations_limit() {
    let file = "https://docs.example.test/auth.json";
    let editions = [
        (KIND_30, "3.0.4", Edition::OpenApi30),
        (KIND_31, "3.1.2", Edition::OpenApi31),
        (KIND_32, "3.2.0", Edition::OpenApi32),
    ];
    for (kind, version, edition) in editions {
        let key = json!({"type": "apiKey", "in": "header", "name": "X-Other"});
        let outside = |layout: Option<ResourceLayout>| {
            let bytes = json!({ "Key": key }).to_string().into_bytes();
            let input = ResourceInput::at(file, bytes).unwrap();
            let mut options = Options::default();
            options.resources = vec![match layout {
                Some(layout) => input.layout(layout),
                None => input,
            }];
            options
        };
        let typed = ResourceLayout::new().protocol("/Key", ReferenceKind::SecurityScheme, edition);
        let within = |result_bytes: usize| {
            let mut options = Options::default();
            options.result_bytes = result_bytes;
            options
        };
        let refers = |to: String| referring(version, "Bad", Some(json!({"$ref": to})));
        let elsewhere = refers(format!("{file}#/Key"));
        let mut here = refers("#/x-logins/Key".into());
        here["x-logins"] = json!({"Key": key, "pad": "p".repeat(1 << 16)});
        // Each step of a chain is read in a pass of its own, which costs the document's bytes.
        let mut chain = here.clone();
        chain["x-logins"]["Key"] = json!({"$ref": "#/x-logins/Next"});
        chain["x-logins"]["Next"] = key.clone();
        let pass = chain.to_string().len();
        for (api, options, read) in [
            (&elsewhere, outside(None), false),
            (&elsewhere, outside(Some(typed)), true),
            (&here, within(1 << 16), false),
            (&here, within(8 << 20), true),
            (&chain, within(pass), false),
            (&chain, within(2 * pass), true),
        ] {
            let provider = OpenApi::new(options).unwrap();
            let data = sdk::source_data(api, None);
            let pulled = sdk::pull_new(&provider, kind, &data).await.ok().unwrap();
            let report = sdk::result_json(&pulled.result)["report"].clone();
            let omitted = report["omitted"].as_array().map_or(&[][..], Vec::as_slice);
            if read {
                assert!(omitted.is_empty(), "{version}: {report}");
                continue;
            }
            assert_eq!(omitted.len(), 1, "{version}: {report}");
            let omitted = &omitted[0];
            assert_eq!(omitted["status"], "implementation-unsupported", "{report}");
            assert_eq!(omitted["details"]["class"], "notSupported", "{report}");
            let said = "is a reference to an object that this implementation did not read";
            assert!(
                omitted["message"].as_str().unwrap().contains(said),
                "{report}"
            );
        }
    }
}

/// The same limit reached through a parameter, a request body or a response is this adapter's
/// own too, at a call and in a pull. It leaves out that operation alone: the pull still offers the
/// others. An object that was read, but as something else, stays the description's defect.
#[tokio::test]
async fn a_declaration_nothing_typed_is_this_implementations_limit() {
    let within = |result_bytes| {
        let mut options = Options::default();
        options.result_bytes = result_bytes;
        OpenApi::new(options).unwrap()
    };
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let last = [
            (
                "parameter",
                json!({"in": "query", "name": "q", "schema": {"type": "string"}}),
            ),
            (
                "request body",
                json!({"content": {"application/json": {"schema": {}}}}),
            ),
            ("response", json!({"description": "ok"})),
            (
                "security scheme",
                json!({"type": "apiKey", "in": "header", "name": "X-Key"}),
            ),
        ];
        for (what, declared) in last {
            let first = json!({"$ref": "#/x-parts/a"});
            let mut post =
                json!({"operationId": "send", "responses": {"204": {"description": "ok"}}});
            let mut api = json!({"openapi": version, "info": {"title": "Parts", "version": "1"},
                "servers": [{"url": ORIGIN}],
                "x-parts": {"a": {"$ref": "#/x-parts/b"}, "b": declared, "pad": "p".repeat(1 << 13)}});
            match what {
                "parameter" => post["parameters"] = json!([first]),
                "request body" => post["requestBody"] = first,
                "response" => post["responses"]["200"] = first,
                _ => {
                    api["components"]["securitySchemes"]["Bad"] = first;
                    post["security"] = json!([{"Bad": []}]);
                }
            }
            api["paths"] = json!({"/x": {"post": post}, "/other": {"get":
                {"operationId": "other", "responses": {"204": {"description": "ok"}}}}});
            let pass = api.to_string().len();
            for (provider, read) in [
                (within(pass), false),
                (within(2 * pass), true),
                (OpenApi::default(), true),
            ] {
                let case = format!("{version} {what}");
                let data = sdk::source_data(&api, None);
                let pulled = sdk::result_json(&sdk::pulled(&provider, kind, &data).await);
                let omitted = pulled["report"]["omitted"]
                    .as_array()
                    .map_or(&[][..], Vec::as_slice);
                let added = &pulled["additions"]["operations"];
                assert!(added.get("other").is_some(), "{case}: {pulled}");
                assert_eq!(added.get("send").is_some(), read, "{case}: {pulled}");
                let seen = Seen::default();
                let provider = provider.with_transport(host(seen.clone()));
                let binding = json!({"path": "/x", "method": "post"});
                let context = json!({"credentials": {ORIGIN: {"Bad": "fixture-key"}}});
                let request = sdk::request(kind, &data, &binding, Some(&context));
                let (result, why) = sdk::diagnosed(&provider, request, &["{}"]).await;
                if read {
                    assert!(omitted.is_empty(), "{case}: {pulled}");
                    assert!(result.is_ok(), "{case}: {why:?}");
                    assert_eq!(seen.borrow().len(), 1, "{case}");
                    continue;
                }
                assert_eq!(omitted.len(), 1, "{case}: {pulled}");
                assert_eq!(
                    omitted[0]["status"], "implementation-unsupported",
                    "{case}: {pulled}"
                );
                let said = format!("implementation did not read as a {what}");
                assert!(
                    omitted[0]["message"].as_str().unwrap().contains(&said),
                    "{case}: {pulled}"
                );
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{case}");
                assert!(seen.borrow().is_empty(), "{case}");
                let why = why.unwrap();
                let refusal = sdk::openapi(&why).refusal().unwrap();
                assert_eq!(
                    refusal.class(),
                    Some(RefusalClass::NotSupported),
                    "{case}: {refusal}"
                );
            }
        }
    }
}

/// Beside a file that was not supplied, the object this implementation did not read is named first,
/// since the file does not cure it. The file follows, and the remedy names it.
#[tokio::test]
async fn an_unread_declaration_is_named_before_a_missing_file() {
    let file = "https://files.example.test/pet.json";
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let parameter = |name: &str| json!({"in": "query", "name": name, "schema": {}});
        let api = json!({"openapi": version, "info": {"title": "Parts", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "x-parts": {"a": {"$ref": "#/x-parts/b"}, "b": parameter("b"),
                "c": {"$ref": "#/x-parts/d"}, "d": parameter("d"), "pad": "p".repeat(1 << 13)},
            "paths": {"/x": {"get": {"operationId": "send",
                "parameters": [{"$ref": "#/x-parts/a"}, {"$ref": "#/x-parts/c"},
                    {"in": "query", "name": "pet", "schema": {"$ref": file}}],
                "responses": {"200": {"description": "ok"}}}}}});
        let mut options = Options::default();
        options.result_bytes = api.to_string().len();
        let provider = OpenApi::new(options).unwrap();
        let data = sdk::source_data(&api, None);
        let pulled = sdk::result_json(&sdk::pulled(&provider, kind, &data).await);
        let omitted = &pulled["report"]["omitted"][0];
        let remedy = &omitted["details"]["remedy"];
        assert_eq!(remedy["kind"], "resource", "{version}: {pulled}");
        assert_eq!(remedy["target"], file, "{version}: {pulled}");
        let seen = Seen::default();
        let provider = provider.with_transport(host(seen.clone()));
        let binding = json!({"path": "/x", "method": "get"});
        let request = sdk::request(kind, &data, &binding, None);
        let (result, why) = sdk::diagnosed(&provider, request, &["{}"]).await;
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{version}");
        assert!(seen.borrow().is_empty(), "{version}");
        let refused = sdk::openapi(&why.unwrap()).refusal().unwrap().to_string();
        for message in [omitted["message"].as_str().unwrap(), &refused] {
            let unread = message.find("implementation did not read as a parameter");
            let missing = message.find(file);
            assert!(unread.is_some() && unread < missing, "{version}: {message}");
            assert!(!message.contains("could not be resolved"), "{message}");
        }
    }
}

/// An object left unread as a parameter is still a wrong reference for a login that names it: what
/// this implementation did not read is judged by the kind of object the reference expects.
#[tokio::test]
async fn an_unread_parameter_is_no_unread_login() {
    let file = "https://docs.example.test/api.json";
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let get =
            |id: &str| json!({"operationId": id, "responses": {"204": {"description": "ok"}}});
        let (mut listed, mut guarded) = (get("listed"), get("guarded"));
        listed["parameters"] = json!([{"$ref": "#/x-parts/p"}]);
        guarded["security"] = json!([{"Bad": []}]);
        let api = json!({"openapi": version, "info": {"title": "Parts", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "components": {"securitySchemes": {"Bad": {"$ref": format!("{file}#/x-parts/p")}}},
            "x-parts": {"p": {"in": "query", "name": "q", "schema": {"type": "string"}},
                "pad": "p".repeat(1 << 13)},
            "paths": {"/listed": {"get": listed}, "/guarded": {"get": guarded}}});
        let mut options = Options::default();
        options.result_bytes = 1 << 13;
        for (provider, listed) in [
            (
                OpenApi::new(options).unwrap(),
                Some("implementation-unsupported"),
            ),
            (OpenApi::default(), None),
        ] {
            let data = sdk::source_data(&api, Some(file));
            let pulled = sdk::result_json(&sdk::pulled(&provider, kind, &data).await);
            let omitted = pulled["report"]["omitted"].as_array().unwrap();
            let status = |target: &str| {
                (omitted.iter())
                    .find(|entry| entry["details"]["target"] == target)
                    .map(|entry| entry["status"].as_str().unwrap())
            };
            assert_eq!(
                status("/paths/~1guarded/get"),
                Some("excluded"),
                "{version}: {pulled}"
            );
            assert_eq!(status("/paths/~1listed/get"), listed, "{version}: {pulled}");
        }
    }
}

/// A login `type` that 3.1 does not define is the description's defect (OA31-023) for a binding
/// that exists already too. A report can only leave such an entry `unassessed`, and its reason and
/// remedy say whose defect it is.
#[tokio::test]
async fn an_existing_binding_with_an_undefined_login_type_names_the_descriptions_defect() {
    let mut api = description(
        "3.1.2",
        "Bad",
        &json!({"type": "apiKey", "in": "header", "name": "X-Bad"}),
    );
    let paths = api["paths"].as_object_mut().unwrap();
    paths.remove("/mixed");
    paths.remove("/optional");
    let provider = OpenApi::default();
    let run = sdk::pull_new(&provider, KIND_31, &sdk::source_data(&api, None))
        .await
        .ok()
        .unwrap();
    let mut obi: Value = serde_json_compat::from_str(&run.text()).unwrap();
    assert_eq!(obi["bindings"].as_object().unwrap().len(), 1, "{obi}");
    obi["sources"][sdk::SOURCE]["data"]["document"]["components"]["securitySchemes"]["Bad"] =
        json!({"type": "carrier-pigeon"});
    let next = sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    let report = sdk::result_json(&next.result)["report"].clone();
    let entry = &report["existing"][0];
    assert_eq!(entry["status"], "unassessed", "{report}");
    assert_eq!(
        entry["reasonCode"], "openbindings.openapi.security-alternative-unusable",
        "{report}"
    );
    assert_eq!(
        entry["details"]["remedy"],
        json!({"kind": "description", "target": "/components/securitySchemes/Bad"}),
        "{report}"
    );
    assert!(
        entry["message"].as_str().unwrap().contains("OA31-023"),
        "{report}"
    );
}

#[tokio::test]
async fn the_kind_limits_query_key_names_even_when_the_service_declares_them_correctly() {
    for (kind, version) in KINDS {
        let scheme = json!({"type": "apiKey", "in": "query", "name": "access[key]"});
        let key = place(version, "Restricted");
        let other = place(version, "Other");
        for inherited in [false, true] {
            for scope in [
                "only",
                "both",
                "either",
                "other fault",
                "header",
                "blocked header",
                "missing",
            ] {
                let mut doc = description(version, "Restricted", &scheme);
                let mut security = json!([{"Restricted": []}]);
                let mut target = "OA31-098".to_owned();
                let mut remedy = "ruledLimit";
                match scope {
                    "both" => security = json!([{"Restricted": [],"Key": []}]),
                    "either" => {
                        security = json!([{"Restricted": []}, {"Key": []}]);
                        *doc.pointer_mut(&place(version, "Key")).unwrap() = scheme.clone();
                    }
                    "other fault" => {
                        security = json!([{"Restricted": []}, {"Other": []}]);
                        let schemes = if version == "2.0" {
                            &mut doc["securityDefinitions"]
                        } else {
                            &mut doc["components"]["securitySchemes"]
                        };
                        schemes["Other"] = json!({"type": "apiKey", "in": "query"});
                        target.clone_from(&other);
                        remedy = "description";
                    }
                    "blocked header" => {
                        *doc.pointer_mut(&key).unwrap() =
                            json!({"type":"apiKey","in":"header","name":"Host"});
                        target.clone_from(&key);
                        remedy = "description";
                    }
                    "header" => {
                        doc.pointer_mut(&key).unwrap()["in"] = json!("header");
                        target = format!("{key}/name");
                        remedy = "description";
                    }
                    "missing" => {
                        doc.pointer_mut(&key)
                            .unwrap()
                            .as_object_mut()
                            .unwrap()
                            .remove("name");
                        target.clone_from(&key);
                        remedy = "description";
                    }
                    _ => {}
                }
                let operation = &mut doc["paths"]["/alone"]["get"];
                if inherited {
                    operation.as_object_mut().unwrap().remove("security");
                    doc["security"] = security;
                } else {
                    operation["security"] = security;
                }
                if remedy == "description" {
                    assert!(doc.pointer(&target).is_some(), "{target}");
                }
                let src = source(kind, &doc, None);
                let seen = Seen::default();
                let provider = OpenApi::default().with_transport(host(seen.clone()));
                let binding = json!({"path": "/alone", "method": "get"});
                let held = json!({"credentials": {ORIGIN: {"Restricted": "fixture-restricted"}}});
                let case = format!("{version} {scope} inherited={inherited}");
                for context in [None, Some(&held)] {
                    let request = || sdk::request(kind, &src.data, &binding, context);
                    let Preflight::Refused(early) =
                        sdk::checked_preflight(&provider, &request()).unwrap()
                    else {
                        panic!("{case}");
                    };
                    assert_eq!(early.code(), "security-alternative-unusable", "{case}");
                    assert_eq!(early.remedy().kind(), remedy, "{case}");
                    assert_eq!(early.remedy().target(), target, "{case}");
                    let (result, why) = sdk::diagnosed(&provider, request(), &["{}"]).await;
                    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{case}");
                    assert!(seen.borrow().is_empty(), "{case}");
                    let why = why.unwrap();
                    let refusal = sdk::openapi(&why).refusal().unwrap();
                    assert_eq!(refusal.code(), "security-alternative-unusable", "{case}");
                    assert_eq!(refusal.class(), Some(RefusalClass::Unusable), "{case}");
                    assert_eq!(refusal.remedy().kind(), remedy, "{case}");
                    assert_eq!(refusal.remedy().target(), target, "{case}");
                    if remedy == "ruledLimit" {
                        for message in [early.to_string(), refusal.to_string()] {
                            assert!(message.contains("parameter name outside the HTTP token syntax required by OpenBindings rule OA31-098"), "{case}: {message}");
                            assert!(!message.contains("requires a token"), "{case}: {message}");
                        }
                    }
                    assert!(
                        !refusal.to_string().contains("fixture-restricted"),
                        "{case}"
                    );
                }
                let pull = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
                let report = sdk::result_json(&pull);
                let lost = report["report"]["omitted"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|x| x["details"]["target"] == "/paths/~1alone/get")
                    .unwrap();
                assert_eq!(lost["status"], "excluded", "{case}");
                assert_eq!(lost["rule"], "OA31-098", "{case}");
                assert_eq!(
                    lost["details"]["remedy"],
                    json!({"kind":remedy,"target":target}),
                    "{case}"
                );
                let said = lost["message"].as_str().unwrap();
                assert_eq!(
                    said.contains("Correct the description"),
                    remedy == "description",
                    "{case}: {said}"
                );
                if remedy == "ruledLimit" {
                    assert!(
                        said.contains("OA31-098")
                            && said.contains("query")
                            && said.contains("parameter name outside the HTTP token syntax"),
                        "{case}: {said}"
                    );
                }
            }
        }
    }
}

/// A literal query pair cannot silently supply an API key. It can supply
/// a declared parameter, which in turn supplies the same key (OA31-091).
#[tokio::test]
async fn a_fixed_query_and_a_limited_name_identify_the_same_rule_in_either_order() {
    for (kind, version) in KINDS {
        for scope in [
            "alone",
            "either",
            "reversed",
            "malformed",
            "malformed first",
            "covered",
        ] {
            let path = "/artifact?slot=fixed";
            let first = json!({"type":"apiKey","in":"query","name":"access[key]"});
            let mut doc = description(version, "Bracket", &first);
            let malformed = scope.starts_with("malformed");
            let key = place(version, "Key");
            let location = if malformed { "path" } else { "query" };
            *doc.pointer_mut(&key).unwrap() = json!({"type":"apiKey","in":location,"name":"slot"});
            let alternatives = match scope {
                "alone" => json!([{"Key":[]}]),
                "reversed" | "malformed first" => json!([{"Key":[]},{"Bracket":[]}]),
                _ => json!([{"Bracket":[]},{"Key":[]}]),
            };
            doc["security"] = alternatives;
            doc["paths"] = json!({(path):{"get":{"operationId":"artifact","responses":{"204":{"description":"ok"}}}}});
            if scope == "covered" {
                let mut param = json!({"in":"query","name":"slot","required":true});
                if version == "2.0" {
                    param["type"] = json!("string");
                } else {
                    param["schema"] = json!({"type":"string"});
                }
                doc["paths"][path]["parameters"] = json!([param]);
            }
            let src = source(kind, &doc, None);
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let context = json!({"security":["Key"],"credentials":{ORIGIN:{"Key":"other-value","Bracket":"do-not-send"}}});
            let case = format!("{version} {scope}");
            if scope == "covered" {
                call(&provider, &src, path, "get", &["{}"], Some(&context))
                    .await
                    .unwrap();
                let seen = seen.borrow();
                assert_eq!(seen.len(), 1, "{case}");
                assert_eq!(seen[0].target, format!("{ORIGIN}{path}"), "{case}");
                continue;
            }
            let (remedy, target) = if malformed {
                ("description", key.as_str())
            } else {
                ("ruledLimit", "OA31-098")
            };
            let binding = json!({"path":path,"method":"get"});
            for held in [None, Some(&context)] {
                let request = || sdk::request(kind, &src.data, &binding, held);
                let Preflight::Refused(early) =
                    sdk::checked_preflight(&provider, &request()).unwrap()
                else {
                    panic!("{case}")
                };
                let (result, why) = sdk::diagnosed(&provider, request(), &["{}"]).await;
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{case}");
                assert!(seen.borrow().is_empty(), "{case}");
                let why = why.unwrap();
                let late = sdk::openapi(&why).refusal().unwrap();
                for refusal in [&early, late] {
                    assert_eq!(refusal.code(), "security-alternative-unusable", "{case}");
                    assert_eq!(refusal.remedy().kind(), remedy, "{case}");
                    assert_eq!(refusal.remedy().target(), target, "{case}");
                    let said = refusal.to_string();
                    assert!(
                        !said.contains("do-not-send") && !said.contains("other-value"),
                        "{case}"
                    );
                    assert_eq!(
                        said.contains("HTTP token syntax"),
                        scope != "alone",
                        "{case}: {said}"
                    );
                    assert_eq!(said.contains("Paths key"), !malformed, "{case}: {said}");
                }
            }
            let result = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
            let report = sdk::result_json(&result);
            let omitted = report["report"]["omitted"].as_array().unwrap();
            assert_eq!(omitted.len(), 1, "{case}: {report}");
            assert_eq!(omitted[0]["status"], "excluded", "{case}");
            assert_eq!(
                omitted[0]["details"]["remedy"],
                json!({"kind":remedy,"target":target}),
                "{case}"
            );
        }
    }
}
