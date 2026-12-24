//! Swagger 2.0 security. Expected results come from OAS 2.0 (Security Definitions, Security
//! Scheme and Security Requirement Objects, and the Operation Object's `security`) and from
//! the `openbindings.openapi-2.0` kind. A recording host shows exactly
//! what each call sends, or that it sends nothing. Every credential is a made-up value
//! containing "fake", so one search finds a leaked one.
//!
//! Holding credentials never chooses between alternatives that need different ones: the
//! caller does, with context `security`, whether the credentials satisfy one or several
//! (OA20-036, OA31-100).
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::{BindingRequest, InvocationError};
use openbindings_openapi::{KIND_20, OpenApi, Preflight};
use serde_json_compat::{Value, json};
use std::{cell::RefCell, collections::BTreeSet, pin::Pin, rc::Rc};

const ORIGIN: &str = "https://api.example.test";
/// Origins that differ from the destination in host, port or scheme.
const ELSEWHERE: [&str; 3] = [
    "https://elsewhere.example.test",
    "https://api.example.test:8443",
    "http://api.example.test",
];
const PLAIN: &str = "https://api.example.test/v1/things";
const WITH_QUERY_KEY: &str =
    "https://api.example.test/v1/things?api_key=fake%20query%2Fkey%2B1%26x%3D2";
const EVERY: &[&str] = &["Basic", "OAuth", "Query", "Key", "Second"];

// RFC 7617: the user name, a colon and the password, as UTF-8 and then Base64.
const BASIC: (&str, &str) = (
    "authorization",
    "Basic ZmFrZS11c8OpcjpmYWtlOnBhc3Mgd8O2cmQ=",
);
const BEARER: (&str, &str) = ("authorization", "Bearer fake-oauth.token~1+/==");
const KEY: (&str, &str) = ("x-key", "fake-header-key");
const SECOND: (&str, &str) = ("x-second", "fake-second-key");

fn credential(scheme: &str) -> Value {
    match scheme {
        "Basic" => json!({"username": "fake-usér", "password": "fake:pass wörd"}),
        "OAuth" => json!("fake-oauth.token~1+/=="),
        "Query" => json!("fake query/key+1&x=2"),
        "Key" => json!("fake-header-key"),
        "Second" => json!("fake-second-key"),
        other => panic!("no credential for {other}"),
    }
}

/// One GET at `/things`. The document requires `Key`; `security` is the operation's own
/// member, absent when `None`.
fn description(security: Option<&Value>) -> Value {
    let mut get = json!({"responses": {"204": {"description": "empty"}}});
    if let Some(security) = security {
        get["security"] = security.clone();
    }
    json!({
        "swagger": "2.0",
        "info": {"title": "Things", "version": "1"},
        "schemes": ["https"],
        "host": "api.example.test",
        "basePath": "/v1",
        "securityDefinitions": {
            "Basic": {"type": "basic"},
            "OAuth": {
                "type": "oauth2",
                "flow": "accessCode",
                "authorizationUrl": "https://login.example.test/authorize",
                "tokenUrl": "https://login.example.test/token",
                "scopes": {"read": "Read things", "write": "Change things"}
            },
            "Query": {"type": "apiKey", "in": "query", "name": "api_key"},
            "Key": {"type": "apiKey", "in": "header", "name": "X-Key"},
            "Second": {"type": "apiKey", "in": "header", "name": "X-Second"}
        },
        "security": [{"Key": []}],
        "paths": {"/things": {"get": get}}
    })
}

fn request(security: Option<&Value>, context: Option<&Value>) -> BindingRequest {
    let data = sdk::source_data(&description(security), None);
    let binding = json!({"path": "/things", "method": "get"});
    sdk::request(KIND_20, &data, &binding, context)
}

/// Context holding the credentials of `schemes` for `origin`.
fn holding(origin: &str, schemes: &[&str]) -> Value {
    let held: serde_json_compat::Map<String, Value> = schemes
        .iter()
        .map(|name| ((*name).to_owned(), credential(name)))
        .collect();
    json!({"credentials": {origin: held}})
}

/// One request at the host: its method, target, headers in name order, and whether it had
/// a body. `Accept` is left out, since it says nothing about security.
#[derive(Clone, Debug, PartialEq)]
struct Sent {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: bool,
}
fn get(target: &str, headers: &[(&str, &str)]) -> Sent {
    let mut headers: Vec<_> = headers
        .iter()
        .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
        .collect();
    headers.sort();
    Sent {
        method: "GET".into(),
        target: target.into(),
        headers,
        body: false,
    }
}

