//! Authority controls on grouped bearer credentials. Schemes one alternative groups share
//! the Authorization header, so one token answers for all of them. A challenge names one
//! sign-in authority for that token only when every alias agrees on its endpoints and an
//! authorization code flow there declares every scope the alternative requests. Otherwise
//! each alias keeps the requested scopes but no acquisition endpoint. A token supplied
//! under any alias is sent once, to the destination, in one Authorization header. A
//! single scheme never pairs one flow's authorization URL with another flow's token URL.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_30, KIND_31, KIND_32, OpenApi};
use sdk::{alternatives, credential_origin, selected};
use serde_json_compat::{Value, json};
use wire::{Seen, Source, Wire, call, challenge, host, source};

const EDITIONS: [(&str, &str); 3] = [(KIND_32, "3.2.0"), (KIND_31, "3.1.2"), (KIND_30, "3.0.4")];
const ORIGIN: &str = "https://secure.example.test";
const AUTHORIZE: &str = "https://auth.example.test/authorize";
const TOKEN: &str = "https://auth.example.test/token";
const OTHER_TOKEN: &str = "https://auth.example.test/other-token";
const MACHINE: &str = "https://auth.example.test/machine";
const DISCOVERY: &str = "https://auth.example.test/.well-known/openid-configuration";
const PATH: &str = "/target";

fn document(version: &str, schemes: Value, requirement: Value) -> Value {
    json!({
        "openapi": version,
        "info": {"title": "Authority controls", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": schemes},
        "paths": {PATH: {"get": {"security": [requirement], "responses": {"204": {"description": "empty"}}}}}
    })
}
fn code(token: &str, scopes: Value) -> Value {
    json!({"type": "oauth2", "flows": {"authorizationCode": {
        "authorizationUrl": AUTHORIZE, "tokenUrl": token, "scopes": scopes
    }}})
}
/// A code flow at the shared endpoints beside a client credentials flow at another token URL.
fn code_and_machine(scopes: Value) -> Value {
    json!({"type": "oauth2", "flows": {
        "authorizationCode": {"authorizationUrl": AUTHORIZE, "tokenUrl": TOKEN, "scopes": scopes.clone()},
        "clientCredentials": {"tokenUrl": MACHINE, "scopes": scopes}
    }})
}
fn implicit(scopes: Value) -> Value {
    json!({"type": "oauth2", "flows": {"implicit": {"authorizationUrl": AUTHORIZE, "scopes": scopes}}})
}
fn both() -> Value {
    json!({"read": "Read things", "write": "Change things"})
}
fn read() -> Value {
    json!({"read": "Read things"})
}
fn write() -> Value {
    json!({"write": "Change things"})
}

/// One call with a recording host; a sent request is the only one, and a challenge sends
/// nothing.
async fn send(
    src: &Source,
    context: Option<&Value>,
) -> Result<Wire, openbindings_invocation::InvocationError> {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let result = call(&provider, src, PATH, "get", &["{}"], context).await;
    let seen = seen.borrow();
    match result {
        Ok(()) => {
            assert_eq!(seen.len(), 1, "one request");
            Ok(seen[0].clone())
        }
        Err(error) => {
            assert!(seen.is_empty(), "a challenge precedes the host");
            Err(error)
        }
    }
}

/// The challenge offers the group as one bearer alternative at the destination, with
/// `expected` as every alias's annotation; a token under any alias is then sent once.
async fn check_group(label: &str, src: &Source, requirement: &Value, expected: &Value) {
    let mut aliases: Vec<String> = requirement.as_object().unwrap().keys().cloned().collect();
    aliases.sort();
    let prompt = challenge(&send(src, None).await.unwrap_err());
    let offered = alternatives(&prompt);
    assert_eq!(offered.len(), 1, "{label} {prompt}");
    let alternative = &offered[0];
    let mut chosen = selected(alternative);
    chosen.sort();
    assert_eq!(chosen, aliases, "{label} {prompt}");
    assert_eq!(
        credential_origin(alternative).as_deref(),
        Some(ORIGIN),
        "{label}"
    );
    let named = &alternative["properties"]["credentials"]["properties"][ORIGIN]["properties"];
    let mut keys: Vec<String> = named.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, aliases, "{label} {prompt}");
    for alias in &aliases {
        assert_eq!(
            named[alias.as_str()]["oauth2"],
            *expected,
            "{label} {alias} {prompt}"
        );
    }
    for alias in &aliases {
        let context = json!({"credentials": {ORIGIN: {alias.as_str(): "fixture-token"}}});
        let wire = send(src, Some(&context)).await.unwrap();
        assert_eq!(wire.method.to_ascii_uppercase(), "GET", "{label} {alias}");
        assert_eq!(wire.target, format!("{ORIGIN}{PATH}"), "{label} {alias}");
        let authorization: Vec<&str> = wire
            .headers
            .iter()
            .filter(|(name, _)| name == "authorization")
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(
            authorization,
            ["Bearer fixture-token"],
            "{label} {alias} {wire:?}"
        );
    }
}

