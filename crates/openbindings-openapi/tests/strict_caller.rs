//! A strict caller supplies exactly what each challenge's schema asks and nothing else, as
//! the context interface tells it to. Each answer is the least object the schema and its
//! chosen branch accept, with fake secrets, and satisfies the challenge's whole schema. Every scenario
//! reaches the transport: each further challenge asks for the previous answer again, so no
//! strict caller loops.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{
    KIND_30, KIND_31, OpenApi, REQUEST_MEDIA_POINT_30, REQUEST_MEDIA_POINT_31, SECURITY_POINT_30,
    SECURITY_POINT_31, SERVER_POINT_30, SERVER_POINT_31,
};
use sdk::{alternatives, satisfies, value};
use serde_json_compat::{Map, Value, json};
use wire::{Seen, Source, Wire, call, challenge, host, source};

/// Each kind with its version and its server, media and security points.
const KINDS: [(&str, &str, [&str; 3]); 2] = [
    (
        KIND_31,
        "3.1.2",
        [SERVER_POINT_31, REQUEST_MEDIA_POINT_31, SECURITY_POINT_31],
    ),
    (
        KIND_30,
        "3.0.4",
        [SERVER_POINT_30, REQUEST_MEDIA_POINT_30, SECURITY_POINT_30],
    ),
];
const ONE: &str = "https://one.example.test";
const TWO: &str = "https://two.example.test";
const TEMPLATED: &str = "https://{region}.example.test";

/// Declared servers with these URLs; the templated one has a `region` variable.
fn servers(urls: &[&str]) -> Vec<Value> {
    urls.iter()
        .map(|url| match *url {
            TEMPLATED => json!({"url": url, "variables": {"region": {"default": "one", "enum": ["one", "two"]}}}),
            _ => json!({"url": url}),
        })
        .collect()
}
fn document(version: &str, urls: &[&str]) -> Value {
    let secured = |security: Value| json!({"security": security, "responses": {"204": {"description": "empty"}}});
    let mut post = secured(json!([{"Token": []}]));
    post["requestBody"] = json!({"content": {
        "application/vnd.first+json": {},
        "application/vnd.second+json": {}
    }});
    json!({
        "openapi": version,
        "info": {"title": "Strict caller", "version": "1"},
        "servers": servers(urls),
        "components": {"securitySchemes": {
            "Token": {"type": "http", "scheme": "bearer"},
            "Key": {"type": "apiKey", "in": "header", "name": "X-Key"},
            "Second": {"type": "apiKey", "in": "header", "name": "X-Second"}
        }},
        "paths": {
            "/one": {"get": secured(json!([{"Token": []}]))},
            "/either": {"get": secured(json!([{"Token": []}, {"Key": []}]))},
            "/either-or-anonymous": {"get": secured(json!([{"Token": []}, {"Key": []}, {}]))},
            "/pair-or-key": {"get": secured(json!([{"Key": [], "Second": []}, {"Key": []}]))},
            "/items": {"post": post}
        }
    })
}

/// The least object `schema` accepts: constants as given, the first of an enumeration,
/// an exact scheme set as listed, a grant as its example, a fake secret named by its
/// member, and an object of its required members alone.
fn least(schema: &Value, name: &str) -> Value {
    if let Some(constant) = schema.get("const") {
        return constant.clone();
    }
    if let Some(choices) = schema.get("enum") {
        return choices[0].clone();
    }
    match schema["type"].as_str() {
        Some("object") => {
            let mut object = Map::new();
            for member in schema["required"].as_array().into_iter().flatten() {
                let member = member.as_str().unwrap();
                object.insert(
                    member.to_owned(),
                    least(&schema["properties"][member], member),
                );
            }
            Value::Object(object)
        }
        Some("string") => {
            assert_eq!(schema["writeOnly"], true, "only secrets are free strings");
            json!(format!("fixture-{name}"))
        }
        Some("array") => match schema["items"].get("enum") {
            Some(names) => names.clone(),
            None => schema["examples"][0].clone(),
        },
        _ => panic!("no least value for {schema}"),
    }
}

