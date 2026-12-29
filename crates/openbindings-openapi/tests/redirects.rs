//! Redirects. A 301, 302, 303, 307 or 308 with a usable `Location` is followed, up to 20
//! times, each hop a separate `Transport::execute` call: 303 makes every method but GET and
//! HEAD a GET without content, 301 and 302 turn POST into GET without content, and
//! otherwise the method and content are repeated, a 3.1 GET's content on a 303 included.
//! Credentials stay on the original origin. An https to http hop, a 3xx
//! without `Location` and an unusable `Location` are not followed: that 3xx is the final
//! response, a non-2xx no `failure` maps. More redirects than the limit, incomplete header
//! evidence and an opaque redirect are exchange failures.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Diagnostic, Header, Outcome,
    diagnostics::Code,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::JsonValue;
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, CancellationToken, InvocationError, OutputEvent,
};
use openbindings_openapi::{CODE_STATUS, KIND_30, KIND_31, OpenApi, Options};
use serde_json_compat::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    error::Error,
    future::Future,
    pin::Pin,
    rc::Rc,
    sync::Arc,
};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];
const ORIGIN: &str = "https://api.example.test";
const FAILED: &str = "ERR_EXECUTION_FAILED";
const OK: &str = r#"{"ok":true}"#;

/// A source of `kind`: its label and its data's JSON text.
struct Source {
    kind: &'static str,
    data: String,
}
fn source(kind: &'static str, version: &str) -> Source {
    let ok = json!({"200": {"description": "ok"}});
    let body = json!({"content": {"application/json": {}}});
    let document = json!({
        "openapi": version,
        "info": {"title": "Redirects", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {
            "Token": {"type": "http", "scheme": "bearer"},
            "Key": {"type": "apiKey", "in": "header", "name": "X-Key"},
            "Query": {"type": "apiKey", "in": "query", "name": "api_key"}
        }},
        "paths": {
            "/items": {
                "get": {"responses": ok},
                "post": {"requestBody": body, "responses": ok},
                "put": {"requestBody": body, "responses": ok},
                "patch": {"requestBody": body, "responses": ok},
                "delete": {"responses": ok}
            },
            "/token": {"get": {"security": [{"Token": []}], "responses": ok}},
            "/key": {"get": {"security": [{"Key": []}], "responses": ok}},
            "/query": {"get": {"security": [{"Query": []}], "responses": ok}}
        }
    });
    Source {
        kind,
        data: json!({"document": document.to_string()}).to_string(),
    }
}

/// One request as the host saw it.
#[derive(Clone, Debug, PartialEq)]
struct Hop {
    method: String,
    target: String,
    /// Lowercased names with their values, in order.
    headers: Vec<(String, String)>,
    body: Option<String>,
}
impl Hop {
    fn of(request: &PreparedRequest) -> Self {
        Self {
            method: request.method().as_str().to_owned(),
            target: request.target().to_owned(),
            headers: request
                .headers()
                .iter()
                .map(|h| {
                    (
                        h.name().to_ascii_lowercase(),
                        String::from_utf8_lossy(h.value()).into_owned(),
                    )
                })
                .collect(),
            body: request
                .body()
                .map(|b| String::from_utf8(b.to_vec()).unwrap()),
        }
    }
    fn header(&self, name: &str) -> Option<&str> {
        let mut values = self.headers.iter().filter(|(n, _)| n == name);
        let value = values.next().map(|(_, v)| v.as_str());
        assert!(values.next().is_none(), "one {name} header at most");
        value
    }
}

/// One response as a host delivers it.
#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<Header>,
    body: &'static str,
    state: BodyState,
    /// The host's report of a transport failure, if it had one.
    failure: Option<&'static str>,
    delivery: HeaderDelivery,
    opaque: bool,
}
impl Reply {
    fn status(status: u16) -> Self {
        Self {
            status,
            headers: vec![],
            body: "",
            state: BodyState::Complete,
            failure: None,
            delivery: HeaderDelivery::Complete,
            opaque: false,
        }
    }
    /// A 200 with a JSON value.
    fn ok() -> Self {
        Self {
            body: OK,
            ..Self::status(200)
        }
        .header("content-type", "application/json")
    }
    /// A redirect status with one `Location`.
    fn to(status: u16, location: &str) -> Self {
        Self::status(status).header("location", location)
    }
    fn header(mut self, name: &str, value: impl AsRef<[u8]>) -> Self {
        self.headers.push(Header::new(name, value));
        self
    }
    fn result(self) -> TransportResult {
        let mut response = ResponseInput::new(
            self.status,
            self.headers,
            Arc::from(self.body.as_bytes()),
            self.state,
            Provenance::Wire,
        );
        response.header_delivery = self.delivery;
        response.opaque_redirect = self.opaque;
        TransportResult {
            upload: UploadState::Complete,
            response: Some(response),
            error_detail: self.failure.map(Arc::from),
        }
    }
}