#[derive(Clone, Copy, Debug)]
enum Reply {
    Status(u16),
    Redirect(&'static str),
    /// The connection ends before any response.
    Lost,
}
impl Reply {
    fn result(self) -> TransportResult {
        let (status, headers) = match self {
            Self::Status(status) => (status, vec![]),
            Self::Redirect(location) => (302, vec![Header::new("Location", location)]),
            Self::Lost => {
                return TransportResult {
                    upload: UploadState::Complete,
                    response: None,
                    error_detail: None,
                };
            }
        };
        let mut response = ResponseInput::new(
            status,
            headers,
            [].into(),
            BodyState::Complete,
            Provenance::Wire,
        );
        response.header_delivery = HeaderDelivery::Complete;
        TransportResult {
            upload: UploadState::Complete,
            response: Some(response),
            error_detail: None,
        }
    }
}

type Host = Box<dyn Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>>>;

/// A host that records each request and answers the first with `first`, the rest with 204.
fn host(seen: &Rc<RefCell<Vec<Sent>>>, first: Reply) -> Host {
    let seen = seen.clone();
    Box::new(move |request, cancellation| {
        let seen = seen.clone();
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        let mut headers: Vec<_> = wire
                            .headers()
                            .iter()
                            .map(|h| {
                                (
                                    h.name().to_ascii_lowercase(),
                                    String::from_utf8(h.value().to_vec()).unwrap(),
                                )
                            })
                            .filter(|(name, _)| name != "accept")
                            .collect();
                        headers.sort();
                        let mut seen = seen.borrow_mut();
                        seen.push(Sent {
                            method: wire.method().as_str().to_owned(),
                            target: wire.target().to_owned(),
                            headers,
                            body: wire.body().is_some_and(|body| !body.is_empty()),
                        });
                        let reply = if seen.len() == 1 {
                            first
                        } else {
                            Reply::Status(204)
                        };
                        reply.result()
                    },
                )
                .await
        })
    })
}

/// No credential, as supplied or as sent, appears in `text`.
fn shows_no_credential(case: &str, text: &str) {
    assert!(!text.contains("fake"), "{case}: {text}");
    assert!(
        !text.contains(BASIC.1.strip_prefix("Basic ").unwrap()),
        "{case}: {text}"
    );
}

/// One call: its result, every request that reached the host, and the reason given to the
/// host, if any. Whatever a failed call reports to its caller or its host is checked to
/// show no credential.
async fn call(
    case: &str,
    request: &BindingRequest,
    first: Reply,
) -> (Result<(), InvocationError>, Vec<Sent>, Option<String>) {
    let seen = Rc::default();
    let provider = OpenApi::default().with_transport(host(&seen, first));
    let (result, diagnostic) = sdk::diagnosed(&provider, request.clone(), &["{}"]).await;
    if let Err(error) = &result {
        shows_no_credential(case, &format!("{error} {error:?}"));
        if let Some(data) = error.data() {
            shows_no_credential(case, &data.text());
        }
    }
    if let Some(why) = &diagnostic {
        let mut cause: Option<&dyn std::error::Error> = Some(&**why);
        while let Some(error) = cause {
            shows_no_credential(case, &format!("{error} {error:?}"));
            cause = error.source();
        }
    }
    let sent = seen.borrow().clone();
    let result = result.map(|values| assert!(values.is_empty()));
    (result, sent, diagnostic.map(|why| why.to_string()))
}

/// Preflight is ready and the call sends exactly `expected`.
async fn sends(case: &str, request: &BindingRequest, expected: &Sent) {
    let preflight = sdk::checked_preflight(&OpenApi::default(), request).unwrap();
    assert!(
        matches!(preflight, Preflight::Ready),
        "{case}: {preflight:?}"
    );
    let (result, sent, _) = call(case, request, Reply::Status(204)).await;
    assert_eq!(sent, std::slice::from_ref(expected), "{case}");
    assert!(result.is_ok(), "{case}: {result:?}");
}

fn set<S: AsRef<str>>(names: &[S]) -> BTreeSet<String> {
    names.iter().map(|name| name.as_ref().to_owned()).collect()
}

/// Preflight and the call ask for the same thing, one of `alternatives` with all of its
/// credentials for the destination alone, and nothing is sent. Returns the challenge.
async fn asks(case: &str, request: &BindingRequest, alternatives: &[&[&str]]) -> Value {
    let preflight = sdk::checked_preflight(&OpenApi::default(), request).unwrap();
    let Preflight::Challenge(predicted) = preflight else {
        panic!("{case}: {preflight:?}");
    };
    let text = predicted.value().value().text().into_owned();
    shows_no_credential(case, &text);
    let predicted: Value = serde_json_compat::from_str(&text).unwrap();
    let (result, sent, _) = call(case, request, Reply::Status(204)).await;
    assert_eq!(sent, [], "{case}");
    assert_eq!(sdk::challenge(&result.unwrap_err()), predicted, "{case}");

    let offered = sdk::alternatives(&predicted);
    let selected: Vec<_> = offered.iter().map(|a| set(&sdk::selected(a))).collect();
    let expected: Vec<_> = alternatives.iter().map(|names| set(names)).collect();
    assert_eq!(selected, expected, "{case}");
    for (alternative, names) in offered.iter().zip(&expected) {
        assert_eq!(&set(&sdk::credentials(alternative)), names, "{case}");
        let origin = sdk::credential_origin(alternative);
        let expected = (!names.is_empty()).then_some(ORIGIN);
        assert_eq!(origin.as_deref(), expected, "{case}");
    }
    predicted
}

struct Case {
    name: &'static str,
    /// The operation's own `security`, absent when `None`.
    security: Option<Value>,
    /// The caller's explicit choice, absent when `None`.
    choice: Option<Value>,
    held: &'static [&'static str],
    /// The held credentials the request needs.
    needs: &'static [&'static str],
    target: &'static str,
    headers: &'static [(&'static str, &'static str)],
    /// What is asked for when one is missing. Empty when the request then goes without
    /// credentials.
    asks: &'static [&'static [&'static str]],
}

