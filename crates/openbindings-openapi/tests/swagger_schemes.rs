//! The scheme a Swagger 2.0 call uses when the caller names no server: of the declared
//! schemes `https` when present, else `http` (OA20-049). A server the caller names is
//! used instead, and a description that settles no scheme or host is asked about.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{
    KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Options, Preflight, RefusalClass, ResourceInput,
};
use serde_json_compat::{Value, json};
use wire::Seen;

/// `GET /items` at `host` under `schemes`, each left out when absent.
fn api(host: Option<&str>, schemes: Option<Value>) -> Value {
    let mut api = json!({
        "swagger": "2.0",
        "info": {"title": "Items", "version": "1"},
        "basePath": "/v1",
        "paths": {"/items": {"get": {"responses": {"204": {"description": "empty"}}}}}
    });
    if let Some(host) = host {
        api["host"] = json!(host);
    }
    if let Some(schemes) = schemes {
        api["schemes"] = schemes;
    }
    api
}

/// What a call did: the one target it sent to, or the challenge it ended with.
async fn call(
    kind: &str,
    api: &Value,
    location: Option<&str>,
    context: Option<&Value>,
) -> Result<String, Value> {
    call_with(Options::default(), kind, api, location, context).await
}
async fn call_with(
    options: Options,
    kind: &str,
    api: &Value,
    location: Option<&str>,
    context: Option<&Value>,
) -> Result<String, Value> {
    let binding = json!({"path": "/items", "method": "get"});
    let request = || sdk::request(kind, &sdk::source_data(api, location), &binding, context);
    let seen = Seen::default();
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(wire::host(seen.clone()));
    let flight = sdk::checked_preflight(&provider, &request()).unwrap();
    let (result, why) = sdk::diagnosed(&provider, request(), &["{}"]).await;
    let sent = seen.borrow().clone();
    match result {
        Ok(_) => {
            assert!(matches!(flight, Preflight::Ready), "{api}");
            let [wire] = sent.as_slice() else {
                panic!("one request: {sent:?}")
            };
            Ok(wire.target.clone())
        }
        Err(error) => {
            assert!(sent.is_empty(), "{api}: {sent:?}");
            let why = why.map(|why| why.to_string());
            assert_eq!(error.code(), "CONTEXT_REQUIRED", "{api}: {why:?}");
            assert!(matches!(flight, Preflight::Challenge(_)), "{api}");
            Err(sdk::challenge(&error))
        }
    }
}

