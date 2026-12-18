//! Context admission: the kinds read three context members, `server`, `security` and
//! `credentials`, with no kind prefix; other members carry no meaning. Whenever the adapter
//! reads the context, a context over `Options.context_bytes`, or one whose members the
//! kinds cannot read, refuses before any challenge or request: a `credentials` key that is
//! not a canonical origin never counts as absent. The SDK admits no context that repeats a
//! member name, so such a context never reaches an attempt. Secured and unsecured
//! operations agree. Every invocation reads a supplied context, since `server` applies even
//! with one server; without a context nothing is checked.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings::JsonValue;
use openbindings_invocation::{CarrierErrorKind, Context, InvocationError};
use openbindings_openapi::{KIND_30, KIND_31, OpenApi, Options, Preflight};
use serde_json_compat::{Value, json};
use wire::{Seen, Source, Wire, host, source};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];
const A: &str = "https://a.example.test";
const B: &str = "https://b.example.test";
const ONLY: &str = "https://only.example.test";

/// `/open` and `/secured` share two servers; `/one` has one server.
fn document(version: &str) -> Value {
    let empty = json!({"204": {"description": "empty"}});
    json!({
        "openapi": version,
        "info": {"title": "Context admission", "version": "1"},
        "servers": [{"url": A}, {"url": B}],
        "components": {"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}},
        "paths": {
            "/open": {"get": {"responses": empty}},
            "/secured": {"get": {"security": [{"Token": []}], "responses": empty}},
            "/one": {"get": {"servers": [{"url": ONLY}], "responses": empty}}
        }
    })
}

/// Invoke one binding with one input value and a context given as JSON text. Returns
/// what reached the host.
async fn send(
    options: Options,
    src: &Source,
    path: &str,
    method: &str,
    input: &str,
    context: Option<&str>,
) -> Result<Vec<Wire>, InvocationError> {
    let seen = Seen::default();
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(host(seen.clone()));
    let mut request = sdk::request(
        &src.kind,
        &src.data,
        &json!({"path": path, "method": method}),
        None,
    );
    if let Some(text) = context {
        request = request.with_context(Context::try_from(JsonValue::parse(text).unwrap()).unwrap());
    }
    let (values, outcome) = sdk::drive(&provider, request, &[input]).await;
    assert!(values.is_empty(), "an empty response emits no value");
    let seen = seen.borrow().clone();
    match outcome {
        Ok(()) => Ok(seen),
        Err(error) => {
            assert!(seen.is_empty(), "a refusal or challenge precedes the host");
            Err(error)
        }
    }
}
/// A context that repeats a member name at any depth never becomes an attempt's context:
/// the SDK refuses to admit it, so no request can carry it to the host.
fn unadmitted(context: &str) {
    let parsed = JsonValue::parse(context).unwrap();
    assert!(parsed.has_duplicate_names(), "{context}");
    assert!(matches!(
        Context::try_from(parsed),
        Err(error) if error.kind() == CarrierErrorKind::DuplicateMember
    ));
}
/// What `/secured` needs to send to `A`: the server and a credential for its origin.
fn secured() -> String {
    json!({"server": {"url": A}, "credentials": {A: {"Token": "fixture-token"}}}).to_string()
}

#[tokio::test]
async fn a_repeated_server_member_refuses() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        // Read first-wins, either name would choose a destination.
        for (first, second) in [(A, B), (B, A)] {
            unadmitted(&format!(
                r#"{{"server":{{"url":"{first}"}},"server":{{"url":"{second}"}}}}"#
            ));
            unadmitted(&format!(
                r#"{{"server":{{"url":"{first}","url":"{second}"}}}}"#
            ));
        }
        // Named once, `server` decides.
        let context = json!({"server": {"url": B}}).to_string();
        let wires = send(
            Options::default(),
            &src,
            "/open",
            "get",
            "{}",
            Some(&context),
        )
        .await
        .unwrap();
        assert_eq!(wires[0].target, format!("{B}/open"));
    }
}

