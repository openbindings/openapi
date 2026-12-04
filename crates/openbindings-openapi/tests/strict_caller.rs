//! A strict caller supplies exactly what each challenge's schema asks and nothing else, as
//! the context interface tells it to. Each answer is the least object the schema and its
//! chosen branch accept, with fake secrets, and satisfies the challenge's whole schema. Every scenario
//! reaches the transport: each further challenge asks for the previous answer again, so no
//! strict caller loops.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_30, KIND_31, OpenApi};
use sdk::{alternatives, satisfies, value};
use serde_json_compat::{Map, Value, json};
use wire::{Seen, Source, Wire, call, call_bound, challenge, host, source};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];
const ONE: &str = "https://one.example.test";
const TWO: &str = "https://two.example.test";
const ELSEWHERE: &str = "https://elsewhere.example.test";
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
/// an exact scheme set as listed, a fake secret named by its member, an object of its
/// required members alone, and the least of a nested `oneOf`'s first branch.
fn least(schema: &Value, name: &str) -> Value {
    if let Some(constant) = schema.get("const") {
        return constant.clone();
    }
    if let (Some(branches), None) = (schema["oneOf"].as_array(), schema.get("type")) {
        return least(&branches[0], name);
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
            assert_eq!(
                schema["writeOnly"], true,
                "these fixtures ask for bearer tokens and API keys"
            );
            json!(format!("fixture-{name}"))
        }
        Some("array") => schema["items"]["enum"].clone(),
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
    let binding = json!({"path": path, "method": method});
    strictly_bound(src, &binding, input, start, pick).await
}
/// [`strictly`] with the whole binding data given.
async fn strictly_bound(
    src: &Source,
    binding: &Value,
    input: &str,
    start: Option<Value>,
    pick: usize,
) -> (Wire, Vec<Value>) {
    let path = binding["path"].as_str().unwrap();
    let mut context = start;
    let mut answered: Vec<Value> = Vec::new();
    let mut previous: Option<Value> = None;
    for _ in 0..5 {
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        match call_bound(&provider, src, binding, &[input], context.as_ref()).await {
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

/// The top-level members a challenge's schema requires, beside any branches.
fn required(challenge: &Value) -> Vec<String> {
    let schema = &challenge["schema"];
    let required = schema["required"].as_array().cloned().unwrap_or_default();
    required
        .iter()
        .map(|member| member.as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn one_server_and_a_bearer_scheme() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version, &[ONE]), None);
        // From nothing, and from credentials for another origin, one answer is enough.
        for start in [
            None,
            Some(json!({"credentials": {ELSEWHERE: {"Token": "fixture-elsewhere"}}})),
        ] {
            let (wire, answered) = strictly(&src, "/one", "get", "{}", start, 0).await;
            assert_eq!(answered.len(), 1, "{version}");
            assert_eq!(wire.header("authorization"), Some("Bearer fixture-Token"));
        }
    }
}

#[tokio::test]
async fn two_servers_and_a_bearer_scheme() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version, &[ONE, TWO]), None);
        // Credentials first: the server is chosen, and the strict answer to that challenge
        // carries only the server, since secrets never reappear in a schema; the security
        // challenge then asks for that choice again with everything the alternative needs.
        let start = json!({"credentials": {ONE: {"Token": "fixture-Token"}}});
        let (wire, answered) = strictly(&src, "/one", "get", "{}", Some(start), 0).await;
        assert_eq!(answered.len(), 2, "{version}");
        assert_eq!(required(&answered[0]), ["server"]);
        let second = &answered[1]["schema"];
        assert_eq!(
            second["properties"]["server"],
            json!({"const": {"url": ONE}})
        );
        assert_eq!(
            required(&answered[1]),
            ["server", "security", "credentials"]
        );
        assert!(wire.target.starts_with(ONE), "{}", wire.target);
        assert_eq!(wire.header("authorization"), Some("Bearer fixture-Token"));
    }
}

#[tokio::test]
async fn two_servers_media_in_the_binding_and_a_bearer_scheme() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version, &[ONE, TWO]), None);
        let input = r#"{"body":{"name":"fixture"}}"#;
        // The binding names the media, so context is asked only for the server and then
        // the credentials, each challenge asking again for what came before.
        let binding =
            json!({"path": "/items", "method": "post", "media": "application/vnd.first+json"});
        let (wire, answered) = strictly_bound(&src, &binding, input, None, 0).await;
        let members: Vec<Vec<String>> = answered.iter().map(required).collect();
        assert_eq!(
            members,
            [vec!["server"], vec!["server", "security", "credentials"]],
            "{version}"
        );
        assert_eq!(
            wire.header("content-type"),
            Some("application/vnd.first+json")
        );
        assert_eq!(wire.header("authorization"), Some("Bearer fixture-Token"));
        // Without `media` the declarations decide nothing, and the body is refused before
        // any challenge.
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let error = call(&provider, &src, "/items", "post", &[input], None)
            .await
            .unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED");
        assert!(seen.borrow().is_empty());
    }
}