#[tokio::test]
async fn https_is_used_when_declared_and_http_otherwise() {
    let mut failures = Vec::new();
    for (schemes, expected) in [
        (json!(["http"]), "http"),
        (json!(["https"]), "https"),
        (json!(["https", "http"]), "https"),
        (json!(["http", "https"]), "https"),
        // The kind excludes ws and wss, which leave the choice between the others alone.
        (json!(["ws", "http"]), "http"),
        (json!(["wss", "ws", "http", "https"]), "https"),
    ] {
        let expected = format!("{expected}://api.example/v1/items");
        // An operation's own list replaces the document's.
        let mut own = api(Some("api.example"), Some(json!(["https", "http"])));
        own["paths"]["/items"]["get"]["schemes"] = schemes.clone();
        for api in [api(Some("api.example"), Some(schemes.clone())), own] {
            let sent = call(KIND_20, &api, None, None).await;
            if sent.as_ref() != Ok(&expected) {
                failures.push(format!("{schemes}: {sent:?}, not {expected}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn the_location_supplies_a_missing_scheme_or_host() {
    let mut failures = Vec::new();
    let both = || Some(json!(["http", "https"]));
    for (host, schemes, location, expected) in [
        (
            None,
            None,
            "http://docs.example/api.json",
            "http://docs.example",
        ),
        (
            None,
            None,
            "https://docs.example/api.json",
            "https://docs.example",
        ),
        (
            Some("api.example"),
            None,
            "http://docs.example/api.json",
            "http://api.example",
        ),
        (
            Some("api.example"),
            None,
            "https://docs.example/api.json",
            "https://api.example",
        ),
        // A declared scheme is used, not the location's.
        (
            None,
            both(),
            "http://docs.example/api.json",
            "https://docs.example",
        ),
        (
            None,
            Some(json!(["http"])),
            "https://docs.example/api.json",
            "http://docs.example",
        ),
    ] {
        let expected = format!("{expected}/v1/items");
        let api = api(host, schemes);
        let sent = call(KIND_20, &api, Some(location), None).await;
        if sent.as_ref() != Ok(&expected) {
            failures.push(format!("{api} at {location}: {sent:?}, not {expected}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn neither_a_scheme_nor_a_location_asks_for_the_base_url() {
    for (host, schemes) in [
        (Some("api.example"), None),
        (None, None),
        (None, Some(json!(["http", "https"]))),
        // An empty list declares no scheme (OA20-033).
        (Some("api.example"), Some(json!([]))),
    ] {
        let api = api(host, schemes);
        let asked = call(KIND_20, &api, None, None).await.unwrap_err();
        assert!(sdk::base_url_offered(&asked), "{asked}");
        assert!(sdk::server_choices(&asked).is_empty(), "{asked}");
        let context = json!({"server": {"baseUrl": "http://other.example/base"}});
        assert_eq!(
            call(KIND_20, &api, None, Some(&context)).await.unwrap(),
            "http://other.example/base/items"
        );
    }
}

/// An empty list falls back to nothing, and a location that is no http or https URI gives no
/// server either, so both ask, whatever else is declared (OA20-033, OA20-034).
#[tokio::test]
async fn a_list_or_location_that_gives_no_server_asks_for_the_base_url() {
    let mut cleared = api(Some("api.example"), Some(json!(["https"])));
    cleared["paths"]["/items"]["get"]["schemes"] = json!([]);
    let open = api(Some("api.example"), None);
    for (api, location) in [
        (&cleared, None),
        (&cleared, Some("https://docs.example/api.json")),
        (&open, Some("file:///srv/api.json")),
    ] {
        let asked = call(KIND_20, api, location, None).await.unwrap_err();
        assert!(sdk::base_url_offered(&asked), "{location:?}: {asked}");
        let context = json!({"server": {"baseUrl": "https://other.example/base"}});
        assert_eq!(
            call(KIND_20, api, location, Some(&context)).await.unwrap(),
            "https://other.example/base/items"
        );
    }
}

#[tokio::test]
async fn a_server_the_caller_names_is_used_instead() {
    let declared = ["http://api.example/v1", "https://api.example/v1"];
    let api = api(Some("api.example"), Some(json!(["http", "https"])));
    for url in declared {
        let context = json!({"server": {"url": url}});
        assert_eq!(
            call(KIND_20, &api, None, Some(&context)).await.unwrap(),
            format!("{url}/items")
        );
    }
    for base in ["http://api.example/v1", "http://other.example/base"] {
        let context = json!({"server": {"baseUrl": base}});
        assert_eq!(
            call(KIND_20, &api, None, Some(&context)).await.unwrap(),
            format!("{base}/items")
        );
    }
    // A URL the description does not declare is never replaced by the default.
    let context = json!({"server": {"url": "https://elsewhere.example/v1"}});
    let asked = call(KIND_20, &api, None, Some(&context)).await.unwrap_err();
    assert_eq!(sdk::server_choices(&asked), declared);
}

/// The Path Item is in another file, whose operation declares `schemes` of its own.
fn elsewhere(host: Option<&str>, schemes: Value) -> (Options, Value) {
    let mut entry = api(host, Some(json!(["https"])));
    let part = "https://docs.example/part.json";
    entry["paths"]["/items"] = json!({"$ref": format!("{part}#/paths/~1items")});
    let mut other = api(Some("ignored.example"), Some(json!(["https"])));
    other["paths"]["/items"]["get"]["schemes"] = schemes;
    let mut options = Options::default();
    options.resources = vec![ResourceInput::at(part, other.to_string().into_bytes()).unwrap()];
    (options, entry)
}

#[tokio::test]
async fn schemes_in_a_referenced_file_are_used_unasked_only_at_the_locations_origin() {
    let location = Some("https://api.example/spec/entry.json");
    for (schemes, declared) in [
        (json!(["http"]), &["http://api.example/v1"][..]),
        // The http server does not take the place of the elected https one.
        (
            json!(["http", "https"]),
            &["http://other.example/v1", "https://other.example/v1"],
        ),
    ] {
        let host = declared[0].split('/').nth(2);
        let (options, api) = elsewhere(host, schemes);
        let asked = call_with(options.clone(), KIND_20, &api, location, None).await;
        let asked = asked.unwrap_err();
        assert_eq!(sdk::server_choices(&asked), declared);
        assert!(sdk::base_url_offered(&asked), "{asked}");
        let context = json!({"server": {"url": declared[0]}});
        assert_eq!(
            call_with(options, KIND_20, &api, location, Some(&context))
                .await
                .unwrap(),
            format!("{}/items", declared[0])
        );
    }
    let (options, api) = elsewhere(Some("api.example"), json!(["http", "https"]));
    assert_eq!(
        call_with(options, KIND_20, &api, location, None)
            .await
            .unwrap(),
        "https://api.example/v1/items"
    );
}

#[tokio::test]
async fn an_origin_taken_from_the_location_is_named_only_by_a_base_url() {
    // The host is the location's, and the referenced file's scheme gives another origin.
    let location = Some("https://api.example/spec/entry.json");
    let (options, api) = elsewhere(None, json!(["http"]));
    for context in [
        None,
        Some(json!({"server": {"url": "http://api.example/v1"}})),
    ] {
        let asked = call_with(options.clone(), KIND_20, &api, location, context.as_ref()).await;
        let asked = asked.unwrap_err();
        assert!(sdk::base_url_offered(&asked), "{asked}");
        assert!(sdk::server_choices(&asked).is_empty(), "{asked}");
    }
    let context = json!({"server": {"baseUrl": "http://api.example/v1"}});
    assert_eq!(
        call_with(options, KIND_20, &api, location, Some(&context))
            .await
            .unwrap(),
        "http://api.example/v1/items"
    );
}

/// A `server.url` that names no declared server is asked about again. The question offers no
/// server that only a base URL can name, so each answer it gives lets the call go on.
#[tokio::test]
async fn an_outdated_server_url_is_offered_only_servers_it_can_name() {
    let outdated = json!({"server": {"url": "https://old.example/v1"}});
    let location = Some("https://api.example.test:8443/s.json");
    let (options, api) = elsewhere(None, json!(["http"]));
    let asked = call_with(options, KIND_20, &api, location, Some(&outdated)).await;
    let asked = asked.unwrap_err();
    assert!(sdk::server_choices(&asked).is_empty(), "{asked}");
    assert!(sdk::base_url_offered(&asked), "{asked}");
    // Of two schemes, only the one at the location's origin can be named.
    let (options, api) = elsewhere(None, json!(["http", "https"]));
    let ask = call_with(options.clone(), KIND_20, &api, location, Some(&outdated)).await;
    let ask = ask.unwrap_err();
    let offered = sdk::server_choices(&ask);
    assert_eq!(offered, ["https://api.example.test:8443/v1"]);
    let answer = json!({"server": {"url": offered[0]}});
    let sent = call_with(options, KIND_20, &api, location, Some(&answer)).await;
    assert_eq!(sent.unwrap(), "https://api.example.test:8443/v1/items");
}

/// Of a fetched document's schemes only the one at the location's own origin can be named by
/// `server.url`, and no call uses it unasked in place of `https`.
#[tokio::test]
async fn a_server_url_moves_no_fetched_document_to_another_scheme() {
    let location = "http://docs.example/spec/entry.json";
    let entry = api(None, Some(json!(["http", "https"]))).to_string();
    let run = async |context: Option<Value>| {
        let mut options = Options::default();
        let bytes = entry.clone().into_bytes();
        (options.location_documents).insert(location.into(), bytes.into());
        let seen = Seen::default();
        let provider = OpenApi::new(options)
            .unwrap()
            .with_transport(wire::host(seen.clone()));
        let source = json!({"location": location}).to_string();
        let binding = json!({"path": "/items", "method": "get"});
        let request = sdk::request(KIND_20, &source, &binding, context.as_ref());
        let (result, _) = sdk::diagnosed(&provider, request, &["{}"]).await;
        let sent: Vec<_> = seen.borrow().iter().map(|w| w.target.clone()).collect();
        (result.map_err(|error| sdk::challenge(&error)), sent)
    };
    let named = json!({"server": {"url": "https://docs.example/v1"}});
    for context in [None, Some(named)] {
        let (result, sent) = run(context).await;
        assert!(sent.is_empty(), "{sent:?}");
        let asked = result.unwrap_err();
        assert_eq!(sdk::server_choices(&asked), ["http://docs.example/v1"]);
        assert!(sdk::base_url_offered(&asked), "{asked}");
    }
    for (member, base) in [
        ("url", "http://docs.example/v1"),
        ("baseUrl", "https://docs.example/v1"),
    ] {
        let (_, sent) = run(Some(json!({"server": {member: base}}))).await;
        assert_eq!(sent, [format!("{base}/items")]);
    }
}

#[tokio::test]
async fn openapi_3_servers_differing_in_scheme_are_still_asked_about() {
    let declared = ["http://api.example/v1", "https://api.example/v1"];
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let api = json!({
            "openapi": version,
            "info": {"title": "Items", "version": "1"},
            "servers": [{"url": declared[0]}, {"url": declared[1]}],
            "paths": {"/items": {"get": {"responses": {"204": {"description": "empty"}}}}}
        });
        let asked = call(kind, &api, None, None).await.unwrap_err();
        assert_eq!(sdk::server_choices(&asked), declared, "{kind}");
    }
}

#[tokio::test]
async fn a_pull_discloses_a_loopback_server_used_unasked() {
    for (schemes, base) in [
        (json!(["http"]), "http://localhost:8080/v1"),
        (json!(["http", "https"]), "https://localhost:8080/v1"),
    ] {
        let api = api(Some("localhost:8080"), Some(schemes));
        let data = sdk::source_data(&api, Some("https://docs.example/api.json"));
        let pulled = sdk::pulled(&OpenApi::default(), KIND_20, &data).await;
        let report = sdk::result_json(&pulled);
        let notice = &report["report"]["existing"][0]["notices"][0];
        assert_eq!(
            notice["code"], "openbindings.openapi.loopback-server",
            "{base}: {report}"
        );
        assert!(
            notice["message"].as_str().unwrap().contains(base),
            "{notice}"
        );
    }
}

/// A `host` that is no host with an optional port leaves the declared server unusable (OA20-033)
/// but not the operation: the caller's own base URL replaces the servers (OA31-088).
#[tokio::test]
async fn an_unusable_host_is_refused_and_a_base_url_replaces_it() {
    for bad in [
        json!(""),
        json!("https://api.example"),
        json!("api.example/v2"),
        json!("a b"),
        json!(7),
    ] {
        let mut api = api(None, Some(json!(["https"])));
        api["host"] = bad.clone();
        let data = sdk::source_data(&api, None);
        let binding = json!({"path": "/items", "method": "get"});
        let seen = Seen::default();
        // The message names the host. The remedy is what the caller can do, as for an unusable
        // server of a 3.x description: a base URL of its own where the provider takes one.
        for (caller_base_url, remedy) in [
            (true, ("context", "/server/baseUrl")),
            (false, ("description", "/host")),
        ] {
            let mut options = Options::default();
            options.caller_base_url = caller_base_url;
            let provider = OpenApi::new(options).unwrap();
            let provider = provider.with_transport(wire::host(seen.clone()));
            let request = sdk::request(KIND_20, &data, &binding, None);
            let (result, why) = sdk::diagnosed(&provider, request, &["{}"]).await;
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{bad}");
            assert!(seen.borrow().is_empty(), "{bad}");
            let why = why.unwrap();
            let refusal = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(refusal.class(), Some(RefusalClass::Unusable), "{refusal}");
            assert_eq!(refusal.code(), "server-url-unusable", "{refusal}");
            let message = refusal.message().unwrap();
            assert!(message.contains("The description's host"), "{refusal}");
            assert_eq!(
                (refusal.remedy().kind(), refusal.remedy().target()),
                remedy,
                "{refusal}"
            );
        }

        let own = json!({"server": {"baseUrl": "https://mine.example/v3"}});
        assert_eq!(
            call(KIND_20, &api, None, Some(&own)).await.unwrap(),
            "https://mine.example/v3/items",
            "{bad}"
        );

        api["paths"]["/items"]["get"]["operationId"] = json!("list");
        let data = sdk::source_data(&api, None);
        let pulled = sdk::result_json(&sdk::pulled(&OpenApi::default(), KIND_20, &data).await);
        let omitted = &pulled["report"]["omitted"][0];
        assert_eq!(
            omitted["reasonCode"], "openbindings.openapi.server-url-unusable",
            "{pulled}"
        );
        assert_eq!(omitted["details"]["remedy"]["target"], "/host", "{pulled}");
    }
}