#[tokio::test]
async fn a_repeated_security_or_credential_member_refuses() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        unadmitted(&format!(
            r#"{{"server":{{"url":"{A}"}},"security":["Token"],"security":[],"credentials":{{"{A}":{{"Token":"t"}}}}}}"#
        ));
        unadmitted(&format!(
            r#"{{"server":{{"url":"{A}"}},"credentials":{{"{A}":{{"Token":"t"}},"{A}":{{"Token":"u"}}}}}}"#
        ));
        unadmitted(&format!(
            r#"{{"server":{{"url":"{A}"}},"credentials":{{"{A}":{{"Token":"t","Token":"u"}}}}}}"#
        ));
        let wires = send(
            Options::default(),
            &src,
            "/secured",
            "get",
            "{}",
            Some(&secured()),
        )
        .await
        .unwrap();
        assert_eq!(
            wires[0].header("authorization"),
            Some("Bearer fixture-token")
        );
    }
}

/// `username` with its `n` escaped, as JSON text spells it.
const ESCAPED_USERNAME: &str = concat!("user", "\\", "u006eame");

#[tokio::test]
async fn basic_credential_member_names_compare_decoded() {
    assert_eq!(ESCAPED_USERNAME.as_bytes(), b"user\x5Cu006eame");
    for (kind, version) in KINDS {
        let mut api = document(version);
        api["components"]["securitySchemes"]["Login"] = json!({"type": "http", "scheme": "basic"});
        api["paths"]["/basic"] = json!({"get": {"security": [{"Login": []}],
            "responses": {"204": {"description": "empty"}}}});
        let src = source(kind, &api, None);
        let provider = OpenApi::new(Options::default()).unwrap();
        let binding = json!({"path": "/basic", "method": "get"});
        let context = |login: &str| {
            let text = format!(
                r#"{{"server":{{"url":"{A}"}},"credentials":{{"{A}":{{"Login":{login}}}}}}}"#
            );
            Context::try_from(JsonValue::parse(text).unwrap())
        };
        // An escaped spelling of a member name is that name.
        for (case, login) in [
            r#"{"username":"u","password":"p"}"#.to_owned(),
            format!(r#"{{"{ESCAPED_USERNAME}":"u","password":"p"}}"#),
        ]
        .iter()
        .enumerate()
        {
            let request = sdk::request(&src.kind, &src.data, &binding, None)
                .with_context(context(login).unwrap());
            let preflight = sdk::checked_preflight(&provider, &request);
            assert!(
                matches!(preflight, Ok(Preflight::Ready)),
                "{version} case {case}"
            );
        }
        // Repeated under an escaped and a plain spelling, a member is repeated, and the SDK
        // admits no context that repeats one.
        for (case, login) in [
            format!(r#"{{"username":"u","{ESCAPED_USERNAME}":"v"}}"#),
            format!(r#"{{"username":"u","{ESCAPED_USERNAME}":"v","password":"p"}}"#),
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(
                context(login).err().map(|error| error.kind()),
                Some(CarrierErrorKind::DuplicateMember),
                "{version} case {case}"
            );
        }
    }
}

#[tokio::test]
async fn secured_and_unsecured_operations_agree() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        let good = secured();
        let unrelated = format!(r#"{{"x-note":{{"a":1,"a":2}},{}"#, &good[1..]);
        unadmitted(&unrelated);
        // Without the defect both operations send.
        for path in ["/open", "/secured"] {
            let wires = send(Options::default(), &src, path, "get", "{}", Some(&good))
                .await
                .unwrap();
            assert_eq!(wires[0].target, format!("{A}{path}"));
        }
        // The same size limit applies to both, exactly at `Options.context_bytes`.
        for (limit, admitted) in [(good.len(), true), (good.len() - 1, false)] {
            let mut options = Options::default();
            options.context_bytes = limit;
            for path in ["/open", "/secured"] {
                let result = send(options.clone(), &src, path, "get", "{}", Some(&good)).await;
                match admitted {
                    true => assert_eq!(result.unwrap().len(), 1),
                    false => assert_eq!(result.unwrap_err().code(), "ERR_REFUSED"),
                }
            }
        }
    }
}

#[tokio::test]
async fn members_the_kinds_cannot_read_refuse_before_any_challenge() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        // Each would otherwise meet the server challenge `/open` and `/secured` raise
        // without a `server`; a context the kinds cannot read is refused first, secured or
        // not.
        for context in [
            json!({"server": "https://a.example.test"}),
            json!({"server": {"url": 7}}),
            json!({"server": {"variables": {"region": 1}}}),
            json!({"server": {"variables": []}}),
            json!({"server": {"href": A}}),
            // A base URL must be an absolute http or https URL with no userinfo, query or
            // fragment, and replaces the effective servers, so nothing may stand beside it.
            json!({"server": {"baseUrl": 7}}),
            json!({"server": {"baseUrl": "/relative"}}),
            json!({"server": {"baseUrl": "ftp://mine.example.test"}}),
            json!({"server": {"baseUrl": "https://user@mine.example.test"}}),
            json!({"server": {"baseUrl": "https://mine.example.test/?a=1"}}),
            json!({"server": {"baseUrl": "https://mine.example.test/#top"}}),
            json!({"server": {"baseUrl": "https://mine.example.test", "url": A}}),
            json!({"server": {"baseUrl": "https://mine.example.test", "variables": {}}}),
            json!({"security": "Token"}),
            json!({"security": [1]}),
            json!({"security": ["Token", "Token"]}),
            json!({"credentials": []}),
            json!({"credentials": {A: "fixture-token"}}),
            // A key that is not a canonical origin never counts as absent: a path, which
            // would otherwise widen to the origin, a trailing slash, a default port, an
            // uppercase host, userinfo, or no origin at all.
            json!({"credentials": {"https://a.example.test/tenant-a": {"Token": "t"}}}),
            json!({"credentials": {"https://a.example.test/": {"Token": "t"}}}),
            json!({"credentials": {"https://a.example.test:443": {"Token": "t"}}}),
            json!({"credentials": {"https://A.example.test": {"Token": "t"}}}),
            json!({"credentials": {"https://user@a.example.test": {"Token": "t"}}}),
            json!({"credentials": {"Token": {"Token": "t"}}}),
        ] {
            for path in ["/open", "/secured"] {
                let error = send(
                    Options::default(),
                    &src,
                    path,
                    "get",
                    "{}",
                    Some(&context.to_string()),
                )
                .await
                .unwrap_err();
                assert_eq!(error.code(), "ERR_REFUSED", "{version} {path} {context}");
            }
        }
    }
}