#[tokio::test]
async fn conflicting_or_uncovered_grouped_authorities_keep_scopes_and_withhold_endpoints() {
    for (kind, version) in EDITIONS {
        for (label, schemes, requirement, scopes) in [
            // A's code flow declares every requested scope, but B, at the same authorization
            // URL, names another token URL on the same host.
            (
                "conflicting-token-url",
                json!({"A": code(TOKEN, both()), "B": code(OTHER_TOKEN, write())}),
                json!({"A": ["read"], "B": ["write"]}),
                both(),
            ),
            // The implicit flow agrees on the authorization URL, but the only code flow does
            // not declare `write`, which the group requests.
            (
                "code-implicit-uncovered",
                json!({"A": code(TOKEN, read()), "B": implicit(write())}),
                json!({"A": ["read"], "B": ["write"]}),
                both(),
            ),
            // OpenID Connect names its authority only through discovery, so the OAuth
            // scheme's endpoints are not known to be the same authority's.
            (
                "oauth-openid-connect",
                json!({"A": code(TOKEN, both()), "C": {"type": "openIdConnect", "openIdConnectUrl": DISCOVERY}}),
                json!({"A": ["read"], "C": ["openid"]}),
                json!({"read": "Read things", "openid": ""}),
            ),
        ] {
            let label = format!("{version} {label}");
            let src = source(kind, &document(version, schemes, requirement.clone()), None);
            check_group(&label, &src, &requirement, &json!({"scopes": scopes})).await;
            // No alias, and nothing else in the challenge, carries an acquisition endpoint.
            let text = challenge(&send(&src, None).await.unwrap_err()).to_string();
            for url in [AUTHORIZE, TOKEN, OTHER_TOKEN, DISCOVERY] {
                assert!(!text.contains(url), "{label} {url} {text}");
            }
        }
    }
}

#[tokio::test]
async fn a_conflicting_token_url_beside_the_covering_flow_withholds_endpoints_either_way() {
    for (kind, version) in EDITIONS {
        // Both schemes' code flows agree, but a client credentials flow names another token
        // URL. It conflicts whether it sits beside the covering code flow or on the other
        // scheme, whichever of A and B covers.
        for (label, schemes) in [
            (
                "covering-a-with-machine",
                json!({"A": code_and_machine(both()), "B": code(TOKEN, write())}),
            ),
            (
                "covering-b-with-machine",
                json!({"A": code(TOKEN, read()), "B": code_and_machine(both())}),
            ),
            (
                "covering-a-other-with-machine",
                json!({"A": code(TOKEN, both()), "B": code_and_machine(write())}),
            ),
            (
                "covering-b-other-with-machine",
                json!({"A": code_and_machine(read()), "B": code(TOKEN, both())}),
            ),
        ] {
            let label = format!("{version} {label}");
            let requirement = json!({"A": ["read"], "B": ["write"]});
            let src = source(kind, &document(version, schemes, requirement.clone()), None);
            check_group(&label, &src, &requirement, &json!({"scopes": both()})).await;
            let text = challenge(&send(&src, None).await.unwrap_err()).to_string();
            for url in [AUTHORIZE, TOKEN, MACHINE] {
                assert!(!text.contains(url), "{label} {url} {text}");
            }
        }
    }
}