fn cases() -> Vec<Case> {
    let case = |name, security| Case {
        name,
        security,
        choice: None,
        held: EVERY,
        needs: &[],
        target: PLAIN,
        headers: &[],
        asks: &[],
    };
    vec![
        Case {
            needs: &["Key"],
            headers: &[KEY],
            asks: &[&["Key"]],
            ..case("the document's security applies", None)
        },
        Case {
            needs: &["Basic"],
            headers: &[BASIC],
            asks: &[&["Basic"]],
            ..case("basic overrides", Some(json!([{"Basic": []}])))
        },
        Case {
            needs: &["OAuth"],
            headers: &[BEARER],
            asks: &[&["OAuth"]],
            ..case("oauth2 overrides", Some(json!([{"OAuth": ["read"]}])))
        },
        Case {
            needs: &["Query"],
            target: WITH_QUERY_KEY,
            asks: &[&["Query"]],
            ..case("a query key overrides", Some(json!([{"Query": []}])))
        },
        Case {
            needs: &["Basic", "Query"],
            target: WITH_QUERY_KEY,
            headers: &[BASIC],
            asks: &[&["Basic", "Query"]],
            ..case(
                "basic and a query key",
                Some(json!([{"Basic": [], "Query": []}])),
            )
        },
        Case {
            needs: &["OAuth", "Second"],
            headers: &[BEARER, SECOND],
            asks: &[&["OAuth", "Second"]],
            ..case(
                "oauth2 and a header key",
                Some(json!([{"OAuth": ["read"], "Second": []}])),
            )
        },
        // Both would fill Authorization, so the kind makes the first alternative unusable.
        Case {
            needs: &["Key"],
            headers: &[KEY],
            asks: &[&["Key"]],
            ..case(
                "basic and oauth2 collide",
                Some(json!([{"Basic": [], "OAuth": []}, {"Key": []}])),
            )
        },
        // An alternative needing credentials is used before the empty one, in either order.
        Case {
            needs: &["OAuth"],
            headers: &[BEARER],
            ..case(
                "no credentials, listed last",
                Some(json!([{"OAuth": ["read"]}, {}])),
            )
        },
        Case {
            needs: &["Query"],
            target: WITH_QUERY_KEY,
            ..case(
                "no credentials, listed first",
                Some(json!([{}, {"Query": []}])),
            )
        },
        case("only no credentials", Some(json!([{}]))),
        case("an empty list removes the document's", Some(json!([]))),
        // An explicit choice is used, whatever else is held.
        Case {
            choice: Some(json!([])),
            ..case(
                "no credentials, chosen",
                Some(json!([{"OAuth": ["read"]}, {"Key": []}, {}])),
            )
        },
        Case {
            choice: Some(json!(["Key"])),
            needs: &["Key"],
            headers: &[KEY],
            asks: &[&["Key"]],
            ..case(
                "a header key, chosen",
                Some(json!([{"OAuth": ["read"]}, {"Key": []}, {}])),
            )
        },
    ]
}

#[tokio::test]
async fn each_requirement_sends_exactly_its_credentials_or_asks_and_sends_nothing() {
    for case in cases() {
        let security = case.security.as_ref();
        let chosen = |mut context: Value| {
            if let Some(choice) = &case.choice {
                context["security"] = choice.clone();
            }
            context
        };
        let bare = get(PLAIN, &[]);
        let full = get(case.target, case.headers);

        // Held credentials the requirement does not name are not sent.
        let context = chosen(holding(ORIGIN, case.held));
        sends(case.name, &request(security, Some(&context)), &full).await;

        // Another origin's credentials are not sent beside the destination's own.
        let mut mixed = context.clone();
        for origin in ELSEWHERE {
            mixed["credentials"][origin] = json!({
                "Basic": {"username": "fake-other", "password": "fake-other"},
                "OAuth": "fake-other", "Query": "fake-other", "Key": "fake-other",
                "Second": "fake-other"
            });
        }
        let name = format!("{}, others held elsewhere", case.name);
        sends(&name, &request(security, Some(&mixed)), &full).await;

        // Each needed credential missing in turn, then none held, then all held only for
        // other origins.
        let mut lacking: Vec<(String, Value)> = case
            .needs
            .iter()
            .map(|missing| {
                let rest: Vec<_> = case.held.iter().copied().filter(|n| n != missing).collect();
                (format!("without {missing}"), holding(ORIGIN, &rest))
            })
            .collect();
        lacking.push(("with none".into(), json!({})));
        for origin in ELSEWHERE {
            lacking.push((format!("held for {origin}"), holding(origin, EVERY)));
        }
        for (state, context) in lacking {
            let name = format!("{}, {state}", case.name);
            let request = request(security, Some(&chosen(context)));
            if case.asks.is_empty() {
                sends(&name, &request, &bare).await;
            } else {
                asks(&name, &request, case.asks).await;
            }
        }
    }
}