/// What reached the host: every `Transport::execute` entry, and every request that
/// reached the HTTP callback after the client's admission.
#[derive(Default)]
struct Log {
    diagnostic: RefCell<Option<sdk::Diagnostic>>,
    executed: RefCell<Vec<Hop>>,
    dispatched: RefCell<Vec<Hop>>,
}
impl Log {
    fn executed(&self) -> usize {
        self.executed.borrow().len()
    }
    fn dispatched(&self) -> Vec<Hop> {
        self.dispatched.borrow().clone()
    }
}

type Host = Box<dyn Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>>>;

/// A host that answers each request with the next reply, in order.
fn host(log: &Rc<Log>, replies: Vec<Reply>) -> Host {
    let log = log.clone();
    let replies = Rc::new(RefCell::new(VecDeque::from(replies)));
    Box::new(move |request, cancellation| {
        log.executed.borrow_mut().push(Hop::of(&request));
        let reply = replies
            .borrow_mut()
            .pop_front()
            .expect("a reply for each hop");
        let log = log.clone();
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        log.dispatched.borrow_mut().push(Hop::of(&wire));
                        reply.result()
                    },
                )
                .await
        })
    })
}

/// Invoke one binding with one input value and return its output text, if any.
async fn call<P: BindingInvoker>(
    provider: &P,
    source: &Source,
    path: &str,
    method: &str,
    input: &str,
    context: Option<&Value>,
    control: &CancellationToken,
) -> Result<Option<String>, InvocationError> {
    let binding = json!({"path": path, "method": method});
    let request = sdk::request(source.kind, &source.data, &binding, context);
    let (values, outcome) = sdk::drive_with(provider, request, &[input], control.clone()).await;
    assert!(values.len() <= 1, "at most one value");
    outcome?;
    Ok(values.into_iter().next())
}

/// Run one invocation against scripted replies, returning its result and the log.
async fn run(
    source: &Source,
    path: &str,
    method: &str,
    input: &str,
    context: Option<&Value>,
    replies: Vec<Reply>,
) -> (Result<Option<String>, InvocationError>, Rc<Log>) {
    run_with(
        Options::default(),
        source,
        path,
        method,
        input,
        context,
        replies,
    )
    .await
}
async fn run_with(
    options: Options,
    source: &Source,
    path: &str,
    method: &str,
    input: &str,
    context: Option<&Value>,
    replies: Vec<Reply>,
) -> (Result<Option<String>, InvocationError>, Rc<Log>) {
    let log = Rc::new(Log::default());
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(host(&log, replies));
    let binding = json!({"path": path, "method": method});
    let request = sdk::request(source.kind, &source.data, &binding, context);
    let (result, diagnostic) = sdk::diagnosed(&provider, request, &[input]).await;
    log.diagnostic.replace(diagnostic);
    (result.map(|values| values.into_iter().next()), log)
}

fn failed(result: Result<Option<String>, InvocationError>) {
    let error = result.unwrap_err();
    assert_eq!(error.code(), FAILED);
    assert!(error.data().is_none());
}
/// A final 3xx that no `failure` maps completes with the kind's status code, and no data.
fn unmapped(result: Result<Option<String>, InvocationError>) {
    let error = result.unwrap_err();
    assert_eq!(error.code(), CODE_STATUS);
    assert!(error.data().is_none());
}