#[tokio::test]
async fn other_members_carry_no_meaning() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        // The earlier kind-qualified configuration points, and any other member, choose
        // nothing: the server is still asked for.
        let earlier = kind.replace(".r3", ".r2");
        let context = json!({
            "configuration": {format!("{earlier}.server"): {"url": B}},
            "x-trace": {"id": 1},
            "headers": {"Authorization": "Bearer elsewhere"}
        });
        let error = send(
            Options::default(),
            &src,
            "/open",
            "get",
            "{}",
            Some(&context.to_string()),
        )
        .await
        .unwrap_err();
        assert_eq!(sdk::server_choices(&sdk::challenge(&error)), [A, B]);
        // A canonical origin of another scheme is a key the kinds can read, holding nothing
        // for this destination.
        let other =
            json!({"server": {"url": A}, "credentials": {"wss://a.example.test": {"Token": "t"}}});
        assert!(
            send(
                Options::default(),
                &src,
                "/open",
                "get",
                "{}",
                Some(&other.to_string())
            )
            .await
            .is_ok()
        );
    }
}

#[tokio::test]
async fn without_a_context_nothing_is_checked() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        let mut options = Options::default();
        options.context_bytes = 0;
        let wires = send(options.clone(), &src, "/one", "get", "{}", None)
            .await
            .unwrap();
        assert_eq!(wires[0].target, format!("{ONLY}/one"));
        // An empty context is read, and is over a zero limit.
        assert_eq!(
            send(options, &src, "/one", "get", "{}", Some("{}"))
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
    }
}