#[tokio::test]
async fn two_satisfied_alternatives_ask_which_and_an_explicit_choice_is_honored() {
    // Either declaration order asks, and so does an empty alternative beside them.
    for (name, security, offers) in [
        (
            "oauth2 first",
            json!([{"OAuth": ["read"]}, {"Key": []}]),
            vec![&["OAuth"][..], &["Key"]],
        ),
        (
            "header key first",
            json!([{"Key": []}, {"OAuth": ["read"]}]),
            vec![&["Key"][..], &["OAuth"]],
        ),
        (
            "with no credentials",
            json!([{"OAuth": ["read"]}, {"Key": []}, {}]),
            vec![&["OAuth"][..], &["Key"], &[]],
        ),
    ] {
        let mut context = holding(ORIGIN, EVERY);
        asks(name, &request(Some(&security), Some(&context)), &offers).await;
        for names in &offers {
            context["security"] = json!(names);
            let headers: &[_] = match *names {
                ["OAuth"] => &[BEARER],
                ["Key"] => &[KEY],
                _ => &[],
            };
            let case = format!("{name}, {names:?} chosen");
            let request = request(Some(&security), Some(&context));
            sends(&case, &request, &get(PLAIN, headers)).await;
        }
    }
}

#[tokio::test]
async fn holding_the_credentials_of_one_of_several_alternatives_does_not_choose_it() {
    // Neither order nor an empty alternative beside them changes that.
    for (security, offers) in [
        (
            json!([{"OAuth": ["read"]}, {"Key": []}]),
            vec![&["OAuth"][..], &["Key"]],
        ),
        (
            json!([{"Key": []}, {"OAuth": ["read"]}]),
            vec![&["Key"][..], &["OAuth"]],
        ),
        (
            json!([{}, {"Key": []}, {"Basic": [], "Query": []}]),
            vec![&[][..], &["Key"], &["Basic", "Query"]],
        ),
    ] {
        let name = security.to_string();
        let mut context = holding(ORIGIN, &["Key", "Second"]);
        asks(&name, &request(Some(&security), Some(&context)), &offers).await;
        context["security"] = json!(["Key"]);
        let request = request(Some(&security), Some(&context));
        sends(&name, &request, &get(PLAIN, &[KEY])).await;
    }
    // With none held, the empty alternative is used where there is one.
    let security = json!([{}, {"Key": []}, {"OAuth": ["read"]}]);
    let request = request(Some(&security), Some(&holding(ORIGIN, &["Second"])));
    sends("none held", &request, &get(PLAIN, &[])).await;
}

#[tokio::test]
async fn a_login_held_in_part_asks_before_going_on_without_one() {
    let security = json!([{}, {"Basic": [], "Query": []}]);
    let offers = [&[][..], &["Basic", "Query"]];
    for held in ["Basic", "Query"] {
        let mut context = holding(ORIGIN, &[held, "Key"]);
        asks(held, &request(Some(&security), Some(&context)), &offers).await;
        context["security"] = json!([]);
        let request = request(Some(&security), Some(&context));
        sends(held, &request, &get(PLAIN, &[])).await;
    }
    let context = holding(ORIGIN, &["Basic", "Query"]);
    let request = request(Some(&security), Some(&context));
    sends("both held", &request, &get(WITH_QUERY_KEY, &[BASIC])).await;
}

/// An `Authorization` parameter supplies the field basic and OAuth 2 credentials take. One that
/// supplies a login in part configures it, so the call does not go on without it. One that
/// supplies it whole is that login (OA20-038, OA31-100).
#[tokio::test]
async fn an_authorization_parameter_that_supplies_part_of_a_login_asks() {
    let run = async |security: Value, choice: Option<Value>| {
        let mut api = description(Some(&security));
        api["paths"]["/things"]["get"]["parameters"] =
            json!([{"name": "Authorization", "in": "header", "type": "string"}]);
        let binding = json!({"path": "/things", "method": "get"});
        let context = choice.map(|choice| json!({"security": choice}));
        let data = sdk::source_data(&api, None);
        let request = sdk::request(KIND_20, &data, &binding, context.as_ref());
        let seen = Rc::default();
        let provider = OpenApi::default().with_transport(host(&seen, Reply::Status(204)));
        let input = r#"{"header":{"Authorization":"Custom x"}}"#;
        let (result, _) = sdk::diagnosed(&provider, request, &[input]).await;
        let sent = seen.borrow().clone();
        (result.map_err(|error| sdk::challenge(&error)), sent)
    };
    let sent = [get(PLAIN, &[("authorization", "Custom x")])];
    for login in ["Basic", "OAuth"] {
        let part = json!([{}, {login: [], "Key": []}]);
        let (result, none) = run(part.clone(), None).await;
        assert_eq!(none, [], "{login}");
        let offered: Vec<_> = sdk::alternatives(&result.unwrap_err())
            .iter()
            .map(|a| set(&sdk::selected(a)))
            .collect();
        assert_eq!(offered, [set::<&str>(&[]), set(&[login, "Key"])]);
        assert_eq!(run(part, Some(json!([]))).await.1, sent, "{login}");
        for whole in [
            json!([{}, {login: []}]),
            json!([{login: [], "Key": []}, {}, {login: []}]),
        ] {
            assert_eq!(run(whole, None).await.1, sent, "{login}");
        }
    }
    // No login here takes the field.
    assert_eq!(run(json!([{}, {"Key": []}]), None).await.1, sent);
}

