//! Servers: the effective servers are the operation's, else the Path Item's, else the
//! document's, and none means `/`. Relative URLs resolve against `location`; variables
//! take a supplied value, else their default; several servers are chosen at context
//! `server` by a declared URL. The destination, after election, substitution and
//! resolution, is the canonical origin that keys the request's credentials.
#[path = "support/sdk.rs"]
mod sdk;
use sdk::{Call, TestCall};
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{DirectLoopback, KIND_30, KIND_31, OpenApi};
use serde_json_compat::{Value, json};
use wire::{Seen, Source, call, challenge, host, source};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];
const LOCATION: &str = "https://descriptions.example.test/apis/openapi.json";

fn empty() -> Value {
    json!({"204": {"description": "empty"}})
}
/// One `GET /ping` operation under the given document-level servers, if any.
fn ping(version: &str, servers: Option<Value>) -> Value {
    let mut document = json!({
        "openapi": version,
        "info": {"title": "Servers", "version": "1"},
        "paths": {"/ping": {"get": {"responses": empty()}}}
    });
    if let Some(servers) = servers {
        document["servers"] = servers;
    }
    document
}
/// A context whose `server` is `value`.
fn served(value: Value) -> Value {
    json!({"server": value})
}
async fn targets(
    src: &Source,
    path: &str,
    method: &str,
    context: Option<&Value>,
) -> Result<String, openbindings_invocation::InvocationError> {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let result = call(&provider, src, path, method, &["{}"], context).await;
    let seen = seen.borrow();
    match result {
        Ok(()) => Ok(seen[0].target.clone()),
        Err(error) => {
            assert!(seen.is_empty(), "a refusal or challenge precedes the host");
            Err(error)
        }
    }
}
/// Assert that the target needs a base URL of the caller's own, asked for alone, and goes
/// where one sends it.
async fn needs_base_url(src: &Source, context: Option<&Value>) {
    let error = targets(src, "/ping", "get", context).await.unwrap_err();
    let challenge = challenge(&error);
    assert!(sdk::base_url_offered(&challenge), "{challenge}");
    assert!(sdk::server_choices(&challenge).is_empty(), "{challenge}");
    let base = served(json!({"baseUrl": "https://mine.example.test/base/"}));
    assert_eq!(
        targets(src, "/ping", "get", Some(&base)).await.unwrap(),
        "https://mine.example.test/base/ping"
    );
}
async fn unsupported(src: &Source, reason: &str) {
    let result = sdk::pulled(&OpenApi::default(), &src.kind, &src.data).await;
    assert!(
        sdk::omissions(&result).contains(&(
            "/paths/~1ping/get".to_owned(),
            if reason == "server-url-unusable" {
                "excluded"
            } else {
                "implementation-unsupported"
            }
            .to_owned(),
            format!("openbindings.openapi.{reason}")
        ))
    );
    assert_eq!(
        targets(src, "/ping", "get", None).await.unwrap_err().code(),
        "ERR_REFUSED"
    );
}

#[tokio::test]
async fn effective_servers_are_the_operations_else_the_path_items_else_the_documents() {
    for (kind, version) in KINDS {
        let document = json!({
            "openapi": version,
            "info": {"title": "Precedence", "version": "1"},
            "servers": [{"url": "https://document.example.test/v1"}],
            "paths": {
                "/root": {"get": {"responses": empty()}},
                "/item": {
                    "servers": [{"url": "https://path-item.example.test"}],
                    "get": {"responses": empty()},
                    "put": {
                        "servers": [{"url": "https://operation.example.test/"}],
                        "responses": empty()
                    }
                }
            }
        });
        let src = source(kind, &document, None);
        for (path, method, target) in [
            ("/root", "get", "https://document.example.test/v1/root"),
            ("/item", "get", "https://path-item.example.test/item"),
            // One trailing `/` on the server URL is dropped before the path is appended.
            ("/item", "put", "https://operation.example.test/item"),
        ] {
            assert_eq!(
                targets(&src, path, method, None).await.unwrap(),
                target,
                "{version} {method} {path}"
            );
        }
    }
}

#[tokio::test]
async fn no_servers_mean_one_server_at_the_location_root() {
    for (kind, version) in KINDS {
        for servers in [None, Some(json!([]))] {
            let document = ping(version, servers.clone());
            let src = source(kind, &document, Some(LOCATION));
            assert_eq!(
                targets(&src, "/ping", "get", None).await.unwrap(),
                "https://descriptions.example.test/ping",
                "{version} {servers:?}"
            );
            // Without a `location`, the implied `/` has nothing to resolve against, so only a
            // base URL of the caller's own can stand for it.
            needs_base_url(&source(kind, &document, None), None).await;
        }
    }
}