#[tokio::test]
async fn each_redirect_status_applies_its_method_and_content_rule() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        for status in [301, 302, 303, 307, 308] {
            for method in ["get", "post", "put", "patch", "delete"] {
                let content = matches!(method, "post" | "put" | "patch");
                let input = if content { r#"{"body":{"n":1}}"# } else { "{}" };
                let (result, log) = run(
                    &src,
                    "/items",
                    method,
                    input,
                    None,
                    vec![Reply::to(status, "/moved"), Reply::ok()],
                )
                .await;
                let case = format!("{version} {status} {method}");
                assert_eq!(result.unwrap().as_deref(), Some(OK), "{case}");
                let hops = log.dispatched();
                assert_eq!(hops.len(), 2, "{case}");
                assert_eq!(log.executed(), 2, "{case}");
                let (first, next) = (&hops[0], &hops[1]);
                assert_eq!(first.target, format!("{ORIGIN}/items"), "{case}");
                assert_eq!(next.target, format!("{ORIGIN}/moved"), "{case}");
                // 303 makes every method but GET and HEAD a GET without content; 301 and 302
                // do so for POST.
                let to_get = (status == 303 && method != "get")
                    || (matches!(status, 301 | 302) && method == "post");
                let method = method.to_ascii_uppercase();
                if to_get {
                    assert_eq!(next.method, "GET", "{case}");
                    assert_eq!(next.body, None, "{case}");
                    assert_eq!(next.header("content-type"), None, "{case}");
                } else {
                    assert_eq!(next.method, method, "{case}");
                    assert_eq!(next.body, first.body, "{case}");
                    assert_eq!(
                        next.header("content-type"),
                        first.header("content-type"),
                        "{case}"
                    );
                }
                if content {
                    assert_eq!(first.body.as_deref(), Some(r#"{"n":1}"#), "{case}");
                    assert_eq!(first.header("content-type"), Some("application/json"));
                }
            }
        }
    }
}

#[tokio::test]
async fn a_chain_of_hops_follows_each_location_in_turn() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        let (result, log) = run(
            &src,
            "/items",
            "post",
            r#"{"body":{"n":1}}"#,
            None,
            vec![
                Reply::to(307, "https://api.example.test/a"),
                // Relative to the previous target.
                Reply::to(308, "b?q=1"),
                Reply::to(301, "https://other.example.test/c"),
                // The fragment is not part of the next target.
                Reply::to(303, "/d#part"),
                Reply {
                    body: "done",
                    ..Reply::status(200)
                }
                .header("content-type", "text/plain"),
            ],
        )
        .await;
        // The final response is read under the response rules.
        assert_eq!(result.unwrap().as_deref(), Some(r#""done""#), "{version}");
        let hops: Vec<_> = log
            .dispatched()
            .into_iter()
            .map(|h| (h.method, h.target, h.body))
            .collect();
        let body = Some(r#"{"n":1}"#.to_owned());
        assert_eq!(
            hops,
            [
                ("POST".into(), format!("{ORIGIN}/items"), body.clone()),
                ("POST".into(), format!("{ORIGIN}/a"), body.clone()),
                ("POST".into(), format!("{ORIGIN}/b?q=1"), body),
                ("GET".into(), "https://other.example.test/c".into(), None),
                ("GET".into(), "https://other.example.test/d".into(), None),
            ],
            "{version}"
        );
        assert_eq!(log.executed(), 5);
        let (result, log) = run(
            &src,
            "/items",
            "get",
            "{}",
            None,
            vec![Reply::to(302, "/a"), Reply::to(307, "/b"), Reply::ok()],
        )
        .await;
        assert_eq!(result.unwrap().as_deref(), Some(OK));
        assert_eq!(log.executed(), 3);
        assert_eq!(log.dispatched().len(), 3);
    }
}

#[tokio::test]
async fn redirect_limits_belong_to_the_host_and_never_authorize_a_retry() {
    use openbindings_openapi::{KIND_20, KIND_32};

    let swagger = json!({
        "swagger": "2.0", "info": {"title": "Redirects", "version": "1"},
        "host": "api.example.test", "schemes": ["https"],
        "paths": {"/items": {"get": {"responses": {"200": {"description": "ok"}}}}}
    });
    for src in [
        Source {
            kind: KIND_20,
            data: json!({"document": swagger.to_string()}).to_string(),
        },
        source(KIND_30, "3.0.4"),
        source(KIND_31, "3.1.2"),
        source(KIND_32, "3.2.1"),
    ] {
        for configured in [0, 2, 20, 25] {
            let mut options = Options::default();
            options.limits.redirects = configured;
            let limit = configured.min(20);
            let replies = (0..=limit)
                .map(|n| Reply::to(307, &format!("/hop/{n}")))
                .collect();
            let (result, log) = run_with(options, &src, "/items", "get", "{}", None, replies).await;
            failed(result);
            assert_eq!(log.executed(), limit + 1);
            let hops = log.dispatched();
            assert_eq!(hops.len(), limit + 1);
            assert_eq!(hops[0].target, format!("{ORIGIN}/items"));
            for (n, hop) in hops[1..].iter().enumerate() {
                assert_eq!(hop.target, format!("{ORIGIN}/hop/{n}"));
            }
            let reported = log.diagnostic.borrow();
            let why = sdk::openapi(reported.as_ref().unwrap());
            assert_eq!(why.limit(), Some("limits.redirects"));
            assert_eq!(why.remedy().kind(), "implementationLimit");
            assert_eq!(why.remedy().target(), "limits.redirects");
            let message = why.to_string();
            assert!(message.contains(&format!("more than {limit} redirects")));
            if limit == 20 {
                assert!(message.contains("more than 20 redirects (OA31-113)"));
                assert!(message.contains("adapter sets the host limit at 20"));
                assert!(message.contains("shorten the redirect chain"));
                assert!(!message.contains("raise"));
            } else {
                assert!(!message.contains("OA31-113"));
                assert!(message.contains("raise limits.redirects up to 20"));
            }
        }
    }
}

#[tokio::test]
async fn twenty_redirects_are_followed_and_a_twenty_first_fails() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        let chain = |redirects: usize| {
            let mut replies: Vec<_> = (0..redirects)
                .map(|n| Reply::to(302, &format!("/hop/{n}")))
                .collect();
            replies.push(Reply::ok());
            replies
        };
        let (result, log) = run(&src, "/items", "get", "{}", None, chain(20)).await;
        assert_eq!(result.unwrap().as_deref(), Some(OK), "{version}");
        assert_eq!(log.executed(), 21);
        assert_eq!(log.dispatched().len(), 21);
        let (result, log) = run(&src, "/items", "get", "{}", None, chain(21)).await;
        failed(result);
        let reported = log.diagnostic.take();
        let why = sdk::openapi(reported.as_ref().unwrap());
        assert_eq!(why.limit(), Some("limits.redirects"));
        assert_eq!(
            why.client_message().as_deref(),
            Some("at least 21 redirects exceed the limit of 20")
        );
        assert_eq!(
            why.source()
                .unwrap()
                .downcast_ref::<Diagnostic>()
                .unwrap()
                .code(),
            Code::Limit
        );
        assert!(why.to_string().contains("more than 20 redirects"));
        assert!(why.response().is_some());
        assert_eq!(
            log.executed(),
            21,
            "the twenty-first redirect is not followed"
        );
        // The limit is the client's `Limits::redirects`, taken from the adapter's options.
        for (limit, redirects, ok) in [(2, 2, true), (2, 3, false), (0, 1, false)] {
            let mut options = Options::default();
            options.limits.redirects = limit;
            let (result, log) =
                run_with(options, &src, "/items", "get", "{}", None, chain(redirects)).await;
            assert_eq!(result.is_ok(), ok, "{limit} {redirects}");
            assert_eq!(log.executed(), limit.min(redirects) + 1);
        }
    }
}