#[tokio::test]
async fn consistent_grouped_authorities_with_declared_coverage_keep_their_endpoints() {
    for (kind, version) in EDITIONS {
        let mut cases = vec![
            (
                "same-code-endpoints",
                json!({"A": code(TOKEN, both()), "B": code(TOKEN, write())}),
                json!({"A": ["read"], "B": ["write"]}),
                both(),
            ),
            (
                "code-implicit-covered",
                json!({"A": code(TOKEN, both()), "B": implicit(write())}),
                json!({"A": ["read"], "B": ["write"]}),
                both(),
            ),
        ];
        // OAS 3.1 and 3.2 let a plain bearer scheme list roles; they request no scope, so
        // the code flow covering the OAuth scopes covers the group.
        if version != "3.0.4" {
            cases.push((
                "plain-role",
                json!({"A": code(TOKEN, read()), "Token": {"type": "http", "scheme": "bearer"}}),
                json!({"A": ["read"], "Token": ["admin"]}),
                read(),
            ));
        }
        for (label, schemes, requirement, scopes) in cases {
            let label = format!("{version} {label}");
            let src = source(kind, &document(version, schemes, requirement.clone()), None);
            let expected =
                json!({"authorizationUrl": AUTHORIZE, "tokenUrl": TOKEN, "scopes": scopes});
            check_group(&label, &src, &requirement, &expected).await;
        }
    }
}

#[tokio::test]
async fn implicit_and_client_credentials_never_synthesize_a_sign_in_pair() {
    for (kind, version) in EDITIONS {
        let schemes = json!({"Mixed": {"type": "oauth2", "flows": {
            "implicit": {"authorizationUrl": AUTHORIZE, "scopes": read()},
            "clientCredentials": {"tokenUrl": MACHINE, "scopes": read()}
        }}});
        let requirement = json!({"Mixed": ["read"]});
        let src = source(kind, &document(version, schemes, requirement), None);
        let prompt = challenge(&send(&src, None).await.unwrap_err());
        let offered = alternatives(&prompt);
        assert_eq!(offered.len(), 1, "{version} {prompt}");
        assert_eq!(selected(&offered[0]), ["Mixed"], "{version}");
        assert_eq!(
            credential_origin(&offered[0]).as_deref(),
            Some(ORIGIN),
            "{version}"
        );
        let hint = offered[0]["properties"]["credentials"]["properties"][ORIGIN]["properties"]
            ["Mixed"]["oauth2"]
            .as_object()
            .unwrap_or_else(|| panic!("{version} {prompt}"))
            .clone();
        assert!(
            !(hint.contains_key("authorizationUrl") && hint.contains_key("tokenUrl")),
            "{version} {prompt}"
        );
        // Whatever is carried is the declaring flow's own endpoint.
        if let Some(url) = hint.get("authorizationUrl") {
            assert_eq!(url, AUTHORIZE, "{version}");
        }
        if let Some(url) = hint.get("tokenUrl") {
            assert_eq!(url, MACHINE, "{version}");
        }
        assert!(hint.get("refreshUrl").is_none(), "{version} {prompt}");
        assert_eq!(hint.get("scopes"), Some(&read()), "{version} {prompt}");
        let context = json!({"credentials": {ORIGIN: {"Mixed": "fixture-token"}}});
        let wire = send(&src, Some(&context)).await.unwrap();
        assert_eq!(wire.target, format!("{ORIGIN}{PATH}"), "{version}");
        assert_eq!(
            wire.header("authorization"),
            Some("Bearer fixture-token"),
            "{version}"
        );
    }
}