#[tokio::test]
async fn preflight_describes_the_credential_each_scheme_needs() {
    for (scheme, scopes) in [
        ("Basic", json!([])),
        ("OAuth", json!(["read"])),
        ("Query", json!([])),
        ("Key", json!([])),
    ] {
        let security = json!([{scheme: scopes}]);
        let challenge = asks(scheme, &request(Some(&security), None), &[&[scheme]]).await;
        let schema = &challenge["schema"]["properties"]["credentials"]["properties"][ORIGIN]["properties"]
            [scheme];
        if scheme == "Basic" {
            assert_eq!(schema["type"], "object");
            assert_eq!(schema["required"], json!(["username", "password"]));
            assert_eq!(schema["properties"]["password"]["writeOnly"], true);
        } else {
            assert_eq!(schema["type"], "string", "{scheme}");
            assert_eq!(schema["writeOnly"], true, "{scheme}");
        }
        if scheme == "OAuth" {
            assert_eq!(
                schema["oauth2"],
                json!({
                    "authorizationUrl": "https://login.example.test/authorize",
                    "tokenUrl": "https://login.example.test/token",
                    "scopes": {"read": "Read things"}
                })
            );
        }
    }
}

#[tokio::test]
async fn a_credential_that_cannot_be_carried_is_refused_without_showing_it() {
    for (scheme, value) in [
        // Outside b64token (RFC 6750 section 2.1).
        ("OAuth", json!("fake token with spaces")),
        // A user name cannot hold a colon (RFC 7617 section 2).
        (
            "Basic",
            json!({"username": "fake:user", "password": "fake"}),
        ),
        // Not a field value (RFC 9110 section 5.5).
        ("Key", json!("fake\r\nX-Injected: fake")),
        // Not a credential of the scheme's type.
        ("Basic", json!("fake-user:fake-password")),
        ("Query", json!({"value": "fake"})),
    ] {
        let case = format!("{scheme} {value}");
        let security = json!([{scheme: []}]);
        let context = json!({"credentials": {ORIGIN: {scheme: value}}});
        let request = request(Some(&security), Some(&context));
        let preflight = sdk::checked_preflight(&OpenApi::default(), &request).unwrap();
        let Preflight::Refused(why) = &preflight else {
            panic!("{case}: {preflight:?}");
        };
        shows_no_credential(&case, &format!("{why} {why:?}"));
        let (result, sent, reason) = call(&case, &request, Reply::Status(204)).await;
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{case}");
        assert_eq!(reason.as_deref(), why.message(), "{case}");
        assert_eq!(sent, [], "{case}");
    }
}