#[tokio::test]
async fn a_host_limit_above_twenty_is_held_at_twenty() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        let chain = |redirects: usize| {
            let mut replies: Vec<_> = (0..redirects)
                .map(|n| Reply::to(302, &format!("/hop/{n}")))
                .collect();
            replies.push(Reply::ok());
            replies
        };
        // This adapter follows at most 20 redirects even with a higher host setting.
        for limit in [21, 1000, usize::MAX] {
            let mut options = Options::default();
            options.limits.redirects = limit;
            let (result, log) = run_with(
                options.clone(),
                &src,
                "/items",
                "get",
                "{}",
                None,
                chain(21),
            )
            .await;
            failed(result);
            assert_eq!(log.executed(), 21, "{version} {limit}");
            let (result, log) =
                run_with(options, &src, "/items", "get", "{}", None, chain(20)).await;
            assert_eq!(result.unwrap().as_deref(), Some(OK), "{version} {limit}");
            assert_eq!(log.executed(), 21, "{version} {limit}");
        }
    }
}

#[tokio::test]
async fn a_body_cut_short_after_the_status_names_the_connection_closure() {
    let reply = Reply {
        state: BodyState::Failed,
        failure: Some("the connection closed before the whole body arrived"),
        ..Reply::ok()
    };
    let (result, log) = run(
        &source(KIND_31, "3.1.2"),
        "/items",
        "get",
        "{}",
        None,
        vec![reply],
    )
    .await;
    failed(result);
    let diagnostic = log.diagnostic.borrow();
    let diagnostic = diagnostic.as_ref().unwrap();
    assert_eq!(
        diagnostic.to_string(),
        "The connection closed before the whole body arrived. Check the response body delivery with the service."
    );
    assert_eq!(log.dispatched().len(), 1);
}

#[tokio::test]
async fn a_redirect_received_with_a_transport_failure_or_truncation_is_not_followed() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        for (method, input, status) in [
            ("post", r#"{"body":{"n":1}}"#, 307),
            ("post", r#"{"body":{"n":1}}"#, 308),
            ("get", "{}", 302),
        ] {
            // Complete headers naming a redirect, then a body the host could not finish:
            // the call is unsuccessful and nothing more is sent.
            for (state, failure) in [
                (BodyState::Failed, Some("response body delivery failed")),
                (BodyState::Truncated, None),
                (BodyState::Complete, Some("response body delivery failed")),
            ] {
                let reply = Reply {
                    body: "moved",
                    state,
                    failure,
                    ..Reply::to(status, "/moved")
                };
                let (result, log) = run(
                    &src,
                    "/items",
                    method,
                    input,
                    None,
                    vec![reply, Reply::ok()],
                )
                .await;
                let case = format!("{version} {method} {status} {state:?} {failure:?}");
                failed(result);
                assert_eq!(log.executed(), 1, "{case}");
                assert_eq!(log.dispatched().len(), 1, "{case}");
            }
        }
    }
}

/// A credential for one scheme, for the original origin.
fn credentials(scheme: &str) -> Value {
    json!({"credentials": {ORIGIN: {scheme: "fixture-credential"}}})
}

