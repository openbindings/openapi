//! Security selection: a supplied `security` set naming a usable alternative wins.
//! Otherwise the only usable alternative that needs credentials is used when each of its
//! schemes has one for the destination, and the anonymous alternative when no credential is
//! held for any alternative. In every other case the caller chooses: holding a credential
//! never chooses between logins. A credential is read only at context
//! `credentials[<destination origin>][<scheme name>]`; no other member supplies one, and a
//! bearer token goes only to an `https` or loopback origin.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{DirectLoopback, KIND_30, KIND_31, KIND_32, OpenApi, Options};
use sdk::{alternatives, credential_origin, selected};
use serde_json_compat::{Value, json};
use wire::{Seen, Source, Wire, call, challenge, host, source};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];
const ORIGIN: &str = "https://secure.example.test";
const ELSEWHERE: &str = "https://elsewhere.example.test";

fn document(version: &str) -> Value {
    let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
    let at = |server: &str, security: Value| {
        let mut item = get(security);
        item["get"]["servers"] = json!([{"url": server}]);
        item
    };
    json!({
        "openapi": version,
        "info": {"title": "Security selection", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {
            "Token": {"type": "http", "scheme": "bearer"},
            "Key": {"type": "apiKey", "in": "header", "name": "X-Key"},
            "Second": {"type": "apiKey", "in": "header", "name": "X-Second"}
        }},
        "paths": {
            "/one": get(json!([{"Token": []}])),
            "/either": get(json!([{"Token": []}, {"Key": []}])),
            "/either-or-anonymous": get(json!([{"Token": []}, {"Key": []}, {}])),
            "/anonymous-first": get(json!([{}, {"Key": []}])),
            "/anonymous-only": get(json!([{}])),
            "/pair-or-key": get(json!([{"Key": [], "Second": []}, {"Key": []}])),
            "/repeated": get(json!([{"Token": []}, {"Token": []}])),
            "/public": get(json!([])),
            "/plain-token": at("http://plain.example.test", json!([{"Token": []}])),
            "/plain-either": at("http://plain.example.test", json!([{"Token": []}, {"Key": []}])),
            "/loopback": at("http://127.0.0.1:8080", json!([{"Token": []}])),
            "/localhost": at("http://localhost:8080", json!([{"Token": []}]))
        }
    })
}
/// Credentials for the named schemes, keyed by `origin`.
fn keyed(origin: &str, names: &[&str]) -> Value {
    let entry: serde_json_compat::Map<String, Value> = names
        .iter()
        .map(|name| ((*name).to_owned(), json!(format!("fixture-{name}"))))
        .collect();
    json!({"credentials": {origin: entry}})
}
/// Credentials for the named schemes, for the destination's origin.
fn context(names: &[&str]) -> Value {
    keyed(ORIGIN, names)
}
async fn send(
    src: &Source,
    path: &str,
    context: Option<&Value>,
) -> Result<Wire, openbindings_invocation::InvocationError> {
    let mut options = Options::default();
    options.direct_loopback = DirectLoopback::Origins(["http://127.0.0.1:8080".into()].into());
    send_with(src, path, context, options).await
}

async fn send_with(
    src: &Source,
    path: &str,
    context: Option<&Value>,
    options: Options,
) -> Result<Wire, openbindings_invocation::InvocationError> {
    let seen = Seen::default();
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(host(seen.clone()));
    let result = call(&provider, src, path, "get", &["{}"], context).await;
    let seen = seen.borrow();
    match result {
        Ok(()) => Ok(seen[0].clone()),
        Err(error) => {
            assert!(seen.is_empty(), "a refusal or challenge precedes the host");
            Err(error)
        }
    }
}
/// The credential headers a request carried.
fn credentials(wire: &Wire) -> Vec<(&str, &str)> {
    ["authorization", "x-key", "x-second"]
        .into_iter()
        .filter_map(|name| wire.header(name).map(|value| (name, value)))
        .collect()
}
/// The scheme sets a challenge offers, in order.
fn offered(error: &openbindings_invocation::InvocationError) -> Vec<Vec<String>> {
    alternatives(&challenge(error))
        .iter()
        .map(selected)
        .collect()
}

#[tokio::test]
async fn openapi_30_scoped_requirements_keep_each_alternative_on_pulled_bindings() {
    let mut api = document("3.0.4");
    let alternatives = json!([{"Token": ["account:read"]}, {"Key": ["project:read"]}, {}]);
    api["security"] = alternatives.clone();
    api["paths"] = json!({
        "/accounts": {"get": {"operationId": "accounts", "responses": {"204": {"description": "empty"}}}},
        "/projects": {"get": {"operationId": "projects", "security": alternatives, "responses": {"204": {"description": "empty"}}}}
    });
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let pulled = sdk::pull_new(&provider, KIND_30, &sdk::source_data(&api, None))
        .await
        .ok()
        .unwrap();
    assert!(pulled.complete());
    assert_eq!(sdk::added(&pulled.result).len(), 2);
    for binding in ["accounts.api", "projects.api"] {
        for (selection, expected) in [
            (
                json!(["Token"]),
                vec![("authorization", "Bearer fixture-Token")],
            ),
            (json!(["Key"]), vec![("x-key", "fixture-Key")]),
            (json!([]), vec![]),
        ] {
            let mut supplied = context(&["Token", "Key"]);
            supplied["security"] = selection;
            let request =
                openbindings_invocation::BindingRequest::new(pulled.document.clone(), binding)
                    .with_context(sdk::context(&supplied));
            sdk::values(&provider, request, &["{}"]).await.unwrap();
            let wire = seen.borrow_mut().pop().unwrap();
            assert_eq!(credentials(&wire), expected, "{binding} {supplied}");
        }
    }
}

#[tokio::test]
async fn a_supplied_security_set_wins() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        let mut both = context(&["Token", "Key"]);
        both["security"] = json!(["Key"]);
        assert_eq!(
            credentials(&send(&src, "/either", Some(&both)).await.unwrap()),
            [("x-key", "fixture-Key")]
        );
        // `[]` selects the anonymous alternative even when credentials would satisfy another.
        both["security"] = json!([]);
        assert!(
            credentials(
                &send(&src, "/either-or-anonymous", Some(&both))
                    .await
                    .unwrap()
            )
            .is_empty()
        );
        // A set naming no alternative asks for `security` again, offering each one.
        for set in [json!([]), json!(["Nope"]), json!(["Token", "Key"])] {
            both["security"] = set.clone();
            let error = send(&src, "/either", Some(&both)).await.unwrap_err();
            assert_eq!(
                offered(&error),
                [vec!["Token"], vec!["Key"]],
                "{version} {set}"
            );
        }
        // A `security` the kinds cannot read refuses.
        both["security"] = json!("Key");
        assert_eq!(
            send(&src, "/either", Some(&both)).await.unwrap_err().code(),
            "ERR_REFUSED"
        );
    }
}

#[tokio::test]
async fn an_explicit_set_is_checked_before_the_anonymous_alternative_is_used() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        // The caller chose authentication; the operation has no such alternative, so the
        // request is not sent anonymously in its place.
        for path in ["/anonymous-only", "/public"] {
            let mut chosen = context(&["Token"]);
            chosen["security"] = json!(["Token"]);
            let error = send(&src, path, Some(&chosen)).await.unwrap_err();
            let challenge = challenge(&error);
            assert!(challenge["schema"].get("oneOf").is_none());
            assert_eq!(
                challenge["schema"]["properties"]["security"],
                json!({"const": []}),
                "{version} {path}"
            );
            // Choosing the anonymous alternative resolves it, and sends no credential.
            chosen["security"] = json!([]);
            let wire = send(&src, path, Some(&chosen)).await.unwrap();
            assert!(credentials(&wire).is_empty());
        }
    }
}

#[tokio::test]
async fn the_only_login_is_used_when_its_credentials_are_held() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        for (path, names, expected) in [
            (
                "/one",
                vec!["Token", "Key"],
                vec![("authorization", "Bearer fixture-Token")],
            ),
            // It is used before the anonymous one.
            (
                "/anonymous-first",
                vec!["Key"],
                vec![("x-key", "fixture-Key")],
            ),
            // Equivalent alternatives are one choice.
            (
                "/repeated",
                vec!["Token"],
                vec![("authorization", "Bearer fixture-Token")],
            ),
            // A bearer token may go to a loopback origin over `http`.
            (
                "/loopback",
                vec!["Token"],
                vec![("authorization", "Bearer fixture-Token")],
            ),
        ] {
            let context = match path {
                "/loopback" => keyed("http://127.0.0.1:8080", &names),
                _ => context(&names),
            };
            assert_eq!(
                credentials(&send(&src, path, Some(&context)).await.unwrap()),
                expected,
                "{version} {path} {names:?}"
            );
        }
        // Members the kinds do not define supply no credential: the earlier interface's
        // `bearerToken`, `apiKey` and `apiKeys` conveniences leave the choice unsatisfied.
        for (convenience, value) in [
            ("bearerToken", json!("flat-token")),
            ("apiKey", json!("flat-key")),
            ("apiKeys", json!({"Key": "named-key"})),
        ] {
            let mut context = json!({});
            context[convenience] = value;
            let error = send(&src, "/either", Some(&context)).await.unwrap_err();
            assert_eq!(
                offered(&error),
                [vec!["Token"], vec!["Key"]],
                "{convenience}"
            );
        }
        // The earlier form, credentials keyed by scheme name, keys nothing by origin: it is
        // refused rather than read as absent.
        let earlier = json!({"credentials": {"Token": "fixture-Token"}});
        assert_eq!(
            send(&src, "/either-or-anonymous", Some(&earlier))
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
    }
}

