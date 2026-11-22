//! Security selection: a supplied `schemes` choice wins. Otherwise, of the alternatives
//! whose every scheme has a credential in context, a single one that needs credentials is
//! used; with none, the anonymous alternative; with several, the caller chooses. When
//! nothing is satisfied and nothing is anonymous, the missing credentials are challenged.
//! A scheme's credential is read at context `credentials[<scheme name>]`; no other
//! context member supplies one.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_30, KIND_31, OpenApi, SECURITY_POINT_30, SECURITY_POINT_31};
use sdk::{alternatives, at_point, grants, selected};
use serde_json_compat::{Value, json};
use wire::{Seen, Source, Wire, call, challenge, host, source};

const KINDS: [(&str, &str, &str); 2] = [
    (KIND_31, "3.1.2", SECURITY_POINT_31),
    (KIND_30, "3.0.4", SECURITY_POINT_30),
];
const ORIGIN: &str = "https://secure.example.test";

fn document(version: &str) -> Value {
    let get = |security: Value| json!({"get": {"security": security, "responses": {"204": {"description": "empty"}}}});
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
            "/pair-or-key": get(json!([{"Key": [], "Second": []}, {"Key": []}])),
            "/repeated": get(json!([{"Token": []}, {"Token": []}])),
            "/public": get(json!([]))
        }
    })
}
/// Credentials for the named schemes, each granted to the destination's origin.
fn context(point: &str, names: &[&str]) -> Value {
    let mut context = json!({"credentials": {}, "configuration": {point: {"origins": {}}}});
    for name in names {
        context["credentials"][*name] = json!(format!("fixture-{name}"));
        context["configuration"][point]["origins"][*name] = json!([ORIGIN]);
    }
    context
}
async fn send(
    src: &Source,
    path: &str,
    context: Option<&Value>,
) -> Result<Wire, openbindings_invocation::InvocationError> {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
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

#[tokio::test]
async fn a_supplied_scheme_choice_wins() {
    for (kind, version, point) in KINDS {
        let src = source(kind, &document(version), None);
        let mut both = context(point, &["Token", "Key"]);
        both["configuration"][point]["schemes"] = json!(["Key"]);
        assert_eq!(
            credentials(&send(&src, "/either", Some(&both)).await.unwrap()),
            [("x-key", "fixture-Key")]
        );
        // `[]` selects the anonymous alternative even when credentials would satisfy another.
        both["configuration"][point]["schemes"] = json!([]);
        assert!(
            credentials(
                &send(&src, "/either-or-anonymous", Some(&both))
                    .await
                    .unwrap()
            )
            .is_empty()
        );
        for schemes in [
            json!([]),
            json!(["Nope"]),
            json!(["Token", "Key"]),
            json!("Key"),
        ] {
            both["configuration"][point]["schemes"] = schemes.clone();
            assert_eq!(
                send(&src, "/either", Some(&both)).await.unwrap_err().code(),
                "ERR_REFUSED",
                "{version} {schemes}"
            );
        }
    }
}

#[tokio::test]
async fn the_one_alternative_the_credentials_satisfy_is_used() {
    for (kind, version, point) in KINDS {
        let src = source(kind, &document(version), None);
        for (path, names, expected) in [
            (
                "/either",
                vec!["Token"],
                vec![("authorization", "Bearer fixture-Token")],
            ),
            ("/either", vec!["Key"], vec![("x-key", "fixture-Key")]),
            // A satisfied alternative that needs credentials wins over the anonymous one.
            (
                "/either-or-anonymous",
                vec!["Token"],
                vec![("authorization", "Bearer fixture-Token")],
            ),
            (
                "/anonymous-first",
                vec!["Key"],
                vec![("x-key", "fixture-Key")],
            ),
            // A credential for one scheme of a pair satisfies only the single-key alternative.
            ("/pair-or-key", vec!["Key"], vec![("x-key", "fixture-Key")]),
            // Equivalent alternatives are one choice.
            (
                "/repeated",
                vec!["Token"],
                vec![("authorization", "Bearer fixture-Token")],
            ),
        ] {
            let context = context(point, &names);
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
            let mut context = context(point, &[]);
            context[convenience] = value;
            context["configuration"][point]["origins"] =
                json!({"Token": [ORIGIN], "Key": [ORIGIN]});
            let error = send(&src, "/either", Some(&context)).await.unwrap_err();
            let offered: Vec<_> = alternatives(&challenge(&error))
                .iter()
                .map(sdk::credentials)
                .collect();
            assert_eq!(offered, [["Key"], ["Token"]], "{version} {convenience}");
        }
    }
}

#[tokio::test]
async fn without_satisfied_credentials_the_anonymous_alternative_is_used() {
    for (kind, version, point) in KINDS {
        let src = source(kind, &document(version), None);
        for path in ["/either-or-anonymous", "/anonymous-first"] {
            for context in [None, Some(json!({})), Some(context(point, &[]))] {
                let wire = send(&src, path, context.as_ref()).await.unwrap();
                assert!(
                    credentials(&wire).is_empty(),
                    "{version} {path} {context:?}"
                );
            }
        }
        // A credential for a scheme no alternative fully uses satisfies nothing.
        let wire = send(
            &src,
            "/either-or-anonymous",
            Some(&context(point, &["Second"])),
        )
        .await
        .unwrap();
        assert!(credentials(&wire).is_empty());
    }
}

#[tokio::test]
async fn credentials_satisfying_several_alternatives_leave_the_choice_to_the_caller() {
    for (kind, version, point) in KINDS {
        let src = source(kind, &document(version), None);
        for (path, choices) in [
            ("/either", json!([["Key"], ["Token"]])),
            ("/either-or-anonymous", json!([[], ["Key"], ["Token"]])),
            ("/pair-or-key", json!([["Key"], ["Key", "Second"]])),
        ] {
            let names = if path == "/pair-or-key" {
                vec!["Key", "Second"]
            } else {
                vec!["Token", "Key"]
            };
            let error = send(&src, path, Some(&context(point, &names)))
                .await
                .unwrap_err();
            let offered: Vec<Value> = alternatives(&challenge(&error))
                .iter()
                .map(|alternative| {
                    // Each alternative asks for everything the next attempt needs to use
                    // it: its exact scheme set, every credential it names and a grant for
                    // each. The anonymous alternative needs its empty set alone.
                    let names = selected(alternative, point);
                    assert_eq!(sdk::credentials(alternative), names);
                    assert_eq!(grants(alternative, point), names);
                    let (required, at) = if names.is_empty() {
                        (json!(["configuration"]), json!(["schemes"]))
                    } else {
                        (
                            json!(["credentials", "configuration"]),
                            json!(["schemes", "origins"]),
                        )
                    };
                    assert_eq!(alternative["required"], required);
                    assert_eq!(at_point(alternative, point)["required"], at);
                    json!(names)
                })
                .collect();
            assert_eq!(Value::Array(offered), choices, "{version} {path}");
            // Choosing one resolves it.
            let mut chosen = context(point, &names);
            chosen["configuration"][point]["schemes"] =
                choices[choices.as_array().unwrap().len() - 1].clone();
            assert!(
                send(&src, path, Some(&chosen)).await.is_ok(),
                "{version} {path}"
            );
        }
    }
}

#[tokio::test]
async fn with_nothing_satisfied_or_anonymous_the_missing_credentials_are_challenged() {
    for (kind, version, point) in KINDS {
        let src = source(kind, &document(version), None);
        // One alternative: its credential, a secret, and its grant.
        let error = send(&src, "/one", None).await.unwrap_err();
        let offered = alternatives(&challenge(&error));
        assert_eq!(offered.len(), 1);
        assert_eq!(sdk::credentials(&offered[0]), ["Token"]);
        assert_eq!(grants(&offered[0], point), ["Token"]);
        let token = &offered[0]["properties"]["credentials"]["properties"]["Token"];
        assert_eq!(token["type"], "string");
        assert_eq!(token["writeOnly"], true);
        assert!(
            token["description"]
                .as_str()
                .unwrap()
                .contains("bearer token")
        );
        // Several alternatives: any one of them would do.
        for context in [None, Some(context(point, &["Second"]))] {
            let error = send(&src, "/either", context.as_ref()).await.unwrap_err();
            let challenge = challenge(&error);
            let offered = alternatives(&challenge);
            assert_eq!(challenge["schema"]["oneOf"].as_array().unwrap().len(), 2);
            let asked: Vec<_> = offered
                .iter()
                .map(|a| (a["title"].clone(), sdk::credentials(a), grants(a, point)))
                .collect();
            assert_eq!(
                asked,
                [
                    (json!("Key"), vec!["Key".to_owned()], vec!["Key".to_owned()]),
                    (
                        json!("Token"),
                        vec!["Token".to_owned()],
                        vec!["Token".to_owned()]
                    )
                ]
            );
            let key = &offered[0]["properties"]["credentials"]["properties"]["Key"];
            assert!(key["description"].as_str().unwrap().contains("API key"));
            // The destination's origin is the grant's example, never a granted value.
            assert_eq!(
                at_point(&offered[1], point)["properties"]["origins"]["properties"]["Token"]["examples"],
                json!([["https://secure.example.test:443"]])
            );
        }
        // The schema is the whole next context: a grant already supplied is asked for
        // again, beside the credential and the scheme set it goes with.
        let mut granted = context(point, &[]);
        granted["configuration"][point]["origins"] = json!({"Key": [ORIGIN]});
        let error = send(&src, "/either", Some(&granted)).await.unwrap_err();
        let offered = alternatives(&challenge(&error));
        assert_eq!(sdk::credentials(&offered[0]), ["Key"]);
        assert_eq!(grants(&offered[0], point), ["Key"]);
        assert_eq!(selected(&offered[0], point), ["Key"]);
        assert_eq!(
            offered[0]["required"],
            json!(["credentials", "configuration"])
        );
        // Supplying one alternative's credentials then selects it.
        assert_eq!(
            credentials(
                &send(&src, "/either", Some(&context(point, &["Key"])))
                    .await
                    .unwrap()
            ),
            [("x-key", "fixture-Key")]
        );
    }
}

#[tokio::test]
async fn origins_and_the_earlier_refusals_stay_in_force() {
    for (kind, version, point) in KINDS {
        let src = source(kind, &document(version), None);
        // The satisfied alternative still needs a grant for this destination. The
        // challenge asks for the whole next context of that alternative: its credential,
        // its scheme set and the grant.
        let mut ungranted = context(point, &["Token"]);
        ungranted["configuration"][point]
            .as_object_mut()
            .unwrap()
            .remove("origins");
        let error = send(&src, "/either", Some(&ungranted)).await.unwrap_err();
        let challenge = challenge(&error);
        assert!(challenge["schema"].get("oneOf").is_none());
        assert_eq!(
            challenge["schema"]["required"],
            json!(["credentials", "configuration"])
        );
        assert_eq!(sdk::credentials(&challenge["schema"]), ["Token"]);
        assert_eq!(
            at_point(&challenge["schema"], point),
            &json!({
                "type": "object",
                "properties": {
                    "schemes": {
                        "type": "array",
                        "uniqueItems": true,
                        "minItems": 1,
                        "maxItems": 1,
                        "items": {"enum": ["Token"]}
                    },
                    "origins": {
                        "type": "object",
                        "properties": {"Token": {
                            "type": "array",
                            "minItems": 1,
                            "items": {"type": "string"},
                            "description": "Origins approved to receive this credential, as scheme://host:port. The example is this request's destination; approving it is the caller's decision.",
                            "examples": [["https://secure.example.test:443"]]
                        }},
                        "required": ["Token"]
                    }
                },
                "required": ["schemes", "origins"]
            })
        );
        for (mutate, label) in [
            (
                Box::new(|c: &mut Value, point: &str| {
                    c["configuration"][point]["origins"]["Token"] =
                        json!(["https://elsewhere.test"]);
                }) as Box<dyn Fn(&mut Value, &str)>,
                "nonmatching grant",
            ),
            (
                Box::new(|c: &mut Value, _: &str| c["credentials"]["Token"] = json!(7)),
                "credential that is not a string",
            ),
            (
                Box::new(|c: &mut Value, point: &str| {
                    c["configuration"][point]["surprise"] = json!(true)
                }),
                "unknown security member",
            ),
            (
                Box::new(|c: &mut Value, _: &str| c["credentials"] = json!([])),
                "credentials that are not an object",
            ),
        ] {
            let mut context = context(point, &["Token"]);
            mutate(&mut context, point);
            assert_eq!(
                send(&src, "/either", Some(&context))
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {label}"
            );
        }
        // A member the kinds do not define changes nothing, even beside the credential.
        let mut unrelated = context(point, &["Token"]);
        unrelated["bearerToken"] = json!("conflicting");
        assert_eq!(
            credentials(&send(&src, "/either", Some(&unrelated)).await.unwrap()),
            [("authorization", "Bearer fixture-Token")]
        );
        // An unsecured operation ignores authentication context entirely.
        let wire = send(
            &src,
            "/public",
            Some(&json!({"credentials": [], "bearerToken": 7})),
        )
        .await
        .unwrap();
        assert!(credentials(&wire).is_empty());
    }
}