#[tokio::test]
async fn credentials_stay_on_the_same_origin_and_never_reach_another() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        for (path, scheme, header, value) in [
            (
                "/token",
                "Token",
                "authorization",
                "Bearer fixture-credential",
            ),
            ("/key", "Key", "x-key", "fixture-credential"),
        ] {
            let context = credentials(scheme);
            let case = format!("{version} {scheme}");
            // The same origin keeps the credential, wherever the path goes.
            let (result, log) = run(
                &src,
                path,
                "get",
                "{}",
                Some(&context),
                vec![
                    Reply::to(302, "/elsewhere"),
                    Reply::to(307, "https://API.example.test:443/again"),
                    Reply::ok(),
                ],
            )
            .await;
            assert_eq!(result.unwrap().as_deref(), Some(OK), "{case}");
            let hops = log.dispatched();
            assert_eq!(hops.len(), 3, "{case}");
            for hop in &hops {
                assert_eq!(hop.header(header), Some(value), "{case} {}", hop.target);
            }
            // Another host or port is another origin: the credential is removed there, and
            // it does not return when a later hop comes back to the original origin.
            for elsewhere in [
                "https://other.example.test/elsewhere",
                "https://api.example.test:8443/elsewhere",
            ] {
                let (result, log) = run(
                    &src,
                    path,
                    "get",
                    "{}",
                    Some(&context),
                    vec![
                        Reply::to(302, elsewhere),
                        Reply::to(302, "https://api.example.test/back"),
                        Reply::ok(),
                    ],
                )
                .await;
                assert_eq!(result.unwrap().as_deref(), Some(OK), "{case} {elsewhere}");
                let hops = log.dispatched();
                assert_eq!(hops.len(), 3, "{case} {elsewhere}");
                assert_eq!(hops[0].header(header), Some(value), "{case}");
                assert_eq!(hops[1].target, elsewhere, "{case}");
                for hop in &hops[1..] {
                    assert_eq!(hop.header(header), None, "{case} {}", hop.target);
                    assert!(
                        hop.headers.iter().all(|(n, _)| n != "authorization"),
                        "{case} {}",
                        hop.target
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn a_followed_redirect_targets_its_location_and_adds_no_query_key() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        let context = credentials("Query");
        // The first request carries the key as a query pair. Followed redirects use
        // Location as given, including unrelated pairs with the same name (OA31-114).
        let (result, log) = run(
            &src,
            "/query",
            "get",
            "{}",
            Some(&context),
            vec![
                Reply::to(302, "/moved?page=2"),
                Reply::to(307, "/again?api_key=fixture-credential&page=3"),
                Reply::to(302, "https://other.example.test/landing?api_key=OTHER"),
                Reply::ok(),
            ],
        )
        .await;
        assert_eq!(result.unwrap().as_deref(), Some(OK), "{version}");
        let targets: Vec<_> = log.dispatched().into_iter().map(|h| h.target).collect();
        assert_eq!(
            targets,
            [
                format!("{ORIGIN}/query?api_key=fixture-credential"),
                format!("{ORIGIN}/moved?page=2"),
                format!("{ORIGIN}/again?api_key=fixture-credential&page=3"),
                "https://other.example.test/landing?api_key=OTHER".to_owned(),
            ],
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_redirect_that_repeats_a_query_credential_is_followed_only_at_its_own_origin() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        let context = credentials("Query");
        let reply = Reply::to(
            307,
            "https://other.example.test/landing?api_key=fixture-credential",
        );
        let (result, log) = run(&src, "/query", "get", "{}", Some(&context), vec![reply]).await;
        unmapped(result);
        {
            let reported = log.diagnostic.borrow();
            let why = sdk::openapi(reported.as_ref().unwrap());
            assert_eq!(
                why.response().unwrap().redirect_origin(),
                Some("https://other.example.test")
            );
            assert!(why.to_string().contains("OA31-113"));
            assert!(!why.to_string().contains("fixture-credential"));
        }
        assert_eq!(log.executed(), 1, "{version}");
        // The key stops at another origin on a later hop too, but not back at its own.
        let back = "https://api.example.test/back?api_key=fixture-credential";
        for (last, followed) in [
            (Reply::ok(), true),
            (
                Reply::to(
                    302,
                    "https://other.example.test/out?api_key=fixture-credential",
                ),
                false,
            ),
        ] {
            let replies = vec![
                Reply::to(307, "https://other.example.test/landing"),
                Reply::to(307, back),
                last,
            ];
            let (result, log) = run(&src, "/query", "get", "{}", Some(&context), replies).await;
            if followed {
                assert_eq!(result.unwrap().as_deref(), Some(OK), "{version}");
            } else {
                unmapped(result);
            }
            let hops = log.dispatched();
            assert_eq!(hops.len(), 3, "{version}");
            assert_eq!(hops[2].target, back, "{version}");
        }
    }
}

#[tokio::test]
async fn a_key_the_path_writes_follows_a_redirect_that_repeats_it() {
    for (kind, version) in KINDS {
        let document = json!({
            "openapi": version,
            "info": {"title": "Published key", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "components": {"securitySchemes": {
                "Query": {"type": "apiKey", "in": "query", "name": "k"}
            }},
            "paths": {"/items?k=public": {"get": {
                "parameters": [{"name": "k", "in": "query", "schema": {"type": "string"}}],
                "security": [{"Query": []}],
                "responses": {"200": {"description": "ok"}}
            }}}
        });
        let src = Source {
            kind,
            data: json!({"document": document.to_string()}).to_string(),
        };
        let go = |to: &str, last| {
            let replies = vec![Reply::to(307, to), last];
            run(&src, "/items?k=public", "get", "{}", None, replies)
        };
        let other = "https://other.example.test/landing?k=public";
        let (result, log) = go(other, Reply::ok()).await;
        assert_eq!(result.unwrap().as_deref(), Some(OK), "{version}");
        assert_eq!(log.dispatched()[1].target, other, "{version}");
        // A 401 after a redirect names the dropped key only when the redirect dropped it.
        for (to, dropped) in [
            ("/landing", true),
            ("https://other.example.test/landing", true),
            ("/landing?%6B=public", false),
        ] {
            let (result, log) = go(to, Reply::status(401)).await;
            unmapped(result);
            let reported = log.diagnostic.borrow();
            let why = reported.as_ref().unwrap().to_string();
            let said = why.contains("left out the API key written in the binding's path");
            assert_eq!(said, dropped, "{version} {to}: {why}");
        }
    }
}

#[tokio::test]
async fn an_https_to_http_redirect_is_the_final_response() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        for status in [301, 302, 303, 307, 308] {
            for location in ["http://api.example.test/items", "http://127.0.0.1/private"] {
                let (result, log) = run(
                    &src,
                    "/items",
                    "get",
                    "{}",
                    None,
                    vec![Reply::to(status, location)],
                )
                .await;
                // The 3xx is read as the final response: a non-2xx, which no `failure`
                // maps, completes unsuccessfully with no data.
                unmapped(result);
                assert_eq!(log.executed(), 1, "{version} {status} {location}");
            }
        }
    }
}

#[tokio::test]
async fn an_unusable_location_is_the_final_response() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        for reply in [
            Reply::to(302, "ftp://api.example.test/items"),
            Reply::to(302, "mailto:someone@example.test"),
            Reply::to(302, "https://user@api.example.test/items"),
            Reply::to(302, "https://[::1/items"),
            Reply::to(302, "https://api.example.test/a b"),
            Reply::to(307, "/a").header("location", "/b"),
            Reply::status(308).header("location", b"/caf\xE9"),
        ] {
            let (result, log) = run(&src, "/items", "get", "{}", None, vec![reply]).await;
            unmapped(result);
            assert_eq!(log.executed(), 1, "{version}");
        }
    }
}

