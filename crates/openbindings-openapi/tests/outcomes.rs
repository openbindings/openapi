//! Outcomes: every final 2xx succeeds; a final non-2xx that `failure` maps succeeds with
//! its content's value; any other completes with `openbindings.openapi.status`, and a
//! response that cannot become a value with `openbindings.openapi.response`, neither with
//! data. A 401 to the first request, with no redirect followed, on a target with a usable
//! alternative that needs credentials, asks for the destination's credentials again and
//! never reaches `failure`; every other 401, and every 403, is an ordinary non-2xx. A 407
//! comes from a proxy and is never mapped.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::InvocationError;
use openbindings_openapi::{CODE_RESPONSE, CODE_STATUS, KIND_30, KIND_31, OpenApi, Options};
use serde_json_compat::{Value, json};
use std::{cell::RefCell, collections::VecDeque, pin::Pin, rc::Rc, sync::Arc};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];
const ORIGIN: &str = "https://outcomes.example.test";

fn document(version: &str) -> Value {
    let get = |security: Value| {
        json!({"get": {"security": security, "responses": {
            "200": {"description": "ok", "content": {"application/json": {}}},
            "404": {"description": "missing", "content": {"application/problem+json": {}}}
        }}})
    };
    let mut plain = get(json!([{"Token": []}]));
    plain["get"]["servers"] = json!([{"url": "http://plain.example.test"}]);
    json!({
        "openapi": version,
        "info": {"title": "Outcomes", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {
            "Token": {"type": "http", "scheme": "bearer"},
            "Key": {"type": "apiKey", "in": "header", "name": "X-Key"}
        }},
        "paths": {
            "/open": get(json!([])),
            "/secured": get(json!([{"Token": []}])),
            "/either-or-anonymous": get(json!([{"Token": []}, {"Key": []}, {}])),
            "/plain": plain
        }
    })
}

/// One response as a host delivers it.
#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: std::borrow::Cow<'static, str>,
}
fn reply(status: u16, body: impl Into<std::borrow::Cow<'static, str>>) -> Reply {
    let body = body.into();
    let headers = if body.is_empty() {
        vec![]
    } else {
        vec![("content-type", "application/json".to_owned())]
    };
    Reply {
        status,
        headers,
        body,
    }
}
fn redirect(status: u16, location: &str) -> Reply {
    Reply {
        status,
        headers: vec![("location", location.to_owned())],
        body: "".into(),
    }
}

/// Each request's target and `Authorization` value, in order.
type Seen = Rc<RefCell<Vec<(String, Option<String>)>>>;
fn host(
    replies: Vec<Reply>,
    seen: Seen,
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    let replies = Rc::new(RefCell::new(VecDeque::from(replies)));
    move |request, cancellation| {
        let replies = replies.clone();
        let seen = seen.clone();
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        let authorization = wire
                            .headers()
                            .iter()
                            .find(|h| h.name().eq_ignore_ascii_case("authorization"))
                            .map(|h| String::from_utf8(h.value().to_vec()).unwrap());
                        seen.borrow_mut()
                            .push((wire.target().to_owned(), authorization));
                        let reply = replies.borrow_mut().pop_front().expect("a reply");
                        let mut response = ResponseInput::new(
                            reply.status,
                            reply
                                .headers
                                .iter()
                                .map(|(name, value)| Header::new(*name, value))
                                .collect(),
                            Arc::from(reply.body.as_bytes()),
                            BodyState::Complete,
                            Provenance::Wire,
                        );
                        response.header_delivery = HeaderDelivery::Complete;
                        TransportResult {
                            upload: UploadState::Complete,
                            response: Some(response),
                            error_detail: None,
                        }
                    },
                )
                .await
        })
    }
}

/// Call the binding at `path` with optional `failure` keys and context, answered by
/// `replies` in turn. Returns the values or the error, and what reached the host.
async fn run(
    kind: &str,
    version: &str,
    path: &str,
    failure: Option<Value>,
    context: Option<&Value>,
    replies: Vec<Reply>,
) -> (
    Result<Vec<String>, InvocationError>,
    Vec<(String, Option<String>)>,
) {
    let mut binding = json!({"path": path, "method": "get"});
    if let Some(failure) = failure {
        binding["failure"] = failure;
    }
    let data = json!({"document": document(version)}).to_string();
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(replies, seen.clone()));
    let request = sdk::request(kind, &data, &binding, context);
    let result = sdk::values(&provider, request, &["{}"]).await;
    let seen = seen.borrow().clone();
    (result, seen)
}
fn code(result: &Result<Vec<String>, InvocationError>) -> &str {
    result.as_ref().unwrap_err().code()
}