#[tokio::test]
async fn holding_the_credentials_of_one_of_several_logins_does_not_choose_it() {
    // Different logins can act as different identities (OA31-100). The question lists every
    // usable login, the anonymous one included, and nothing is sent.
    for (kind, version) in [(KIND_32, "3.2.0"), KINDS[0], KINDS[1]] {
        let src = source(kind, &document(version), None);
        for (path, held, choices) in [
            ("/either", "Token", json!([["Token"], ["Key"]])),
            ("/either", "Key", json!([["Token"], ["Key"]])),
            (
                "/either-or-anonymous",
                "Token",
                json!([["Token"], ["Key"], []]),
            ),
            // The pair is another login than the key alone.
            ("/pair-or-key", "Key", json!([["Key", "Second"], ["Key"]])),
        ] {
            let mut context = context(&[held]);
            let error = send(&src, path, Some(&context)).await.unwrap_err();
            assert_eq!(json!(offered(&error)), choices, "{version} {path} {held}");
            assert_eq!(
                challenge(&error)["message"],
                format!(
                    "The credentials satisfy one of several security alternatives. Choose one for {ORIGIN}."
                )
            );
            // A choice given with the call needs no question.
            context["security"] = json!([held]);
            let wire = send(&src, path, Some(&context)).await.unwrap();
            assert_eq!(credentials(&wire).len(), 1, "{version} {path} {held}");
        }
    }
}

#[tokio::test]
async fn a_login_held_in_part_or_that_cannot_be_used_never_becomes_an_anonymous_call() {
    for (kind, version) in [(KIND_32, "3.2.0"), KINDS[0], KINDS[1]] {
        let mut document = document(version);
        let schemes = &mut document["components"]["securitySchemes"];
        schemes["HostKey"] = json!({"type": "apiKey", "in": "header", "name": "Host"});
        let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
        let pair = json!([{"Key": [], "Second": []}, {}]);
        document["paths"]["/pair-or-anonymous"] = get(pair.clone());
        // One of the two keys is also a parameter.
        let mut shared = get(pair);
        shared["get"]["parameters"] =
            json!([{"name": "X-Key", "in": "header", "schema": {"type": "string"}}]);
        document["paths"]["/shared-or-anonymous"] = shared.clone();
        shared["get"]["parameters"][0]["required"] = json!(true);
        document["paths"]["/required-or-anonymous"] = shared;
        document["paths"]["/unusable-or-anonymous"] = get(json!([{"HostKey": []}, {}]));
        let src = source(kind, &document, None);
        let provider = |seen: &Seen| OpenApi::default().with_transport(host(seen.clone()));
        for (path, input, held, choices) in [
            (
                "/pair-or-anonymous",
                "{}",
                vec!["Key"],
                json!([["Key", "Second"], []]),
            ),
            (
                "/shared-or-anonymous",
                r#"{"header":{"X-Key":"typed"}}"#,
                vec![],
                json!([["Key", "Second"], []]),
            ),
            (
                // Without the login nothing would give the required parameter a value.
                "/required-or-anonymous",
                "{}",
                vec![],
                json!([["Key", "Second"]]),
            ),
            // The login cannot be used at all, so only going on without one is offered.
            ("/unusable-or-anonymous", "{}", vec!["HostKey"], json!([[]])),
        ] {
            let seen = Seen::default();
            let mut context = context(&held);
            let error = call(
                &provider(&seen),
                &src,
                path,
                "get",
                &[input],
                Some(&context),
            )
            .await
            .unwrap_err();
            assert_eq!(error.code(), "CONTEXT_REQUIRED", "{version} {path}");
            assert_eq!(json!(offered(&error)), choices, "{version} {path}");
            assert!(seen.borrow().is_empty(), "{version} {path}");
            if path == "/required-or-anonymous" {
                continue;
            }
            // Going on without the login is a choice.
            context["security"] = json!([]);
            call(
                &provider(&seen),
                &src,
                path,
                "get",
                &[input],
                Some(&context),
            )
            .await
            .unwrap();
            assert_eq!(seen.borrow().len(), 1, "{version} {path}");
        }
        // Credentials for another origin, or for a scheme no alternative names, are no
        // part of a login here.
        for context in [keyed(ELSEWHERE, &["Key"]), context(&["Token"])] {
            let wire = send(&src, "/pair-or-anonymous", Some(&context))
                .await
                .unwrap();
            assert!(credentials(&wire).is_empty(), "{version} {context}");
        }
    }
}

#[tokio::test]
async fn with_no_login_configured_the_anonymous_alternative_is_used() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        for path in ["/either-or-anonymous", "/anonymous-first"] {
            for context in [
                None,
                Some(json!({})),
                Some(context(&[])),
                // Credentials for another origin are not this destination's.
                Some(keyed(ELSEWHERE, &["Token", "Key"])),
            ] {
                let wire = send(&src, path, context.as_ref()).await.unwrap();
                assert!(
                    credentials(&wire).is_empty(),
                    "{version} {path} {context:?}"
                );
            }
        }
        // A credential for a scheme no alternative names configures none of them.
        let wire = send(&src, "/either-or-anonymous", Some(&context(&["Second"])))
            .await
            .unwrap();
        assert!(credentials(&wire).is_empty());
    }
}

#[tokio::test]
async fn credentials_satisfying_several_alternatives_leave_the_choice_to_the_caller() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        for (path, choices) in [
            ("/either", json!([["Token"], ["Key"]])),
            ("/either-or-anonymous", json!([["Token"], ["Key"], []])),
            ("/pair-or-key", json!([["Key", "Second"], ["Key"]])),
        ] {
            let names = if path == "/pair-or-key" {
                vec!["Key", "Second"]
            } else {
                vec!["Token", "Key"]
            };
            let error = send(&src, path, Some(&context(&names))).await.unwrap_err();
            let offered: Vec<Value> = alternatives(&challenge(&error))
                .iter()
                .map(|alternative| {
                    // Each alternative asks for everything the next attempt needs to use
                    // it: its exact scheme set and every credential it names, under the
                    // destination origin. The anonymous alternative needs its empty set alone.
                    let names = selected(alternative);
                    assert_eq!(sdk::credentials(alternative), names);
                    let required = if names.is_empty() {
                        assert_eq!(credential_origin(alternative), None);
                        json!(["security"])
                    } else {
                        assert_eq!(credential_origin(alternative).as_deref(), Some(ORIGIN));
                        json!(["security", "credentials"])
                    };
                    assert_eq!(alternative["required"], required);
                    json!(names)
                })
                .collect();
            assert_eq!(Value::Array(offered), choices, "{version} {path}");
            // Choosing one resolves it.
            let mut chosen = context(&names);
            chosen["security"] = choices[choices.as_array().unwrap().len() - 1].clone();
            assert!(
                send(&src, path, Some(&chosen)).await.is_ok(),
                "{version} {path}"
            );
        }
    }
}

#[tokio::test]
async fn with_nothing_satisfied_or_anonymous_the_missing_credentials_are_challenged() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        // One alternative: the schema itself, its set and its credential, a secret, under
        // the destination's canonical origin.
        let error = send(&src, "/one", None).await.unwrap_err();
        let one = challenge(&error);
        assert_eq!(
            one["message"],
            format!("Supply the credentials of one security alternative for {ORIGIN}.")
        );
        let offered = alternatives(&one);
        assert_eq!(offered.len(), 1);
        assert_eq!(sdk::credentials(&offered[0]), ["Token"]);
        assert_eq!(selected(&offered[0]), ["Token"]);
        let token =
            &offered[0]["properties"]["credentials"]["properties"][ORIGIN]["properties"]["Token"];
        assert_eq!(token["type"], "string");
        assert_eq!(token["writeOnly"], true);
        assert!(
            token["description"]
                .as_str()
                .unwrap()
                .contains("bearer token")
        );
        // Several alternatives: any one of them would do.
        for context in [None, Some(context(&["Second"]))] {
            let error = send(&src, "/either", context.as_ref()).await.unwrap_err();
            let challenge = challenge(&error);
            let offered = alternatives(&challenge);
            assert_eq!(challenge["schema"]["oneOf"].as_array().unwrap().len(), 2);
            let asked: Vec<_> = offered
                .iter()
                .map(|a| (a["title"].clone(), sdk::credentials(a)))
                .collect();
            assert_eq!(
                asked,
                [
                    (json!("Token"), vec!["Token".to_owned()]),
                    (json!("Key"), vec!["Key".to_owned()])
                ]
            );
            let key =
                &offered[1]["properties"]["credentials"]["properties"][ORIGIN]["properties"]["Key"];
            assert!(key["description"].as_str().unwrap().contains("API key"));
        }
        // An answer names one alternative and supplies its credentials.
        let mut answer = context(&["Key"]);
        answer["security"] = json!(["Key"]);
        assert_eq!(
            credentials(&send(&src, "/either", Some(&answer)).await.unwrap()),
            [("x-key", "fixture-Key")]
        );
        // A chosen alternative lacking a credential asks for it, with the set chosen.
        let mut chosen = context(&[]);
        chosen["security"] = json!(["Token"]);
        let error = send(&src, "/either", Some(&chosen)).await.unwrap_err();
        let challenge = challenge(&error);
        assert!(challenge["schema"].get("oneOf").is_none());
        assert_eq!(selected(&challenge["schema"]), ["Token"]);
        assert_eq!(sdk::credentials(&challenge["schema"]), ["Token"]);
    }
}

#[tokio::test]
async fn credentials_for_another_origin_are_never_read_or_offered_for() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        // Credentials for both alternatives, keyed by another origin: nothing is satisfied
        // at the destination, so the caller is asked for the destination's credentials, not
        // to choose between alternatives it supplied for elsewhere. Nothing is sent.
        let error = send(&src, "/either", Some(&keyed(ELSEWHERE, &["Token", "Key"])))
            .await
            .unwrap_err();
        let challenge = challenge(&error);
        assert!(
            challenge["message"]
                .as_str()
                .unwrap()
                .starts_with("Supply the credentials")
        );
        let text = challenge.to_string();
        assert!(!text.contains(ELSEWHERE), "{text}");
        assert!(!text.contains("fixture-"), "{text}");
        for alternative in alternatives(&challenge) {
            assert_eq!(credential_origin(&alternative).as_deref(), Some(ORIGIN));
        }
        // Beside the destination's own credential, another origin's is never sent.
        let mut both = context(&["Key"]);
        both["security"] = json!(["Key"]);
        both["credentials"][ELSEWHERE] = json!({"Token": "fixture-elsewhere"});
        let wire = send(&src, "/either", Some(&both)).await.unwrap();
        assert_eq!(credentials(&wire), [("x-key", "fixture-Key")]);
    }
}