#[tokio::test]
async fn no_location_and_statuses_that_are_not_redirects_to_follow_are_final() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        let mut replies: Vec<_> = [301, 302, 303, 307, 308]
            .into_iter()
            .map(Reply::status)
            .collect();
        replies.extend(
            [300, 304, 305, 306]
                .into_iter()
                .map(|s| Reply::to(s, "/moved")),
        );
        for reply in replies {
            let status = reply.status;
            let (result, log) = run(&src, "/items", "get", "{}", None, vec![reply]).await;
            unmapped(result);
            assert_eq!(log.executed(), 1, "{version} {status}");
        }
    }
}

#[tokio::test]
async fn incomplete_header_evidence_completes_unsuccessfully() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        for delivery in [HeaderDelivery::Unspecified, HeaderDelivery::Incomplete] {
            let mut reply = Reply::to(302, "/moved");
            reply.delivery = delivery;
            let (result, log) = run(&src, "/items", "get", "{}", None, vec![reply]).await;
            failed(result);
            assert_eq!(log.executed(), 1, "{version} {delivery:?}");
        }
        // Header lines the client omits beyond its bounds could hide a `Location`.
        let mut options = Options::default();
        options.limits.headers = 1;
        let reply = Reply::to(302, "/moved").header("x-extra", "1");
        let (result, log) = run_with(options, &src, "/items", "get", "{}", None, vec![reply]).await;
        failed(result);
        assert_eq!(log.executed(), 1, "{version}");
    }
}

#[tokio::test]
async fn an_opaque_redirect_completes_unsuccessfully() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        // A browser's manual redirect exposes neither its status nor its `Location`.
        let mut reply = Reply::status(0);
        reply.delivery = HeaderDelivery::Unspecified;
        reply.opaque = true;
        let (result, log) = run(&src, "/items", "get", "{}", None, vec![reply]).await;
        failed(result);
        assert_eq!(log.executed(), 1, "{version}");
        assert!(log.dispatched().len() == 1);
    }
}

#[tokio::test]
async fn each_hop_enters_the_transport_exactly_once() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        let (result, log) = run(
            &src,
            "/items",
            "put",
            r#"{"body":[1,2]}"#,
            None,
            vec![Reply::to(308, "/a"), Reply::to(302, "/b"), Reply::ok()],
        )
        .await;
        assert_eq!(result.unwrap().as_deref(), Some(OK));
        // What `execute` received is exactly what reached the HTTP callback, hop by hop.
        assert_eq!(*log.executed.borrow(), log.dispatched(), "{version}");
        assert_eq!(log.executed(), 3);
    }
}