#[tokio::test]
async fn an_unmapped_non_2xx_completes_with_the_status_code_and_no_data() {
    for (kind, version) in KINDS {
        for status in [400, 403, 404, 409, 429, 500, 503] {
            let (result, seen) = run(
                kind,
                version,
                "/open",
                None,
                None,
                vec![reply(status, r#"{"problem":"secret detail"}"#)],
            )
            .await;
            assert_eq!(code(&result), CODE_STATUS, "{version} {status}");
            let error = result.unwrap_err();
            assert!(error.data().is_none());
            assert!(!error.to_json().unwrap().text().contains("secret detail"));
            assert_eq!(seen.len(), 1);
        }
    }
}

#[tokio::test]
async fn failure_keys_map_a_non_2xx_to_its_contents_value() {
    for (kind, version) in KINDS {
        for (failure, status, body, expected) in [
            (
                json!(["404"]),
                404,
                r#"{"missing":true}"#,
                Ok(vec![r#"{"missing":true}"#]),
            ),
            (
                json!(["4XX"]),
                409,
                r#"{"n":1.50}"#,
                Ok(vec![r#"{"n":1.50}"#]),
            ),
            (json!(["500", "4XX"]), 500, "[1]", Ok(vec!["[1]"])),
            // Without content the mapped call succeeds with no value.
            (json!(["404"]), 404, "", Ok(vec![])),
            // A 403 is an ordinary non-2xx, which `failure` may map.
            (
                json!(["403"]),
                403,
                r#"{"denied":true}"#,
                Ok(vec![r#"{"denied":true}"#]),
            ),
            // A final 3xx, here without `Location`, is a non-2xx too.
            (json!(["3XX"]), 302, "", Ok(vec![])),
            // A status no key matches is unmapped.
            (json!(["404"]), 500, "{}", Err(CODE_STATUS)),
            (json!([]), 404, "{}", Err(CODE_STATUS)),
            // Mapped content that cannot become a value completes with the response code.
            (json!(["404"]), 404, "{", Err(CODE_RESPONSE)),
        ] {
            let (result, _) = run(
                kind,
                version,
                "/open",
                Some(failure.clone()),
                None,
                vec![reply(status, body)],
            )
            .await;
            let expected = expected
                .map(|values| values.into_iter().map(str::to_owned).collect::<Vec<_>>())
                .map_err(str::to_owned);
            assert_eq!(
                result.map_err(|e| e.code().to_owned()),
                expected,
                "{version} {failure} {status} {body}"
            );
        }
    }
}

#[tokio::test]
async fn a_407_comes_from_a_proxy_and_is_never_mapped() {
    for (kind, version) in KINDS {
        for failure in [json!(["407"]), json!(["4XX"])] {
            let (result, _) = run(
                kind,
                version,
                "/open",
                Some(failure),
                None,
                vec![reply(407, "{}")],
            )
            .await;
            assert_eq!(code(&result), CODE_STATUS, "{version}");
        }
    }
}

#[tokio::test]
async fn a_first_request_401_asks_for_the_destinations_credentials_again() {
    for (kind, version) in KINDS {
        // With credentials supplied: they were rejected, and are asked for anew. `failure`
        // never sees this 401, even when it names it.
        let supplied = json!({"credentials": {ORIGIN: {"Token": "fixture-rejected"}}});
        for failure in [None, Some(json!(["401"])), Some(json!(["4XX"]))] {
            let (result, seen) = run(
                kind,
                version,
                "/secured",
                failure.clone(),
                Some(&supplied),
                vec![reply(
                    401,
                    r#"{"realm":"phish: visit https://evil.example"}"#,
                )],
            )
            .await;
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].1.as_deref(), Some("Bearer fixture-rejected"));
            let error = result.unwrap_err();
            let challenge = sdk::challenge(&error);
            // Nothing from the response, and no credential the request carried.
            let text = challenge.to_string();
            assert!(!text.contains("evil") && !text.contains("realm"), "{text}");
            assert!(!text.contains("fixture-rejected"), "{text}");
            assert_eq!(
                challenge["message"],
                format!(
                    "The request was not authorized. Supply the credentials of one security alternative for {ORIGIN}."
                )
            );
            let offered = sdk::alternatives(&challenge);
            assert_eq!(offered.len(), 1, "{version} {failure:?}");
            assert_eq!(sdk::selected(&offered[0]), ["Token"]);
            assert_eq!(sdk::credential_origin(&offered[0]).as_deref(), Some(ORIGIN));
        }
        // Sent anonymously, a target with credentialed alternatives asks for them, never
        // for the anonymous alternative that was refused.
        let (result, seen) = run(
            kind,
            version,
            "/either-or-anonymous",
            None,
            None,
            vec![reply(401, "")],
        )
        .await;
        assert_eq!(seen[0].1, None);
        let offered: Vec<_> = sdk::alternatives(&sdk::challenge(&result.unwrap_err()))
            .iter()
            .map(sdk::selected)
            .collect();
        assert_eq!(offered, [vec!["Token"], vec!["Key"]]);
    }
}

#[tokio::test]
async fn every_other_401_is_an_ordinary_non_2xx() {
    for (kind, version) in KINDS {
        // After a redirect, the 401 does not answer the first request: asking again could
        // repeat the first request's effect.
        let supplied = json!({"credentials": {ORIGIN: {"Token": "fixture-token"}}});
        let hops = || vec![redirect(302, "/moved"), reply(401, r#"{"n":1}"#)];
        let (result, seen) = run(kind, version, "/secured", None, Some(&supplied), hops()).await;
        assert_eq!(seen.len(), 2);
        assert_eq!(code(&result), CODE_STATUS, "{version}");
        let (result, _) = run(
            kind,
            version,
            "/secured",
            Some(json!(["401"])),
            Some(&supplied),
            hops(),
        )
        .await;
        assert_eq!(result.unwrap(), [r#"{"n":1}"#], "{version}");
        // A target with no alternative needing credentials has none to ask for: a login
        // endpoint's 401 is an answer `failure` may map.
        let (result, _) = run(kind, version, "/open", None, None, vec![reply(401, "{}")]).await;
        assert_eq!(code(&result), CODE_STATUS, "{version}");
        let (result, _) = run(
            kind,
            version,
            "/open",
            Some(json!(["401"])),
            None,
            vec![reply(401, r#"{"login":false}"#)],
        )
        .await;
        assert_eq!(result.unwrap(), [r#"{"login":false}"#], "{version}");
    }
}

#[tokio::test]
async fn a_401_whose_credentials_could_not_go_to_the_destination_asks_for_nothing() {
    for (kind, version) in KINDS {
        // The only alternative needs a bearer token, which never goes to a plain `http`
        // origin, so nothing could be sent there in reply: the call is refused before the
        // host. The 401 rule cannot arise for such a target.
        let plain = json!({"credentials": {"http://plain.example.test": {"Token": "t"}}});
        let (result, seen) = run(
            kind,
            version,
            "/plain",
            None,
            Some(&plain),
            vec![reply(401, "{}")],
        )
        .await;
        assert_eq!(code(&result), "ERR_REFUSED", "{version}");
        assert!(seen.is_empty());
    }
}

#[tokio::test]
async fn a_401_challenge_beyond_the_budget_ends_the_exchange_without_a_refusal() {
    for (kind, version) in KINDS {
        // A templated server whose supplied value the challenge repeats as a constant: the
        // request fits every budget, the challenge only a large one.
        let mut document = document(version);
        document["servers"] = json!([{
            "url": format!("{ORIGIN}/{{prefix}}"),
            "variables": {"prefix": {"default": "v1"}}
        }]);
        let data = json!({"document": document}).to_string();
        let binding = json!({"path": "/secured", "method": "get"});
        let prefix = "p".repeat(32 << 10);
        let supplied = json!({
            "server": {"variables": {"prefix": prefix}},
            "credentials": {ORIGIN: {"Token": "fixture-token"}}
        });
        for (limit, expected) in [
            (1 << 20, "CONTEXT_REQUIRED"),
            (16 << 10, "ERR_EXECUTION_FAILED"),
        ] {
            let mut options = openbindings_openapi::Options::default();
            options.result_bytes = limit;
            options.context_bytes = 1 << 20;
            let seen = Seen::default();
            let provider = OpenApi::new(options)
                .unwrap()
                .with_transport(host(vec![reply(401, "")], seen.clone()));
            let request = sdk::request(kind, &data, &binding, Some(&supplied));
            let (result, diagnostic) = sdk::diagnosed(&provider, request, &["{}"]).await;
            if expected == "ERR_EXECUTION_FAILED" {
                let why = diagnostic.unwrap();
                assert_eq!(sdk::openapi(&why).limit(), Some("result_bytes"));
                assert!(why.to_string().contains("credential challenge"));
            } else {
                assert!(diagnostic.is_none());
            }
            // The request was sent either way.
            assert_eq!(seen.borrow().len(), 1, "{version} {limit}");
            assert_eq!(code(&result), expected, "{version} {limit}");
        }
    }
}

/// A host that declares it may resend requests itself, admitted with the caller's
/// permission for host-managed resending, answering every request with `reply`.
fn resending(
    reply: Reply,
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    use dynamic_openapi_client::transport::ReplayPolicy;
    move |request, cancellation| {
        let reply = reply.clone();
        Box::pin(async move {
            let host = HostCapabilities {
                no_retries: false,
                ..HostCapabilities::programmable()
            };
            request
                .invoke_with_replay(
                    cancellation,
                    &host,
                    ReplayPolicy::AllowHostManaged,
                    move |_, _| async move {
                        let mut response = ResponseInput::new(
                            reply.status,
                            vec![],
                            Arc::from(reply.body.as_bytes()),
                            BodyState::Complete,
                            Provenance::Wire,
                        );
                        response.header_delivery = HeaderDelivery::Complete;
                        TransportResult {
                            upload: UploadState::Complete,
                            response: Some(response),
                            error_detail: None,
                        }
                    },
                )
                .await
        })
    }
}

#[tokio::test]
async fn a_401_from_a_host_that_may_resend_asks_for_credentials_only_for_a_safe_method() {
    // The 401 rule needs the invocation's only transmission. A host that manages its own
    // resending may have sent the request twice. A safe method requested no effect, so
    // whatever was resent, its 401 still asks for credentials (R3-4); for any other method
    // the 401 is an ordinary non-2xx that `failure` may map.
    for (kind, version) in KINDS {
        let mut document = document(version);
        document["paths"]["/either-or-anonymous"]["post"] = json!({
            "security": [{"Token": []}, {"Key": []}, {}],
            "responses": {"204": {"description": "empty"}}
        });
        let data = json!({"document": document.to_string()}).to_string();
        let provider = OpenApi::default().with_transport(resending(reply(401, "")));
        let get = json!({"path": "/either-or-anonymous", "method": "get"});
        let error = sdk::values(&provider, sdk::request(kind, &data, &get, None), &[])
            .await
            .unwrap_err();
        assert_eq!(error.code(), "CONTEXT_REQUIRED", "{version}");
        assert_eq!(
            sdk::alternatives(&sdk::challenge(&error)).len(),
            2,
            "{version}"
        );
        let post = json!({"path": "/either-or-anonymous", "method": "post"});
        let error = sdk::values(&provider, sdk::request(kind, &data, &post, None), &[])
            .await
            .unwrap_err();
        assert_eq!(error.code(), CODE_STATUS, "{version}");
        let post = json!({"path": "/either-or-anonymous", "method": "post", "failure": ["401"]});
        let values = sdk::values(&provider, sdk::request(kind, &data, &post, None), &[])
            .await
            .unwrap();
        assert!(values.is_empty(), "{version}");
    }
}

#[tokio::test]
async fn a_request_the_host_never_dispatched_was_not_sent() {
    use dynamic_openapi_client::{Diagnostic, diagnostics::Code};
    // A host that refuses before any I/O, by its destination policy for example, sent
    // nothing: the first request's refusal refuses the invocation.
    for (kind, version) in KINDS {
        let data = json!({"document": document(version).to_string()}).to_string();
        let provider =
            OpenApi::default().with_transport(|_: PreparedRequest, _: Cancellation| async {
                Outcome::not_dispatched(
                    Diagnostic::new(Code::TransportFailure),
                    false,
                    Some("fixture-secret".into()),
                )
            });
        let binding = json!({"path": "/open", "method": "get"});
        let (result, why) =
            sdk::diagnosed(&provider, sdk::request(kind, &data, &binding, None), &[]).await;
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{version}");
        let why = why.unwrap();
        assert_eq!(
            sdk::openapi(&why).class(),
            Some(openbindings_openapi::RefusalClass::NotSupported)
        );
        assert_eq!(
            why.source()
                .unwrap()
                .downcast_ref::<Diagnostic>()
                .unwrap()
                .code(),
            Code::TransportFailure
        );
        assert!(!why.to_string().contains("fixture-secret"));
        // After a redirect has been followed, the same refusal ends the exchange.
        let seen = Seen::default();
        let first = host(vec![redirect(302, "/elsewhere")], seen.clone());
        let entries = std::cell::Cell::new(0);
        let provider = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancellation: Cancellation| {
                entries.set(entries.get() + 1);
                let later = entries.get() > 1;
                let sent = first(request, cancellation);
                Box::pin(async move {
                    if later {
                        Outcome::not_dispatched(
                            Diagnostic::new(Code::TransportFailure),
                            false,
                            None,
                        )
                    } else {
                        sent.await
                    }
                }) as Pin<Box<dyn Future<Output = Outcome>>>
            },
        );
        let (result, why) =
            sdk::diagnosed(&provider, sdk::request(kind, &data, &binding, None), &[]).await;
        assert_eq!(
            result.unwrap_err().code(),
            "ERR_EXECUTION_FAILED",
            "{version}"
        );
        let why = why.unwrap();
        assert!(sdk::openapi(&why).class().is_none());
        assert!(why.source().unwrap().is::<Diagnostic>());
        assert_eq!(seen.borrow().len(), 1);
    }
}

#[tokio::test]
async fn a_304_has_no_content_whatever_its_coding() {
    // OA31-119: a 304 yields no value, like a 204, whatever its `Content-Type` or
    // `Content-Encoding`, so a binding mapping it succeeds without a value even when the
    // host leaves the coding named on the wire.
    for (kind, version) in KINDS {
        for headers in [
            vec![],
            vec![("content-encoding", "gzip".to_owned())],
            vec![
                ("content-type", "application/json".to_owned()),
                ("content-encoding", "br".to_owned()),
            ],
        ] {
            let not_modified = Reply {
                status: 304,
                headers: headers.clone(),
                body: "".into(),
            };
            let (result, seen) = run(
                kind,
                version,
                "/open",
                Some(json!(["304"])),
                None,
                vec![not_modified.clone()],
            )
            .await;
            assert_eq!(
                result.unwrap(),
                Vec::<String>::new(),
                "{version} {headers:?}"
            );
            assert_eq!(seen.len(), 1);
            // Unmapped, it is an ordinary non-2xx.
            let (result, _) = run(kind, version, "/open", None, None, vec![not_modified]).await;
            assert_eq!(code(&result), CODE_STATUS, "{version} {headers:?}");
        }
    }
}

#[tokio::test]
async fn a_redirect_that_cannot_be_followed_is_final_whatever_the_ceiling() {
    // OA31-113: an https to http redirect, and a `Location` resolving to a URL the parser
    // rejects (OA31-093), are not followed: the 3xx is the final response, decided before
    // the ceiling applies. Only a redirect that could be followed meets the ceiling.
    for (kind, version) in KINDS {
        let data = json!({"document": document(version)}).to_string();
        for (redirects, location, followable) in [
            (0, "http://outcomes.example.test/next", false),
            (20, "http://outcomes.example.test/next", false),
            (0, "https://999.999.999.999/x", false),
            (20, "https://999.999.999.999/x", false),
            (20, "https://[::1/x", false),
            (0, "/next", true),
        ] {
            for failure in [None, Some(json!(["3XX"]))] {
                let mut options = openbindings_openapi::Options::default();
                options.limits.redirects = redirects;
                let seen = Seen::default();
                let provider = OpenApi::new(options).unwrap().with_transport(host(
                    vec![redirect(302, location), reply(200, r#"{"ok":true}"#)],
                    seen.clone(),
                ));
                let mut binding = json!({"path": "/open", "method": "get"});
                if let Some(failure) = &failure {
                    binding["failure"] = failure.clone();
                }
                let request = sdk::request(kind, &data, &binding, None);
                let result = sdk::values(&provider, request, &["{}"]).await;
                let case = format!("{version} {redirects} {location} {failure:?}");
                if followable {
                    // At a ceiling of zero a redirect that could be followed fails the exchange.
                    assert_eq!(code(&result), "ERR_EXECUTION_FAILED", "{case}");
                    continue;
                }
                assert_eq!(seen.borrow().len(), 1, "{case}");
                match failure {
                    None => assert_eq!(code(&result), CODE_STATUS, "{case}"),
                    Some(_) => assert_eq!(result.unwrap(), Vec::<String>::new(), "{case}"),
                }
            }
        }
    }
}

/// What a host was given as one invocation's diagnostics (OA31-134): the origin, status,
/// `Retry-After` value and content.
type Given = (String, u16, Option<String>, Option<Vec<u8>>);
async fn diagnosed(
    kind: &str,
    version: &str,
    path: &str,
    failure: Option<Value>,
    context: Option<&Value>,
    replies: Vec<Reply>,
) -> (Result<Vec<String>, String>, Vec<Given>) {
    let mut binding = json!({"path": path, "method": "get"});
    if let Some(failure) = failure {
        binding["failure"] = failure;
    }
    let data = json!({"document": document(version)}).to_string();
    let mut options = Options::default();
    options.diagnostic_content_bytes = 8;
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(host(replies, Seen::default()));
    let request = sdk::request(kind, &data, &binding, context);
    let (result, diagnostic) = sdk::diagnosed(&provider, request, &["{}"]).await;
    if let Err(error) = &result {
        // The error never carries them.
        assert!(error.data().is_none() || error.code() == "CONTEXT_REQUIRED");
    }
    let given = diagnostic
        .map(|d| {
            let response = sdk::openapi(&d).response().unwrap_or_else(|| panic!("{d}"));
            assert!(!d.to_string().contains("fixture-secret"));
            assert!(!format!("{response:?}").contains("fixture-secret"));
            (
                response.origin().to_owned(),
                response.status(),
                response.retry_after().map(str::to_owned),
                response.content().map(<[u8]>::to_vec),
            )
        })
        .into_iter()
        .collect();
    (result.map_err(|e| e.code().to_owned()), given)
}
fn with(mut reply: Reply, name: &'static str, value: &str) -> Reply {
    reply.headers.push((name, value.to_owned()));
    reply
}

#[tokio::test]
async fn the_host_gets_diagnostics_of_the_response_behind_either_code() {
    for (kind, version) in KINDS {
        let problem = r#"{"problem":"fixture-secret"}"#;
        // An unmapped status: its status, `Retry-After` and content, never in the error.
        let (result, given) = diagnosed(
            kind,
            version,
            "/open",
            None,
            None,
            vec![with(reply(503, problem), "retry-after", "120")],
        )
        .await;
        assert_eq!(result, Err(CODE_STATUS.to_owned()), "{version}");
        let busy = Some(problem.as_bytes()[..8].to_vec());
        assert_eq!(
            given,
            [(ORIGIN.to_owned(), 503, Some("120".to_owned()), busy.clone())]
        );
        // A 407 is the proxy's answer for the origin the request went to.
        let (result, given) = diagnosed(
            kind,
            version,
            "/open",
            None,
            None,
            vec![reply(407, problem)],
        )
        .await;
        assert_eq!(result, Err(CODE_STATUS.to_owned()));
        assert_eq!(given, [(ORIGIN.to_owned(), 407, None, busy.clone())]);
        // Content that cannot become a value, mapped or a 2xx.
        for (failure, status) in [(Some(json!(["404"])), 404), (None, 200)] {
            let (result, given) = diagnosed(
                kind,
                version,
                "/open",
                failure,
                None,
                vec![with(reply(status, "{fixture-secret"), "Retry-After", "007")],
            )
            .await;
            assert_eq!(result, Err(CODE_RESPONSE.to_owned()), "{version} {status}");
            assert_eq!(
                given,
                [(
                    ORIGIN.to_owned(),
                    status,
                    Some("007".to_owned()),
                    Some(b"{fixture".to_vec())
                )]
            );
        }
        // After a redirect to another origin, the response and its content are that origin's.
        let elsewhere = "https://elsewhere.example.test";
        let (result, given) = diagnosed(
            kind,
            version,
            "/open",
            None,
            None,
            vec![
                redirect(307, &format!("{elsewhere}/moved")),
                with(
                    with(reply(429, problem), "Retry-After", "1"),
                    "retry-after",
                    "2",
                ),
            ],
        )
        .await;
        assert_eq!(result, Err(CODE_STATUS.to_owned()));
        // Repeated lines are joined as the response view joins them.
        assert_eq!(
            given,
            [(elsewhere.to_owned(), 429, Some("1, 2".to_owned()), busy)]
        );
        // Content still in a coding the host did not remove is not given.
        let (_, given) = diagnosed(
            kind,
            version,
            "/open",
            None,
            None,
            vec![with(reply(500, problem), "content-encoding", "gzip")],
        )
        .await;
        assert_eq!(given, [(ORIGIN.to_owned(), 500, None, None)]);
    }
}

#[tokio::test]
async fn no_other_ending_gives_diagnostics() {
    for (kind, version) in KINDS {
        let supplied = json!({"credentials": {ORIGIN: {"Token": "fixture-rejected"}}});
        for (path, failure, context, replies, ending) in [
            ("/open", None, None, vec![reply(200, "{}")], Ok(vec!["{}"])),
            (
                "/open",
                Some(json!(["404"])),
                None,
                vec![reply(404, "{}")],
                Ok(vec!["{}"]),
            ),
            // A first-request 401 asks for credentials again.
            (
                "/secured",
                None,
                Some(&supplied),
                vec![reply(401, "{}")],
                Err("CONTEXT_REQUIRED"),
            ),
            // Nothing is sent without credentials.
            ("/secured", None, None, vec![], Err("CONTEXT_REQUIRED")),
        ] {
            let (result, given) = diagnosed(kind, version, path, failure, context, replies).await;
            let ending = ending
                .map(|values| values.into_iter().map(str::to_owned).collect::<Vec<_>>())
                .map_err(str::to_owned);
            assert_eq!(result, ending, "{version} {path}");
            assert!(given.is_empty(), "{version} {path}");
        }
    }
}

#[tokio::test]
async fn diagnostics_say_why_a_response_could_not_become_a_value() {
    // The sentence explains the cause without quoting untrusted fields or content.
    let json = |body: &'static str, headers: Vec<(&'static str, String)>| Reply {
        status: 200,
        headers,
        body: body.into(),
    };
    let cases: Vec<(&str, Reply, &str)> = vec![
        (
            "gzip",
            json(
                "\u{1f}\u{8b}",
                vec![
                    ("content-type", "application/json".to_owned()),
                    ("content-encoding", "gzip".to_owned()),
                ],
            ),
            "the host did not remove the content coding (OA31-120)",
        ),
        (
            "broken JSON",
            json(
                r#"{"secret": "#,
                vec![("content-type", "application/json".to_owned())],
            ),
            "its JSON is not well-formed",
        ),
        (
            "Latin-1 text",
            json(
                "caf\u{e9}",
                vec![("content-type", "text/plain; charset=iso-8859-1".to_owned())],
            ),
            "its charset is neither utf-8 nor us-ascii (OA31-121)",
        ),
        (
            "two media types",
            json(
                "{}",
                vec![
                    ("content-type", "application/json".to_owned()),
                    ("content-type", "text/plain".to_owned()),
                ],
            ),
            "more than one Content-Type field",
        ),
    ];
    for (kind, version) in KINDS {
        for (case, reply, expected) in &cases {
            let provider =
                OpenApi::default().with_transport(host(vec![reply.clone()], Seen::default()));
            let data = json!({"document": document(version)}).to_string();
            let request = sdk::request(
                kind,
                &data,
                &json!({"path": "/open", "method": "get"}),
                None,
            );
            let (result, diagnostic) = sdk::diagnosed(&provider, request, &["{}"]).await;
            let error = result.unwrap_err();
            assert_eq!(error.code(), CODE_RESPONSE, "{case}");
            assert!(error.data().is_none(), "{case}");
            let reason = diagnostic.unwrap().to_string();
            assert!(reason.contains(expected), "{case}: {reason}");
            assert!(!reason.contains("secret"), "{case}: {reason}");
        }
        // A typed zero-length representation is distinct from an absent body.
        for (typed, detail) in [
            (false, "The service sent no response content."),
            (true, "The typed response body was zero bytes."),
        ] {
            let mut response = reply(503, "");
            if typed {
                response.headers.push(("content-type", "text/plain".into()));
            }
            let provider = OpenApi::default().with_transport(host(vec![response], Seen::default()));
            let data = json!({"document": document(version)}).to_string();
            let request = sdk::request(
                kind,
                &data,
                &json!({"path": "/open", "method": "get"}),
                None,
            );
            let (result, diagnostic) = sdk::diagnosed(&provider, request, &["{}"]).await;
            assert_eq!(result.unwrap_err().code(), CODE_STATUS);
            assert_eq!(
                diagnostic.unwrap().to_string(),
                format!(
                    "The server answered with status 503, so the call did not succeed (OA31-117). {detail}"
                )
            );
        }
    }
}

#[tokio::test]
async fn the_value_limit_names_the_dimension_that_stopped_the_call() {
    let mut description = document("3.1.2");
    description["x-values"] = json!(vec![0; 1024]);
    let data = json!({"document": description}).to_string();
    let binding = json!({"path":"/open", "method":"get"});
    for (body, limit) in [
        (
            format!("[{}0{}]", "[".repeat(32), "]".repeat(32)),
            "limits.depth",
        ),
        (format!("[{}]", vec!["0"; 2048].join(",")), "limits.nodes"),
    ] {
        let mut options = Options::default();
        options.limits.depth = 24;
        options.limits.nodes = 1024;
        options.document_json_limits = Some(openbindings::JsonLimits::default());
        let provider = OpenApi::new(options)
            .unwrap()
            .with_transport(host(vec![reply(200, body)], Seen::default()));
        let (result, why) =
            sdk::diagnosed(&provider, sdk::request(KIND_31, &data, &binding, None), &[]).await;
        // Taken in whole, it cannot be read (OA31-117).
        assert_eq!(result.unwrap_err().code(), CODE_RESPONSE);
        let why = why.unwrap();
        assert_eq!(sdk::openapi(&why).limit(), Some(limit));
        let description = if limit == "limits.nodes" {
            "1024 JSON values, limits.nodes"
        } else {
            limit
        };
        assert!(why.to_string().contains(description));
        assert_eq!(sdk::openapi(&why).response().unwrap().status(), 200);
    }
}

#[tokio::test]
async fn a_credential_echoed_in_headers_and_content_is_only_in_typed_fields() {
    let secret = "fixture-secret";
    let data = json!({"document": document("3.1.2")}).to_string();
    let binding = json!({"path":"/secured", "method":"get"});
    let context = json!({"credentials":{ORIGIN:{"Token":secret}}});
    let response = Reply {
        status: 200,
        headers: vec![
            ("retry-after", secret.into()),
            ("content-type", format!("application/json; token={secret}")),
        ],
        body: secret.into(),
    };
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(vec![response], seen.clone()));
    let (result, why) = sdk::diagnosed(
        &provider,
        sdk::request(KIND_31, &data, &binding, Some(&context)),
        &[],
    )
    .await;
    assert_eq!(result.unwrap_err().code(), CODE_RESPONSE);
    assert_eq!(seen.borrow()[0].1.as_deref(), Some("Bearer fixture-secret"));
    let why = why.unwrap();
    assert!(!why.to_string().contains(secret));
    let response = sdk::openapi(&why).response().unwrap();
    assert_eq!(response.retry_after(), Some(secret));
    assert_eq!(response.content(), Some(secret.as_bytes()));
}