#[tokio::test]
async fn a_string_holding_an_unpaired_surrogate_refuses_rather_than_counting_as_absent() {
    // A member the kinds read that holds a string with an unpaired surrogate cannot be sent
    // (OA31-127), and so cannot a credential in such a string under the destination origin,
    // for any scheme the effective security names: none is read as absent, so neither the
    // one server, a variable's default nor another alternative stands in.
    for (kind, version) in KINDS {
        let mut document = document(version);
        document["paths"]["/variable"] = json!({"get": {
            "servers": [{"url": "https://{region}.example.test", "variables": {"region": {"default": "us"}}}],
            "responses": {"204": {"description": "empty"}}
        }});
        document["paths"]["/either"] = json!({"get": {
            "servers": [{"url": ONLY}],
            "security": [{"Token": []}, {"Key": []}, {}],
            "responses": {"204": {"description": "empty"}}
        }});
        document["components"]["securitySchemes"]["Key"] =
            json!({"type": "apiKey", "in": "header", "name": "X-Key"});
        let src = source(kind, &document, None);
        for (path, context) in [
            ("/one", r#"{"server":{"url":"\uD800"}}"#),
            (
                "/variable",
                r#"{"server":{"variables":{"region":"\uDC00"}}}"#,
            ),
            (
                "/either",
                r#"{"credentials":{"https://only.example.test":{"Key":"\uD800x"}}}"#,
            ),
            (
                "/either",
                r#"{"security":[],"credentials":{"https://only.example.test":{"Token":"a\uDBFF"}}}"#,
            ),
            // Every string the kinds read refuses, keys included, under every origin and
            // scheme name, not only the destination's and the effective security's.
            (
                "/either",
                r#"{"credentials":{"https://only.example.test":{"Tok\uD800en":"secret"}}}"#,
            ),
            (
                "/either",
                r#"{"credentials":{"https://other.example.test":{"K":"\uD800"}}}"#,
            ),
            (
                "/one",
                r#"{"credentials":{"https://other.example.test":{"\uDC00":"x"}}}"#,
            ),
            (
                "/one",
                r#"{"credentials":{"https://only.example.test":{"Basic":{"username":"u","password":"\uD800"}}}}"#,
            ),
            (
                "/one",
                r#"{"credentials":{"https://only.example.test":{"Other":{"\uD800":"x"}}}}"#,
            ),
            (
                "/one",
                r#"{"credentials":{"https://only.example.test":{"Other":["a","\uDFFF"]}}}"#,
            ),
        ] {
            let outcome = send(Options::default(), &src, path, "get", "{}", Some(context)).await;
            assert_eq!(
                outcome.unwrap_err().code(),
                "ERR_REFUSED",
                "{version} {path} {context}"
            );
        }
        // The same members in decodable strings proceed.
        for (path, context) in [
            ("/one", format!(r#"{{"server":{{"url":"{ONLY}"}}}}"#)),
            (
                "/variable",
                r#"{"server":{"variables":{"region":"eu"}}}"#.to_owned(),
            ),
            ("/either", r#"{"security":[]}"#.to_owned()),
            // Credentials the call does not use, in decodable strings, are no defect.
            (
                "/either",
                r#"{"credentials":{"https://other.example.test":{"K":"x","B":{"username":"u","password":"p"},"N":[1,{"a":"b"}]}}}"#
                    .to_owned(),
            ),
        ] {
            let sent = send(Options::default(), &src, path, "get", "{}", Some(&context))
                .await
                .unwrap();
            assert_eq!(sent.len(), 1, "{version} {path}");
        }
    }
}