#[tokio::test]
async fn overlapping_alternatives_take_exactly_one_answer_each() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version, &[ONE]), None);
        let both =
            json!({"credentials": {ONE: {"Key": "fixture-Key", "Second": "fixture-Second"}}});
        // Nothing supplied, then credentials satisfying both: either way an exact answer to
        // one branch satisfies the challenge, so it satisfies no other branch.
        for start in [None, Some(both)] {
            for (pick, expected) in [
                (0, (Some("fixture-Key"), Some("fixture-Second"))),
                (1, (Some("fixture-Key"), None)),
            ] {
                let (wire, answered) =
                    strictly(&src, "/pair-or-key", "get", "{}", start.clone(), pick).await;
                assert_eq!(answered.len(), 1, "{version}");
                let titles: Vec<_> = alternatives(&answered[0])
                    .iter()
                    .map(|a| a["title"].clone())
                    .collect();
                assert_eq!(titles, [json!("Key and Second"), json!("Key")]);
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
    for (kind, version) in KINDS {
        let src = source(kind, &document(version, &[ONE]), None);
        let both = json!({"credentials": {ONE: {"Token": "fixture-Token", "Key": "fixture-Key"}}});
        let (wire, answered) =
            strictly(&src, "/either-or-anonymous", "get", "{}", Some(both), 2).await;
        assert_eq!(answered.len(), 1, "{version}");
        let titles: Vec<_> = alternatives(&answered[0])
            .iter()
            .map(|a| a["title"].clone())
            .collect();
        assert_eq!(
            titles,
            [json!("Token"), json!("Key"), json!("No credentials")]
        );
        assert_eq!(
            (wire.header("authorization"), wire.header("x-key")),
            (None, None),
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_start_from_a_scheme_choice_alone() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version, &[ONE]), None);
        let chosen = json!({"security": ["Key"]});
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
    for (kind, version) in KINDS {
        // One templated server: the supplied variables are asked for again, and the
        // credentials are asked for under the origin they resolve to.
        let src = source(kind, &document(version, &[TEMPLATED]), None);
        let start = json!({"server": {"variables": {"region": "two"}}});
        let (wire, answered) = strictly(&src, "/one", "get", "{}", Some(start), 0).await;
        assert_eq!(answered.len(), 1, "{version}");
        let schema = &answered[0]["schema"];
        assert_eq!(
            schema["properties"]["server"],
            json!({"const": {"variables": {"region": "two"}}})
        );
        assert_eq!(sdk::credential_origin(schema).as_deref(), Some(TWO));
        assert!(wire.target.starts_with(TWO), "{}", wire.target);
        assert_eq!(wire.header("authorization"), Some("Bearer fixture-Token"));
        // Two servers and two alternatives: the chosen server, variables included, is
        // required once beside the branches, and every answer keeps it.
        let src = source(kind, &document(version, &[TEMPLATED, ONE]), None);
        let start = json!({"server": {"url": TEMPLATED, "variables": {"region": "two"}}});
        for (pick, expected) in [
            (0, (Some("Bearer fixture-Token"), None)),
            (1, (None, Some("fixture-Key"))),
        ] {
            let (wire, answered) =
                strictly(&src, "/either", "get", "{}", Some(start.clone()), pick).await;
            assert_eq!(answered.len(), 1, "{version}");
            let schema = &answered[0]["schema"];
            assert_eq!(
                schema["properties"]["server"],
                json!({"const": {"url": TEMPLATED, "variables": {"region": "two"}}})
            );
            for branch in schema["oneOf"].as_array().unwrap() {
                assert!(branch["properties"].get("server").is_none());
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
async fn supplied_variables_survive_a_server_choice() {
    for (kind, version) in KINDS {
        // Two templated declarations sharing a variable, both defaulting to `one`, and a
        // plain one that declares none. The caller supplies `region: two` without a `url`:
        // the server challenge keeps the value as a constant and offers only declarations
        // that declare it, so a strict answer cannot fall back to the default host.
        let mut document = document(version, &[]);
        let templated = |host: &str| {
            json!({"url": format!("https://{{region}}.{host}.test"),
                "variables": {"region": {"default": "one", "enum": ["one", "two"]}}})
        };
        document["servers"] = json!([templated("a"), templated("b"), {"url": ONE}]);
        let src = source(kind, &document, None);
        let start = json!({"server": {"variables": {"region": "two"}}});
        let (wire, answered) =
            strictly(&src, "/either-or-anonymous", "get", "{}", Some(start), 0).await;
        assert_eq!(answered.len(), 1, "{version}");
        let branches = answered[0]["schema"]["properties"]["server"]["oneOf"].clone();
        for (i, url) in ["https://{region}.a.test", "https://{region}.b.test"]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                branches[i],
                json!({
                    "title": url,
                    "type": "object",
                    "properties": {
                        "url": {"type": "string", "enum": [url]},
                        "variables": {
                            "type": "object",
                            "properties": {"region": {"const": "two"}},
                            "required": ["region"],
                            "additionalProperties": false
                        }
                    },
                    "required": ["url", "variables"],
                    "additionalProperties": false
                })
            );
        }
        assert_eq!(wire.target, "https://two.a.test/either-or-anonymous");
        // A value no declaration admits leaves nothing to offer, and refuses.
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let error = call(
            &provider,
            &src,
            "/either-or-anonymous",
            "get",
            &["{}"],
            Some(&json!({"server": {"variables": {"region": "three"}}})),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED");
        assert!(seen.borrow().is_empty());
    }
}

#[tokio::test]
async fn a_large_server_choice_is_required_once() {
    for (kind, version) in KINDS {
        let mut document = document(version, &[]);
        document["servers"] = json!([{
            "url": "https://one.example.test/{prefix}",
            "variables": {"prefix": {"default": "v1"}}
        }]);
        let src = source(kind, &document, None);
        let prefix = "p".repeat(40 << 10);
        let start = json!({"server": {"variables": {"prefix": prefix}}});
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