/// One operation requiring every kind of credential that can go together, so each check
/// covers a query key, a header key and Authorization.
fn together() -> [(&'static str, Value, Sent); 2] {
    [
        (
            "basic",
            json!([{"Basic": [], "Query": [], "Key": []}]),
            get(WITH_QUERY_KEY, &[BASIC, KEY]),
        ),
        (
            "oauth2",
            json!([{"OAuth": ["read"], "Query": [], "Key": []}]),
            get(WITH_QUERY_KEY, &[BEARER, KEY]),
        ),
    ]
}

#[tokio::test]
async fn a_failed_exchange_does_not_show_the_credentials_it_sent() {
    for (name, security, expected) in together() {
        for reply in [Reply::Status(401), Reply::Status(500), Reply::Lost] {
            let case = format!("{name} {reply:?}");
            let context = holding(ORIGIN, EVERY);
            let request = request(Some(&security), Some(&context));
            let (result, sent, reason) = call(&case, &request, reply).await;
            assert!(result.is_err(), "{case}");
            // A 401 asks for credentials again instead of giving a reason.
            let asked = matches!(reply, Reply::Status(401));
            assert_eq!(reason.is_none(), asked, "{case}");
            assert_eq!(sent, std::slice::from_ref(&expected), "{case}");
        }
    }
}

#[tokio::test]
async fn a_redirect_to_another_origin_carries_no_credential() {
    for (name, security, expected) in together() {
        for location in [
            "https://elsewhere.example.test/landing?page=2",
            "https://api.example.test:8443/landing",
        ] {
            let case = format!("{name} {location}");
            // Even a credential held for the new origin was not supplied for this request.
            let mut context = holding(ORIGIN, EVERY);
            context["credentials"][ELSEWHERE[0]] = json!({"Key": "fake-other"});
            context["credentials"][ELSEWHERE[1]] = json!({"Key": "fake-other"});
            let request = request(Some(&security), Some(&context));
            let (result, sent, _) = call(&case, &request, Reply::Redirect(location)).await;
            assert_eq!(sent, [expected.clone(), get(location, &[])], "{case}");
            assert!(result.is_ok(), "{case}: {result:?}");
        }
    }
}

/// Beside a login that is needed, a supplied `Authorization` parameter takes the place of the
/// login's credential, held or not. A required one with no value takes a held credential, and
/// without either the call asks (OA20-017, OA20-038).
#[tokio::test]
async fn an_authorization_parameter_and_a_login_share_one_field() {
    for (login, header) in [("Basic", BASIC), ("OAuth", BEARER)] {
        for required in [false, true] {
            let run = async |scheme: &str, held: &[&str], input: &str| {
                let mut api = description(Some(&json!([{login: []}])));
                api["schemes"] = json!([scheme]);
                api["paths"]["/things"]["get"]["parameters"] = json!([{"name": "Authorization",
                    "in": "header", "type": "string", "required": required}]);
                let binding = json!({"path": "/things", "method": "get"});
                let context = holding(&format!("{scheme}://api.example.test"), held);
                let data = sdk::source_data(&api, None);
                let request = sdk::request(KIND_20, &data, &binding, Some(&context));
                let seen = Rc::default();
                let provider = OpenApi::default().with_transport(host(&seen, Reply::Status(204)));
                let (result, _) = sdk::diagnosed(&provider, request, &[input]).await;
                let sent = seen.borrow().clone();
                (result.map_err(|error| error.code().to_owned()), sent)
            };
            let case = format!("{login}, required {required}");
            let supplied = r#"{"header":{"Authorization":"Custom x"}}"#;
            for held in [&[][..], &[login]] {
                let (_, sent) = run("https", held, supplied).await;
                assert_eq!(
                    sent,
                    [get(PLAIN, &[("authorization", "Custom x")])],
                    "{case}"
                );
            }
            let (_, sent) = run("https", &[login], "{}").await;
            assert_eq!(sent, [get(PLAIN, &[header])], "{case}");
            let (result, sent) = run("https", &[], "{}").await;
            assert_eq!(result.unwrap_err(), "CONTEXT_REQUIRED", "{case}");
            assert_eq!(sent, [], "{case}");
            // A parameter does not let a bearer token go over plain HTTP (OA31-102). Its own value
            // is no token, so nothing is left that needs HTTPS.
            if login == "OAuth" {
                let (result, sent) = run("http", &[login], "{}").await;
                assert_eq!(result.unwrap_err(), "ERR_REFUSED", "{case}");
                assert_eq!(sent, [], "{case}");
                let (_, sent) = run("http", &[login], supplied).await;
                let plain = PLAIN.replace("https:", "http:");
                assert_eq!(
                    sent,
                    [get(&plain, &[("authorization", "Custom x")])],
                    "{case}"
                );
            }
        }
    }
}

/// An API key in a place Swagger 2.0 does not define disables its alternative alone, and the
/// reason names the place (OA20-037).
#[tokio::test]
async fn an_api_key_in_another_place_disables_only_its_alternative() {
    let with = |security: Value| {
        let mut api = description(Some(&security));
        api["securityDefinitions"]["Odd"] = json!({"type": "apiKey", "in": "cookie", "name": "s"});
        let binding = json!({"path": "/things", "method": "get"});
        let context = holding(ORIGIN, &["Key"]);
        sdk::request(
            KIND_20,
            &sdk::source_data(&api, None),
            &binding,
            Some(&context),
        )
    };
    sends(
        "beside a key",
        &with(json!([{"Odd": []}, {"Key": []}])),
        &get(PLAIN, &[KEY]),
    )
    .await;
    let (result, sent, why) = call("alone", &with(json!([{"Odd": []}])), Reply::Status(204)).await;
    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
    assert_eq!(sent, []);
    let why = why.unwrap();
    assert!(why.contains(r#""Odd" is in "cookie""#), "{why}");
}

/// What a call does about a required `Authorization` parameter without a value.
enum Then {
    /// Sends these headers, once.
    Sends(&'static [(&'static str, &'static str)]),
    /// Asks for one of these alternatives.
    Asks(&'static [&'static [&'static str]]),
    /// Refuses, naming the parameter.
    Refuses,
}

/// A required parameter says that its field needs a value. It neither chooses a login nor takes
/// the credential of one that was not chosen: without a value of its own it takes a credential of
/// the chosen alternative, and otherwise nothing is sent (OA20-038, OA31-098, OA31-100).
#[tokio::test]
async fn a_required_authorization_parameter_takes_only_the_chosen_logins_credential() {
    use Then::{Asks, Refuses, Sends};
    let either = json!([{"Basic": []}, {"OAuth": ["read"]}]);
    let or_none = json!([{"Basic": []}, {}]);
    let or_key = json!([{"Basic": []}, {"Key": []}]);
    let every = json!([{"Key": []}, {"Basic": []}, {"OAuth": ["read"]}]);
    let pair = json!([{"Basic": [], "Second": []}, {"Key": []}]);
    let rows: Vec<(&Value, Option<Value>, &[&str], Then)> = vec![
        // Basic chosen, only the token of the other login held.
        (
            &either,
            Some(json!(["Basic"])),
            &["OAuth"],
            Asks(&[&["Basic"]]),
        ),
        (
            &either,
            Some(json!(["OAuth"])),
            &["Basic"],
            Asks(&[&["OAuth"]]),
        ),
        (
            &either,
            Some(json!(["Basic"])),
            &["Basic", "OAuth"],
            Sends(&[BASIC]),
        ),
        (
            &either,
            Some(json!(["OAuth"])),
            &["Basic", "OAuth"],
            Sends(&[BEARER]),
        ),
        // Going on without a login chosen, its credential held.
        (&or_none, Some(json!([])), &["Basic"], Refuses),
        (
            &or_none,
            Some(json!(["Basic"])),
            &["Basic"],
            Sends(&[BASIC]),
        ),
        // A key of its own field chosen, a login held.
        (&or_key, Some(json!(["Key"])), &["Basic", "Key"], Refuses),
        (&every, Some(json!(["Key"])), EVERY, Refuses),
        // Only the login that gives the value is held: it is offered and not elected, though
        // every other alternative leaves the field empty.
        (&or_key, None, &["Basic"], Asks(&[&["Basic"]])),
        // No choice: holding one of several logins, or all of them, chooses none, and an
        // alternative that leaves the field empty is not offered.
        (&either, None, &[], Asks(&[&["Basic"], &["OAuth"]])),
        (&either, None, &["Basic"], Asks(&[&["Basic"], &["OAuth"]])),
        (
            &either,
            None,
            &["Basic", "OAuth"],
            Asks(&[&["Basic"], &["OAuth"]]),
        ),
        (&or_none, None, &[], Asks(&[&["Basic"]])),
        (&or_key, None, &["Key"], Asks(&[&["Basic"]])),
        (&every, None, &["Key"], Asks(&[&["Basic"], &["OAuth"]])),
        // Schemes required together.
        (
            &pair,
            Some(json!(["Basic", "Second"])),
            &["Basic", "Second"],
            Sends(&[BASIC, SECOND]),
        ),
        (
            &pair,
            Some(json!(["Basic", "Second"])),
            &["Second", "OAuth"],
            Asks(&[&["Basic", "Second"]]),
        ),
    ];
    for (security, choice, held, then) in rows {
        let case = format!("{security} chosen {choice:?} held {held:?}");
        let mut context = holding(ORIGIN, held);
        if let Some(choice) = &choice {
            context["security"] = choice.clone();
        }
        let with = |required: bool| {
            let mut api = description(Some(security));
            api["paths"]["/things"]["get"]["parameters"] = json!([{"name": "Authorization",
                "in": "header", "type": "string", "required": required}]);
            let binding = json!({"path": "/things", "method": "get"});
            sdk::request(
                KIND_20,
                &sdk::source_data(&api, None),
                &binding,
                Some(&context),
            )
        };
        let request = with(true);
        match then {
            Sends(headers) => sends(&case, &request, &get(PLAIN, headers)).await,
            Asks(alternatives) => {
                // A preflight cannot tell whether the input gives the value.
                let preflight = sdk::checked_preflight(&OpenApi::default(), &request).unwrap();
                assert!(!matches!(preflight, Preflight::Refused(_)), "{case}");
                let (result, sent, _) = call(&case, &request, Reply::Status(204)).await;
                assert_eq!(sent, [], "{case}");
                let challenge = sdk::challenge(&result.unwrap_err());
                let offered: Vec<_> = (sdk::alternatives(&challenge).iter())
                    .map(|a| set(&sdk::selected(a)))
                    .collect();
                let expected: Vec<_> = alternatives.iter().map(|names| set(names)).collect();
                assert_eq!(offered, expected, "{case}");
            }
            Refuses => {
                let (result, sent, why) = call(&case, &request, Reply::Status(204)).await;
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{case}");
                assert_eq!(sent, [], "{case}");
                let why = why.unwrap();
                assert!(
                    why.contains(r#"header parameter "Authorization" is required"#)
                        && !why.contains("bearer token"),
                    "{case}: {why}"
                );
                // An optional parameter is left out, and the choice is sent as it is.
                let (result, sent, _) = call(&case, &with(false), Reply::Status(204)).await;
                assert!(result.is_ok(), "{case}: {result:?}");
                let key = if choice == Some(json!(["Key"])) {
                    &[KEY][..]
                } else {
                    &[]
                };
                assert_eq!(sent, [get(PLAIN, key)], "{case}");
            }
        }
        // Its own value goes as it is, whatever is held, under any choice that can be used.
        if choice.is_some() {
            let seen = Rc::default();
            let provider = OpenApi::default().with_transport(host(&seen, Reply::Status(204)));
            let own = r#"{"header":{"Authorization":"Custom x"}}"#;
            let (result, _) = sdk::diagnosed(&provider, request, &[own]).await;
            for sent in seen.borrow().iter() {
                let fields: Vec<_> = (sent.headers.iter())
                    .filter(|(name, _)| name == "authorization")
                    .map(|(_, value)| value.as_str())
                    .collect();
                assert_eq!(fields, ["Custom x"], "{case}");
            }
            assert_eq!(result.is_ok(), seen.borrow().len() == 1, "{case}");
        }
    }
}

/// Over plain HTTP a chosen key is refused for the parameter it leaves empty, whatever else is
/// held, never for a token nobody chose.
#[tokio::test]
async fn a_token_that_was_not_chosen_is_no_reason_over_plain_http() {
    let security = json!([{"OAuth": ["read"]}, {"Key": []}]);
    let mut api = description(Some(&security));
    api["schemes"] = json!(["http"]);
    api["paths"]["/things"]["get"]["parameters"] =
        json!([{"name": "Authorization", "in": "header", "type": "string", "required": true}]);
    let mut context = holding(ELSEWHERE[2], &["OAuth", "Key"]);
    context["security"] = json!(["Key"]);
    let binding = json!({"path": "/things", "method": "get"});
    let request = sdk::request(
        KIND_20,
        &sdk::source_data(&api, None),
        &binding,
        Some(&context),
    );
    let (result, sent, why) = call("key", &request, Reply::Status(204)).await;
    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
    assert_eq!(sent, []);
    let why = why.unwrap();
    assert!(
        why.contains(r#""Authorization" is required"#) && !why.contains("token"),
        "{why}"
    );
}

/// A 401 offers no login that would leave the required parameter empty, and each login keeps the
/// description of its own scheme.
#[tokio::test]
async fn each_offered_login_is_described_by_its_own_scheme() {
    let mut api = description(Some(
        &json!([{"Key": []}, {"Basic": []}, {"OAuth": ["read"]}]),
    ));
    api["paths"]["/things"]["get"]["parameters"] =
        json!([{"name": "Authorization", "in": "header", "type": "string", "required": true}]);
    for (name, said) in [
        ("Basic", "The office login."),
        ("OAuth", "The partner login."),
    ] {
        api["securityDefinitions"][name]["description"] = json!(said);
    }
    let binding = json!({"path": "/things", "method": "get"});
    let data = sdk::source_data(&api, None);
    let mut chosen = holding(ORIGIN, &["Basic"]);
    chosen["security"] = json!(["Basic"]);
    for (context, reply) in [
        (None, Reply::Status(204)),
        (Some(&chosen), Reply::Status(401)),
    ] {
        let request = sdk::request(KIND_20, &data, &binding, context);
        let (result, sent, _) = call("described", &request, reply).await;
        assert_eq!(sent.len(), usize::from(context.is_some()));
        let challenge = sdk::challenge(&result.unwrap_err());
        let offered = sdk::alternatives(&challenge);
        assert_eq!(offered.len(), 2, "{challenge}");
        for (alternative, (own, other)) in offered.iter().zip([
            ("The office login.", "The partner login."),
            ("The partner login.", "The office login."),
        ]) {
            let text = alternative.to_string();
            assert!(text.contains(own) && !text.contains(other), "{text}");
        }
    }
}

/// The question for a chosen login names the scheme whose credential is missing, and not one that is
/// held.
#[tokio::test]
async fn a_chosen_login_names_the_credential_it_still_needs() {
    let security = json!([{"Basic": [], "Second": []}, {"Key": []}]);
    let mut context = holding(ORIGIN, &["Second", "Key"]);
    context["security"] = json!(["Basic", "Second"]);
    let request = request(Some(&security), Some(&context));
    let challenge = asks("half held", &request, &[&["Basic", "Second"]]).await;
    assert_eq!(
        challenge["message"],
        "Supply what the chosen security alternative still needs, the credential for \"Basic\", for https://api.example.test."
    );
}

/// A stored key that is empty cannot supply a declared query parameter that admits no empty value
/// (OA20-024). The refusal names the scheme and the parameter and points to the credential, since
/// the input is not at fault. The input's own value takes the key's place.
#[tokio::test]
async fn an_empty_stored_key_is_refused_at_the_credential() {
    for (required, permitted) in [(true, false), (false, false), (true, true)] {
        let mut api = description(Some(&json!([{"Query": []}, {"Key": []}])));
        let mut parameter =
            json!({"name": "api_key", "in": "query", "type": "string", "required": required});
        if permitted {
            parameter["allowEmptyValue"] = json!(true);
        }
        api["paths"]["/things"]["get"]["parameters"] = json!([parameter]);
        let context = json!({"security": ["Query"], "credentials": {ORIGIN: {"Query": ""}}});
        let request = sdk::request(
            KIND_20,
            &sdk::source_data(&api, None),
            &json!({"path": "/things", "method": "get"}),
            Some(&context),
        );
        let case = format!("required {required}, permitted {permitted}");
        let run = async |input: &str| {
            let seen = Rc::default();
            let provider = OpenApi::default().with_transport(host(&seen, Reply::Status(204)));
            let (result, why) = sdk::diagnosed(&provider, request.clone(), &[input]).await;
            let sent = seen.borrow().clone();
            (result.map(drop), sent, why)
        };
        // Only a call knows whether the input gives the value.
        let preflight = sdk::checked_preflight(&OpenApi::default(), &request).unwrap();
        assert!(
            matches!(preflight, Preflight::Ready),
            "{case}: {preflight:?}"
        );
        let (result, sent, why) = run("{}").await;
        if permitted {
            assert!(result.is_ok(), "{case}: {result:?}");
            assert_eq!(sent, [get(&format!("{PLAIN}?api_key="), &[])], "{case}");
        } else {
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{case}");
            assert_eq!(sent, [], "{case}");
            let why = why.unwrap();
            let refusal = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(refusal.code(), "credential-unsendable", "{case}");
            assert_eq!(
                (refusal.remedy().kind(), refusal.remedy().target()),
                ("context", "/credentials/https:~1~1api.example.test/Query"),
                "{case}"
            );
            let said = refusal.message().unwrap_or_default();
            assert!(
                said.contains(r#"security scheme "Query""#)
                    && said.contains(r#"query parameter "api_key""#),
                "{case}: {said}"
            );
        }
        let (result, sent, _) = run(r#"{"query":{"api_key":"own"}}"#).await;
        assert!(result.is_ok(), "{case}: {result:?}");
        assert_eq!(sent, [get(&format!("{PLAIN}?api_key=own"), &[])], "{case}");
    }
}
