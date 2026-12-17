//! Resources a host retrieved through redirects (Q32-090). The host supplies the final
//! response's bytes at the URI it finally retrieved, with the URI it requested as an alias:
//! `ResourceInput::at(final, bytes)?.aliases([requested])?`. A reference finds the resource
//! at the requested URI, and its relative servers (OA31-090) and relative references resolve
//! against the final URI, the servers still under the live-input rule (OA31-094/095). The
//! adapter follows no redirect and fetches nothing, so the recording host here only ever
//! sees the operation's own request.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{
    ErrorKind, KIND_32, OpenApi, Options, ResourceInput, diagnostics::Code,
};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire, challenge, host, source};

const LOCATION: &str = "https://api.example.test/api.json";
/// What the entry document references; the host's request for it was redirected.
const REQUESTED: &str = "https://api.example.test/old/part.json";
/// Where the host finally read the referenced description.
const RETRIEVED: &str = "https://api.example.test/new/part.json";

fn empty() -> Value {
    json!({"204": {"description": "empty"}})
}
/// An entry document whose Path Items are in the redirected resource.
fn entry() -> Value {
    json!({
        "openapi": "3.2.1",
        "info": {"title": "Items", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {
            "/items": {"$ref": format!("{REQUESTED}#/components/pathItems/items")},
            "/items/{id}": {"$ref": format!("{REQUESTED}#/components/pathItems/item")}
        }
    })
}
/// The redirected description: Path Items whose server is relative, so its base decides
/// the target, and a canonical `$self` on another origin, which is no base for servers.
fn part() -> Value {
    json!({
        "openapi": "3.2.1",
        "info": {"title": "Parts", "version": "1"},
        "paths": {},
        "$self": "https://description.example.test/canonical/part.json",
        "components": {"pathItems": {
            "items": {"servers": [{"url": "service"}], "get": {"responses": empty()}},
            "item": {"servers": [{"url": "service"}], "get": {
                "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
                "responses": empty()
            }}
        }}
    })
}
/// `content` as the host holds it after requesting `requested` and being redirected to
/// `retrieved`.
fn redirected(requested: &str, retrieved: &str, content: &Value) -> ResourceInput {
    ResourceInput::at(retrieved, content.to_string().into_bytes())
        .and_then(|input| input.aliases([requested.to_owned()]))
        .unwrap()
}
fn with_redirect(retrieved: &str) -> Options {
    with_redirect_of(retrieved, &part())
}
fn with_redirect_of(retrieved: &str, content: &Value) -> Options {
    let mut options = Options::default();
    options.resources = vec![redirected(REQUESTED, retrieved, content)];
    options
}
/// `document` requiring the API key `h`, sent in `X-Key`.
fn secured(mut document: Value) -> Value {
    document["security"] = json!([{"h": []}]);
    let schemes = json!({"h": {"type": "apiKey", "in": "header", "name": "X-Key"}});
    match document.get_mut("components") {
        Some(components) => components["securitySchemes"] = schemes,
        None => document["components"] = json!({"securitySchemes": schemes}),
    }
    document
}

/// What one call did: the requests the host received, the terminal code, and the refusal's
/// code and remedy target when it was refused.
struct Called {
    seen: Vec<Wire>,
    error: Option<String>,
    refusal: Option<(&'static str, String)>,
    challenge: Option<Value>,
}
async fn called(
    options: Options,
    document: &Value,
    location: Option<&str>,
    path: &str,
    input: &str,
    context: Option<&Value>,
) -> Called {
    let seen = Seen::default();
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(host(seen.clone()));
    let src = source(KIND_32, document, location);
    let binding = json!({"path": path, "method": "get"});
    let request = sdk::request(&src.kind, &src.data, &binding, context);
    let (result, diagnostic) = sdk::diagnosed(&provider, request, &[input]).await;
    let refusal = match (&result, &diagnostic) {
        (Err(error), Some(diagnostic)) if error.code() == "ERR_REFUSED" => {
            let refusal = sdk::openapi(diagnostic)
                .refusal()
                .expect("a refusal reason");
            Some((refusal.code(), refusal.remedy().target().to_owned()))
        }
        _ => None,
    };
    let challenge = match &result {
        Err(error) if error.code() == "CONTEXT_REQUIRED" => Some(challenge(error)),
        _ => None,
    };
    let seen = seen.borrow().clone();
    Called {
        seen,
        error: result.err().map(|e| e.code().to_owned()),
        refusal,
        challenge,
    }
}
/// The call was refused before anything reached the host.
fn refused(called: &Called) -> (&'static str, &str) {
    assert!(called.seen.is_empty(), "{:?}", called.seen);
    assert_eq!(called.error.as_deref(), Some("ERR_REFUSED"));
    let (code, target) = called.refusal.as_ref().expect("a refusal");
    (code, target.as_str())
}

#[tokio::test]
async fn a_relative_server_resolves_against_the_final_retrieval_uri() {
    let called = called(
        with_redirect(RETRIEVED),
        &entry(),
        Some(LOCATION),
        "/items",
        "{}",
        None,
    )
    .await;
    assert_eq!(called.error, None);
    // One request: the operation's. Neither the requested nor the final URI is fetched.
    assert_eq!(called.seen.len(), 1, "{:?}", called.seen);
    assert_eq!(called.seen[0].method, "GET");
    assert_eq!(
        called.seen[0].target,
        "https://api.example.test/new/service/items"
    );
}

#[tokio::test]
async fn a_templated_path_also_takes_the_final_base() {
    // The client resolves a server it elects by index against the resource's retrieval URI,
    // the final one.
    let called = called(
        with_redirect(RETRIEVED),
        &entry(),
        Some(LOCATION),
        "/items/{id}",
        r#"{"path":{"id":"a"}}"#,
        None,
    )
    .await;
    assert_eq!(called.error, None);
    assert_eq!(called.seen.len(), 1, "{:?}", called.seen);
    assert_eq!(
        called.seen[0].target,
        "https://api.example.test/new/service/items/a"
    );
}

#[tokio::test]
async fn a_resource_supplied_by_address_keeps_that_address_as_its_base() {
    // A resource the host supplies at a URI, with no alias, is based there.
    let mut options = Options::default();
    options.resources =
        vec![ResourceInput::at(REQUESTED, part().to_string().into_bytes()).unwrap()];
    let called = called(options, &entry(), Some(LOCATION), "/items", "{}", None).await;
    assert_eq!(called.error, None);
    assert_eq!(called.seen.len(), 1, "{:?}", called.seen);
    assert_eq!(
        called.seen[0].target,
        "https://api.example.test/old/service/items"
    );
}

#[tokio::test]
async fn missing_final_bytes_leave_the_reference_unresolved() {
    // The host read only the redirect, so it supplies nothing for the requested URI.
    let called = called(
        Options::default(),
        &entry(),
        Some(LOCATION),
        "/items",
        "{}",
        None,
    )
    .await;
    assert_eq!(refused(&called), ("path-item-resource-missing", REQUESTED));
}

#[tokio::test]
async fn withheld_final_bytes_are_not_found_through_an_implied_redirect() {
    // The host holds the final URI's bytes but did not follow the redirect to them, for
    // example because its policy denied that hop, so it records no alias. Nothing infers one.
    let mut options = Options::default();
    options.resources =
        vec![ResourceInput::at(RETRIEVED, part().to_string().into_bytes()).unwrap()];
    let called = called(options, &entry(), Some(LOCATION), "/items", "{}", None).await;
    assert_eq!(refused(&called), ("path-item-resource-missing", REQUESTED));
}

#[tokio::test]
async fn a_final_uri_on_another_origin_is_live_input() {
    // The relative server reaches the final URI's origin, not the source location's, so
    // context must name it: nothing is sent and no credential is released.
    let context = json!({"credentials": {"https://cdn.example.test": {"h": "cdn-secret"}}});
    let called = called(
        with_redirect("https://cdn.example.test/part.json"),
        &entry(),
        Some(LOCATION),
        "/items",
        "{}",
        Some(&context),
    )
    .await;
    assert!(called.seen.is_empty(), "{:?}", called.seen);
    assert_eq!(called.error.as_deref(), Some("CONTEXT_REQUIRED"));
    let challenge = called.challenge.expect("a challenge");
    assert!(sdk::base_url_offered(&challenge), "{challenge}");
}

#[tokio::test]
async fn only_the_destinations_credential_is_sent() {
    // Both documents declare the requirement, so it holds wherever the client reads it.
    // Secrets for the description's canonical origin and for an origin a redirect could
    // have passed through: neither is the destination's.
    let context = json!({"credentials": {
        "https://api.example.test": {"h": "for-the-api"},
        "https://description.example.test": {"h": "unrelated-secret"},
        "https://cdn.example.test": {"h": "another-secret"}
    }});
    let called = called(
        with_redirect_of(RETRIEVED, &secured(part())),
        &secured(entry()),
        Some(LOCATION),
        "/items",
        "{}",
        Some(&context),
    )
    .await;
    assert_eq!(called.error, None);
    assert_eq!(called.seen.len(), 1, "{:?}", called.seen);
    let wire = &called.seen[0];
    assert_eq!(wire.target, "https://api.example.test/new/service/items");
    assert_eq!(wire.header("x-key"), Some("for-the-api"));
    for (name, value) in &wire.headers {
        assert!(
            !value.contains("unrelated-secret") && !value.contains("another-secret"),
            "{name}: {value}"
        );
    }
}

#[test]
fn a_requested_uri_names_one_resource() {
    // The client refuses an alias that another supplied resource already stands for.
    let conflict = |resources: Vec<ResourceInput>| {
        let mut options = Options::default();
        options.resources = resources;
        let error = OpenApi::new(options).err().expect("a conflict");
        assert_eq!(
            (error.kind(), error.code()),
            (ErrorKind::InvalidInput, "resource-admission")
        );
        let target = error.remedy().unwrap().target();
        assert!(target.starts_with("/resources/1"), "{target}");
    };
    // The same requested URI redirected to two final URIs.
    conflict(vec![
        redirected(REQUESTED, RETRIEVED, &part()),
        redirected(
            REQUESTED,
            "https://api.example.test/newer/part.json",
            &part(),
        ),
    ]);
    // A requested URI a direct resource holds with other bytes, in either order.
    let direct = || ResourceInput::at(REQUESTED, &b"{}"[..]).unwrap();
    conflict(vec![direct(), redirected(REQUESTED, RETRIEVED, &part())]);
    conflict(vec![redirected(REQUESTED, RETRIEVED, &part()), direct()]);
    // The same redirect recorded twice with the same bytes is one resource.
    let mut options = Options::default();
    options.resources = vec![
        redirected(REQUESTED, RETRIEVED, &part()),
        redirected(REQUESTED, RETRIEVED, &part()),
    ];
    assert!(OpenApi::new(options).is_ok());
}

#[tokio::test]
async fn a_requested_uri_cannot_be_the_entry_location() {
    // The entry is found and based at `location`, which the client then refuses as an alias.
    let called = called(
        with_redirect(RETRIEVED),
        &entry(),
        Some(REQUESTED),
        "/items",
        "{}",
        None,
    )
    .await;
    let (code, target) = refused(&called);
    assert_eq!(code, "resource-admission");
    assert!(target.starts_with("/resources/0"), "{target}");
}

#[test]
fn both_uris_are_absolute_without_fragment_or_userinfo() {
    // The client refuses either URI before the adapter is given the resource.
    let content = part().to_string();
    for (requested, retrieved) in [
        ("https://api.example.test/old/part.json#x", RETRIEVED),
        ("old/part.json", RETRIEVED),
        (REQUESTED, "https://user@api.example.test/new/part.json"),
        (REQUESTED, "/new/part.json"),
    ] {
        let input = ResourceInput::at(retrieved, content.as_bytes())
            .and_then(|input| input.aliases([requested.to_owned()]));
        assert_eq!(
            input.err().map(|diagnostic| diagnostic.code()),
            Some(Code::InvalidResourceUri),
            "{requested} {retrieved}"
        );
    }
}

/// A redirected resource whose Path Item is a relative reference to a sibling resource.
fn delegating_part() -> Value {
    json!({
        "openapi": "3.2.1",
        "info": {"title": "Parts", "version": "1"},
        "paths": {},
        "components": {"pathItems": {
            "items": {"$ref": "shared.json#/components/pathItems/items"}
        }}
    })
}
fn sibling() -> Value {
    let mut sibling = part();
    sibling.as_object_mut().unwrap().remove("$self");
    sibling
}

#[tokio::test]
async fn relative_references_resolve_against_the_final_retrieval_uri() {
    // RFC 3986 section 5.1.3: the base of a retrieved representation is the URI used to
    // retrieve it, the last one after redirects.
    let mut options = Options::default();
    options.resources = vec![
        redirected(REQUESTED, RETRIEVED, &delegating_part()),
        ResourceInput::at(
            "https://api.example.test/new/shared.json",
            sibling().to_string().into_bytes(),
        )
        .unwrap(),
    ];
    let called = called(options, &entry(), Some(LOCATION), "/items", "{}", None).await;
    assert_eq!(called.error, None);
    assert_eq!(called.seen.len(), 1, "{:?}", called.seen);
    assert_eq!(
        called.seen[0].target,
        "https://api.example.test/new/service/items"
    );
}