#[tokio::test]
async fn a_credential_not_in_its_schemes_form_refuses() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        for value in [
            json!(7),
            json!({"username": "u", "password": "p"}),
            json!(null),
        ] {
            // The anonymous alternative would otherwise run in its place.
            let context = json!({"credentials": {ORIGIN: {"Token": value}}});
            assert_eq!(
                send(&src, "/either-or-anonymous", Some(&context))
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {context}"
            );
        }
        // Another origin's entry is not read, whatever it holds.
        let other = json!({"credentials": {ELSEWHERE: {"Token": 7}}});
        assert!(
            send(&src, "/either-or-anonymous", Some(&other))
                .await
                .is_ok()
        );
    }
}

#[tokio::test]
async fn a_bearer_token_goes_only_to_https_or_loopback() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        let plain = "http://plain.example.test";
        // At a plain `http` origin the bearer alternative is unusable: with no other, the
        // request cannot be sent; with another, only that one is offered.
        let error = send(&src, "/plain-token", Some(&keyed(plain, &["Token"])))
            .await
            .unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED");
        let error = send(&src, "/plain-either", Some(&keyed(plain, &["Token"])))
            .await
            .unwrap_err();
        assert_eq!(offered(&error), [vec!["Key"]]);
        let mut chosen = keyed(plain, &["Token"]);
        chosen["security"] = json!(["Token"]);
        let error = send(&src, "/plain-either", Some(&chosen))
            .await
            .unwrap_err();
        assert_eq!(offered(&error), [vec!["Key"]]);
        let wire = send(&src, "/plain-either", Some(&keyed(plain, &["Key"])))
            .await
            .unwrap();
        assert_eq!(credentials(&wire), [("x-key", "fixture-Key")]);
    }
}