#[tokio::test]
async fn an_empty_list_defers_and_the_implied_root_is_the_entry_documents() {
    use dynamic_openapi_client::{graph::ReferenceKind, inspect::Edition};
    use openbindings_openapi::{Options, ResourceInput, ResourceLayout};
    const PIECES: &str = "https://pieces.example.test/shared/routes.json";
    let get = |servers: Option<Value>| {
        let mut operation = json!({"responses": empty()});
        if let Some(servers) = servers {
            operation["servers"] = servers;
        }
        operation
    };
    for (kind, version) in KINDS {
        let edition = if version.starts_with("3.0") {
            Edition::OpenApi30
        } else {
            Edition::OpenApi31
        };
        // Path Items in another document: one declaring an empty list, one whose operation
        // declares one, and one declaring nothing, which inherits the entry document's.
        let pieces = json!({
            "Declared": {"servers": [], "get": get(None)},
            "Own": {"get": get(Some(json!([])))},
            "Inherits": {"get": get(None)}
        });
        let mut layout = ResourceLayout::new();
        for name in ["/Declared", "/Own", "/Inherits"] {
            layout = layout.protocol(name, ReferenceKind::PathItem, edition);
        }
        let mut options = Options::default();
        options.resources = vec![
            ResourceInput::at(PIECES, pieces.to_string().into_bytes())
                .unwrap()
                .layout(layout),
        ];
        for document_servers in [
            None,
            Some(json!([])),
            Some(json!([{"url": "https://document.example.test"}])),
        ] {
            let mut document = json!({
                "openapi": version,
                "info": {"title": "Implied servers", "version": "1"},
                "paths": {
                    "/document": {"get": get(None)},
                    "/operation": {"get": get(Some(json!([])))},
                    "/path-item": {"servers": [], "get": get(None)},
                    "/declared": {"$ref": format!("{PIECES}#/Declared")},
                    "/own": {"$ref": format!("{PIECES}#/Own")},
                    "/inherits": {"$ref": format!("{PIECES}#/Inherits")}
                }
            });
            if let Some(servers) = &document_servers {
                document["servers"] = servers.clone();
            }
            for location in [Some(LOCATION), None] {
                let src = source(kind, &document, location);
                let pulled =
                    sdk::pulled(&OpenApi::new(options.clone()).unwrap(), kind, &src.data).await;
                for path in [
                    "/document",
                    "/operation",
                    "/path-item",
                    "/declared",
                    "/own",
                    "/inherits",
                ] {
                    // An empty list defers to the next level, and only the entry document
                    // gives the default `/`, against its own location, even when the empty
                    // list is declared in another document.
                    let origin = match &document_servers {
                        Some(servers) if servers[0].is_object() => {
                            Some("https://document.example.test")
                        }
                        _ => location.map(|_| "https://descriptions.example.test"),
                    };
                    let case = format!("{version} {path} {location:?} {document_servers:?}");
                    assert!(sdk::binding_for(&pulled, path, "get").is_some(), "{case}");
                    let seen = Seen::default();
                    let provider = OpenApi::new(options.clone())
                        .unwrap()
                        .with_transport(host(seen.clone()));
                    let result = call(&provider, &src, path, "get", &["{}"], None).await;
                    match origin {
                        Some(origin) => {
                            result.unwrap();
                            assert_eq!(
                                seen.borrow()[0].target,
                                format!("{origin}{path}"),
                                "{case}"
                            );
                        }
                        // With no base, only a base URL of the caller's own can stand
                        // for the implied `/`.
                        None => {
                            let challenge = challenge(&result.unwrap_err());
                            assert!(sdk::base_url_offered(&challenge), "{case}");
                            assert!(sdk::server_choices(&challenge).is_empty(), "{case}");
                            assert!(seen.borrow().is_empty(), "{case}");
                        }
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn relative_server_urls_resolve_against_the_location() {
    for (kind, version) in KINDS {
        for (url, target) in [
            ("/v2", "https://descriptions.example.test/v2/ping"),
            ("v2/", "https://descriptions.example.test/apis/v2/ping"),
            ("..", "https://descriptions.example.test/ping"),
            (
                "//mirror.example.test:8443",
                "https://mirror.example.test:8443/ping",
            ),
        ] {
            let document = ping(version, Some(json!([{"url": url}])));
            assert_eq!(
                targets(
                    &source(kind, &document, Some(LOCATION)),
                    "/ping",
                    "get",
                    None
                )
                .await
                .unwrap(),
                target,
                "{version} {url}"
            );
            needs_base_url(&source(kind, &document, None), None).await;
        }
        // Beside an absolute server, a relative one without a `location` is offered as no
        // declared choice, and named it needs a base URL of the caller's own.
        let document = ping(
            version,
            Some(json!([{"url": "/v2"}, {"url": "https://absolute.example.test"}])),
        );
        let src = source(kind, &document, None);
        let error = targets(&src, "/ping", "get", None).await.unwrap_err();
        assert_eq!(
            sdk::server_choices(&challenge(&error)),
            ["https://absolute.example.test"]
        );
        needs_base_url(&src, Some(&served(json!({"url": "/v2"})))).await;
        assert_eq!(
            targets(
                &src,
                "/ping",
                "get",
                Some(&served(json!({"url": "https://absolute.example.test"})))
            )
            .await
            .unwrap(),
            "https://absolute.example.test/ping"
        );
        // With a `location`, both resolve.
        let src = source(kind, &document, Some(LOCATION));
        assert_eq!(
            targets(&src, "/ping", "get", Some(&served(json!({"url": "/v2"}))))
                .await
                .unwrap(),
            "https://descriptions.example.test/v2/ping"
        );
    }
}

#[tokio::test]
async fn variables_take_a_supplied_value_else_their_default() {
    for (kind, version) in KINDS {
        let document = ping(
            version,
            Some(json!([{
                "url": "https://{region}.example.test/{version}",
                "variables": {
                    "region": {"default": "eu", "enum": ["eu", "us"]},
                    "version": {"default": "v1"},
                    "tenant": {"default": "shared"}
                }
            }])),
        );
        let src = source(kind, &document, None);
        for (variables, target) in [
            (None, "https://eu.example.test/v1/ping"),
            (Some(json!({})), "https://eu.example.test/v1/ping"),
            (
                Some(json!({"region": "us"})),
                "https://us.example.test/v1/ping",
            ),
            (
                Some(json!({"version": "v9"})),
                "https://eu.example.test/v9/ping",
            ),
            (
                Some(json!({"region": "us", "version": "beta"})),
                "https://us.example.test/beta/ping",
            ),
            // A declared variable the URL does not use changes nothing.
            (
                Some(json!({"tenant": "acme"})),
                "https://eu.example.test/v1/ping",
            ),
        ] {
            let context = variables.map(|v| served(json!({"variables": v})));
            assert_eq!(
                targets(&src, "/ping", "get", context.as_ref())
                    .await
                    .unwrap(),
                target,
                "{version} {context:?}"
            );
        }
        // `url` is optional with one server, and names it exactly when given.
        let named = served(
            json!({"url": "https://{region}.example.test/{version}", "variables": {"region": "us"}}),
        );
        assert_eq!(
            targets(&src, "/ping", "get", Some(&named)).await.unwrap(),
            "https://us.example.test/v1/ping"
        );
        for variables in [
            json!({"region": "ap"}),
            json!({"region": ""}),
            json!({"zone": "a"}),
            json!({"region": 7}),
            json!({"region": null}),
            json!(["us"]),
            json!("us"),
        ] {
            assert_eq!(
                targets(
                    &src,
                    "/ping",
                    "get",
                    Some(&served(json!({"variables": variables})))
                )
                .await
                .unwrap_err()
                .code(),
                "ERR_REFUSED",
                "{version} {variables}"
            );
        }
    }
}

#[tokio::test]
async fn a_templated_destination_is_the_origin_its_credentials_are_keyed_by() {
    for (kind, version) in KINDS {
        let mut document = ping(
            version,
            Some(json!([{
                "url": "https://{region}.example.test",
                "variables": {"region": {"default": "eu", "enum": ["eu", "us"]}}
            }])),
        );
        document["components"] =
            json!({"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}});
        document["security"] = json!([{"Token": []}]);
        let src = source(kind, &document, None);
        let context = |region: Option<&str>, origin: &str| {
            let mut context = json!({"credentials": {origin: {"Token": "fixture-token"}}});
            if let Some(region) = region {
                context["server"] = json!({"variables": {"region": region}});
            }
            context
        };
        assert_eq!(
            targets(
                &src,
                "/ping",
                "get",
                Some(&context(Some("us"), "https://us.example.test"))
            )
            .await
            .unwrap(),
            "https://us.example.test/ping"
        );
        assert_eq!(
            targets(
                &src,
                "/ping",
                "get",
                Some(&context(None, "https://eu.example.test"))
            )
            .await
            .unwrap(),
            "https://eu.example.test/ping"
        );
        // A credential for another destination is never read for this one: the
        // destination's own credentials are asked for, under its canonical origin.
        for (region, origin, asked) in [
            (None, "https://us.example.test", "https://eu.example.test"),
            (
                Some("us"),
                "https://eu.example.test",
                "https://us.example.test",
            ),
        ] {
            let error = targets(&src, "/ping", "get", Some(&context(region, origin)))
                .await
                .unwrap_err();
            let challenge = challenge(&error);
            assert_eq!(
                sdk::credential_origin(&challenge["schema"]).as_deref(),
                Some(asked),
                "{version} {region:?} {origin}"
            );
            assert!(!challenge.to_string().contains("fixture-token"));
        }
    }
}

#[tokio::test]
async fn a_variable_the_url_does_not_use_never_reappears_in_a_challenge() {
    for (kind, version) in KINDS {
        let mut document = ping(
            version,
            Some(json!([{
                "url": "https://{region}.example.test",
                "variables": {
                    "region": {"default": "eu", "enum": ["eu", "us"]},
                    "tenant": {"default": "shared"}
                }
            }])),
        );
        document["components"] =
            json!({"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}});
        document["security"] = json!([{"Token": []}]);
        let src = source(kind, &document, None);
        // `tenant` decides nothing, so the security challenge carries only what decided the
        // destination, and never the supplied value.
        let context = served(json!({"variables": {"region": "us", "tenant": "confidential-0123"}}));
        let error = targets(&src, "/ping", "get", Some(&context))
            .await
            .unwrap_err();
        let challenge = challenge(&error);
        assert_eq!(
            challenge["schema"]["properties"]["server"],
            json!({"const": {"variables": {"region": "us"}}})
        );
        assert!(!challenge.to_string().contains("confidential-0123"));
    }
}

#[tokio::test]
async fn a_server_choice_offers_each_declared_server_in_document_order_with_its_description() {
    // The document lists its servers in the order it prefers them, and describes them in
    // its own words: the challenge keeps both, one titled branch per server.
    for (kind, version) in KINDS {
        let document = ping(
            version,
            Some(json!([
                {"url": "https://zulu.example.test", "description": "Production"},
                {"url": "https://alpha.example.test"},
                {"url": "https://beta.example.test", "description": "Sandbox, reset nightly"}
            ])),
        );
        let src = source(kind, &document, None);
        let error = targets(&src, "/ping", "get", None).await.unwrap_err();
        let challenge = challenge(&error);
        assert_eq!(
            sdk::server_choices(&challenge),
            [
                "https://zulu.example.test",
                "https://alpha.example.test",
                "https://beta.example.test"
            ],
            "{version}"
        );
        let branches = sdk::server_branches(&challenge);
        let titled: Vec<_> = branches
            .iter()
            .map(|b| (b["title"].clone(), b.get("description").cloned()))
            .collect();
        assert_eq!(
            titled[..3],
            [
                (
                    json!("https://zulu.example.test"),
                    Some(json!("Production"))
                ),
                (json!("https://alpha.example.test"), None),
                (
                    json!("https://beta.example.test"),
                    Some(json!("Sandbox, reset nightly"))
                ),
            ],
            "{version}"
        );
        assert_eq!(
            branches[3]["title"], "A base URL of the caller's own",
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_server_choice_offers_the_variables_each_server_substitutes() {
    // Context `server` elects a server and its variable values (OA31-088, OA31-089), so the
    // challenge offers each declared server's variables beside its URL: optional, each a
    // string with its declared enum, in document order, and default. A value outside the
    // enum, or a variable the server does not declare, would refuse; the schema admits
    // neither.
    for (kind, version) in KINDS {
        let document = ping(
            version,
            Some(json!([
                {"url": "https://{account}.example.test/{stage}", "variables": {
                    "account": {"default": "apiexamples"},
                    "stage": {"default": "v1", "enum": ["v2", "v1", "v2"]},
                    "unused": {"default": "x"}
                }},
                {"url": "https://static.example.test"}
            ])),
        );
        let src = source(kind, &document, None);
        let error = targets(&src, "/ping", "get", None).await.unwrap_err();
        let branches = sdk::server_branches(&challenge(&error));
        assert_eq!(
            branches[0]["properties"]["variables"],
            json!({
                "type": "object",
                "properties": {
                    "account": {"type": "string", "default": "apiexamples"},
                    "stage": {"type": "string", "enum": ["v2", "v1"], "default": "v1"}
                },
                "additionalProperties": false
            }),
            "{version}"
        );
        assert_eq!(branches[0]["required"], json!(["url"]), "{version}");
        assert!(
            branches[1]["properties"].get("variables").is_none(),
            "{version}"
        );
        // An answer the schema admits proceeds with the values it gives.
        let answer = served(json!({
            "url": "https://{account}.example.test/{stage}",
            "variables": {"account": "storeframework", "stage": "v2"}
        }));
        let schema =
            openbindings::JsonValue::parse(challenge(&error)["schema"].to_string()).unwrap();
        assert!(sdk::satisfies(&schema, &answer.to_string()), "{version}");
        for refused in [
            json!({"stage": "v3"}),
            json!({"region": "eu"}),
            json!({"stage": 2}),
        ] {
            let mut refused_answer = answer.clone();
            refused_answer["server"]["variables"] = refused.clone();
            assert!(
                !sdk::satisfies(&schema, &refused_answer.to_string()),
                "{version} {refused}"
            );
        }
        assert_eq!(
            targets(&src, "/ping", "get", Some(&answer)).await.unwrap(),
            "https://storeframework.example.test/v2/ping",
            "{version}"
        );
    }
}

#[tokio::test]
async fn several_servers_are_chosen_by_url_at_the_server_point() {
    for (kind, version) in KINDS {
        let document = ping(
            version,
            Some(json!([
                {"url": "https://b.example.test"},
                {"url": "https://a.example.test/v1"},
                {"url": "https://b.example.test"}
            ])),
        );
        let src = source(kind, &document, None);
        for context in [
            None,
            Some(json!({})),
            Some(served(json!({}))),
            Some(served(json!({"variables": {}}))),
        ] {
            let error = targets(&src, "/ping", "get", context.as_ref())
                .await
                .unwrap_err();
            let challenge = challenge(&error);
            let schema = &challenge["schema"];
            assert_eq!(schema["type"], "object");
            assert_eq!(schema["required"], json!(["server"]));
            // Each declared server once, in document order, titled by its URL, or a base
            // URL of the caller's own.
            assert_eq!(
                schema["properties"]["server"]["oneOf"][0],
                json!({
                    "title": "https://b.example.test",
                    "type": "object",
                    "properties": {"url": {"type": "string", "enum": ["https://b.example.test"]}},
                    "required": ["url"],
                    "additionalProperties": false
                }),
                "{version} {context:?}"
            );
            assert_eq!(
                sdk::server_choices(&challenge),
                ["https://b.example.test", "https://a.example.test/v1"],
                "{version} {context:?}"
            );
            assert_eq!(
                schema["properties"]["server"]["oneOf"]
                    .as_array()
                    .unwrap()
                    .len(),
                3
            );
            assert!(sdk::base_url_offered(&challenge));
        }
        for (url, target) in [
            (
                "https://a.example.test/v1",
                "https://a.example.test/v1/ping",
            ),
            ("https://b.example.test", "https://b.example.test/ping"),
        ] {
            assert_eq!(
                targets(&src, "/ping", "get", Some(&served(json!({"url": url}))))
                    .await
                    .unwrap(),
                target
            );
        }
        for choice in [
            json!("https://a.example.test/v1"),
            json!({"url": null}),
            json!({"url": "https://a.example.test/v1", "variables": {"x": "y"}}),
            json!({"url": "https://a.example.test/v1", "other": 1}),
        ] {
            assert_eq!(
                targets(&src, "/ping", "get", Some(&served(choice.clone())))
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {choice}"
            );
        }
        // A `url` naming no effective server, as written, is asked for again among the
        // declared ones: the document may no longer declare the server it named.
        for url in [
            "https://a.example.test/v1/",
            "HTTPS://A.EXAMPLE.TEST/v1",
            "https://c.example.test",
        ] {
            let error = targets(&src, "/ping", "get", Some(&served(json!({"url": url}))))
                .await
                .unwrap_err();
            assert_eq!(
                sdk::server_choices(&challenge(&error)),
                ["https://b.example.test", "https://a.example.test/v1"],
                "{version} {url}"
            );
        }
        // Identical declarations are one server, so no choice is needed.
        let document = ping(
            version,
            Some(
                json!([{"url": "https://same.example.test"}, {"url": "https://same.example.test"}]),
            ),
        );
        assert_eq!(
            targets(&source(kind, &document, None), "/ping", "get", None)
                .await
                .unwrap(),
            "https://same.example.test/ping"
        );
        // One URL declared with different variables is told apart by the variables it
        // needs; whose declarations' own variables cannot be read, it is unusable.
        let document = ping(
            version,
            Some(json!([
                {"url": "https://{host}.example.test", "variables": {"host": {"default": "one"}}},
                {"url": "https://{host}.example.test", "variables": {"host": {"enum": []}}}
            ])),
        );
        unsupported(&source(kind, &document, None), "server-url-unusable").await;
    }
}

#[tokio::test]
async fn a_base_url_of_the_callers_own_replaces_the_effective_servers() {
    for (kind, version) in KINDS {
        for servers in [
            Some(json!([{"url": "https://only.example.test"}])),
            Some(json!([{"url": "https://a.example.test"}, {"url": "https://b.example.test"}])),
            // An implied `/` that has no `location` to resolve against.
            None,
        ] {
            let src = source(kind, &ping(version, servers.clone()), None);
            // The URL Standard's serialization of the base URL, less one trailing `/`, is
            // where the path is appended.
            for (base, target) in [
                (
                    "https://mine.example.test",
                    "https://mine.example.test/ping",
                ),
                (
                    "HTTPS://Mine.Example.TEST:443/v1/",
                    "https://mine.example.test/v1/ping",
                ),
                ("http://127.1:8080/v1", "http://127.0.0.1:8080/v1/ping"),
            ] {
                assert_eq!(
                    targets(
                        &src,
                        "/ping",
                        "get",
                        Some(&served(json!({"baseUrl": base})))
                    )
                    .await
                    .unwrap(),
                    target,
                    "{version} {servers:?} {base}"
                );
            }
            // Nothing may elect a server beside it, and it is a URL the kinds can send to.
            for choice in [
                json!({"baseUrl": "https://mine.example.test", "url": "https://a.example.test"}),
                json!({"baseUrl": "https://mine.example.test", "variables": {}}),
                json!({"baseUrl": 7}),
                json!({"baseUrl": "mine.example.test"}),
                json!({"baseUrl": "https://mine.example.test/?a=1"}),
            ] {
                assert_eq!(
                    targets(&src, "/ping", "get", Some(&served(choice.clone())))
                        .await
                        .unwrap_err()
                        .code(),
                    "ERR_REFUSED",
                    "{version} {servers:?} {choice}"
                );
            }
        }
    }
}

#[tokio::test]
async fn server_declarations_this_implementation_cannot_send_to_are_refused() {
    for (kind, version) in KINDS {
        for servers in [
            json!([{"url": "https://query.example.test/?tenant=a"}]),
            json!([{"url": "https://fragment.example.test/#top"}]),
            json!([{"url": "https://{host}.example.test"}]),
            json!([{"url": "https://{host}.example.test", "variables": {"host": {}}}]),
            json!([{"url": "https://{host}.example.test", "variables": {"host": {"default": "a", "enum": [1]}}}]),
            json!([{"url": "https://{host.example.test", "variables": {"host": {"default": "a"}}}]),
        ] {
            let src = source(kind, &ping(version, Some(servers.clone())), Some(LOCATION));
            unsupported(&src, "server-url-unusable").await;
        }
        // Beside a usable server, an unusable one is no choice.
        let document = ping(
            version,
            Some(
                json!([{"url": "https://query.example.test/?tenant=a"}, {"url": "https://plain.example.test"}]),
            ),
        );
        let src = source(kind, &document, None);
        let error = targets(&src, "/ping", "get", None).await.unwrap_err();
        assert_eq!(
            sdk::server_choices(&challenge(&error)),
            ["https://plain.example.test"]
        );
        assert_eq!(
            targets(
                &src,
                "/ping",
                "get",
                Some(&served(
                    json!({"url": "https://query.example.test/?tenant=a"})
                ))
            )
            .await
            .unwrap_err()
            .code(),
            "ERR_REFUSED"
        );
    }
}

#[tokio::test]
async fn a_target_whose_every_server_is_another_protocols_needs_a_callers_base_url() {
    // OA31-132 excludes servers whose scheme is not `http` or `https`, applied by OA31-093,
    // but context `server.baseUrl` replaces the effective servers (OA31-088). So a target
    // with no other effective server is offered and called at a base URL of the caller's
    // own. Without one it cannot be sent (OA31-093, the corpus's Q096), and no case of
    // OA31-130 asks for one, so the call refuses. Only a host that refuses a caller's base
    // URL leaves such a target outside the kind, which a pull reports as an exclusion under
    // OA31-093.
    let mut options = openbindings_openapi::Options::default();
    options.caller_base_url = false;
    let strict = OpenApi::new(options).unwrap();
    let base = served(json!({"baseUrl": "https://mine.example.test/base/"}));
    for (kind, version) in KINDS {
        for servers in [
            json!([{"url": "ftp://files.example.test"}]),
            json!([{"url": "wss://a.example.test"}, {"url": "ftp://b.example.test"}]),
        ] {
            let src = source(kind, &ping(version, Some(servers.clone())), Some(LOCATION));
            let result = sdk::pulled(&OpenApi::default(), &src.kind, &src.data).await;
            assert!(
                sdk::omissions(&result).is_empty(),
                "{version} {servers}: {:?}",
                sdk::omissions(&result)
            );
            assert!(
                sdk::binding_for(&result, "/ping", "get").is_some(),
                "{version} {servers}"
            );
            assert_eq!(
                targets(&src, "/ping", "get", Some(&base)).await.unwrap(),
                "https://mine.example.test/base/ping",
                "{version} {servers}"
            );
            // Without a base URL, or naming one of them, the call refuses before any request.
            let named = served(json!({"url": servers[0]["url"]}));
            for context in [None, Some(&named)] {
                assert_eq!(
                    targets(&src, "/ping", "get", context)
                        .await
                        .unwrap_err()
                        .code(),
                    "ERR_REFUSED",
                    "{version} {servers} {context:?}"
                );
                let request = sdk::request(
                    kind,
                    &src.data,
                    &json!({"path": "/ping", "method": "get"}),
                    context,
                );
                assert!(
                    matches!(
                        OpenApi::default().call_result(&request, None).await,
                        Ok(Call::Refused(ref refusal)) if refusal.code() == "server-scheme-excluded"
                    ),
                    "{version} {servers} {context:?}"
                );
            }
            // The step as printed supplies one, as above.
            let request = sdk::request(
                kind,
                &src.data,
                &json!({"path": "/ping", "method": "get"}),
                None,
            );
            let Ok(Call::Refused(why)) = OpenApi::default().call_result(&request, None).await
            else {
                panic!("{version} {servers}");
            };
            assert_eq!(
                why.message(),
                Some(
                    "No effective server is http or https (OA31-093). Set context at /server/baseUrl."
                )
            );
            assert_eq!(why.remedy().target(), "/server/baseUrl");
            // A host refusing a caller's base URL leaves the target excluded.
            let result = sdk::pulled(&strict, &src.kind, &src.data).await;
            let entry = sdk::result_json(&result)["report"]["omitted"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["details"]["target"] == "/paths/~1ping/get")
                .cloned()
                .unwrap();
            assert_eq!(entry["status"], "excluded", "{version} {servers}");
            assert_eq!(
                entry["reasonCode"], "openbindings.openapi.server-scheme-excluded",
                "{version} {servers}"
            );
            assert_eq!(entry["rule"], "OA31-093", "{version} {servers}");
            let request = sdk::request(
                kind,
                &src.data,
                &json!({"path": "/ping", "method": "get"}),
                None,
            );
            assert!(
                matches!(
                    strict.call_result(&request, None).await,
                    Ok(Call::Refused(ref refusal)) if refusal.code() == "server-scheme-excluded"
                ),
                "{version} {servers}"
            );
        }
        // Beside an unusable `https` server, the exclusion no longer accounts for the
        // target alone.
        let servers =
            json!([{"url": "ftp://files.example.test"}, {"url": "https://q.example.test/?a=1"}]);
        let src = source(kind, &ping(version, Some(servers)), Some(LOCATION));
        unsupported(&src, "server-url-unusable").await;
        // Beside a usable one, such a server is no choice.
        let servers =
            json!([{"url": "ftp://files.example.test"}, {"url": "https://plain.example.test"}]);
        let src = source(kind, &ping(version, Some(servers)), None);
        let error = targets(&src, "/ping", "get", None).await.unwrap_err();
        assert_eq!(
            sdk::server_choices(&challenge(&error)),
            ["https://plain.example.test"],
            "{version}"
        );
    }
}

#[tokio::test]
async fn an_enum_limits_supplied_values_in_30_and_holds_the_default_in_31() {
    // OA31-089: in 3.1 an `enum` is nonempty and holds the default, or its server is
    // unusable. OA30-021: in 3.0 it limits only supplied values, so an empty `enum`, or a
    // default outside it, is no defect, the default is inserted when nothing is supplied,
    // and a supplied value is accepted when the `enum` lists it or it equals the default.
    for variable in [
        json!({"default": "beta", "enum": ["v1", "v2"]}),
        json!({"default": "beta", "enum": []}),
    ] {
        let servers =
            json!([{"url": "https://api.example.test/{v}", "variables": {"v": variable}}]);
        let src = source(KIND_31, &ping("3.1.2", Some(servers.clone())), None);
        unsupported(&src, "server-url-unusable").await;
        let src = source(KIND_30, &ping("3.0.4", Some(servers)), None);
        let supplied = |value: &str| served(json!({"variables": {"v": value}}));
        assert_eq!(
            targets(&src, "/ping", "get", None).await.unwrap(),
            "https://api.example.test/beta/ping",
            "{variable}"
        );
        assert_eq!(
            targets(&src, "/ping", "get", Some(&supplied("beta")))
                .await
                .unwrap(),
            "https://api.example.test/beta/ping",
            "{variable}"
        );
        let listed = variable["enum"].as_array().unwrap().first().cloned();
        if let Some(listed) = listed {
            let listed = listed.as_str().unwrap();
            assert_eq!(
                targets(&src, "/ping", "get", Some(&supplied(listed)))
                    .await
                    .unwrap(),
                format!("https://api.example.test/{listed}/ping"),
                "{variable}"
            );
        }
        assert_eq!(
            targets(&src, "/ping", "get", Some(&supplied("v3")))
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED",
            "{variable}"
        );
    }
}

#[tokio::test]
async fn declarations_of_one_url_with_equal_variables_count_once_however_written() {
    for (kind, version) in KINDS {
        // The same variables, written with another member order, spacing and escape.
        let text = format!(
            r#"{{"openapi":"{version}","info":{{"title":"Equal","version":"1"}},
            "servers":[
              {{"url":"https://{{region}}.example.test","variables":{{"region":{{"default":"eu","enum":["eu","us"]}}}}}},
              {{"url":"https://{{region}}.example.test","variables":{{ "region" : {{ "enum" : [ "eu" , "us" ], "default" : "eu" }} }}}}
            ],
            "paths":{{"/ping":{{"get":{{"responses":{{"204":{{"description":"empty"}}}}}}}}}}}}"#
        );
        let src = Source {
            kind: kind.into(),
            data: json!({"document": text}).to_string(),
        };
        assert_eq!(
            targets(&src, "/ping", "get", None).await.unwrap(),
            "https://eu.example.test/ping",
            "{version}"
        );
        let us = served(json!({"variables": {"region": "us"}}));
        assert_eq!(
            targets(&src, "/ping", "get", Some(&us)).await.unwrap(),
            "https://us.example.test/ping",
            "{version}"
        );
        // With different variables the URL elects a server only when the supplied values
        // make both declarations expand alike; otherwise the variable is asked for.
        let differing = text.replacen(r#""default" : "eu""#, r#""default" : "us""#, 1);
        assert_ne!(differing, text);
        let src = Source {
            kind: kind.into(),
            data: json!({"document": differing}).to_string(),
        };
        let error = targets(&src, "/ping", "get", None).await.unwrap_err();
        let schema = &challenge(&error)["schema"]["properties"]["server"]["oneOf"][0];
        assert_eq!(
            schema["properties"]["url"]["enum"],
            json!(["https://{region}.example.test"]),
            "{version}"
        );
        assert_eq!(
            schema["properties"]["variables"]["required"],
            json!(["region"]),
            "{version}"
        );
        assert_eq!(
            targets(&src, "/ping", "get", Some(&us)).await.unwrap(),
            "https://us.example.test/ping",
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_relative_value_for_an_absolute_default_resolves_against_the_location() {
    for (kind, version) in KINDS {
        let servers = json!([{
            "url": "{endpoint}",
            "variables": {"endpoint": {"default": "https://api.example.test"}}
        }]);
        let mut document = ping(version, Some(servers));
        let anonymous = source(kind, &document, Some(LOCATION));
        let staging = served(json!({"variables": {"endpoint": "/staging"}}));
        // The client resolves the chosen relative URL against the declaring location.
        assert_eq!(
            targets(&anonymous, "/ping", "get", Some(&staging))
                .await
                .unwrap(),
            "https://descriptions.example.test/staging/ping",
            "{version}"
        );
        // So does the destination whose canonical origin keys the credentials.
        document["components"] =
            json!({"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}});
        document["security"] = json!([{"Token": []}]);
        let secured = source(kind, &document, Some(LOCATION));
        let mut context = staging.clone();
        context["credentials"] =
            json!({"https://descriptions.example.test": {"Token": "fixture-token"}});
        assert_eq!(
            targets(&secured, "/ping", "get", Some(&context))
                .await
                .unwrap(),
            "https://descriptions.example.test/staging/ping",
            "{version}"
        );
        // A credential for the default's origin is not the chosen destination's.
        context["credentials"] = json!({"https://api.example.test": {"Token": "fixture-token"}});
        let error = targets(&secured, "/ping", "get", Some(&context))
            .await
            .unwrap_err();
        assert_eq!(
            sdk::credential_origin(&challenge(&error)["schema"]).as_deref(),
            Some("https://descriptions.example.test"),
            "{version}"
        );
    }
}

#[tokio::test]
async fn credentials_are_keyed_by_the_destinations_canonical_origin() {
    for (kind, version) in KINDS {
        for (url, origin) in [
            (
                "https://api.example.test:8443/v1/",
                "https://api.example.test:8443",
            ),
            ("http://127.0.0.1/v1", "http://127.0.0.1"),
            ("http://[::1]:8080", "http://[::1]:8080"),
        ] {
            let mut document = ping(version, Some(json!([{"url": url}])));
            document["components"] =
                json!({"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}});
            document["security"] = json!([{"Token": []}]);
            let src = source(kind, &document, None);
            // A credential under the canonical origin is the destination's.
            let seen = Seen::default();
            let mut options = openbindings_openapi::Options::default();
            options.direct_loopback = DirectLoopback::Origins([origin.to_owned()].into());
            let provider = OpenApi::new(options)
                .unwrap()
                .with_transport(host(seen.clone()));
            let context = json!({"credentials": {origin: {"Token": "fixture-token"}}});
            call(&provider, &src, "/ping", "get", &["{}"], Some(&context))
                .await
                .unwrap();
            assert_eq!(
                seen.borrow()[0].header("authorization"),
                Some("Bearer fixture-token"),
                "{version} {url}"
            );
            // Unanswered, the challenge names that canonical origin.
            let error = call(&provider, &src, "/ping", "get", &["{}"], None)
                .await
                .unwrap_err();
            assert_eq!(
                sdk::credential_origin(&challenge(&error)["schema"]).as_deref(),
                Some(origin),
                "{version} {url}"
            );
        }
    }
}

#[tokio::test]
async fn a_server_url_is_sent_as_the_url_standard_serializes_it() {
    // The target starts with the URL Standard's serialization of the server URL: lowercase
    // scheme and host, IDNA A-labels, the default port dropped, IPv4 and IPv6 in their one
    // spelling. Only those change; a server URL whose path the parser would change cannot
    // be sent.
    for (kind, version) in KINDS {
        for (url, target) in [
            (
                "HTTPS://API.Example.TEST/v1",
                "https://api.example.test/v1/ping",
            ),
            (
                "https://api.example.test:443/v1",
                "https://api.example.test/v1/ping",
            ),
            ("http://127.0.0.1:80/v1", "http://127.0.0.1/v1/ping"),
            ("http://127.1/v1", "http://127.0.0.1/v1/ping"),
            ("http://[0:0:0:0:0:0:0:1]:8080", "http://[::1]:8080/ping"),
            (
                "https://b\u{fc}cher.example.test",
                "https://xn--bcher-kva.example.test/ping",
            ),
        ] {
            let src = source(kind, &ping(version, Some(json!([{"url": url}]))), None);
            assert_eq!(
                targets(&src, "/ping", "get", None).await.unwrap(),
                target,
                "{version} {url}"
            );
        }
        for url in [
            "https://api.example.test/v 1",
            "https://api.example.test/v1/../v2",
        ] {
            let src = source(kind, &ping(version, Some(json!([{"url": url}]))), None);
            unsupported(&src, "server-url-unusable").await;
        }
        // A template's chosen value is substituted before the URL is read.
        let document = ping(
            version,
            Some(
                json!([{"url": "https://{host}.example.test", "variables": {"host": {"default": "api"}}}]),
            ),
        );
        let src = source(kind, &document, None);
        let context = served(json!({"variables": {"host": "API"}}));
        assert_eq!(
            targets(&src, "/ping", "get", Some(&context)).await.unwrap(),
            "https://api.example.test/ping",
            "{version}"
        );
        // A value that makes a dot segment changes the path, which cannot be sent.
        let document = ping(
            version,
            Some(
                json!([{"url": "https://api.example.test/{v}", "variables": {"v": {"default": "v1"}}}]),
            ),
        );
        let src = source(kind, &document, None);
        let context = served(json!({"variables": {"v": ".."}}));
        assert_eq!(
            targets(&src, "/ping", "get", Some(&context))
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED",
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_server_from_a_referenced_resource_is_live_input() {
    use dynamic_openapi_client::{graph::ReferenceKind, inspect::Edition};
    use openbindings_openapi::{Options, ResourceInput, ResourceLayout};
    const PIECES: &str = "https://pieces.example.test/shared/routes.json";
    let get = || json!({"get": {"responses": empty()}});
    for (kind, version) in KINDS {
        let edition = if version.starts_with("3.0") {
            Edition::OpenApi30
        } else {
            Edition::OpenApi31
        };
        let item = |servers: Value| {
            let mut item = get();
            item["servers"] = servers;
            item
        };
        // Path Items in another document, each declaring its own servers.
        let pieces = json!({
            "Other": item(json!([{"url": "https://other.example.test/v1"}])),
            "Home": item(json!([{"url": "https://descriptions.example.test/v2"}])),
            "Relative": item(json!([{"url": "/v3"}])),
            "Tenant": item(json!([{
                "url": "https://{tenant}.example.test",
                "variables": {"tenant": {"default": "acme"}}
            }]))
        });
        let mut layout = ResourceLayout::new();
        for name in ["/Other", "/Home", "/Relative", "/Tenant"] {
            layout = layout.protocol(name, ReferenceKind::PathItem, edition);
        }
        let mut options = Options::default();
        options.resources = vec![
            ResourceInput::at(PIECES, pieces.to_string().into_bytes())
                .unwrap()
                .layout(layout),
        ];
        let document = json!({
            "openapi": version,
            "info": {"title": "Live servers", "version": "1"},
            "servers": [{"url": "https://descriptions.example.test"}],
            "paths": {
                "/other": {"$ref": format!("{PIECES}#/Other")},
                "/home": {"$ref": format!("{PIECES}#/Home")},
                "/relative": {"$ref": format!("{PIECES}#/Relative")},
                "/tenant": {"$ref": format!("{PIECES}#/Tenant")}
            }
        });
        let src = source(kind, &document, Some(LOCATION));
        let attempt = |path: &'static str, context: Option<Value>| {
            let (options, src) = (options.clone(), &src);
            async move {
                let seen = Seen::default();
                let provider = OpenApi::new(options)
                    .unwrap()
                    .with_transport(host(seen.clone()));
                let result = call(&provider, src, path, "get", &["{}"], context.as_ref()).await;
                let seen = seen.borrow();
                result.map(|()| seen[0].target.clone())
            }
        };
        // At the origin of `location` as written, the referenced server applies.
        assert_eq!(
            attempt("/home", None).await.unwrap(),
            "https://descriptions.example.test/v2/home",
            "{version}"
        );
        // Elsewhere, context must name it, and then it is the destination.
        let error = attempt("/other", None).await.unwrap_err();
        assert_eq!(
            sdk::server_choices(&challenge(&error)),
            ["https://other.example.test/v1"],
            "{version}"
        );
        let named = served(json!({"url": "https://other.example.test/v1"}));
        assert_eq!(
            attempt("/other", Some(named)).await.unwrap(),
            "https://other.example.test/v1/other",
            "{version}"
        );
        // An origin written by a variable is named only with the variable supplied.
        let error = attempt(
            "/tenant",
            Some(served(json!({"url": "https://{tenant}.example.test"}))),
        )
        .await
        .unwrap_err();
        let schema = &challenge(&error)["schema"]["properties"]["server"]["oneOf"][0];
        assert_eq!(
            schema["properties"]["variables"]["required"],
            json!(["tenant"]),
            "{version}"
        );
        let named = served(
            json!({"url": "https://{tenant}.example.test", "variables": {"tenant": "beta"}}),
        );
        assert_eq!(
            attempt("/tenant", Some(named)).await.unwrap(),
            "https://beta.example.test/tenant",
            "{version}"
        );
        // An origin that comes from the resource's own location, not the caller, needs a
        // base URL of the caller's own, and one sends the request there.
        let challenge = challenge(&attempt("/relative", None).await.unwrap_err());
        assert!(sdk::base_url_offered(&challenge), "{version}");
        assert!(sdk::server_choices(&challenge).is_empty(), "{version}");
        let base = served(json!({"baseUrl": "https://mine.example.test"}));
        assert_eq!(
            attempt("/relative", Some(base)).await.unwrap(),
            "https://mine.example.test/relative",
            "{version}"
        );
    }
}

/// The `server` a caller answering a server challenge strictly supplies: the first URL it
/// offers, and its variables exactly as the schema has them, each `const` kept and each
/// other required variable given by `choose`.
fn strict_answer(challenge: &Value, choose: impl Fn(&str) -> &'static str) -> Value {
    let branch = &challenge["schema"]["properties"]["server"]["oneOf"][0];
    let url = branch["properties"]["url"]["enum"][0].clone();
    let declared = &branch["properties"]["variables"];
    let variables = match declared.get("const") {
        Some(kept) => kept.clone(),
        None => {
            let mut variables = serde_json_compat::Map::new();
            for name in declared["required"].as_array().into_iter().flatten() {
                let name = name.as_str().unwrap();
                let value = declared["properties"][name]
                    .get("const")
                    .cloned()
                    .unwrap_or_else(|| json!(choose(name)));
                variables.insert(name.to_owned(), value);
            }
            Value::Object(variables)
        }
    };
    let mut server = json!({"url": url});
    if variables.as_object().is_some_and(|v| !v.is_empty()) {
        server["variables"] = variables;
    }
    served(server)
}

#[tokio::test]
async fn a_server_challenge_keeps_the_variables_already_chosen() {
    // OA31-131: a context that proceeds keeps the choices already made. One URL declared
    // twice with differing defaults asks for the variable still undecided and requires the
    // supplied one again, so a strict answer goes where the caller chose.
    for (kind, version) in KINDS {
        let template = "https://{region}.example.test/{stage}";
        let declaration = |stage: &str| json!({"url": template, "variables": {"region": {"default": "prod"}, "stage": {"default": stage}}});
        let src = source(
            kind,
            &ping(version, Some(json!([declaration("v1"), declaration("v2")]))),
            None,
        );
        let chosen = served(json!({"url": template, "variables": {"region": "staging"}}));
        let error = targets(&src, "/ping", "get", Some(&chosen))
            .await
            .unwrap_err();
        let challenge = challenge(&error);
        let variables =
            &challenge["schema"]["properties"]["server"]["oneOf"][0]["properties"]["variables"];
        assert_eq!(
            variables["properties"]["region"],
            json!({"const": "staging"}),
            "{version} {challenge}"
        );
        let mut required: Vec<_> = variables["required"].as_array().unwrap().clone();
        required.sort_by_key(|n| n.as_str().unwrap().to_owned());
        assert_eq!(required, [json!("region"), json!("stage")], "{version}");
        let answer = strict_answer(&challenge, |_| "v1");
        assert_eq!(
            targets(&src, "/ping", "get", Some(&answer)).await.unwrap(),
            "https://staging.example.test/v1/ping",
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_live_server_challenge_keeps_the_variables_already_chosen() {
    use dynamic_openapi_client::{graph::ReferenceKind, inspect::Edition};
    use openbindings_openapi::{Options, ResourceInput, ResourceLayout};
    const PIECES: &str = "https://pieces.example.test/shared/routes.json";
    for (kind, version) in KINDS {
        let edition = if version.starts_with("3.0") {
            Edition::OpenApi30
        } else {
            Edition::OpenApi31
        };
        let template = "https://{tenant}.example.test/{version}";
        let pieces = json!({"Tenant": {
            "servers": [{"url": template, "variables": {"tenant": {"default": "acme"}, "version": {"default": "v1"}}}],
            "get": {"responses": empty()}
        }});
        let mut options = Options::default();
        options.resources = vec![
            ResourceInput::at(PIECES, pieces.to_string().into_bytes())
                .unwrap()
                .layout(ResourceLayout::new().protocol(
                    "/Tenant",
                    ReferenceKind::PathItem,
                    edition,
                )),
        ];
        let document = json!({
            "openapi": version,
            "info": {"title": "Live servers", "version": "1"},
            "paths": {"/tenant": {"$ref": format!("{PIECES}#/Tenant")}}
        });
        let src = source(kind, &document, Some(LOCATION));
        let attempt = |context: Value| {
            let (options, src) = (options.clone(), &src);
            async move {
                let seen = Seen::default();
                let provider = OpenApi::new(options)
                    .unwrap()
                    .with_transport(host(seen.clone()));
                let result = call(&provider, src, "/tenant", "get", &["{}"], Some(&context)).await;
                let seen = seen.borrow();
                result.map(|()| seen[0].target.clone())
            }
        };
        // The path variable is chosen; the origin's variable is asked for, and the path
        // variable required again unchanged.
        let error = attempt(served(
            json!({"url": template, "variables": {"version": "v2"}}),
        ))
        .await
        .unwrap_err();
        let challenge = challenge(&error);
        let variables =
            &challenge["schema"]["properties"]["server"]["oneOf"][0]["properties"]["variables"];
        assert_eq!(
            variables["properties"]["version"],
            json!({"const": "v2"}),
            "{version} {challenge}"
        );
        let answer = strict_answer(&challenge, |_| "beta");
        assert_eq!(
            attempt(answer).await.unwrap(),
            "https://beta.example.test/v2/tenant",
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_supplied_value_must_be_allowed_by_every_declaration_of_its_url() {
    // OA31-089: a supplied value outside a declared `enum` cannot be sent. Each declaration of
    // a duplicated URL checks it, whichever comes first.
    for (kind, version) in KINDS {
        let first = json!({"url": "https://{r}.example.test", "variables": {"r": {"default": "a", "enum": ["a", "stage"]}}});
        let second = json!({"url": "https://{r}.example.test", "variables": {"r": {"default": "b", "enum": ["b"]}}});
        for servers in [json!([first, second]), json!([second, first])] {
            let src = source(kind, &ping(version, Some(servers.clone())), None);
            let stage =
                served(json!({"url": "https://{r}.example.test", "variables": {"r": "stage"}}));
            assert_eq!(
                targets(&src, "/ping", "get", Some(&stage))
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {servers}"
            );
        }
    }
}

#[tokio::test]
async fn a_host_can_refuse_a_callers_base_url_and_never_offer_one() {
    // With `Options.caller_base_url` false, a context naming a base URL of the caller's own
    // refuses, no server challenge offers one, and a server that only one could stand for
    // refuses instead of asking for it. The default allows them.
    let mut options = openbindings_openapi::Options::default();
    options.caller_base_url = false;
    let strict = || OpenApi::new(options.clone()).unwrap();
    for (kind, version) in KINDS {
        let several = source(
            kind,
            &ping(
                version,
                Some(
                    json!([{"url": "https://one.example.test"}, {"url": "https://two.example.test"}]),
                ),
            ),
            None,
        );
        let relative = source(kind, &ping(version, Some(json!([{"url": "/v1"}]))), None);
        let call_with = |provider: OpenApi, src: &Source, context: Option<Value>| {
            let src = Source {
                kind: src.kind.clone(),
                data: src.data.clone(),
            };
            async move {
                let seen = Seen::default();
                let provider = provider.with_transport(host(seen.clone()));
                let result = call(&provider, &src, "/ping", "get", &["{}"], context.as_ref()).await;
                assert!(seen.borrow().is_empty() || result.is_ok());
                result.map(|()| seen.borrow()[0].target.clone())
            }
        };
        let base = served(json!({"baseUrl": "https://mine.example.test/"}));
        // Allowed by default.
        assert_eq!(
            call_with(OpenApi::default(), &several, Some(base.clone()))
                .await
                .unwrap(),
            "https://mine.example.test/ping",
            "{version}"
        );
        // Refused, with its reason, when the host refuses it.
        assert_eq!(
            call_with(strict(), &several, Some(base.clone()))
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED",
            "{version}"
        );
        let request = sdk::request(
            kind,
            &several.data,
            &json!({"path": "/ping", "method": "get"}),
            Some(&base),
        );
        assert!(
            matches!(
                strict().call_result(&request, None).await,
                Ok(Call::Refused(ref refusal)) if refusal.code() == "caller-base-url-refused"
            ),
            "{version}"
        );
        // A server choice offers the declared servers alone.
        let error = call_with(strict(), &several, None).await.unwrap_err();
        let asked = challenge(&error);
        assert!(!sdk::base_url_offered(&asked), "{version} {asked}");
        assert_eq!(
            sdk::server_choices(&asked),
            ["https://one.example.test", "https://two.example.test"],
            "{version}"
        );
        // A relative server with no base needs a base URL, which no challenge may ask for.
        assert_eq!(
            call_with(strict(), &relative, None)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED",
            "{version}"
        );
        let request = sdk::request(
            kind,
            &relative.data,
            &json!({"path": "/ping", "method": "get"}),
            None,
        );
        assert!(
            matches!(
                strict().call_result(&request, None).await,
                Ok(Call::Refused(ref refusal)) if refusal.code() == "server-needs-base-url"
            ),
            "{version}"
        );
    }
}

#[tokio::test]
async fn a_target_only_a_callers_base_url_reaches_says_so_in_the_pull_report() {
    // A target whose every effective server names a scheme the kinds exclude is offered
    // because a caller's base URL can reach it, and a call without one refuses rather than
    // asks. A pull says so in the offered binding's lossy notes; a target with a usable
    // server carries no such note.
    let lossy = |result: &openbindings_source_pull::PullResult| -> Vec<(String, String)> {
        sdk::added(result)[0]["lossy"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|l| {
                (
                    l["reasonCode"].as_str().unwrap().to_owned(),
                    l["message"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    for (kind, version) in KINDS {
        for (servers, noted) in [
            (json!([{"url": "ftp://files.example.test"}]), true),
            (
                json!([{"url": "wss://a.example.test"}, {"url": "ftp://b.example.test"}]),
                true,
            ),
            (
                json!([{"url": "ftp://files.example.test"}, {"url": "https://plain.example.test"}]),
                false,
            ),
        ] {
            let src = source(kind, &ping(version, Some(servers.clone())), Some(LOCATION));
            let result = sdk::pulled(&OpenApi::default(), &src.kind, &src.data).await;
            let notes = lossy(&result);
            let note = notes
                .iter()
                .find(|(code, _)| code == "openbindings.openapi.server-base-url-required");
            assert_eq!(note.is_some(), noted, "{version} {servers}: {notes:?}");
            if let Some((_, message)) = note {
                assert!(message.contains("server.baseUrl"), "{message}");
                assert!(message.contains("OA31-093"), "{message}");
            }
        }
    }
}

#[tokio::test]
async fn an_unsendable_server_variable_default_can_be_replaced_at_the_call() {
    for (kind, version) in KINDS {
        for default in ["{your-agent-url}", "bad host"] {
            let declaration =
                json!({"url":"https://{agent_url}","variables":{"agent_url":{"default":default}}});
            let src = source(kind, &ping(version, Some(json!([declaration]))), None);
            let provider = OpenApi::default();
            let pull = sdk::pulled(&provider, kind, &src.data).await;
            assert_eq!(sdk::added(&pull).len(), 1);
            let request = sdk::request(
                kind,
                &src.data,
                &json!({"path":"/ping","method":"get"}),
                None,
            );
            let Ok(Call::Refused(why)) = provider.call_result(&request, None).await else {
                panic!("expected refusal")
            };
            assert_eq!(
                why.class(),
                Some(openbindings_openapi::RefusalClass::CannotBeSent)
            );
            let message = why.message().unwrap();
            assert!(
                message.contains("OA31-091, OA31-093") && message.contains("{agent_url}"),
                "{message}"
            );
            // The step as printed: set the variable the URL holds where the remedy says.
            assert_eq!(why.remedy().kind(), "context");
            assert_eq!(why.remedy().target(), "/server/variables");
            let context = served(json!({"variables":{"agent_url":"api.example.test"}}));
            assert_eq!(
                targets(&src, "/ping", "get", Some(&context)).await.unwrap(),
                "https://api.example.test/ping"
            );
        }
    }
}

#[tokio::test]
async fn pull_omits_a_template_without_a_sendable_substitution() {
    for (kind, version) in KINDS {
        for (url, variable) in [
            ("https://user:pw@{host}/", json!({"default":"host.test"})),
            ("https://{host}:99999/", json!({"default":"host.test"})),
            (
                "https://{host}/",
                json!({"default":"bad host","enum":["bad host","{here}"]}),
            ),
        ] {
            let servers = json!([{"url":url,"variables":{"host":variable}}]);
            let src = source(kind, &ping(version, Some(servers)), None);
            let provider = OpenApi::default();
            let pull = sdk::pulled(&provider, kind, &src.data).await;
            assert!(sdk::added(&pull).is_empty(), "{version} {url}");
            let entry = &sdk::result_json(&pull)["report"]["omitted"][0];
            let fixed = url.contains('@') || url.contains(":99999");
            let reason = if fixed {
                "openbindings.openapi.server-url-unusable"
            } else {
                "openbindings.openapi.server-profile-unimplemented"
            };
            assert_eq!(entry["reasonCode"], reason);
            let cause = if url.contains(":99999") {
                assert_eq!(entry["rule"], "OA31-093");
                assert_eq!(entry["details"]["remedy"]["target"], "/servers/0/url");
                "its URL with its defaults has an invalid port (OA31-091, OA31-093)"
            } else {
                "its URL with its defaults makes no http or https URL without userinfo, query or fragment that parsing leaves unchanged (OA31-091, OA31-093)"
            };
            assert!(
                entry["message"].as_str().unwrap().contains(cause),
                "{entry}"
            );
            let request = sdk::request(
                kind,
                &src.data,
                &json!({"path":"/ping","method":"get"}),
                None,
            );
            let Ok(Call::Refused(why)) = provider.call_result(&request, None).await else {
                panic!("expected refusal for {url}")
            };
            assert_eq!(
                why.class(),
                Some(openbindings_openapi::RefusalClass::CannotBeSent)
            );
            assert!(!why.message().unwrap().contains("server.variables.host"));
        }
    }
}

#[tokio::test]
async fn pull_offers_a_template_with_a_sendable_enum_value() {
    for (kind, version) in KINDS {
        let servers = json!([{"url":"https://{host}:{port}/", "variables":{
            "host":{"default":"bad host","enum":["bad host","api.example.test"]},
            "port":{"default":"99999","enum":["99999","99998","8443"]}
        }}]);
        let src = source(kind, &ping(version, Some(servers)), None);
        let pull = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        assert_eq!(sdk::added(&pull).len(), 1);
        let context = served(json!({"variables":{"host":"api.example.test","port":"8443"}}));
        assert_eq!(
            targets(&src, "/ping", "get", Some(&context)).await.unwrap(),
            "https://api.example.test:8443/ping"
        );
    }
}

#[tokio::test]
async fn a_repeated_variable_can_supply_both_a_host_and_a_port() {
    for (kind, version) in KINDS {
        for variable in [
            json!({"default":"bad host"}),
            json!({"default":"bad host","enum":["bad host","a","42"]}),
        ] {
            let servers = json!([{"url":"https://{part}:{part}/","variables":{"part":variable}}]);
            let src = source(kind, &ping(version, Some(servers)), None);
            let pull = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
            assert_eq!(sdk::added(&pull).len(), 1, "{variable}");
            let context = served(json!({"variables":{"part":"42"}}));
            assert_eq!(
                targets(&src, "/ping", "get", Some(&context)).await.unwrap(),
                "https://0.0.0.42:42/ping"
            );
        }
    }
}

#[tokio::test]
async fn each_failed_server_retains_its_cause_at_election() {
    use openbindings_openapi::RefusalClass::{CannotBeSent, Excluded, Unusable};
    for (decl, class, rule) in [
        (
            json!({"url":"https://private:secret@host.test/"}),
            CannotBeSent,
            "OA31-093",
        ),
        (
            json!({"url":"https:///private:secret@host.test"}),
            CannotBeSent,
            "OA31-093",
        ),
        (
            json!({"url":"https:/\t/private:secret@host.test"}),
            CannotBeSent,
            "OA31-093",
        ),
        (
            json!({"url":"https://host.test/{suffix}", "variables":{"suffix":{"default":"?q"}}}),
            Unusable,
            "its URL with its defaults holds a query (OA31-090)",
        ),
        (
            json!({"url":"https://host.test/#fragment"}),
            Unusable,
            "its URL with its defaults holds a fragment (OA31-090)",
        ),
        (
            json!({"url":"https://host.test/{"}),
            Unusable,
            "its URL is not a well-formed template (OA31-023)",
        ),
        (json!({"url":"ftp://host.test"}), Excluded, "OA31-093"),
        (
            json!({"url":"https://{host}"}),
            CannotBeSent,
            "declared variable (OA31-089)",
        ),
        (
            json!({"url":"https://{host}", "variables":{"host":{"default":"{here}"}}}),
            CannotBeSent,
            "OA31-091, OA31-093",
        ),
    ] {
        // The sole excluded scheme admits a caller base URL. Refusing caller bases
        // also exercises the profile refusal when there is only one failed server.
        let mut options = openbindings_openapi::Options::default();
        options.caller_base_url = false;
        let provider = OpenApi::new(options).unwrap();
        for selected in [true, false] {
            let servers = if selected {
                json!([decl, {"url":"https://ok.test"}])
            } else {
                json!([decl])
            };
            let context = selected.then(|| served(json!({"url":decl["url"]})));
            let src = source(KIND_31, &ping("3.1.2", Some(servers)), None);
            let request = sdk::request(
                KIND_31,
                &src.data,
                &json!({"path":"/ping","method":"get"}),
                context.as_ref(),
            );
            let Ok(Call::Refused(why)) = provider.call_result(&request, None).await else {
                panic!("expected server refusal");
            };
            let code = if decl["variables"]["host"]["default"] == "{here}" {
                "server-url-unsendable"
            } else if selected {
                "server-unusable"
            } else if class == Excluded {
                "server-scheme-excluded"
            } else {
                "server-url-unusable"
            };
            assert_eq!((why.code(), why.class()), (code, Some(class)), "{why}");
            let message = why.message().unwrap();
            assert!(
                !message.contains("private") && !message.contains("secret"),
                "{code} exposed userinfo"
            );
            if code != "server-scheme-excluded" {
                assert!(message.contains(rule), "{why}");
            }
        }
    }
}

#[tokio::test]
async fn an_excluded_server_is_corrected_where_it_is_declared() {
    let mut options = openbindings_openapi::Options::default();
    options.caller_base_url = false;
    let strict = OpenApi::new(options).unwrap();
    let excluded = json!([{"url":"ftp://files.example.test"}]);
    let usable = json!([{"url":"https://ok.example.test"}]);
    for (kind, version) in KINDS {
        for level in ["", "/paths/~1ping", "/paths/~1ping/get"] {
            let mut api = ping(version, Some(usable.clone()));
            api.pointer_mut(level).unwrap()["servers"] = excluded.clone();
            let src = source(kind, &api, None);
            let request = sdk::request(
                kind,
                &src.data,
                &json!({"path":"/ping","method":"get"}),
                None,
            );
            let Ok(Call::Refused(why)) = strict.call_result(&request, None).await else {
                panic!("{version} {level}: expected a server refusal");
            };
            let at = format!("{level}/servers");
            assert_eq!(
                (why.code(), why.remedy().kind(), why.remedy().target()),
                ("server-scheme-excluded", "description", at.as_str())
            );
            let pull = sdk::pulled(&strict, kind, &src.data).await;
            let omitted = &sdk::result_json(&pull)["report"]["omitted"][0];
            assert_eq!(
                omitted["details"]["remedy"],
                json!({"kind":"description","target":at})
            );
            *api.pointer_mut(&at).unwrap() = usable.clone();
            assert!(
                targets(&source(kind, &api, None), "/ping", "get", None)
                    .await
                    .is_ok()
            );
        }
    }
}

#[tokio::test]
async fn a_malformed_server_list_is_unusable_at_whichever_level_declares_it() {
    let usable = json!([{"url":"https://ok.example.test"}]);
    for (kind, version) in KINDS {
        for malformed in [json!([{"description":"no URL"}]), json!({"url":"/v1"})] {
            let levels = ["", "/paths/~1ping", "/paths/~1ping/get"];
            for (at, level) in levels.into_iter().enumerate() {
                let mut api = ping(version, None);
                for outer in &levels[..at] {
                    api.pointer_mut(outer).unwrap()["servers"] = usable.clone();
                }
                api.pointer_mut(level).unwrap()["servers"] = malformed.clone();
                for inner in &levels[at + 1..] {
                    api.pointer_mut(inner).unwrap()["servers"] = json!([]);
                }
                let src = source(kind, &api, None);
                let request = sdk::request(
                    kind,
                    &src.data,
                    &json!({"path":"/ping","method":"get"}),
                    None,
                );
                let Ok(Call::Refused(why)) = OpenApi::default().call_result(&request, None).await
                else {
                    panic!("{version} {level}: expected a server refusal");
                };
                assert_eq!(
                    (why.code(), why.class()),
                    (
                        "operation-description-unavailable",
                        Some(openbindings_openapi::RefusalClass::Unusable)
                    ),
                    "{version} {level}: {why}"
                );
                // A usable list nearer the operation takes its place.
                if let Some(nearer) = levels.get(at + 1) {
                    api.pointer_mut(nearer).unwrap()["servers"] = usable.clone();
                    assert_eq!(
                        targets(&source(kind, &api, None), "/ping", "get", None)
                            .await
                            .unwrap(),
                        "https://ok.example.test/ping"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn a_fixed_invalid_server_is_excluded_but_an_authored_binding_accepts_a_base() {
    for (kind, version) in KINDS {
        let src = source(
            kind,
            &ping(
                version,
                Some(json!([{
                    "url":"http://bad host.invalid:{port}/f", "variables":{"port":{"default":"80"}}
                }])),
            ),
            None,
        );
        let provider = OpenApi::default();
        let pull = sdk::pulled(&provider, kind, &src.data).await;
        assert!(pull.report().is_complete());
        let entry = &sdk::result_json(&pull)["report"]["omitted"][0];
        assert_eq!(entry["status"], "excluded", "{entry}");
        assert_eq!(entry["rule"], "OA31-091");
        assert!(
            entry["message"]
                .as_str()
                .unwrap()
                .contains("bad host.invalid")
        );
        let base = served(json!({"baseUrl":"https://api.example.test/v1"}));
        let request = sdk::request(
            kind,
            &src.data,
            &json!({"path":"/ping","method":"get"}),
            Some(&base),
        );
        assert!(matches!(
            sdk::checked_preflight(&provider, &request).unwrap(),
            openbindings_openapi::Preflight::Ready
        ));
        assert_eq!(
            targets(&src, "/ping", "get", Some(&base)).await.unwrap(),
            "https://api.example.test/v1/ping"
        );
    }
}

#[tokio::test]
async fn defective_server_declarations_are_exhaustive_and_accept_an_explicit_base() {
    for (kind, version) in KINDS {
        for (server, rule, cause) in [
            (
                json!({"url":"https://{host}.test/v1"}),
                "OA31-089",
                "no declared variable",
            ),
            (
                json!({"url":"https://{host.test/v1"}),
                "OA31-023",
                "not a well-formed template",
            ),
            (
                json!({"url":"https://{host}.test/v1/%2e./v2","variables":{"host":{"default":"api"}}}),
                "OA31-091",
                "fixed dot segment",
            ),
            (
                json!({"url":"https://host.test/{path}","variables":{"path":{"default":"?a=1"}}}),
                "OA31-090",
                "holds a query",
            ),
            (
                json!({"url":"https://{host}.test","variables":{"host":{"default":"a","enum":["b"]}}}),
                "OA31-089",
                "enum that does not contain its default",
            ),
        ] {
            if kind == KIND_30 && server["variables"]["host"].get("enum").is_some() {
                continue;
            }
            let src = source(
                kind,
                &ping(version, Some(json!([server, {"url":"ftp://files.test"}]))),
                None,
            );
            let provider = OpenApi::default();
            let pull = sdk::pulled(&provider, kind, &src.data).await;
            assert!(pull.report().is_complete(), "{server}");
            let report = sdk::result_json(&pull);
            let entry = &report["report"]["omitted"][0];
            assert_eq!(entry["status"], "excluded", "{entry}");
            assert_eq!(
                entry["reasonCode"], "openbindings.openapi.server-url-unusable",
                "{entry}"
            );
            assert_eq!(entry["rule"], rule, "{entry}");
            let message = entry["message"].as_str().unwrap();
            assert!(message.contains(cause), "{message}");
            assert!(message.contains("The server \"ftp://files.test\""));
            let pointer = entry["details"]["remedy"]["target"].as_str().unwrap();
            assert!(pointer.starts_with("/servers/0/"), "{pointer}");
            assert!(
                message.ends_with(&format!("Correct the description at {pointer}.")),
                "{message}"
            );

            let binding = json!({"path":"/ping","method":"get"});
            let request = sdk::request(kind, &src.data, &binding, None);
            let Ok(Call::Refused(refusal)) = provider.call_result(&request, None).await else {
                panic!("the defective server must refuse without a base");
            };
            assert_eq!(refusal.code(), "server-url-unusable");
            let message = refusal.message().unwrap();
            assert!(
                message.contains(" /server/baseUrl.") && message.contains(cause),
                "{message}"
            );
            let pull = sdk::pull_document(&provider, request.interface, sdk::SOURCE)
                .await
                .unwrap();
            let report = sdk::result_json(&pull.result);
            let existing = &report["report"]["existing"][0];
            assert_eq!(existing["status"], "unassessed", "{existing}");
            assert!(
                existing["message"]
                    .as_str()
                    .unwrap()
                    .contains(" /server/baseUrl."),
                "{existing}"
            );

            let mixed = source(
                kind,
                &ping(version, Some(json!([server, {"url":"https://good.test"}]))),
                None,
            );
            let choice = served(json!({"url":server["url"]}));
            let request = sdk::request(kind, &mixed.data, &binding, Some(&choice));
            let Ok(Call::Refused(refusal)) = provider.call_result(&request, None).await else {
                panic!("an explicit choice of a defective server must refuse");
            };
            assert_eq!(refusal.code(), "server-unusable");
            let message = refusal.message().unwrap();
            assert_eq!(refusal.remedy().kind(), "context");
            assert_eq!(refusal.remedy().target(), "/server/baseUrl");
            assert!(
                message.contains(cause) && message.contains(" /server/baseUrl."),
                "{message}"
            );

            let base = served(json!({"baseUrl":"https://api.example.test/v1"}));
            assert_eq!(
                targets(&src, "/ping", "get", Some(&base)).await.unwrap(),
                "https://api.example.test/v1/ping"
            );
            let invalid = served(json!({"baseUrl":"https://api.example.test/v1?bad"}));
            assert_eq!(
                targets(&src, "/ping", "get", Some(&invalid))
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED"
            );
        }
    }
}