/// The least answer to branch `pick` of a challenge, or to its only alternative: what the
/// schema requires beside its `oneOf`, with what the branch requires.
fn answer(challenge: &Value, pick: usize) -> Value {
    let schema = &challenge["schema"];
    let Some(branches) = schema["oneOf"].as_array() else {
        return least(schema, "");
    };
    let mut answer = match schema.get("type") {
        Some(_) => least(schema, ""),
        None => json!({}),
    };
    merge(
        &mut answer,
        least(&branches[pick.min(branches.len() - 1)], ""),
    );
    answer
}
fn merge(into: &mut Value, from: Value) {
    match (into, from) {
        (Value::Object(into), Value::Object(from)) => {
            for (name, value) in from {
                match into.get_mut(&name) {
                    Some(existing) => merge(existing, value),
                    None => {
                        into.insert(name, value);
                    }
                }
            }
        }
        (into, from) => *into = from,
    }
}

/// Whether every member `earlier` holds, at any depth, `later` holds with the same value.
fn contains(later: &Value, earlier: &Value) -> bool {
    match (later, earlier) {
        (Value::Object(later), Value::Object(earlier)) => earlier
            .iter()
            .all(|(name, value)| later.get(name).is_some_and(|l| contains(l, value))),
        _ => later == earlier,
    }
}

/// Call `path` from `start`, answering each challenge strictly with branch `pick` (or the
/// only one), until the request reaches the transport. Returns what reached the wire and
/// the challenges answered on the way.
async fn strictly(
    src: &Source,
    path: &str,
    method: &str,
    input: &str,
    start: Option<Value>,
    pick: usize,
) -> (Wire, Vec<Value>) {
    let mut context = start;
    let mut answered: Vec<Value> = Vec::new();
    let mut previous: Option<Value> = None;
    for _ in 0..5 {
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        match call(&provider, src, path, method, &[input], context.as_ref()).await {
            Ok(()) => return (seen.borrow()[0].clone(), answered),
            Err(error) => {
                assert!(seen.borrow().is_empty(), "a challenge precedes the host");
                let challenge = challenge(&error);
                assert!(
                    !answered.contains(&challenge),
                    "{path}: a challenge repeats"
                );
                let answer = answer(&challenge, pick);
                assert!(
                    satisfies(&value(&challenge["schema"]), &answer.to_string()),
                    "{path}: {answer} does not satisfy {challenge}"
                );
                if let Some(previous) = &previous {
                    assert!(
                        contains(&answer, previous),
                        "{path}: {answer} drops part of the previous answer {previous}"
                    );
                }
                answered.push(challenge);
                previous = Some(answer.clone());
                context = Some(answer);
            }
        }
    }
    panic!("{path}: no request after five strict answers")
}

#[tokio::test]
async fn one_server_and_a_bearer_scheme() {
    for (kind, version, _) in KINDS {
        let src = source(kind, &document(version, &[ONE]), None);
        // From nothing, and from a credential with no grant, one answer is enough.
        for start in [
            None,
            Some(json!({"credentials": {"Token": "fixture-Token"}})),
        ] {
            let (wire, answered) = strictly(&src, "/one", "get", "{}", start, 0).await;
            assert_eq!(answered.len(), 1, "{version}");
            assert_eq!(wire.header("authorization"), Some("Bearer fixture-Token"));
        }
    }
}

#[tokio::test]
async fn two_servers_and_a_bearer_scheme() {
    for (kind, version, [server, _, security]) in KINDS {
        let src = source(kind, &document(version, &[ONE, TWO]), None);
        // Credentials and their grant first: the server is chosen, then the security
        // challenge asks for that choice again with everything the alternative needs.
        let start = json!({
            "credentials": {"Token": "fixture-Token"},
            "configuration": {security: {"origins": {"Token": [ONE]}}}
        });
        let (wire, answered) = strictly(&src, "/one", "get", "{}", Some(start), 0).await;
        assert_eq!(answered.len(), 2, "{version}");
        let second = &answered[1]["schema"]["properties"]["configuration"];
        assert_eq!(second["properties"][server], json!({"const": {"url": ONE}}));
        assert!(wire.target.starts_with(ONE), "{}", wire.target);
        assert_eq!(wire.header("authorization"), Some("Bearer fixture-Token"));
    }
}