#[tokio::test]
async fn destination_policy_runs_at_every_hop() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        let log = Rc::new(Log::default());
        let inner = host(
            &log,
            vec![
                Reply::to(302, "https://internal.example.test/admin"),
                Reply::ok(),
            ],
        );
        let refused = Rc::new(Cell::new(0));
        let refusals = refused.clone();
        // A host that admits only its allowed origin, at every request it is given.
        let provider = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancellation: Cancellation| {
                if !request.target().starts_with("https://api.example.test/") {
                    refusals.set(refusals.get() + 1);
                    let refusal = Outcome::not_dispatched(
                        Diagnostic::new(Code::InvalidDestination),
                        false,
                        None,
                    );
                    return Box::pin(async move { refusal })
                        as Pin<Box<dyn Future<Output = Outcome>>>;
                }
                inner(request, cancellation)
            },
        );
        let control = CancellationToken::new();
        failed(call(&provider, &src, "/items", "get", "{}", None, &control).await);
        assert_eq!(refused.get(), 1, "{version}");
        assert_eq!(log.executed(), 1);
        assert_eq!(log.dispatched().len(), 1);
    }
}

#[tokio::test]
async fn cancellation_between_hops_enters_no_further_hop() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        let log = Rc::new(Log::default());
        let inner = host(&log, vec![Reply::to(302, "/moved"), Reply::ok()]);
        let control = CancellationToken::new();
        let cancel = control.clone();
        // The caller cancels while the first hop's redirect is arriving.
        let provider = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancellation: Cancellation| {
                let hop = inner(request, cancellation);
                let cancel = cancel.clone();
                async move {
                    let outcome = hop.await;
                    cancel.cancel();
                    outcome
                }
            },
        );
        let error = call(&provider, &src, "/items", "get", "{}", None, &control)
            .await
            .unwrap_err();
        assert_eq!(error.code(), "ERR_CANCELLED", "{version}");
        assert_eq!(log.executed(), 1);
    }
}

#[tokio::test]
async fn dropping_the_invocation_cancels_a_pending_hop() {
    struct Dropped(Rc<Cell<bool>>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    for (kind, version) in KINDS {
        let src = source(kind, version);
        let log = Rc::new(Log::default());
        let first = host(&log, vec![Reply::to(307, "/moved")]);
        let hops = Rc::new(Cell::new(0));
        let dropped = Rc::new(Cell::new(false));
        let token = Rc::new(RefCell::new(None::<Cancellation>));
        let (entered, guard, seen) = (hops.clone(), dropped.clone(), token.clone());
        let provider = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancellation: Cancellation| {
                entered.set(entered.get() + 1);
                if entered.get() == 1 {
                    return first(request, cancellation);
                }
                // The second hop never completes on its own.
                *seen.borrow_mut() = Some(cancellation);
                let guard = Dropped(guard.clone());
                Box::pin(async move {
                    let _guard = guard;
                    std::future::pending::<Outcome>().await
                }) as Pin<Box<dyn Future<Output = Outcome>>>
            },
        );
        let binding = json!({"path": "/items", "method": "get"});
        let request = sdk::request(src.kind, &src.data, &binding, None);
        let (mut input, mut output) = provider
            .invoke(request, CancellationToken::new())
            .unwrap()
            .split();
        input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
        input.close();
        // Input closure is reported, but no terminal arrives while the hop is pending.
        let terminal = async {
            loop {
                match output.next().await {
                    Some(OutputEvent::InputClosed) => continue,
                    other => break other.is_some(),
                }
            }
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), terminal)
                .await
                .is_err(),
            "{version}"
        );
        assert_eq!(hops.get(), 2);
        assert!(!dropped.get());
        drop(output);
        assert!(dropped.get(), "{version}: the pending hop is dropped");
        assert!(token.borrow().as_ref().unwrap().is_cancelled());
    }
}