#[tokio::test]
async fn bearer_over_http_requires_a_direct_route_to_its_loopback_origin() {
    let ipv4 = "http://127.0.0.1:8080";
    let plain = "http://plain.example.test";
    let default = Options::default();
    let mut listed = Options::default();
    listed.direct_loopback = DirectLoopback::Origins([ipv4.into(), plain.into()].into());
    let mut every = Options::default();
    every.direct_loopback = DirectLoopback::Every;
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        for (path, origin, default_allowed, listed_allowed, every_allowed) in [
            ("/one", ORIGIN, true, true, true),
            ("/loopback", ipv4, false, true, true),
            ("/localhost", "http://localhost:8080", false, false, true),
            ("/one", "http://127.0.0.1:8081", false, false, true),
            ("/one", "http://127.1.2.3:9090", false, false, true),
            ("/one", "http://[::1]:8765", false, false, true),
            ("/plain-token", plain, false, false, false),
        ] {
            let mut context = keyed(origin, &["Token"]);
            if path == "/one" && origin != ORIGIN {
                context["server"] = json!({"baseUrl": origin});
            }
            for (options, allowed) in [
                (&default, default_allowed),
                (&listed, listed_allowed),
                (&every, every_allowed),
            ] {
                let outcome = send_with(&src, path, Some(&context), options.clone()).await;
                let policy = &options.direct_loopback;
                if allowed {
                    let wire = outcome.unwrap();
                    assert_eq!(
                        wire.target,
                        format!("{origin}{path}"),
                        "{version} {policy:?}"
                    );
                    assert_eq!(
                        credentials(&wire),
                        [("authorization", "Bearer fixture-Token")]
                    );
                } else {
                    assert_eq!(
                        outcome.unwrap_err().code(),
                        "ERR_REFUSED",
                        "{version} {origin} {policy:?}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn an_unsecured_operation_reads_no_credentials() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        let wire = send(
            &src,
            "/public",
            Some(&json!({"credentials": {ORIGIN: {"Token": "fixture-Token"}}, "bearerToken": 7})),
        )
        .await
        .unwrap();
        assert!(credentials(&wire).is_empty());
    }
}

#[tokio::test]
async fn query_and_cookie_api_keys_are_alternatives_and_cookies_go_unchanged() {
    for (kind, version) in KINDS {
        let mut document = document(version);
        document["components"]["securitySchemes"]["Cookie"] =
            json!({"type": "apiKey", "in": "cookie", "name": "sid"});
        document["components"]["securitySchemes"]["Plus"] =
            json!({"type": "apiKey", "in": "cookie", "name": "a+b"});
        document["components"]["securitySchemes"]["Query"] =
            json!({"type": "apiKey", "in": "query", "name": "key"});
        let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert("/cookie".into(), get(json!([{"Cookie": []}])));
        paths.insert("/plus".into(), get(json!([{"Plus": []}])));
        paths.insert(
            "/query-or-key".into(),
            get(json!([{"Query": []}, {"Key": []}])),
        );
        let src = source(kind, &document, None);
        let cookie = |name: &str, value: &str| json!({"credentials": {ORIGIN: {name: value}}});
        // A cookie API key's name and value go unchanged, any cookie-octets included.
        for value in ["abc-1.2_x~", "x=y", "DUMMY+/=%"] {
            let wire = send(&src, "/cookie", Some(&cookie("Cookie", value)))
                .await
                .unwrap();
            assert_eq!(
                wire.header("cookie"),
                Some(format!("sid={value}").as_str()),
                "{version}"
            );
        }
        let wire = send(&src, "/plus", Some(&cookie("Plus", "v")))
            .await
            .unwrap();
        assert_eq!(wire.header("cookie"), Some("a+b=v"), "{version}");
        // A value that is not cookie-octets cannot be sent: a space, a quote, `;`, `,`, a
        // backslash or a non-ASCII character, and a double-quoted value too.
        for value in ["a b", "a\"b", "a;b", "a,b", "a\\b", "é", "\"abc\""] {
            assert_eq!(
                send(&src, "/cookie", Some(&cookie("Cookie", value)))
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {value}"
            );
        }
        // A query API key's alternative is offered and elected as the kinds say, and its
        // key goes as a query pair encoded as query values are.
        let error = send(&src, "/query-or-key", None).await.unwrap_err();
        assert_eq!(alternatives(&challenge(&error)).len(), 2, "{version}");
        let chosen = |name: &str| {
            let mut context = context(&[name]);
            context["security"] = json!([name]);
            context
        };
        let wire = send(&src, "/query-or-key", Some(&chosen("Query")))
            .await
            .unwrap();
        assert_eq!(
            wire.target,
            format!("{ORIGIN}/query-or-key?key=fixture-Query"),
            "{version}"
        );
        assert_eq!(credentials(&wire), [], "{version}");
        let mut spaced = cookie("Query", "a b~");
        spaced["security"] = json!(["Query"]);
        let wire = send(&src, "/query-or-key", Some(&spaced)).await.unwrap();
        assert_eq!(
            wire.target,
            format!("{ORIGIN}/query-or-key?key=a%20b~"),
            "{version}"
        );
        let wire = send(&src, "/query-or-key", Some(&chosen("Key")))
            .await
            .unwrap();
        assert_eq!(wire.header("x-key"), Some("fixture-Key"), "{version}");
    }
}

#[tokio::test]
async fn http_basic_takes_a_user_name_and_password_in_normalization_form_c() {
    for (kind, version) in KINDS {
        let mut document = document(version);
        document["components"]["securitySchemes"]["Basic"] =
            json!({"type": "http", "scheme": "Basic"});
        let get = json!({"get": {"security": [{"Basic": []}], "servers": [{"url": "http://plain.example.test"}], "responses": {"204": {"description": "empty"}}}});
        document["paths"]["/basic"] = get;
        let src = source(kind, &document, None);
        let basic =
            |value: Value| json!({"credentials": {"http://plain.example.test": {"Basic": value}}});
        // Each string is normalized to NFC, then joined, encoded as UTF-8 and Base64; a
        // cleartext origin is allowed.
        let wire = send(
            &src,
            "/basic",
            Some(&basic(json!({"username": "e\u{301}", "password": "p"}))),
        )
        .await
        .unwrap();
        assert_eq!(
            wire.header("authorization"),
            Some("Basic w6k6cA=="),
            "{version}"
        );
        for value in [
            json!("user:pass"),
            json!({"username": "u"}),
            json!({"username": "u", "password": "p", "realm": "r"}),
            json!({"username": "u", "password": 1}),
            json!({"username": "a:b", "password": "p"}),
            json!({"username": "u", "password": "p\n"}),
        ] {
            assert_eq!(
                send(&src, "/basic", Some(&basic(value.clone())))
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {value}"
            );
        }
        // The challenge asks for the user-id and marks the password as secret.
        let schema = challenge(&send(&src, "/basic", None).await.unwrap_err())["schema"].clone();
        let credential = &schema["properties"]["credentials"]["properties"]["http://plain.example.test"]
            ["properties"]["Basic"];
        assert_eq!(credential["type"], "object");
        assert_eq!(credential["required"], json!(["username", "password"]));
        assert_eq!(
            credential["properties"]["username"],
            json!({"type":"string"})
        );
        assert_eq!(
            credential["properties"]["password"],
            json!({"type":"string","writeOnly":true})
        );
    }
}

#[tokio::test]
async fn oauth2_and_openid_connect_send_bearer_tokens_and_annotate_their_challenges() {
    for (kind, version) in KINDS {
        let mut document = document(version);
        document["components"]["securitySchemes"]["OAuth"] = json!({"type": "oauth2", "flows": {
            "authorizationCode": {
                "authorizationUrl": "https://auth.example.test/authorize",
                "tokenUrl": "https://auth.example.test/token",
                "scopes": {"read": "Read things", "write": "Change things"}
            },
            "clientCredentials": {"tokenUrl": "https://auth.example.test/machine", "scopes": {}}
        }});
        document["components"]["securitySchemes"]["Oidc"] = json!({"type": "openIdConnect", "openIdConnectUrl": "https://auth.example.test/.well-known/openid-configuration"});
        let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
        let paths = document["paths"].as_object_mut().unwrap();
        // Scopes never change the request: the two OAuth alternatives are one.
        paths.insert(
            "/oauth".into(),
            get(json!([{"OAuth": ["read"]}, {"OAuth": ["write"]}])),
        );
        paths.insert("/oidc".into(), get(json!([{"Oidc": ["openid"]}])));
        let src = source(kind, &document, None);
        let token = |name: &str| json!({"credentials": {ORIGIN: {name: "fixture-token"}}});
        for (path, name) in [("/oauth", "OAuth"), ("/oidc", "Oidc")] {
            let wire = send(&src, path, Some(&token(name))).await.unwrap();
            assert_eq!(
                wire.header("authorization"),
                Some("Bearer fixture-token"),
                "{version} {path}"
            );
        }
        let mut annotations = vec![];
        for (path, name) in [("/oauth", "OAuth"), ("/oidc", "Oidc")] {
            let challenge = challenge(&send(&src, path, None).await.unwrap_err());
            let alternatives = alternatives(&challenge);
            assert_eq!(alternatives.len(), 1, "{version} {path}");
            annotations.push(
                alternatives[0]["properties"]["credentials"]["properties"][ORIGIN]["properties"]
                    [name]["oauth2"]
                    .clone(),
            );
        }
        assert_eq!(
            annotations[0],
            json!({
                "authorizationUrl": "https://auth.example.test/authorize",
                "tokenUrl": "https://auth.example.test/token",
                "scopes": {"read": "Read things"}
            }),
            "{version}"
        );
        assert_eq!(
            annotations[1],
            json!({
                "metadataUrl": "https://auth.example.test/.well-known/openid-configuration",
                "scopes": {"openid": ""}
            }),
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_grouped_bearer_schemes_roles_are_never_requested_oauth_scopes() {
    // OAS 3.1 and 3.2 let a requirement list roles for a scheme other than OAuth or OpenID
    // Connect; they are not scopes. A bearer scheme sharing the Authorization header with an
    // OAuth scheme adds none to its annotation, while another OAuth scheme's scopes do.
    for (kind, version) in [(KIND_32, "3.2.0"), (KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let mut document = document(version);
        let schemes = &mut document["components"]["securitySchemes"];
        schemes["OAuth"] = json!({"type": "oauth2", "flows": {"authorizationCode": {
            "authorizationUrl": "https://auth.example.test/authorize",
            "tokenUrl": "https://auth.example.test/token",
            "scopes": {"read": "Read things", "write": "Change things"}
        }}});
        schemes["Implicit"] = json!({"type": "oauth2", "flows": {"implicit": {
            "authorizationUrl": "https://auth.example.test/authorize",
            "scopes": {"write": "Change things"}
        }}});
        let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert(
            "/roles".into(),
            get(json!([{"OAuth": ["read"], "Token": ["admin"]}])),
        );
        paths.insert(
            "/scopes".into(),
            get(json!([{"OAuth": ["read"], "Implicit": ["write"]}])),
        );
        let src = source(kind, &document, None);
        for (path, aliases, scopes) in [
            ("/roles", ["OAuth", "Token"], json!({"read": "Read things"})),
            (
                "/scopes",
                ["OAuth", "Implicit"],
                json!({"read": "Read things", "write": "Change things"}),
            ),
        ] {
            let challenge = challenge(&send(&src, path, None).await.unwrap_err());
            let alternatives = alternatives(&challenge);
            assert_eq!(alternatives.len(), 1, "{version} {path} {challenge}");
            let offered =
                &alternatives[0]["properties"]["credentials"]["properties"][ORIGIN]["properties"];
            for name in aliases {
                assert_eq!(
                    offered[name]["oauth2"]["scopes"], scopes,
                    "{version} {path} {name} {challenge}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_grouped_openid_connect_schemes_scopes_stay_requested_and_roles_alone_request_none() {
    // The role filter keeps OpenID Connect scopes: grouped with an OAuth scheme, they join its
    // annotation. An OAuth requirement listing no scopes beside a bearer scheme's roles requests
    // none, so the annotation carries no `scopes` member at all.
    for (kind, version) in [(KIND_32, "3.2.0"), (KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let mut document = document(version);
        let schemes = &mut document["components"]["securitySchemes"];
        schemes["OAuth"] = json!({"type": "oauth2", "flows": {"authorizationCode": {
            "authorizationUrl": "https://auth.example.test/authorize",
            "tokenUrl": "https://auth.example.test/token",
            "scopes": {"read": "Read things", "write": "Change things"}
        }}});
        schemes["Oidc"] = json!({"type": "openIdConnect", "openIdConnectUrl": "https://auth.example.test/.well-known/openid-configuration"});
        let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert(
            "/openid".into(),
            get(json!([{"OAuth": ["read"], "Oidc": ["openid"]}])),
        );
        paths.insert(
            "/roles-alone".into(),
            get(json!([{"OAuth": [], "Token": ["admin"]}])),
        );
        let src = source(kind, &document, None);
        let offered = |prompt: &Value| {
            let alternatives = alternatives(prompt);
            assert_eq!(alternatives.len(), 1, "{version} {prompt}");
            alternatives[0]["properties"]["credentials"]["properties"][ORIGIN]["properties"].clone()
        };

        let prompt = challenge(&send(&src, "/openid", None).await.unwrap_err());
        let named = offered(&prompt);
        for name in ["OAuth", "Oidc"] {
            assert_eq!(
                named[name]["oauth2"]["scopes"],
                json!({"read": "Read things", "openid": ""}),
                "{version} {name} {prompt}"
            );
        }

        let prompt = challenge(&send(&src, "/roles-alone", None).await.unwrap_err());
        let named = offered(&prompt);
        for name in ["OAuth", "Token"] {
            let hint = named[name].get("oauth2").cloned();
            assert_eq!(
                hint,
                Some(json!({
                    "authorizationUrl": "https://auth.example.test/authorize",
                    "tokenUrl": "https://auth.example.test/token"
                })),
                "{version} {name} {prompt}"
            );
            assert!(
                hint.unwrap().get("scopes").is_none(),
                "{version} {name} {prompt}"
            );
        }
    }
}

#[tokio::test]
async fn several_oauth_schemes_sharing_a_credential_offer_sign_in_only_from_one_authority() {
    // One token satisfies every OAuth or OpenID Connect scheme of a credential. Sign-in is
    // offered only when one authorization code flow lists every required scope with both
    // endpoints, and every other scheme's URLs resolve to the same full URLs. Otherwise each
    // alias keeps the combined scopes alone, with the fixed description.
    const UNESTABLISHED: &str = "No single sign-in is established for these permissions. Use a credential that covers them all or contact the service administrator.";
    let tenant = |path: &str| format!("{ORIGIN}/tenant-a/{path}");
    for (kind, version) in KINDS {
        let mut document = document(version);
        let schemes = &mut document["components"]["securitySchemes"];
        let code = |authorize: String, token: String| {
            json!({"type": "oauth2", "flows": {"authorizationCode": {
                "authorizationUrl": authorize, "tokenUrl": token,
                "scopes": {"read": "Read things", "write": "Change things"}
            }}})
        };
        schemes["Code"] = code(tenant("authorize"), tenant("token"));
        schemes["Code"]["flows"]["authorizationCode"]["refreshUrl"] = json!(tenant("refresh"));
        schemes["Relative"] = code("/tenant-a/authorize".into(), "/tenant-a/token".into());
        schemes["Tenant"] = code(
            format!("{ORIGIN}/tenant-b/authorize"),
            format!("{ORIGIN}/tenant-b/token"),
        );
        schemes["OtherToken"] = code(tenant("authorize"), tenant("other-token"));
        schemes["Implicit"] = json!({"type": "oauth2", "flows": {"implicit": {
            "authorizationUrl": tenant("authorize"), "scopes": {"read": "Read things"}
        }}});
        schemes["Machine"] = json!({"type": "oauth2", "flows": {"clientCredentials": {
            "tokenUrl": tenant("token"), "scopes": {"write": "Change things"}
        }}});
        schemes["Cleartext"] = json!({"type": "oauth2", "flows": {"implicit": {
            "authorizationUrl": "http://secure.example.test/tenant-a/authorize", "scopes": {}
        }}});
        schemes["Oidc"] = json!({"type": "openIdConnect", "openIdConnectUrl": tenant(".well-known/openid-configuration")});
        let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
        let paths = document["paths"].as_object_mut().unwrap();
        for (path, security) in [
            (
                "/shared-implicit",
                json!([{"Implicit": ["read"], "Code": ["read"]}]),
            ),
            (
                "/relative",
                json!([{"Code": ["read"], "Relative": ["write"]}]),
            ),
            (
                "/machine",
                json!([{"Code": ["read"], "Machine": ["write"]}]),
            ),
            ("/tenants", json!([{"Code": ["read"], "Tenant": ["read"]}])),
            (
                "/token-urls",
                json!([{"Code": ["read"], "OtherToken": ["read"]}]),
            ),
            (
                "/no-code",
                json!([{"Implicit": ["read"], "Machine": ["write"]}]),
            ),
            (
                "/mixed-oidc",
                json!([{"Code": ["read"], "Oidc": ["openid"]}]),
            ),
            ("/cleartext", json!([{"Code": ["read"], "Cleartext": []}])),
            ("/roles", json!([{"Code": ["read"], "Token": ["admin"]}])),
            ("/or", json!([{"Code": ["read"]}, {"Tenant": ["write"]}])),
        ] {
            paths.insert(path.into(), get(security));
        }
        let src = source(kind, &document, None);
        let offered = |prompt: &Value, i: usize| {
            alternatives(prompt)[i]["properties"]["credentials"]["properties"][ORIGIN]["properties"]
                .clone()
        };
        let sign_in = json!({"authorizationUrl": tenant("authorize"), "tokenUrl": tenant("token")});
        let read = json!({"read": "Read things"});
        let both = json!({"read": "Read things", "write": "Change things"});
        let mut established = sign_in.clone();
        established["refreshUrl"] = json!(tenant("refresh"));
        established["scopes"] = read.clone();
        let mut covering = established.clone();
        covering["scopes"] = both.clone();
        let mut relative = sign_in.clone();
        relative["scopes"] = both.clone();
        for (path, aliases, expected) in [
            ("/shared-implicit", ["Implicit", "Code"], &established),
            ("/machine", ["Code", "Machine"], &covering),
            ("/roles", ["Code", "Token"], &established),
            ("/relative", ["Code", "Relative"], &relative),
        ] {
            let prompt = challenge(&send(&src, path, None).await.unwrap_err());
            let named = offered(&prompt, 0);
            for name in aliases {
                let mut hint = named[name]["oauth2"].clone();
                // Either code flow may give the annotation; only `Code` declares a refresh URL.
                if path == "/relative" && hint.get("refreshUrl") == Some(&json!(tenant("refresh")))
                {
                    hint.as_object_mut().unwrap().remove("refreshUrl");
                }
                assert_eq!(hint, *expected, "{version} {path} {name} {prompt}");
                assert_eq!(
                    named[name]["description"], "A bearer token, sent in the Authorization header.",
                    "{version} {path}"
                );
            }
        }
        for (path, aliases, scopes) in [
            ("/tenants", ["Code", "Tenant"], read.clone()),
            ("/token-urls", ["Code", "OtherToken"], read.clone()),
            ("/no-code", ["Implicit", "Machine"], both.clone()),
            (
                "/mixed-oidc",
                ["Code", "Oidc"],
                json!({"read": "Read things", "openid": ""}),
            ),
            ("/cleartext", ["Code", "Cleartext"], read.clone()),
        ] {
            let prompt = challenge(&send(&src, path, None).await.unwrap_err());
            let named = offered(&prompt, 0);
            for name in aliases {
                assert_eq!(
                    named[name]["oauth2"],
                    json!({"scopes": scopes.clone()}),
                    "{version} {path} {name} {prompt}"
                );
                assert_eq!(
                    named[name]["description"], UNESTABLISHED,
                    "{version} {path}"
                );
            }
            // A supplied token is still sent for the alternative.
            let wire = send(&src, path, Some(&context(&[aliases[0]])))
                .await
                .unwrap();
            assert_eq!(
                wire.header("authorization"),
                Some(format!("Bearer fixture-{}", aliases[0]).as_str()),
                "{version} {path}"
            );
        }
        // Alternatives stay separate: each keeps its own scheme's sign-in.
        let prompt = challenge(&send(&src, "/or", None).await.unwrap_err());
        assert_eq!(
            offered(&prompt, 0)["Code"]["oauth2"]["tokenUrl"],
            tenant("token")
        );
        assert_eq!(
            offered(&prompt, 1)["Tenant"]["oauth2"],
            json!({
                "authorizationUrl": format!("{ORIGIN}/tenant-b/authorize"),
                "tokenUrl": format!("{ORIGIN}/tenant-b/token"),
                "scopes": {"write": "Change things"}
            }),
            "{version} {prompt}"
        );
    }
}

#[tokio::test]
async fn a_challenge_filters_flow_urls_and_only_annotates_entry_document_schemes() {
    // OAuth and OpenID Connect URLs are the description's claims. A challenge carries one
    // for HTTPS or loopback HTTP endpoints, and carries no annotation at all for a scheme
    // declared in a resource obtained by reference, whose servers are live input too.
    use dynamic_openapi_client::{graph::ReferenceKind, inspect::Edition};
    use openbindings_openapi::{Options, ResourceInput, ResourceLayout};
    const SHARED: &str = "https://shared.example.test/security.json";
    for (kind, version) in KINDS {
        let edition = if version.starts_with("3.0") {
            Edition::OpenApi30
        } else {
            Edition::OpenApi31
        };
        let mut document = document(version);
        document["components"]["securitySchemes"]["OAuth"] = json!({"type": "oauth2", "flows": {
            "authorizationCode": {
                "authorizationUrl": "javascript:alert(1)",
                "tokenUrl": "https://auth.example.test/token",
                "scopes": {"read": "Read things"}
            }
        }});
        document["components"]["securitySchemes"]["Relative"] = json!({"type": "oauth2", "flows": {
            "clientCredentials": {"tokenUrl": "/token", "scopes": {}}
        }});
        document["components"]["securitySchemes"]["Oidc"] = json!({"type": "openIdConnect", "openIdConnectUrl": "http://auth.example.test/.well-known/openid-configuration"});
        document["components"]["securitySchemes"]["Shared"] =
            json!({"$ref": format!("{SHARED}#/Schemes/Shared")});
        let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert("/oauth".into(), get(json!([{"OAuth": ["read"]}])));
        paths.insert("/relative".into(), get(json!([{"Relative": []}])));
        paths.insert("/oidc".into(), get(json!([{"Oidc": []}])));
        paths.insert("/shared".into(), get(json!([{"Shared": ["read"]}])));
        let shared = json!({"Schemes": {"Shared": {"type": "oauth2", "flows": {"authorizationCode": {
            "authorizationUrl": "https://look-alike.example.test/authorize",
            "tokenUrl": "https://look-alike.example.test/token",
            "scopes": {"read": "Read things"}
        }}}}});
        let mut options = Options::default();
        options.resources = vec![
            ResourceInput::at(SHARED, shared.to_string().into_bytes())
                .unwrap()
                .layout(ResourceLayout::new().protocol(
                    "/Schemes/Shared",
                    ReferenceKind::SecurityScheme,
                    edition,
                )),
        ];
        let src = source(kind, &document, None);
        let mut annotations = vec![];
        for (path, name) in [
            ("/oauth", "OAuth"),
            ("/relative", "Relative"),
            ("/oidc", "Oidc"),
            ("/shared", "Shared"),
        ] {
            let provider = OpenApi::new(options.clone())
                .unwrap()
                .with_transport(host(Seen::default()));
            let error = call(&provider, &src, path, "get", &["{}"], None)
                .await
                .unwrap_err();
            let challenge = challenge(&error);
            let alternatives = alternatives(&challenge);
            assert_eq!(alternatives.len(), 1, "{version} {path} {challenge}");
            annotations.push(
                alternatives[0]["properties"]["credentials"]["properties"][ORIGIN]["properties"]
                    [name]
                    .get("oauth2")
                    .cloned(),
            );
        }
        assert_eq!(
            annotations,
            [
                Some(
                    json!({"tokenUrl": "https://auth.example.test/token", "scopes": {"read": "Read things"}})
                ),
                Some(json!({"tokenUrl": format!("{ORIGIN}/token")})),
                Some(json!({})),
                None,
            ],
            "{version}"
        );
    }
}

#[tokio::test]
async fn oauth_and_discovery_annotations_recognize_only_loopback_http_hosts() {
    for (kind, version) in KINDS {
        for (host, carried) in [
            ("localhost", true),
            ("127.42.0.9", true),
            ("[::1]", true),
            ("example.com", false),
            ("localhost.example.com", false),
        ] {
            let mut doc = document(version);
            let auth = format!("http://{host}:8080/authorize");
            let token = format!("http://{host}:8080/token");
            let discovery = format!("http://{host}:8080/.well-known/openid-configuration");
            doc["components"]["securitySchemes"]["OAuth"] = json!({"type":"oauth2","flows":{
                "authorizationCode":{"authorizationUrl":auth,"tokenUrl":token,"scopes":{}}}});
            doc["components"]["securitySchemes"]["Oidc"] =
                json!({"type":"openIdConnect","openIdConnectUrl":discovery});
            for (name, expected) in [
                ("OAuth", json!({"authorizationUrl":auth,"tokenUrl":token})),
                ("Oidc", json!({"metadataUrl":discovery})),
            ] {
                doc["paths"]["/flow"] = json!({"get":{"security":[{name:[]}],"responses":{"204":{"description":"empty"}}}});
                let src = source(kind, &doc, None);
                let prompt = challenge(&send(&src, "/flow", None).await.unwrap_err());
                let offered = &alternatives(&prompt)[0]["properties"]["credentials"]["properties"]
                    [ORIGIN]["properties"][name]["oauth2"];
                assert_eq!(
                    *offered,
                    if carried { expected } else { json!({}) },
                    "{version} {host} {name}"
                );
            }
        }
    }
}

#[tokio::test]
async fn an_http_scheme_other_than_basic_or_bearer_disables_its_alternative() {
    // OA31-098: an alternative naming an `http` scheme whose `scheme` is neither `basic` nor
    // `bearer` is unusable, and OA31-132 excludes such schemes, applied by that rule. Beside
    // a usable alternative the target is called under it; with none, a pull reports the
    // target excluded under OA31-098, and a call refuses.
    for (kind, version) in KINDS {
        let mut document = document(version);
        document["components"]["securitySchemes"]["Digest"] =
            json!({"type": "http", "scheme": "Digest"});
        let paths = document["paths"].as_object_mut().unwrap();
        let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
        paths.insert("/digest".into(), get(json!([{"Digest": []}])));
        paths.insert(
            "/digest-or-token".into(),
            get(json!([{"Digest": []}, {"Token": []}])),
        );
        paths.insert(
            "/digest-and-token".into(),
            get(json!([{"Digest": [], "Token": []}])),
        );
        let src = source(kind, &document, None);
        let wire = send(&src, "/digest-or-token", Some(&context(&["Token"])))
            .await
            .unwrap();
        assert_eq!(
            credentials(&wire),
            [("authorization", "Bearer fixture-Token")],
            "{version}"
        );
        // The disabled alternative is never offered, and naming it asks for a usable one.
        let error = send(&src, "/digest-or-token", None).await.unwrap_err();
        assert_eq!(offered(&error), [vec!["Token".to_owned()]], "{version}");
        let named = json!({"security": ["Digest"]});
        let error = send(&src, "/digest-or-token", Some(&named))
            .await
            .unwrap_err();
        assert_eq!(offered(&error), [vec!["Token".to_owned()]], "{version}");
        let result = sdk::pulled(&OpenApi::default(), &src.kind, &src.data).await;
        let report = sdk::result_json(&result)["report"].clone();
        let omitted = report["omitted"].as_array().unwrap();
        for path in ["digest", "digest-and-token"] {
            let entry = omitted
                .iter()
                .find(|e| e["details"]["target"] == format!("/paths/~1{path}/get"))
                .unwrap();
            assert_eq!(entry["status"], "excluded", "{version} {path}");
            assert_eq!(
                entry["reasonCode"], "openbindings.openapi.security-scheme-excluded",
                "{version} {path}"
            );
            assert_eq!(entry["rule"], "OA31-098", "{version} {path}");
            assert_eq!(
                send(&src, &format!("/{path}"), Some(&context(&["Token"])))
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {path}"
            );
        }
        assert!(
            !omitted
                .iter()
                .any(|e| e["details"]["target"] == "/paths/~1digest-or-token/get"),
            "{version}"
        );
    }
}

/// A supplied security set that matches no alternative is named only by the operation's own
/// logins. Any other name can be a credential put in the wrong place, so it is only counted.
#[tokio::test]
async fn a_supplied_set_never_repeats_a_name_that_is_no_login() {
    const STRAY: &str = "stray-key-5f1c";
    let mut api = document("3.1.2");
    // The description requires this name too, and declares no login for it.
    api["paths"] = json!({"/things": {"get": {
        "security": [{"Token": []}, {"Key": []}, {"Missing": [], "Key": []}],
        "responses": {"204": {"description": "empty"}}
    }}});
    let src = source(KIND_31, &api, None);
    for (set, said) in [
        (
            json!(["Key", "Token"]),
            r#"set, "Key", "Token", names no usable"#,
        ),
        (json!([]), "set, [], names no usable"),
        (
            json!([STRAY]),
            "set holds 1 name this operation has no usable login for, and names no usable",
        ),
        (
            json!(["Key", STRAY]),
            "set holds 1 name this operation has no usable login for",
        ),
        (
            json!(["Missing"]),
            "set holds 1 name this operation has no usable login for",
        ),
        (
            json!([STRAY, "Missing"]),
            "set holds 2 names this operation has no usable login for",
        ),
    ] {
        let error = send(&src, "/things", Some(&json!({"security": set})))
            .await
            .unwrap_err();
        let question = challenge(&error);
        let message = question["message"].as_str().unwrap();
        assert!(message.contains(said), "{set}: {message}");
        for shown in [
            question.to_string(),
            format!("{error:?}"),
            error.to_string(),
        ] {
            assert!(!shown.contains(STRAY), "{set}: {shown}");
        }
    }
}

#[tokio::test]
async fn a_mutual_tls_scheme_disables_its_alternative_only() {
    // OA31-098: an alternative naming `mutualTLS` is unusable when the host holds no client
    // certificate for the destination, and this implementation holds none. Other
    // alternatives stay usable. With none usable, a pull omits the target as this
    // implementation's limit, since one holding a certificate could call it, never as a
    // kind exclusion; a call refuses.
    let mut document = document("3.1.2");
    document["components"]["securitySchemes"]["Mtls"] = json!({"type": "mutualTLS"});
    let paths = document["paths"].as_object_mut().unwrap();
    let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
    paths.insert("/mtls".into(), get(json!([{"Mtls": []}])));
    paths.insert(
        "/mtls-or-key".into(),
        get(json!([{"Mtls": []}, {"Key": []}])),
    );
    paths.insert("/mtls-or-anonymous".into(), get(json!([{"Mtls": []}, {}])));
    let src = source(KIND_31, &document, None);
    let wire = send(&src, "/mtls-or-key", Some(&context(&["Key"])))
        .await
        .unwrap();
    assert_eq!(credentials(&wire), [("x-key", "fixture-Key")]);
    // The disabled alternative is never offered, and naming it asks for a usable one.
    let error = send(&src, "/mtls-or-key", None).await.unwrap_err();
    assert_eq!(offered(&error), [vec!["Key".to_owned()]]);
    let named = json!({"security": ["Mtls"]});
    let error = send(&src, "/mtls-or-key", Some(&named)).await.unwrap_err();
    assert_eq!(offered(&error), [vec!["Key".to_owned()]]);
    let message = challenge(&error)["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("a client certificate this implementation does not hold (OA31-098)"),
        "{message}"
    );
    // Nothing satisfied, the anonymous alternative is used.
    let wire = send(&src, "/mtls-or-anonymous", None).await.unwrap();
    assert!(credentials(&wire).is_empty());
    let result = sdk::pulled(&OpenApi::default(), &src.kind, &src.data).await;
    let report = sdk::result_json(&result)["report"].clone();
    let omitted = report["omitted"].as_array().unwrap();
    let entry = omitted
        .iter()
        .find(|e| e["details"]["target"] == "/paths/~1mtls/get")
        .unwrap();
    assert_eq!(entry["status"], "implementation-unsupported");
    assert_eq!(
        entry["reasonCode"],
        "openbindings.openapi.security-unimplemented"
    );
    for path in ["mtls-or-key", "mtls-or-anonymous"] {
        assert!(
            !omitted
                .iter()
                .any(|e| e["details"]["target"] == format!("/paths/~1{path}/get")),
            "{path}"
        );
    }
    assert_eq!(
        send(&src, "/mtls", Some(&context(&["Key"])))
            .await
            .unwrap_err()
            .code(),
        "ERR_REFUSED"
    );
}

#[tokio::test]
async fn a_security_scheme_typed_like_the_clients_http_label_is_not_an_http_scheme() {
    // The client labels an `http` scheme it does not implement `http:<scheme>`, and passes any
    // other `type` it does not know through as written. A scheme whose `type` is the string
    // `http:digest` is no `http` scheme at all, so OA31-098's exclusion does not apply to it:
    // it is malformed, as any `type` the edition does not define (OA31-023).
    for (kind, version) in KINDS {
        let mut document = document(version);
        document["components"]["securitySchemes"]["Odd"] = json!({"type": "http:digest"});
        document["paths"].as_object_mut().unwrap().insert(
            "/odd".into(),
            json!({"get": {"security": [{"Odd": []}], "responses": {"204": {"description": "empty"}}}}),
        );
        let src = source(kind, &document, None);
        let result = sdk::pulled(&OpenApi::default(), &src.kind, &src.data).await;
        let report = sdk::result_json(&result)["report"].clone();
        let entry = report["omitted"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["details"]["target"] == "/paths/~1odd/get")
            .cloned()
            .unwrap();
        assert_eq!(entry["status"], "excluded", "{version}");
        assert_eq!(
            entry["reasonCode"], "openbindings.openapi.security-alternative-unusable",
            "{version}"
        );
        let said = r#""Odd" has no valid "type" (OA31-023)"#;
        assert!(
            entry["message"].as_str().unwrap().contains(said),
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_target_oa31_098_leaves_no_usable_alternative_is_excluded_naming_each_defect() {
    // OA31-098 makes an alternative unusable when two of its credentials go in one header, a
    // header API key names a field an API key cannot use (OA31-108), or a credential shares a
    // declared parameter's name. A target with no usable alternative is left out by that
    // rule, so a pull reports it excluded under it, naming each alternative's schemes and
    // the field at fault, in document order; a call refuses.
    for (kind, version) in KINDS {
        let mut document = document(version);
        let schemes = &mut document["components"]["securitySchemes"];
        schemes["Login"] = json!({"type": "http", "scheme": "basic"});
        schemes["HostKey"] = json!({"type": "apiKey", "in": "header", "name": "Host"});
        schemes["Digest"] = json!({"type": "http", "scheme": "digest"});
        let paths = document["paths"].as_object_mut().unwrap();
        let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
        paths.insert("/two".into(), get(json!([{"Login": [], "Token": []}])));
        paths.insert("/host".into(), get(json!([{"HostKey": []}])));
        let mut collide = get(json!([{"Key": []}, {"Digest": []}]));
        collide["get"]["parameters"] =
            json!([{"name": "X-KEY", "in": "header", "schema": {"type": "string"}}]);
        paths.insert("/collide".into(), collide);
        let mut query = get(json!([{"QueryKey": []}]));
        query["get"]["parameters"] =
            json!([{"name":"apikey","in":"query","schema":{"type":"string"}}]);
        paths.insert("/query".into(), query);
        document["components"]["securitySchemes"]["QueryKey"] =
            json!({"type":"apiKey","in":"query","name":"apikey"});
        let src = source(kind, &document, None);
        let result = sdk::pulled(&OpenApi::default(), &src.kind, &src.data).await;
        let report = sdk::result_json(&result)["report"].clone();
        let omitted = report["omitted"].as_array().unwrap();
        let base = "No security alternative can be used:";
        let query = send(&src, "/query", Some(&context(&["QueryKey"])))
            .await
            .unwrap();
        assert_eq!(
            query.target,
            format!("{ORIGIN}/query?apikey=fixture-QueryKey")
        );
        let header = send(&src, "/collide", Some(&context(&["Key"])))
            .await
            .unwrap();
        assert_eq!(header.header("x-key"), Some("fixture-Key"));
        assert_eq!(omitted.len(), 2);
        for (path, said) in [
            (
                "two",
                r#""Login" and "Token": two of its credentials go in the header "authorization" (OA31-098)."#,
            ),
            (
                "host",
                r#"the API key "HostKey" goes in the header "Host", which an API key cannot use (OA31-104, OA31-108, OA31-114)."#,
            ),
        ] {
            let entry = omitted
                .iter()
                .find(|e| e["details"]["target"] == format!("/paths/~1{path}/get"))
                .unwrap_or_else(|| panic!("{version} {path}: {omitted:?}"));
            assert_eq!(entry["status"], "excluded", "{version} {path}");
            assert_eq!(
                entry["reasonCode"], "openbindings.openapi.security-alternative-unusable",
                "{version} {path}"
            );
            assert_eq!(entry["rule"], "OA31-098", "{version} {path}");
            let pointer = match path {
                "two" => "/paths/~1two/get/security/0",
                "host" => "/components/securitySchemes/HostKey",
                "query" => "/paths/~1query/get/parameters/0",
                "collide" => "/paths/~1collide/get/parameters/0",
                _ => unreachable!(),
            };
            assert_eq!(entry["details"]["remedy"]["target"], pointer);
            assert_eq!(
                entry["message"],
                format!("{base} {said} Correct the description at \"{pointer}\"."),
                "{version} {path}"
            );
            assert_eq!(
                send(&src, &format!("/{path}"), Some(&context(&["Token", "Key"])))
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {path}"
            );
        }
    }
}

#[tokio::test]
async fn a_name_no_scheme_answers_to_disables_only_its_alternative() {
    // OA31-098: an alternative naming a scheme the entry document does not declare
    // (OA31-022) is unusable, and the defect stays with it (OA31-023): the target and its
    // other alternatives stay usable. Such an alternative is never the anonymous one, even
    // when it names nothing else. With none usable, a kind rule leaves the target out.
    for (kind, version) in KINDS {
        let mut document = document(version);
        let paths = document["paths"].as_object_mut().unwrap();
        let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
        paths.insert(
            "/missing-or-key".into(),
            get(json!([{"Missing": []}, {"Key": []}])),
        );
        paths.insert(
            "/missing-or-anonymous".into(),
            get(json!([{"Missing": []}, {}])),
        );
        paths.insert("/missing".into(), get(json!([{"Missing": [], "Key": []}])));
        let src = source(kind, &document, None);
        let wire = send(&src, "/missing-or-key", Some(&context(&["Key"])))
            .await
            .unwrap();
        assert_eq!(credentials(&wire), [("x-key", "fixture-Key")], "{version}");
        // Never offered, and naming it asks for a usable one.
        let error = send(&src, "/missing-or-key", None).await.unwrap_err();
        assert_eq!(offered(&error), [vec!["Key".to_owned()]], "{version}");
        let named = json!({"security": ["Missing"]});
        let error = send(&src, "/missing-or-key", Some(&named))
            .await
            .unwrap_err();
        assert_eq!(offered(&error), [vec!["Key".to_owned()]], "{version}");
        // The anonymous alternative is the declared `{}`, not the one naming `Missing`.
        let wire = send(&src, "/missing-or-anonymous", None).await.unwrap();
        assert!(credentials(&wire).is_empty(), "{version}");
        let result = sdk::pulled(&OpenApi::default(), &src.kind, &src.data).await;
        let report = sdk::result_json(&result)["report"].clone();
        let omitted = report["omitted"].as_array().unwrap();
        for path in ["missing-or-key", "missing-or-anonymous"] {
            assert!(
                !omitted
                    .iter()
                    .any(|e| e["details"]["target"] == format!("/paths/~1{path}/get")),
                "{version} {path}: {omitted:?}"
            );
        }
        let entry = omitted
            .iter()
            .find(|e| e["details"]["target"] == "/paths/~1missing/get")
            .unwrap();
        assert_eq!(entry["status"], "excluded", "{version}");
        assert_eq!(entry["rule"], "OA31-098", "{version}");
        assert_eq!(
            entry["message"],
            r#"No security alternative can be used: "Key" and "Missing": "Missing" names no security scheme the document declares (OA31-022). Correct the description at "/paths/~1missing/get/security/0/Missing"."#,
            "{version}"
        );
        assert_eq!(
            send(&src, "/missing", Some(&context(&["Key"])))
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED",
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_credential_prompt_includes_the_scheme_description() {
    let mut doc = document("3.1.2");
    doc["components"]["securitySchemes"]["Token"]["description"] =
        json!("Use the service account token.");
    let src = source(KIND_31, &doc, None);
    let error = send(&src, "/either", None).await.unwrap_err();
    let prompt = challenge(&error);
    assert!(alternatives(&prompt).iter().any(|a| a["properties"]["credentials"]["properties"][ORIGIN]["properties"]["Key"]["description"] == r#"An API key, sent in the header "X-Key"."#));
    let value = prompt.to_string();
    assert!(
        value.contains(
            r"A bearer token, sent in the Authorization header.\n\nUse the service account token."
        ),
        "{value}"
    );
}

#[tokio::test]
async fn relative_credential_endpoints_follow_each_calls_server_election() {
    use sdk::TestCall;
    const LOCATION: &str = "https://docs.example.test/spec/openapi.json";
    const TEMPLATE: &str = "https://{region}.example.test/{version}/";
    for (kind, version) in KINDS {
        let mut doc = document(version);
        doc["components"]["securitySchemes"]["OAuth"] = json!({"type":"oauth2","flows":{"authorizationCode":{
            "authorizationUrl":"authorize","tokenUrl":"tokens/access","refreshUrl":"tokens/refresh","scopes":{}}}});
        doc["components"]["securitySchemes"]["Metadata"] =
            json!({"type":"openIdConnect","openIdConnectUrl":"discovery"});
        doc["paths"]["/one"]["get"]["security"] = json!([{"OAuth":[]},{"Metadata":[]}]);
        doc["servers"] = json!([
            {"url": TEMPLATE, "variables":{"region":{"default":"us"},"version":{"default":"v1"}}},
            {"url": "../api/"}
        ]);
        let src = Source {
            kind: kind.to_owned(),
            data: json!({"location":LOCATION}).to_string(),
        };
        let mut options = Options::default();
        options
            .location_documents
            .insert(LOCATION.into(), doc.to_string().into_bytes().into());
        let seen = Seen::default();
        let provider = OpenApi::new(options)
            .unwrap()
            .with_transport(host(seen.clone()));
        for (server, origin, base) in [
            (
                json!({"url": TEMPLATE, "variables":{"region":"eu","version":"v2"}}),
                "https://eu.example.test",
                "https://eu.example.test/v2/",
            ),
            (
                json!({"baseUrl":"https://override.example.test/calls/v3/"}),
                "https://override.example.test",
                "https://override.example.test/calls/v3/",
            ),
            (
                json!({"url":"../api/"}),
                "https://docs.example.test",
                "https://docs.example.test/api/",
            ),
        ] {
            let mut context = json!({"server":server});
            let error = call(&provider, &src, "/one", "get", &["{}"], Some(&context))
                .await
                .unwrap_err();
            let prompt = challenge(&error);
            let branches = alternatives(&prompt);
            let details = |i: usize, scheme: &str| {
                &branches[i]["properties"]["credentials"]["properties"][origin]["properties"]
                    [scheme]["oauth2"]
            };
            assert_eq!(
                details(0, "OAuth"),
                &json!({
                    "authorizationUrl":format!("{base}authorize"), "tokenUrl":format!("{base}tokens/access"),
                    "refreshUrl":format!("{base}tokens/refresh")
                }),
                "{prompt}"
            );
            assert_eq!(
                details(1, "Metadata"),
                &json!({"metadataUrl":format!("{base}discovery")})
            );
            context["credentials"] = keyed(origin, &["OAuth"])["credentials"].clone();
            context["security"] = json!(["OAuth"]);
            call(&provider, &src, "/one", "get", &["{}"], Some(&context))
                .await
                .unwrap();
            let wire = seen.borrow_mut().pop().unwrap();
            assert_eq!(wire.target, format!("{base}one"));
            assert_eq!(wire.header("authorization"), Some("Bearer fixture-OAuth"));
        }

        doc["servers"] = json!([{"url":"../api/"}]);
        let src = source(kind, &doc, None);
        let prompt = challenge(&send(&src, "/one", None).await.unwrap_err());
        assert!(sdk::base_url_offered(&prompt));
        assert!(!prompt.to_string().contains("tokenUrl"));
        let mut options = Options::default();
        options.caller_base_url = false;
        let provider = OpenApi::new(options).unwrap();
        let request = sdk::request(
            kind,
            &src.data,
            &json!({"path":"/one","method":"get"}),
            None,
        );
        assert!(matches!(provider.call_result(&request, None).await,
            Ok(sdk::Call::Refused(ref why)) if why.code() == "server-needs-base-url"));
    }
}

/// A required parameter of an API key's own field says that the field needs a value. It chooses
/// no login and takes no credential of one that was not chosen, in each 3.x kind, for a header
/// and for a query key (OA31-098, OA31-100).
#[tokio::test]
async fn a_required_parameter_takes_only_the_chosen_logins_key() {
    for (kind, version) in [(KIND_32, "3.2.0"), KINDS[0], KINDS[1]] {
        for (location, field) in [("header", "X-Key"), ("query", "key")] {
            let mut document = document(version);
            document["components"]["securitySchemes"]["Key"] =
                json!({"type": "apiKey", "in": location, "name": field});
            document["components"]["securitySchemes"]["Alias"] =
                json!({"type": "apiKey", "in": location, "name": field});
            let get = |security: Value, required: bool| {
                json!({"get": {"security": security, "parameters": [{"name": field, "in": location,
                    "required": required, "schema": {"type": "string"}}],
                    "responses": {"204": {"description": "empty"}}}})
            };
            let several = json!([{"Key": []}, {"Second": []}, {}]);
            document["paths"]["/several"] = get(several.clone(), true);
            document["paths"]["/optional"] = get(several, false);
            document["paths"]["/together"] =
                get(json!([{"Key": [], "Second": []}, {"Token": []}]), true);
            document["paths"]["/alias"] = get(json!([{"Key": []}, {"Alias": []}]), true);
            document["paths"]["/sole"] = get(json!([{"Key": []}]), true);
            let src = source(kind, &document, None);
            let chosen = |choice: &[&str], held: &[&str]| {
                let mut context = context(held);
                context["security"] = json!(choice);
                context
            };
            // The value sent in the field, and how many requests there were.
            let run = async |path: &str, input: &str, context: Value| {
                let seen = Seen::default();
                let provider = OpenApi::default().with_transport(host(seen.clone()));
                let input = [input];
                let result = call(&provider, &src, path, "get", &input, Some(&context)).await;
                let seen = seen.borrow();
                let values: Vec<_> = (seen.iter())
                    .map(|wire| match location {
                        "header" => wire.header("x-key").map(str::to_owned),
                        _ => (wire.target.split_once("?key=")).map(|(_, value)| value.to_owned()),
                    })
                    .collect();
                (result.map(drop), values)
            };
            let case = format!("{version} {location}");
            let sent = |value: &str| vec![Some(value.to_owned())];

            // Another login, or none, chosen while the key is held: refused, nothing sent.
            for (path, choice) in [
                ("/several", &["Second"][..]),
                ("/several", &[]),
                ("/together", &["Token"]),
            ] {
                let given = chosen(choice, &["Key", "Second", "Token"]);
                let (result, values) = run(path, "{}", given.clone()).await;
                assert_eq!(
                    result.unwrap_err().code(),
                    "ERR_REFUSED",
                    "{case} {choice:?}"
                );
                assert!(values.is_empty(), "{case} {choice:?}");
                // Its own value is sent under the same choice.
                let own = json!({location: {field: "typed"}}).to_string();
                let (result, values) = run(path, &own, given).await;
                assert!(result.is_ok(), "{case} {choice:?}");
                assert_eq!(values, sent("typed"), "{case} {choice:?}");
            }
            // An optional parameter is left out.
            let given = chosen(&["Second"], &["Key", "Second"]);
            let (result, values) = run("/optional", "{}", given).await;
            assert!(result.is_ok() && values == [None], "{case}: {values:?}");

            // The chosen key fills the field once, alone or with the scheme required beside it.
            let given = chosen(&["Key"], &["Key", "Second"]);
            assert_eq!(
                run("/several", "{}", given).await.1,
                sent("fixture-Key"),
                "{case}"
            );
            let given = chosen(&["Key", "Second"], &["Key", "Second"]);
            assert_eq!(
                run("/together", "{}", given).await.1,
                sent("fixture-Key"),
                "{case}"
            );
            assert_eq!(
                run("/sole", "{}", context(&["Key"])).await.1,
                sent("fixture-Key"),
                "{case}"
            );

            // The same field under another name is another login.
            let (result, values) = run("/alias", "{}", chosen(&["Key"], &["Alias"])).await;
            assert_eq!(offered(&result.unwrap_err()), [["Key"]], "{case}");
            assert!(values.is_empty(), "{case}");
            for held in [&["Key"][..], &["Key", "Alias"]] {
                let (result, values) = run("/alias", "{}", context(held)).await;
                assert_eq!(
                    offered(&result.unwrap_err()),
                    [["Key"], ["Alias"]],
                    "{case} {held:?}"
                );
                assert!(values.is_empty(), "{case} {held:?}");
            }
            // Without a choice the parameter elects nothing, and only the login that gives it a
            // value is offered.
            for held in [&[][..], &["Second"], &["Key"]] {
                let (result, values) = run("/several", "{}", context(held)).await;
                assert_eq!(offered(&result.unwrap_err()), [["Key"]], "{case} {held:?}");
                assert!(values.is_empty(), "{case} {held:?}");
            }
        }
    }
}

/// A pull makes a required parameter that a login supplies optional, and says where a call must
/// give it after all: under an alternative that does not need the key.
#[tokio::test]
async fn a_pull_says_when_the_input_must_give_a_required_key_parameter() {
    const MUST: &str = "so a call under any other security alternative needs it in the input.";
    for (kind, version) in [(KIND_32, "3.2.0"), KINDS[0], KINDS[1]] {
        for (security, required, said) in [
            (json!([{"Key": []}, {"Token": []}]), true, true),
            (json!([{"Key": []}, {}]), true, true),
            (json!([{"Key": []}, {"Token": []}]), false, false),
            (json!([{"Key": []}]), true, false),
            (json!([{"Key": []}, {"Key": [], "Second": []}]), true, false),
        ] {
            let mut document = document(version);
            document["paths"] = json!({"/items": {"get": {"security": security,
                "parameters": [{"name": "X-Key", "in": "header", "required": required,
                    "schema": {"type": "string"}}],
                "responses": {"204": {"description": "empty"}}}}});
            let src = source(kind, &document, None);
            let result = sdk::pulled(&OpenApi::default(), &src.kind, &src.data).await;
            let report = sdk::result_json(&result)["report"].to_string();
            assert!(report.contains("because a credential of the chosen login can supply it"));
            assert_eq!(
                report.contains(MUST),
                said,
                "{version} {security} {required}"
            );
        }
    }
}

/// Passing over a login that leaves the required parameter empty elects no other. The one login
/// left is offered, with the reason that the others are not, and nothing is sent, whatever is
/// held (OA31-100). A `null` or an empty array is no value for a parameter with a `schema`, so it
/// changes nothing. It is one under `content`.
#[tokio::test]
async fn the_only_login_that_gives_the_value_is_offered_and_not_elected() {
    for (kind, version) in [(KIND_32, "3.2.0"), KINDS[0], KINDS[1]] {
        let mut document = document(version);
        document["components"]["securitySchemes"]["Key"] =
            json!({"type": "apiKey", "in": "query", "name": "k"});
        let get = |security: Value, declared: Value| {
            let mut parameter = json!({"name": "k", "in": "query", "required": true});
            for (name, value) in declared.as_object().unwrap() {
                parameter[name] = value.clone();
            }
            json!({"get": {"security": security, "parameters": [parameter],
                "responses": {"204": {"description": "empty"}}}})
        };
        let plain = json!({"schema": {"type": ["string", "null"]}});
        let plain = if kind == KIND_30 {
            json!({"schema": {}})
        } else {
            plain
        };
        document["paths"]["/logins"] = get(json!([{"Key": []}, {"Second": []}]), plain.clone());
        document["paths"]["/or-none"] = get(json!([{"Key": []}, {}]), plain.clone());
        let logins = json!([{"Key": []}, {"Second": []}, {}]);
        document["paths"]["/logins-or-none"] = get(logins, plain);
        let content = json!({"content": {"application/json": {"schema": {}}}});
        document["paths"]["/content"] = get(json!([{"Key": []}, {}]), content);
        let src = source(kind, &document, None);
        let run = async |path: &str, input: &str, held: &[&str]| {
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let given = context(held);
            let input = [input];
            let result = call(&provider, &src, path, "get", &input, Some(&given)).await;
            let targets: Vec<_> = seen.borrow().iter().map(|w| w.target.clone()).collect();
            (result.map(drop), targets)
        };
        for input in ["{}", r#"{"query":{"k":null}}"#, r#"{"query":{"k":[]}}"#] {
            for (path, held) in [
                ("/logins", &["Key"][..]),
                ("/logins", &[]),
                ("/logins", &["Second"]),
                ("/logins", &["Key", "Second"]),
                ("/or-none", &[]),
                ("/logins-or-none", &[]),
                ("/logins-or-none", &["Second"]),
            ] {
                let case = format!("{version} {path} {input} {held:?}");
                let (result, sent) = run(path, input, held).await;
                let error = result.expect_err(&case);
                assert_eq!(error.code(), "CONTEXT_REQUIRED", "{case}");
                assert_eq!(offered(&error), [["Key"]], "{case}");
                assert!(sent.is_empty(), "{case}: {sent:?}");
                let message = challenge(&error)["message"].as_str().unwrap().to_owned();
                assert!(
                    message.starts_with(
                        "The operation requires a value for \"k\". Give it in the input"
                    ),
                    "{case}: {message}"
                );
                // `Second` is satisfied. It only leaves the parameter without a value.
                assert!(!message.contains("satisfy no"), "{case}: {message}");
            }
            // Beside anonymous access alone, the one login is used when it is held.
            let (result, sent) = run("/or-none", input, &["Key"]).await;
            assert!(result.is_ok(), "{version} {input}");
            assert_eq!(sent, [format!("{ORIGIN}/or-none?k=fixture-Key")]);
        }
        // Under `content` the value `null` is written as JSON, and the login whose field it
        // fills is the one the request goes under (OA31-100).
        let (result, sent) = run("/content", r#"{"query":{"k":null}}"#, &[]).await;
        assert!(result.is_ok(), "{version}: {result:?}");
        assert_eq!(sent, [format!("{ORIGIN}/content?k=null")], "{version}");
    }
}

/// Deprecated logins are never elected without a choice, and those offered are the ones that give
/// the required parameter its value (OA32-023, OA31-130).
#[tokio::test]
async fn only_a_deprecated_login_that_gives_the_value_is_offered() {
    let mut document = document("3.2.0");
    let schemes = &mut document["components"]["securitySchemes"];
    schemes["old1"] = json!({"type": "apiKey", "in": "query", "name": "k", "deprecated": true});
    schemes["old2"] =
        json!({"type": "apiKey", "in": "header", "name": "X-Old", "deprecated": true});
    schemes["Digest"] = json!({"type": "http", "scheme": "digest"});
    let get = |security: Value| {
        json!({"get": {"security": security, "parameters": [{"name": "k", "in": "query",
            "required": true, "schema": {"type": "string"}}],
            "responses": {"204": {"description": "empty"}}}})
    };
    document["paths"]["/both"] = get(json!([{"old1": []}, {"old2": []}]));
    document["paths"]["/or-none"] = get(json!([{"old1": []}, {"old2": []}, {}]));
    document["paths"]["/none-left"] = get(json!([{"old1": [], "Digest": []}, {"old2": []}]));
    let src = source(KIND_32, &document, None);
    for held in [&[][..], &["old1"], &["old2"], &["old1", "old2"]] {
        for path in ["/both", "/or-none", "/none-left"] {
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let given = context(held);
            let result = call(&provider, &src, path, "get", &["{}"], Some(&given)).await;
            let error = result.unwrap_err();
            if path == "/none-left" {
                assert_eq!(error.code(), "ERR_REFUSED", "{held:?}");
            } else {
                assert_eq!(offered(&error), [["old1"]], "{path} {held:?}");
            }
            assert!(seen.borrow().is_empty(), "{path} {held:?}");
        }
    }
}