#[tokio::test]
async fn two_servers_request_media_and_a_bearer_scheme() {
    for (kind, version, [server, media, security]) in KINDS {
        let src = source(kind, &document(version, &[ONE, TWO]), None);
        let input = r#"{"body":{"name":"fixture"}}"#;
        let (wire, answered) = strictly(&src, "/items", "post", input, None, 0).await;
        // The challenges keep their order, each asking again for what came before.
        let points: Vec<Vec<String>> = answered
            .iter()
            .map(|c| {
                c["schema"]["properties"]["configuration"]["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| p.as_str().unwrap().to_owned())
                    .collect()
            })
            .collect();
        assert_eq!(
            points,
            [
                vec![server],
                vec![server, media],
                vec![server, media, security]
            ],
            "{version}"
        );
        assert_eq!(
            wire.header("content-type"),
            Some("application/vnd.first+json")
        );
        assert_eq!(wire.header("authorization"), Some("Bearer fixture-Token"));
    }
}

#[tokio::test]
async fn overlapping_alternatives_take_exactly_one_answer_each() {
    for (kind, version, _) in KINDS {
        let src = source(kind, &document(version, &[ONE]), None);
        let both = json!({"credentials": {"Key": "fixture-Key", "Second": "fixture-Second"}});
        // Nothing supplied, then credentials satisfying both: either way an exact answer to
        // one branch satisfies the challenge, so it satisfies no other branch.
        for start in [None, Some(both)] {
            for (pick, expected) in [
                (0, (Some("fixture-Key"), None)),
                (1, (Some("fixture-Key"), Some("fixture-Second"))),
            ] {
                let (wire, answered) =
                    strictly(&src, "/pair-or-key", "get", "{}", start.clone(), pick).await;
                assert_eq!(answered.len(), 1, "{version}");
                let titles: Vec<_> = alternatives(&answered[0])
                    .iter()
                    .map(|a| a["title"].clone())
                    .collect();
                assert_eq!(titles, [json!("Key"), json!("Key and Second")]);
                assert_eq!(
                    (wire.header("x-key"), wire.header("x-second")),
                    expected,
                    "{version} {pick}"
                );
            }
        }
    }
}

#[tokio::test]
async fn no_credentials_chosen_while_two_alternatives_are_satisfied() {
    for (kind, version, _) in KINDS {
        let src = source(kind, &document(version, &[ONE]), None);
        let both = json!({"credentials": {"Token": "fixture-Token", "Key": "fixture-Key"}});
        let (wire, answered) =
            strictly(&src, "/either-or-anonymous", "get", "{}", Some(both), 0).await;
        assert_eq!(answered.len(), 1, "{version}");
        let titles: Vec<_> = alternatives(&answered[0])
            .iter()
            .map(|a| a["title"].clone())
            .collect();
        assert_eq!(
            titles,
            [json!("No credentials"), json!("Key"), json!("Token")]
        );
        assert_eq!(
            (wire.header("authorization"), wire.header("x-key")),
            (None, None),
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_start_from_origin_grants_alone() {
    for (kind, version, [_, _, security]) in KINDS {
        let src = source(kind, &document(version, &[ONE]), None);
        let granted = json!({"configuration": {security: {"origins": {"Key": [ONE]}}}});
        let (wire, answered) = strictly(&src, "/either", "get", "{}", Some(granted), 0).await;
        assert_eq!(answered.len(), 1, "{version}");
        assert_eq!(
            (wire.header("authorization"), wire.header("x-key")),
            (None, Some("fixture-Key")),
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_start_from_a_scheme_choice_alone() {
    for (kind, version, [_, _, security]) in KINDS {
        let src = source(kind, &document(version, &[ONE]), None);
        let chosen = json!({"configuration": {security: {"schemes": ["Key"]}}});
        let (wire, answered) = strictly(&src, "/either", "get", "{}", Some(chosen), 0).await;
        // The choice holds: one alternative is asked for, and only its credential is sent.
        assert_eq!(answered.len(), 1, "{version}");
        assert_eq!(alternatives(&answered[0]).len(), 1);
        assert_eq!(
            (wire.header("authorization"), wire.header("x-key")),
            (None, Some("fixture-Key")),
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_templated_server_with_supplied_variables() {
    for (kind, version, [server, _, security]) in KINDS {
        // One templated server: the supplied variables are asked for again, and the grant
        // example is the origin they resolve to.
        let src = source(kind, &document(version, &[TEMPLATED]), None);
        let start = json!({"configuration": {server: {"variables": {"region": "two"}}}});
        let (wire, answered) = strictly(&src, "/one", "get", "{}", Some(start), 0).await;
        assert_eq!(answered.len(), 1, "{version}");
        let configuration = &answered[0]["schema"]["properties"]["configuration"];
        assert_eq!(
            configuration["properties"][server],
            json!({"const": {"variables": {"region": "two"}}})
        );
        assert_eq!(
            configuration["properties"][security]["properties"]["origins"]["properties"]["Token"]["examples"],
            json!([["https://two.example.test:443"]])
        );
        assert!(wire.target.starts_with(TWO), "{}", wire.target);
        assert_eq!(wire.header("authorization"), Some("Bearer fixture-Token"));
        // Two servers and two alternatives: the chosen server, variables included, is
        // required once beside the branches, and every answer keeps it.
        let src = source(kind, &document(version, &[TEMPLATED, ONE]), None);
        let start =
            json!({"configuration": {server: {"url": TEMPLATED, "variables": {"region": "two"}}}});
        for (pick, expected) in [
            (0, (None, Some("fixture-Key"))),
            (1, (Some("Bearer fixture-Token"), None)),
        ] {
            let (wire, answered) =
                strictly(&src, "/either", "get", "{}", Some(start.clone()), pick).await;
            assert_eq!(answered.len(), 1, "{version}");
            let schema = &answered[0]["schema"];
            assert_eq!(
                schema["properties"]["configuration"]["properties"][server],
                json!({"const": {"url": TEMPLATED, "variables": {"region": "two"}}})
            );
            for branch in schema["oneOf"].as_array().unwrap() {
                assert!(
                    branch["properties"]["configuration"]["properties"]
                        .get(server)
                        .is_none()
                );
            }
            assert!(wire.target.starts_with(TWO), "{}", wire.target);
            assert_eq!(
                (wire.header("authorization"), wire.header("x-key")),
                expected,
                "{version} {pick}"
            );
        }
    }
}

#[tokio::test]
async fn a_large_server_choice_is_required_once() {
    for (kind, version, [server, _, _]) in KINDS {
        let mut document = document(version, &[]);
        document["servers"] = json!([{
            "url": "https://one.example.test/{prefix}",
            "variables": {"prefix": {"default": "v1"}}
        }]);
        let src = source(kind, &document, None);
        let prefix = "p".repeat(40 << 10);
        let start = json!({"configuration": {server: {"variables": {"prefix": prefix}}}});
        // Two alternatives each need everything, but the supplied server choice is required
        // once beside them, so the challenge stays inside the SDK's default 64 KiB terminal
        // error limit instead of failing the call.
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let error = call(&provider, &src, "/either", "get", &["{}"], Some(&start))
            .await
            .unwrap_err();
        let challenge = challenge(&error);
        assert_eq!(alternatives(&challenge).len(), 2, "{version}");
        let text = challenge.to_string();
        assert_eq!(text.matches(&prefix).count(), 1);
        assert!(text.len() < 64 << 10, "{}", text.len());
        assert!(seen.borrow().is_empty());
    }
}