#[tokio::test]
async fn a_303_keeps_a_get_and_its_content() {
    // OA31-113 and OA31-114: a 303 after GET or HEAD keeps the method, so the content and
    // the content fields a 3.1 GET carries are repeated, `Content-Language` included.
    let ok = json!({"200": {"description": "ok"}});
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Redirects", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "paths": {"/search": {"get": {
            "parameters": [{"name": "Content-Language", "in": "header", "schema": {"type": "string"}}],
            "requestBody": {"content": {"application/json": {}}},
            "responses": ok
        }}}
    });
    let src = Source {
        kind: KIND_31,
        data: json!({"document": document.to_string()}).to_string(),
    };
    let (result, log) = run(
        &src,
        "/search",
        "get",
        r#"{"header":{"Content-Language":"en"},"body":{"q":1}}"#,
        None,
        vec![Reply::to(303, "/moved"), Reply::ok()],
    )
    .await;
    assert_eq!(result.unwrap().as_deref(), Some(OK));
    let hops = log.dispatched();
    let (first, next) = (&hops[0], &hops[1]);
    assert_eq!(next.method, "GET");
    assert_eq!(next.body, first.body);
    assert_eq!(first.body.as_deref(), Some(r#"{"q":1}"#));
    assert_eq!(next.header("content-language"), Some("en"));
    assert_eq!(next.header("content-type"), Some("application/json"));
}

#[tokio::test]
async fn truncated_text_reports_the_body_limit_only_when_the_bound_was_reached() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        for (body, message) in [
            (
                "four",
                "a body of at least 5 bytes exceeds the limit of 4 bytes",
            ),
            ("two", "the response body is incomplete"),
        ] {
            let mut options = Options::default();
            options.limits.body_bytes = 4;
            let mut reply = Reply::status(200).header("content-type", "text/plain");
            reply.body = body;
            reply.state = BodyState::Truncated;
            let (result, log) =
                run_with(options, &src, "/items", "get", "{}", None, vec![reply]).await;
            failed(result);
            let reported = log.diagnostic.take().unwrap();
            let why = sdk::openapi(&reported);
            assert_eq!(why.client_message().as_deref(), Some(message));
            assert!(
                why.to_string().starts_with(&format!(
                    "The HTTP exchange failed. The client reports {message}."
                )),
                "{why}"
            );
            assert_eq!(
                why.remedy().target(),
                if body == "four" {
                    "limits.body_bytes"
                } else {
                    "the response body delivery"
                }
            );
        }
    }
}

#[tokio::test]
async fn a_stopped_redirect_reports_the_cause_and_only_the_origin() {
    let src = source(KIND_31, "3.1.2");
    for (location, cause, origin) in [
        (
            "https://secret@other.example.test/p?q=secret",
            "userinfo",
            Some("https://other.example.test"),
        ),
        (
            r"https://other.example.test\@secret/p",
            "backslash",
            Some("https://other.example.test"),
        ),
        (
            "ftp://other.example.test/p",
            "ftp scheme",
            Some("ftp://other.example.test"),
        ),
        ("file:///secret", "file scheme", None),
        ("userinfo://host/secret", "userinfo scheme", None),
    ] {
        let (result, log) = run(
            &src,
            "/items",
            "get",
            "{}",
            None,
            vec![Reply::to(307, location)],
        )
        .await;
        unmapped(result);
        let reported = log.diagnostic.borrow();
        let why = sdk::openapi(reported.as_ref().unwrap());
        assert!(why.to_string().contains(cause) && !why.to_string().contains("secret"));
        let sentence = why.to_string();
        let values = sdk::reason::values(&sentence, why.message_spans().unwrap());
        let mut expected = vec!["307"];
        if let Some(scheme) = cause.strip_suffix(" scheme") {
            expected.push(scheme);
        }
        assert_eq!(values, expected, "{location}");
        assert_eq!(why.response().unwrap().redirect_origin(), origin);
        assert_eq!(log.executed(), 1);
    }
}

#[tokio::test]
async fn a_dead_redirect_address_never_reads_as_nothing_sent() {
    for (kind, version) in KINDS {
        let src = source(kind, version);
        for (method, input, status, effect) in [
            ("post", r#"{"body":{"order":1}}"#, 303, true),
            ("post", r#"{"body":{"order":1}}"#, 307, true),
            ("get", "{}", 302, false),
        ] {
            // The native companion's words for a request it never sent, and another host's.
            for detail in [
                "connection refused",
                "DNS resolution failed",
                "TLS establishment failed",
                "connection or TLS establishment failed",
                "a host's own words",
            ] {
                let log = Rc::new(Log::default());
                let redirect = host(&log, vec![Reply::to(status, "https://dead.example.test/")]);
                let provider = OpenApi::default().with_transport(
                    move |request: PreparedRequest, cancellation: Cancellation| {
                        let first = request.target().starts_with(ORIGIN);
                        let answered =
                            first.then(|| redirect(request.clone(), cancellation.clone()));
                        async move {
                            if let Some(answered) = answered {
                                return answered.await;
                            }
                            request
                                .invoke(
                                    cancellation,
                                    &HostCapabilities::programmable(),
                                    |_, _| async move {
                                        TransportResult {
                                            upload: UploadState::NotStarted,
                                            response: None,
                                            error_detail: Some(detail.into()),
                                        }
                                    },
                                )
                                .await
                        }
                    },
                );
                let binding = json!({"path": "/items", "method": method});
                let request = sdk::request(src.kind, &src.data, &binding, None);
                let (result, reported) = sdk::diagnosed(&provider, request, &[input]).await;
                assert_eq!(result.unwrap_err().code(), FAILED);
                assert_eq!(log.dispatched().len(), 1);
                let reported = reported.unwrap();
                let why = sdk::openapi(&reported);
                let case = format!("{version} {method} {status} {detail}: {why}");
                assert!(
                    why.to_string()
                        .contains("The earlier request was already sent."),
                    "{case}"
                );
                assert!(!why.to_string().contains("before it sent any"), "{case}");
                assert_eq!(
                    why.to_string()
                        .contains("whether the earlier request took effect"),
                    effect,
                    "{case}"
                );
            }
        }
    }
}
