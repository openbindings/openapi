//! Request media: a supplied body is sent as the operation's one declared media type, or
//! the one concrete JSON type among several (every `+json` type counts); a single declared
//! `*/*` or `application/*` resolves to `application/json`. Otherwise the binding names
//! the media in `media`, a concrete type matched to the most specific declared key, and
//! without it no body is sent. Two keys with one type and subtype make the body unusable.
//! In the 3.0 kind a GET, HEAD or DELETE request body has no meaning; in the 3.1 kind it is
//! sent when declared.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_30, KIND_31, OpenApi};
use serde_json_compat::{Value, json};
use wire::{Seen, Source, Wire, call_bound, host, source};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];

fn document(version: &str) -> Value {
    let post = |keys: &[&str]| {
        let content: serde_json_compat::Map<String, Value> =
            keys.iter().map(|k| ((*k).to_owned(), json!({}))).collect();
        json!({"post": {
            "requestBody": {"content": content},
            "responses": {"204": {"description": "empty"}}
        }})
    };
    json!({
        "openapi": version,
        "info": {"title": "Request media", "version": "1"},
        "servers": [{"url": "https://media.example.test"}],
        "paths": {
            "/json": post(&["application/json"]),
            "/vendor": post(&["application/vnd.acme+json"]),
            "/parameterized": post(&["application/json; charset=utf-8"]),
            "/any": post(&["*/*"]),
            "/application": post(&["application/*"]),
            "/among-others": post(&["text/plain", "application/json", "application/xml"]),
            "/json-and-range": post(&["application/json", "*/*"]),
            "/vendor-and-range": post(&["application/vnd.acme+json", "*/*"]),
            "/json-spellings": post(&["application/json", "Application/JSON", "text/plain"]),
            "/profiles": post(&[
                "application/ld+json; profile=\"https://p.example/A\"",
                "application/ld+json; profile=\"https://p.example/a\""
            ]),
            "/json-and-gltf": post(&["application/json", "model/gltf+json"]),
            "/text-and-range": post(&["text/plain", "*/*"]),
            "/xml-and-range": post(&["application/xml", "application/*"]),
            "/two-ranges": post(&["*/*", "application/*"]),
            "/two-json": post(&["application/json", "application/merge-patch+json", "text/plain"]),
            "/text-range": post(&["text/*"]),
            "/text": post(&["text/plain", "application/xml"])
        }
    })
}
async fn send(
    src: &Source,
    path: &str,
    method: &str,
    media: Option<&str>,
    input: &str,
) -> Result<Wire, openbindings_invocation::InvocationError> {
    let mut binding = json!({"path": path, "method": method});
    if let Some(media) = media {
        binding["media"] = json!(media);
    }
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let result = call_bound(&provider, src, &binding, &[input], None).await;
    let seen = seen.borrow();
    match result {
        Ok(()) => Ok(seen[0].clone()),
        Err(error) => {
            assert!(seen.is_empty(), "a refusal precedes the host");
            Err(error)
        }
    }
}

#[tokio::test]
async fn the_declared_media_decide_when_they_can() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        for (path, media) in [
            ("/json", "application/json"),
            ("/vendor", "application/vnd.acme+json"),
            ("/parameterized", "application/json; charset=utf-8"),
            ("/any", "application/json"),
            ("/application", "application/json"),
            ("/among-others", "application/json"),
            ("/json-and-range", "application/json"),
            // Only concrete JSON keys count.
            ("/vendor-and-range", "application/vnd.acme+json"),
        ] {
            let wire = send(&src, path, "post", None, r#"{"body":{"n":1.50}}"#)
                .await
                .unwrap();
            assert_eq!(wire.header("content-type"), Some(media), "{version} {path}");
            assert_eq!(wire.body.as_deref(), Some(r#"{"n":1.50}"#));
        }
    }
}

#[tokio::test]
async fn without_media_a_body_the_declarations_do_not_place_is_refused() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        for path in [
            "/two-json",
            // Every `+json` type counts as a concrete JSON type, whatever its top-level type.
            "/json-and-gltf",
            // A range beside other keys is never sent unasked.
            "/text-and-range",
            "/xml-and-range",
            "/two-ranges",
        ] {
            let error = send(&src, path, "post", None, r#"{"body":{}}"#)
                .await
                .unwrap_err();
            assert_eq!(error.code(), "ERR_REFUSED", "{version} {path}");
            // Without a body there is no media to choose.
            let wire = send(&src, path, "post", None, "{}").await.unwrap();
            assert_eq!(wire.header("content-type"), None);
            assert_eq!(wire.body, None);
        }
        // Context no longer names request media: an earlier point there means nothing.
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let earlier = json!({"configuration": {
            format!("{}.requestMedia", kind.replace(".r3", ".r2")): "application/json"
        }});
        let error = call_bound(
            &provider,
            &src,
            &json!({"path": "/two-json", "method": "post"}),
            &[r#"{"body":{}}"#],
            Some(&earlier),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED");
        assert!(seen.borrow().is_empty());
    }
}

#[tokio::test]
async fn media_applies_the_most_specific_declared_key() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        for (path, media) in [
            ("/two-json", "application/merge-patch+json"),
            ("/two-json", "application/json"),
            ("/json-and-gltf", "application/json"),
            // A `+json` subtype is JSON under any top-level type.
            ("/json-and-gltf", "model/gltf+json"),
            // A range applies to a concrete JSON type it matches, sent as written.
            ("/text-and-range", "application/json"),
            ("/xml-and-range", "application/vnd.acme+json"),
            ("/two-ranges", "application/json"),
            // Types and subtypes compare ignoring case; `Content-Type` is `media` as written.
            ("/json", "Application/JSON"),
            // A `media` that agrees with the declarations changes nothing.
            ("/among-others", "application/json"),
        ] {
            let wire = send(&src, path, "post", Some(media), r#"{"body":{"n":1}}"#)
                .await
                .unwrap();
            assert_eq!(wire.header("content-type"), Some(media), "{version} {path}");
            assert_eq!(wire.body.as_deref(), Some(r#"{"n":1}"#));
        }
        // A `media` no declared key matches, or that is not a concrete type, makes the
        // binding unusable, with or without a body.
        for (path, media) in [
            ("/json", "application/xml"),
            ("/two-json", "application/problem+json"),
            ("/two-json", "*/*"),
            ("/json", "application/*"),
            ("/json", "json"),
        ] {
            for input in [r#"{"body":{}}"#, "{}"] {
                assert_eq!(
                    send(&src, path, "post", Some(media), input)
                        .await
                        .unwrap_err()
                        .code(),
                    "ERR_REFUSED",
                    "{version} {path} {media} {input}"
                );
            }
        }
        // A non-JSON media is the kinds', but this implementation sends JSON only.
        for (path, media) in [
            ("/text-and-range", "text/plain"),
            ("/xml-and-range", "application/xml"),
            ("/two-json", "text/plain"),
        ] {
            assert_eq!(
                send(&src, path, "post", Some(media), r#"{"body":"x"}"#)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {path}"
            );
        }
    }
}

#[tokio::test]
async fn one_media_type_declared_twice_makes_the_body_unusable() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        // `application/json` and `Application/JSON` are one media type, so neither key
        // applies more than the other, and no body is sent with or without `media`.
        for media in [None, Some("application/json")] {
            assert_eq!(
                send(&src, "/json-spellings", "post", media, r#"{"body":{}}"#)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {media:?}"
            );
            // A call without content does not depend on the request body.
            assert!(
                send(&src, "/json-spellings", "post", media, "{}")
                    .await
                    .is_ok()
            );
        }
    }
}

#[tokio::test]
async fn declared_media_parameters_take_part_in_matching() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        // Two keys that differ in a parameter are two media types. Without `media` neither
        // is the one concrete JSON type, so no body is sent.
        assert_eq!(
            send(&src, "/profiles", "post", None, r#"{"body":{}}"#)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED",
            "{version}"
        );
        // `media` carrying one key's parameter applies that key, and is sent as written.
        let media = "application/ld+json; profile=\"https://p.example/a\"";
        let wire = send(&src, "/profiles", "post", Some(media), r#"{"body":{}}"#)
            .await
            .unwrap();
        assert_eq!(wire.header("content-type"), Some(media), "{version}");
        // `media` carrying neither parameter matches neither key: the binding is unusable,
        // with or without content.
        for input in [r#"{"body":{}}"#, "{}"] {
            assert_eq!(
                send(
                    &src,
                    "/profiles",
                    "post",
                    Some("application/ld+json"),
                    input
                )
                .await
                .unwrap_err()
                .code(),
                "ERR_REFUSED",
                "{version} {input}"
            );
        }
    }
}

#[tokio::test]
async fn request_bodies_without_json_media_are_implementation_unsupported() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        let result = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        let omitted = sdk::omissions(&result);
        for path in ["/text-range", "/text"] {
            let reference = format!("/paths/{}/post", path.replace('/', "~1"));
            assert!(
                omitted.contains(&(
                    reference,
                    "implementation-unsupported".to_owned(),
                    "openbindings.openapi.request-media-unimplemented".to_owned()
                )),
                "{version} {path}"
            );
            for media in [None, Some("text/plain")] {
                assert_eq!(
                    send(&src, path, "post", media, r#"{"body":"x"}"#)
                        .await
                        .unwrap_err()
                        .code(),
                    "ERR_REFUSED"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_get_or_delete_request_body_has_meaning_only_in_the_31_kind() {
    for (kind, version) in KINDS {
        let body = json!({"content": {"application/json": {}}});
        let empty = json!({"204": {"description": "empty"}});
        let document = json!({
            "openapi": version,
            "info": {"title": "Bodies", "version": "1"},
            "servers": [{"url": "https://bodies.example.test"}],
            "paths": {"/search": {
                "get": {"requestBody": body, "responses": empty},
                "delete": {"requestBody": body, "responses": empty}
            }}
        });
        let src = source(kind, &document, None);
        let pulled = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        let meaningful = kind == KIND_31;
        let operations = sdk::added_operations(&pulled);
        assert_eq!(operations.len(), 2);
        for (key, operation) in operations {
            assert_eq!(
                operation["input"]["properties"].get("body").is_some(),
                meaningful,
                "{version} {key}"
            );
        }
        for method in ["get", "delete"] {
            let sent = send(&src, "/search", method, None, r#"{"body":{"q":"x"}}"#).await;
            if meaningful {
                let wire = sent.unwrap();
                assert_eq!(wire.body.as_deref(), Some(r#"{"q":"x"}"#));
                assert_eq!(wire.header("content-type"), Some("application/json"));
            } else {
                assert_eq!(
                    sent.unwrap_err().code(),
                    "ERR_REFUSED",
                    "{version} {method}"
                );
            }
            // Without a body, both kinds send none.
            let wire = send(&src, "/search", method, None, "{}").await.unwrap();
            assert_eq!(wire.body, None);
            assert_eq!(wire.header("content-type"), None);
        }
    }
}
