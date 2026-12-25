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
use openbindings_openapi::{KIND_30, KIND_31, KIND_32, OpenApi};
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

/// JSON Patch beside a resource's own type leaves open whether a body replaces the resource or
/// changes it, under a POST as under a PATCH (OA31-033). A pull writes no `media` either.
#[tokio::test]
async fn a_patch_document_type_beside_another_key_needs_media_under_any_method() {
    let input = r#"{"body":[{"op":"remove","path":"/a"}]}"#;
    let post = |keys: &[&str]| {
        let content: serde_json_compat::Map<String, Value> = keys
            .iter()
            .map(|key| (key.to_string(), json!({})))
            .collect();
        json!({"requestBody":{"required":true,"content":content},
            "responses":{"204":{"description":"empty"}}})
    };
    for (kind, version) in KINDS {
        let api = json!({"openapi":version,"info":{"title":"Patch","version":"1"},
        "servers":[{"url":"https://media.example.test"}],"paths":{
            "/text":{"post":post(&["application/json-patch+json", "text/plain"])},
            "/xml":{"post":post(&["application/json", "application/xml-patch+xml"])},
            "/alone":{"post":post(&["application/json-patch+json"])},
            "/vendor":{"post":post(&["application/strategic-merge-patch+json", "text/plain"])}
        }});
        let src = source(kind, &api, None);
        for (path, media) in [
            ("/text", "application/json-patch+json"),
            ("/xml", "application/json"),
        ] {
            let error = send(&src, path, "post", None, input).await.unwrap_err();
            assert_eq!(error.code(), "ERR_REFUSED", "{version} {path}");
            let request =
                sdk::request(kind, &src.data, &json!({"path":path,"method":"post"}), None);
            let provider = OpenApi::default().with_transport(host(Seen::default()));
            let (_, why) = sdk::diagnosed(&provider, request, &[input]).await;
            let why = why.unwrap();
            let refusal = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(refusal.code(), "request-media-unchosen");
            assert_eq!(
                refusal.class(),
                Some(openbindings_openapi::RefusalClass::CannotBeSent)
            );
            let sent = send(&src, path, "post", Some(media), input).await.unwrap();
            assert_eq!(sent.header("content-type"), Some(media));
        }
        for (path, media) in [
            ("/alone", "application/json-patch+json"),
            ("/vendor", "application/strategic-merge-patch+json"),
        ] {
            let sent = send(&src, path, "post", None, input).await.unwrap();
            assert_eq!(sent.header("content-type"), Some(media), "{version} {path}");
        }
        let pulled = sdk::result_json(&sdk::pulled(&OpenApi::default(), kind, &src.data).await);
        let report = pulled["report"].to_string();
        assert_eq!(
            report
                .matches("openbindings.openapi.request-media-unchosen")
                .count(),
            2,
            "{report}"
        );
        let bindings = pulled["additions"]["bindings"].as_object().unwrap();
        assert_eq!(bindings.len(), 2, "{pulled}");
    }
}

#[tokio::test]
async fn a_supplied_multipart_body_must_produce_a_part() {
    for (kind, version) in KINDS {
        for required in [false, true] {
            let api = json!({"openapi":version,"info":{"title":"Parts","version":"1"},
            "servers":[{"url":"https://media.example.test"}],"paths":{"/upload":{"post":{
                "requestBody":{"required":required,"content":{"multipart/form-data":{"schema":{
                    "type":"object","properties":{"tags":{"type":"array","items":{"type":"string"}}}
                }}}},"responses":{"204":{"description":"ok"}}
            }}}});
            let src = source(kind, &api, None);
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            for (map, input, remedy) in [
                (None, r#"{"body":{}}"#, "/body"),
                (
                    Some(json!({"body":"payload"})),
                    r#"{"payload":{}}"#,
                    "/payload",
                ),
                (None, r#"{"body":{"tags":[]}}"#, "/body"),
                (
                    Some(json!({"body":"pay/load"})),
                    r#"{"pay/load":{}}"#,
                    "/pay~1load",
                ),
                (
                    Some(json!({"body":"*"})),
                    r#"{"tags":[]}"#,
                    "Correct the invocation input at the root value.",
                ),
                (
                    Some(json!({"body":{"const":{}}})),
                    "{}",
                    "Correct binding data at \"/input/body/const\".",
                ),
            ] {
                let mut data = json!({"path":"/upload","method":"post"});
                if let Some(map) = map {
                    data["input"] = map;
                }
                let request = sdk::request(kind, &src.data, &data, None);
                let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
                let why = why.unwrap();
                let refusal = sdk::openapi(&why).refusal().unwrap();
                assert_eq!(refusal.code(), "body-unsendable");
                assert_eq!(
                    refusal.class(),
                    Some(openbindings_openapi::RefusalClass::CannotBeSent)
                );
                let remedy = match remedy.starts_with('/') {
                    true => format!("Correct the invocation input at \"{remedy}\"."),
                    false => remedy.to_owned(),
                };
                assert!(
                    why.to_string()
                        .ends_with(&format!("the form yields no parts (OA31-082). {remedy}")),
                    "{why}"
                );
            }
            assert!(seen.borrow().is_empty());
            // Leaving the body out is a correction only where it is optional.
            let omitted = send(&src, "/upload", "post", None, "{}").await;
            assert_eq!(omitted.is_err(), required);
            assert!(omitted.is_err() || omitted.unwrap().body.is_none());
            let sent = send(&src, "/upload", "post", None, r#"{"body":{"tags":[""]}}"#)
                .await
                .unwrap();
            assert!(sent.body.unwrap().contains("name=\"tags\""));
        }
    }
}

#[tokio::test]
async fn multipart_choices_compare_parameters_and_send_the_authored_spelling() {
    for (kind, version) in KINDS {
        let document = json!({"openapi":version,"info":{"title":"Multipart","version":"1"},
        "servers":[{"url":"https://media.example.test"}],"paths":{"/upload":{"post":{
            "requestBody":{"content":{
                "application/json":{},
                "multipart/form-data":{"schema":{"type":"object","properties":{
                    "concrete":{"type":"object"}, "range":{"type":"object"}
                }},"encoding":{
                    "concrete":{"contentType":"application/json; profile=V1, text/plain"},
                    "range":{"contentType":"application/*+json; profile=V1"}
                }}
            }},"responses":{"204":{"description":"empty"}}
        }}}});
        let src = source(kind, &document, None);
        let concrete = "Application/JSON; Profile=\"V1\"";
        let range = "Application/vnd.note+JSON; prefer=small; Profile=\"V1\"";
        let binding = json!({"path":"/upload","method":"post","media":"multipart/form-data",
            "partMedia":{"concrete":concrete,"range":range}});
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        call_bound(
            &provider,
            &src,
            &binding,
            &[r#"{"body":{"concrete":{},"range":{"id":3}}}"#],
            None,
        )
        .await
        .unwrap();
        let body = seen.borrow_mut().pop().unwrap().body.unwrap();
        assert!(
            body.contains(&format!("Content-Type: {concrete}\r\n\r\n{{}}\r\n")),
            "{body}"
        );
        assert!(
            body.contains(&format!("Content-Type: {range}\r\n\r\n{{\"id\":3}}\r\n")),
            "{body}"
        );

        for (key, media) in [
            ("concrete", "application/json; profile=V1; extra=1"),
            ("range", "application/vnd.note+json; profile=v1"),
        ] {
            let mut unmatched = binding.clone();
            unmatched["partMedia"][key] = json!(media);
            let request = sdk::request(kind, &src.data, &unmatched, None);
            let (result, why) = sdk::diagnosed(&provider, request, &[r#"{"body":{}}"#]).await;
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
            let why = why.unwrap();
            let refusal = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(refusal.code(), "part-media-unmatched");
            assert_eq!(
                refusal.class(),
                Some(openbindings_openapi::RefusalClass::Unusable)
            );
            assert!(why.to_string().contains("OA31-078"));
        }
        let mut json = binding.clone();
        json["media"] = json!("application/json");
        assert_eq!(
            call_bound(&provider, &src, &json, &[r#"{"body":{}}"#], None)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        assert!(seen.borrow().is_empty());
        call_bound(&provider, &src, &json, &["{}"], None)
            .await
            .unwrap();
        assert!(seen.borrow()[0].body.is_none());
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
        // An unmatched concrete media type matters only when sending content (OA31-033).
        // A malformed binding media is refused even without content (OA31-024).
        for (path, media) in [
            ("/json", "application/xml"),
            ("/two-json", "application/problem+json"),
            ("/two-json", "*/*"),
            ("/json", "application/*"),
            ("/json", "json"),
        ] {
            assert_eq!(
                send(&src, path, "post", Some(media), r#"{"body":{}}"#)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED"
            );
            assert_eq!(
                send(&src, path, "post", Some(media), "{}").await.is_ok(),
                matches!(media, "application/xml" | "application/problem+json"),
                "{version} {path} {media}"
            );
        }
        // Any media type goes by the content table's row: text is a string's UTF-8 octets,
        // and another type the octets a canonical Base64 string encodes.
        for (path, media, input) in [
            ("/text-and-range", "text/plain", r#"{"body":"x"}"#),
            ("/xml-and-range", "application/xml", r#"{"body":"eA=="}"#),
            ("/two-json", "text/plain", r#"{"body":"x"}"#),
        ] {
            let wire = send(&src, path, "post", Some(media), input).await.unwrap();
            assert_eq!(wire.header("content-type"), Some(media), "{version} {path}");
            assert_eq!(wire.body.as_deref(), Some("x"), "{version} {path}");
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
        // With neither parameter, content cannot be sent. Omission remains possible.
        assert_eq!(
            send(
                &src,
                "/profiles",
                "post",
                Some("application/ld+json"),
                r#"{"body":{}}"#
            )
            .await
            .unwrap_err()
            .code(),
            "ERR_REFUSED"
        );
        assert!(
            send(&src, "/profiles", "post", Some("application/ld+json"), "{}")
                .await
                .unwrap()
                .body
                .is_none()
        );
    }
}

#[tokio::test]
async fn text_and_binary_bodies_follow_the_content_table() {
    for (kind, version) in KINDS {
        let src = source(kind, &document(version), None);
        let result = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        for path in ["/text-range", "/text"] {
            assert!(
                sdk::binding_for(&result, path, "post").is_some(),
                "{version} {path}"
            );
            // Without `media` neither declaration decides a media type.
            assert_eq!(
                send(&src, path, "post", None, r#"{"body":"x"}"#)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED"
            );
            let wire = send(&src, path, "post", Some("text/plain"), r#"{"body":"x"}"#)
                .await
                .unwrap();
            assert_eq!(wire.body.as_deref(), Some("x"), "{version} {path}");
        }
        for (media, input) in [
            // Text is a string; a non-ASCII one needs `charset=utf-8` but under bare
            // `text/plain`, and no other charset than UTF-8 or US-ASCII is sent.
            ("text/plain", r#"{"body":1}"#),
            ("text/csv", r#"{"body":"caf\u00e9"}"#),
            ("text/plain; charset=us-ascii", r#"{"body":"caf\u00e9"}"#),
            ("text/plain; charset=iso-8859-1", r#"{"body":"x"}"#),
            // Other media take canonical Base64 only.
            ("application/xml", r#"{"body":"eA"}"#),
            ("application/xml", r#"{"body":"eB=="}"#),
            ("application/xml", r#"{"body":"e A=="}"#),
        ] {
            let path = if media.starts_with("text") {
                "/text-range"
            } else {
                "/text"
            };
            assert_eq!(
                send(&src, path, "post", Some(media), input)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {media} {input}"
            );
        }
        let wire = send(
            &src,
            "/text-range",
            "post",
            Some("text/plain; charset=utf-8"),
            r#"{"body":"caf\u00e9"}"#,
        )
        .await
        .unwrap();
        assert_eq!(wire.body.as_deref(), Some("café"), "{version}");
        // Bare `text/plain` sends UTF-8: a non-ASCII string is labelled `charset=utf-8`
        // after the media type's own parameters, and an ASCII one keeps the type as written
        // (OA31-036, OA31-074).
        for (media, input, sent) in [
            (
                "text/plain",
                r#"{"body":"caf\u00e9"}"#,
                "text/plain; charset=utf-8",
            ),
            (
                "Text/Plain; format=flowed",
                r#"{"body":"caf\u00e9"}"#,
                "Text/Plain; format=flowed; charset=utf-8",
            ),
            ("text/plain", r#"{"body":"cafe"}"#, "text/plain"),
        ] {
            let wire = send(&src, "/text-range", "post", Some(media), input)
                .await
                .unwrap();
            assert_eq!(wire.header("content-type"), Some(sent), "{version} {media}");
            assert_eq!(
                wire.body.as_deref(),
                serde_json_compat::from_str::<Value>(input).unwrap()["body"].as_str(),
                "{version} {media}"
            );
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
                operation["input"]["properties"].get("payload").is_some(),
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

#[tokio::test]
async fn form_bodies_are_fields_in_name_order_and_media_values_form_serialized() {
    for (kind, version) in KINDS {
        let form = |schema: Value, encoding: Value| {
            json!({"post": {
                "requestBody": {"content": {"application/x-www-form-urlencoded": {"schema": schema, "encoding": encoding}}},
                "responses": {"204": {"description": "empty"}}
            }})
        };
        let mut document = document(version);
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert("/form".into(), form(
            json!({"type": "object", "properties": {
                "n": {"type": "number"}, "o": {"type": "object"}, "b": {}, "d": {"type": "object"}
            }}),
            json!({"d": {"style": "deepObject", "explode": true}}),
        ));
        paths.insert(
            "/contrast".into(),
            form(
                json!({"type": "object", "properties": {"v": {"type": "string"}, "w": {"type": "string"}, "a~ b": {"type": "string"}}}),
                json!({"w": {"style": "form"}}),
            ),
        );
        paths.insert(
            "/reference".into(),
            form(
                json!({"type": "object", "properties": {"r": {"$ref": "#/components/schemas/R"}}}),
                json!({}),
            ),
        );
        paths.insert(
            "/reserved".into(),
            form(
                json!({}),
                json!({"v": {"allowReserved": true}, "w": {"explode": false, "allowReserved": true}}),
            ),
        );
        paths.insert(
            "/range".into(),
            form(json!({}), json!({"v": {"contentType": "text/*"}})),
        );
        let src = source(kind, &document, None);
        let body = r#"{"body":{"o":{"z":1,"a":"~*"},"n":1e2,"b":"AAE=","d":{"k":"v"}}}"#;
        // Names in UTF-16 order; a number as its numeral, an object as compact JSON with
        // sorted members, and deepObject brackets encoded. A schema without `type` is Base64
        // octets in 3.1 (OA31-078) and follows the value in 3.0, here text (OA30-016). A
        // media-branch value takes the URL Standard's form serializer, so `*` stays and `~`
        // is `%7E`.
        let wire = send(&src, "/form", "post", None, body).await.unwrap();
        let untyped = "b=AAE%3D";
        assert_eq!(
            wire.body.as_deref(),
            Some(
                format!("{untyped}&d%5Bk%5D=v&n=100&o=%7B%22a%22%3A%22%7E*%22%2C%22z%22%3A1%7D")
                    .as_str()
            ),
            "{version}"
        );
        // A media-branch name and value spell a space `+`, keep `*` and encode `~`, and a
        // line break is `%0D%0A`; a style-branch value is encoded as in a query, a space
        // `%20`, `*` `%2A` and `~` kept.
        let wire = send(
            &src,
            "/contrast",
            "post",
            None,
            r#"{"body":{"v":"a b*~+\n","w":"a b*~+","a~ b":"x"}}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            wire.body.as_deref(),
            Some("a%7E+b=x&v=a+b*%7E%2B%0D%0A&w=a%20b%2A~%2B"),
            "{version}"
        );
        // Under `allowReserved` a style-branch value's reserved characters and valid triples
        // pass, but for `#`, `&`, `+`, `=`, `[`, `]` and `'`; a `,` that passes cannot join a
        // value that is not exploded (OA31-066, OA31-067).
        let wire = send(
            &src,
            "/reserved",
            "post",
            None,
            r#"{"body":{"v":"a/b'#c,d%2F%z","w":["a/b","c"]}}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            wire.body.as_deref(),
            Some("v=a/b%27%23c,d%2F%25z&w=a/b,c"),
            "{version}"
        );
        assert_eq!(
            send(&src, "/reserved", "post", None, r#"{"body":{"w":["a,b"]}}"#)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED",
            "{version}"
        );
        // Not implemented here, and refused before sending: a property schema reached
        // through `$ref`, and a `contentType` range, which the kinds exclude.
        for path in ["/reference", "/range"] {
            assert_eq!(
                send(&src, path, "post", None, r#"{"body":{"r":"x","v":"x"}}"#)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {path}"
            );
        }
        // A body that is not an object cannot be form content.
        assert_eq!(
            send(&src, "/form", "post", None, r#"{"body":"n=1"}"#)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
    }
}

#[tokio::test]
async fn multipart_bodies_are_parts_in_name_order_framed_by_the_client() {
    for (kind, version) in KINDS {
        let multipart = |schema: Value, encoding: Value| {
            json!({"post": {
                "requestBody": {"content": {"multipart/form-data": {"schema": schema, "encoding": encoding}}},
                "responses": {"204": {"description": "empty"}}
            }})
        };
        let mut document = document(version);
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert(
            "/upload".into(),
            multipart(
                json!({"type": "object", "properties": {
                    "tag": {"type": "array", "items": {"type": "string"}},
                    "file": {},
                    "meta": {"type": "object"},
                    "n": {"type": "integer"},
                    "png": {"type": "string"},
                    "csv": {"type": "string"},
                    "skip": {"type": "string"},
                    "files": {"type": "array", "items": {}},
                    "coded": {"type": "string", "contentEncoding": "base64"}
                }}),
                json!({"png": {"contentType": "image/png"}, "csv": {"contentType": "text/csv; charset=utf-8"}}),
            ),
        );
        paths.insert(
            "/styled".into(),
            multipart(
                json!({"type": "object", "properties": {"v": {"type": "string"}}}),
                json!({"v": {"style": "form"}}),
            ),
        );
        paths.insert(
            "/required-header".into(),
            multipart(
                json!({"type": "object", "properties": {"f": {"type": "string"}, "g": {"type": "string"}}}),
                json!({"f": {"headers": {"X-Part": {"required": true, "schema": {"type": "string"}}}}}),
            ),
        );
        for media in ["multipart/form-data", "application/x-www-form-urlencoded"] {
            paths.insert(
                format!("/bad-type/{}", media.split('/').next().unwrap()),
                json!({"post": {
                    "requestBody": {"content": {media: {
                        "schema": {"type": "object", "properties": {"f": {"type": "string"}, "g": {"type": "string"}}},
                        "encoding": {"f": {"contentType": "not a media type"}}
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }}),
            );
        }
        let src = source(kind, &document, None);
        let body = r#"{"body":{"tag":["red",null,"blue"],"file":"AAE=","meta":{"z":1.50,"a":"x"},"n":1e2,"png":"AAE=","csv":"a,é","skip":null,"files":[]}}"#;
        if version.starts_with("3.0") {
            // In 3.0 a property schema without `type` follows the value (OA30-016), so
            // `file`, a string, is a text part carrying the string itself. The other parts
            // are 3.1's.
            let wire = send(&src, "/upload", "post", None, body).await.unwrap();
            let boundary = wire
                .header("content-type")
                .unwrap()
                .strip_prefix("multipart/form-data; boundary=")
                .unwrap()
                .to_owned();
            let part = |disposition: &str, media: &str, content: &str| {
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; {disposition}\r\nContent-Type: {media}\r\n\r\n{content}\r\n"
                )
            };
            let expected = [
                part(r#"name="csv""#, "text/csv; charset=utf-8", "a,é"),
                part(r#"name="file""#, "text/plain", "AAE="),
                part(r#"name="meta""#, "application/json", r#"{"a":"x","z":1.5}"#),
                part(r#"name="n""#, "text/plain", "100"),
                part(r#"name="png"; filename="blob""#, "image/png", "\u{0}\u{1}"),
                part(r#"name="tag""#, "text/plain", "red"),
                part(r#"name="tag""#, "text/plain", "blue"),
                format!("--{boundary}--\r\n"),
            ]
            .concat();
            assert_eq!(wire.body.as_deref(), Some(expected.as_str()), "{version}");
            continue;
        }
        // Parts in UTF-16 order of their names, an array's items each a part, null and an
        // empty array contributing nothing. A part carries its media type, `filename="blob"`
        // when it is binary, and its content: text as written, JSON compact with sorted
        // members and canonical numbers, and Base64 decoded.
        let wire = send(&src, "/upload", "post", None, body).await.unwrap();
        let content_type = wire.header("content-type").unwrap();
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        let part = |disposition: &str, media: &str, content: &str| {
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; {disposition}\r\nContent-Type: {media}\r\n\r\n{content}\r\n"
            )
        };
        let expected = [
            part(r#"name="csv""#, "text/csv; charset=utf-8", "a,é"),
            part(
                r#"name="file"; filename="blob""#,
                "application/octet-stream",
                "\u{0}\u{1}",
            ),
            part(r#"name="meta""#, "application/json", r#"{"a":"x","z":1.5}"#),
            part(r#"name="n""#, "text/plain", "100"),
            part(r#"name="png"; filename="blob""#, "image/png", "\u{0}\u{1}"),
            part(r#"name="tag""#, "text/plain", "red"),
            part(r#"name="tag""#, "text/plain", "blue"),
            format!("--{boundary}--\r\n"),
        ]
        .concat();
        assert_eq!(wire.body.as_deref(), Some(expected.as_str()), "{version}");
        // A text part with no `charset` is sent as UTF-8 (OA31-074, ruling R3-7): RFC 7578
        // gives a part the form's charset, UTF-8 when nothing names one.
        let wire = send(&src, "/upload", "post", None, r#"{"body":{"n":"é"}}"#)
            .await
            .unwrap();
        let boundary = wire
            .header("content-type")
            .unwrap()
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap()
            .to_owned();
        assert_eq!(
            wire.body.as_deref(),
            Some(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"n\"\r\nContent-Type: text/plain\r\n\r\né\r\n--{boundary}--\r\n"
                )
                .as_str()
            ),
            "{version}"
        );
        let encoded = send(
            &src,
            "/upload",
            "post",
            None,
            r#"{"body":{"coded":"AA=="}}"#,
        )
        .await
        .unwrap()
        .body
        .unwrap();
        assert!(
            encoded.contains("Content-Transfer-Encoding: base64\r\n\r\nAA==\r\n"),
            "{encoded}"
        );
        // Part names containing a quote or non-ASCII text remain unusable.
        for input in [r#"{"body":{"a\"b":"x"}}"#, r#"{"body":{"é":"x"}}"#] {
            assert_eq!(
                send(&src, "/upload", "post", None, input)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED",
                "{version} {input}"
            );
        }
        // A part goes without a header its Encoding Object requires (OA31-083).
        for input in [r#"{"body":{"g":"x"}}"#, r#"{"body":{"f":"y","g":"x"}}"#] {
            let wire = send(&src, "/required-header", "post", None, input).await;
            let body = wire.unwrap().body.unwrap();
            assert!(!body.to_lowercase().contains("x-part"), "{version} {body}");
        }
        // A `contentType` that is not a media type makes the request body unusable, even when
        // that member is not sent.
        for (path, input) in [
            ("/bad-type/multipart", r#"{"body":{"g":"x"}}"#),
            ("/bad-type/application", r#"{"body":{"g":"x"}}"#),
        ] {
            assert_eq!(
                send(&src, path, "post", None, input)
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
async fn a_style_branch_multipart_member_is_its_pairs_as_parts_without_content_type() {
    // OA31-077 and OA31-082: a member whose Encoding Object sets `style`, `explode` or
    // `allowReserved` is serialized as a query parameter with those fields would be, its
    // `contentType` ignored, and each name/value pair is a part whose `Content-Disposition`
    // carries the name and whose content is the value's UTF-8 octets, not percent-encoded,
    // with no `Content-Type`. Object members go in name order and numbers are canonical.
    let mut document = document("3.1.2");
    document["paths"].as_object_mut().unwrap().insert(
        "/styled".into(),
        json!({"post": {
            "requestBody": {"content": {"multipart/form-data": {
                "schema": {"type": "object", "properties": {
                    "v": {"type": "string"},
                    "e": {"type": "array", "items": {"type": "string"}},
                    "j": {"type": "array", "items": {"type": "string"}},
                    "s": {"type": "array", "items": {"type": "string"}},
                    "p": {"type": "array", "items": {"type": "string"}},
                    "d": {"type": "object"},
                    "o": {"type": "object"},
                    "m": {"type": "object"},
                    "r": {"type": "string"}
                }},
                "encoding": {
                    "v": {"style": "form", "contentType": "application/json"},
                    "e": {"explode": true},
                    "j": {"style": "form", "explode": false},
                    "s": {"style": "spaceDelimited", "explode": false},
                    "p": {"style": "pipeDelimited", "explode": false},
                    "d": {"style": "deepObject", "explode": true},
                    "o": {"style": "form"},
                    "m": {"contentType": "application/json"},
                    "r": {"allowReserved": true}
                }
            }}},
            "responses": {"204": {"description": "empty"}}
        }}),
    );
    let src = source(KIND_31, &document, None);
    let body = r#"{"body":{"v":"a b/c","e":["1","2"],"j":["a","b"],"s":["x","y"],"p":["x","y"],"d":{"b":1.50,"a":"x y"},"o":{"k":"v"},"m":{"n":1e2},"r":"a/b'#%2F"}}"#;
    let wire = send(&src, "/styled", "post", None, body).await.unwrap();
    let content_type = wire.header("content-type").unwrap();
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let part = |name: &str, content: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{content}\r\n"
        )
    };
    let expected = [
        part("d[a]", "x y"),
        part("d[b]", "1.5"),
        part("e", "1"),
        part("e", "2"),
        part("j", "a,b"),
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"m\"\r\nContent-Type: application/json\r\n\r\n{{\"n\":100}}\r\n"
        ),
        part("k", "v"),
        part("p", "x|y"),
        part("r", "a/b'#%2F"),
        part("s", "x y"),
        part("v", "a b/c"),
        format!("--{boundary}--\r\n"),
    ]
    .concat();
    assert_eq!(wire.body.as_deref(), Some(expected.as_str()));
    // A part without `Content-Type` carries the form's charset (RFC 7578 sections 4.4 and
    // 5.1.2), so non-ASCII text is sent as its UTF-8 octets (OA31-077, ruling R3-7).
    let wire = send(&src, "/styled", "post", None, r#"{"body":{"v":"é"}}"#)
        .await
        .unwrap();
    let boundary = wire
        .header("content-type")
        .unwrap()
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap()
        .to_owned();
    assert_eq!(
        wire.body.as_deref(),
        Some(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"v\"\r\n\r\né\r\n--{boundary}--\r\n"
            )
            .as_str()
        )
    );
    // Data holding its style's delimiter cannot be sent, as in a query: a space under
    // `spaceDelimited`, `|` under `pipeDelimited`, and `[` or `]` in a `deepObject` member
    // name; nor can an item that is not a scalar.
    for input in [
        r#"{"body":{"s":["x y"]}}"#,
        r#"{"body":{"p":["x|y"]}}"#,
        r#"{"body":{"d":{"a]":"x"}}}"#,
        r#"{"body":{"e":[["x"]]}}"#,
    ] {
        assert_eq!(
            send(&src, "/styled", "post", None, input)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED",
            "{input}"
        );
    }
}

#[tokio::test]
async fn a_member_with_a_null_type_or_no_property_schema_takes_its_media_from_the_rest() {
    // OA31-078 and OA31-079: a property schema's `type` is one type name or one with
    // `"null"`, which chooses by the other name; a member without a property schema takes
    // its media type from its value's JSON type, by the first four rows.
    let mut document = document("3.1.2");
    document["components"] =
        json!({"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}});
    let paths = document["paths"].as_object_mut().unwrap();
    let schema = json!({"type": "object", "properties": {
        "t": {"type": ["string", "null"]},
        "o": {"type": ["null", "object"]}
    }});
    for media in ["multipart/form-data", "application/x-www-form-urlencoded"] {
        paths.insert(
            format!("/nullable/{}", media.split('/').next().unwrap()),
            json!({"post": {
                "requestBody": {"content": {media: {"schema": schema}}},
                "responses": {"204": {"description": "empty"}}
            }}),
        );
    }
    paths.insert(
        "/nullable/secured".into(),
        json!({"post": {
            "security": [{"Token": []}],
            "requestBody": {"content": {"multipart/form-data": {"schema": schema}}},
            "responses": {"204": {"description": "empty"}}
        }}),
    );
    let src = source(KIND_31, &document, None);
    let wire = send(
        &src,
        "/nullable/multipart",
        "post",
        None,
        r#"{"body":{"t":"x","o":{"b":1.50,"a":true}}}"#,
    )
    .await
    .unwrap();
    let content_type = wire.header("content-type").unwrap();
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let part = |name: &str, media: &str, content: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\nContent-Type: {media}\r\n\r\n{content}\r\n"
        )
    };
    let expected = [
        part("o", "application/json", r#"{"a":true,"b":1.5}"#),
        part("t", "text/plain", "x"),
        format!("--{boundary}--\r\n"),
    ]
    .concat();
    assert_eq!(wire.body.as_deref(), Some(expected.as_str()));
    let body = r#"{"body":{"t":"x","o":{"b":1.50,"a":true},"s":"y","n":7,"j":{"k":[1]}}}"#;
    let wire = send(&src, "/nullable/application", "post", None, body)
        .await
        .unwrap();
    assert_eq!(
        wire.body.as_deref(),
        Some("j=%7B%22k%22%3A%5B1%5D%7D&n=7&o=%7B%22a%22%3Atrue%2C%22b%22%3A1.5%7D&s=y&t=x")
    );
    // A multipart member without a property schema takes its part's media type from its
    // value too: an object or array JSON, a string, number or boolean text, an array one
    // part per item and a null item none.
    let wire = send(
        &src,
        "/nullable/multipart",
        "post",
        None,
        r#"{"body":{"j":{"k":[1.0]},"n":7,"s":"y","a":["x",{"k":1},null,[2],false]}}"#,
    )
    .await
    .unwrap();
    let content_type = wire.header("content-type").unwrap();
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let part = |name: &str, media: &str, content: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\nContent-Type: {media}\r\n\r\n{content}\r\n"
        )
    };
    let expected = [
        part("a", "text/plain", "x"),
        part("a", "application/json", r#"{"k":1}"#),
        part("a", "application/json", "[2]"),
        part("a", "text/plain", "false"),
        part("j", "application/json", r#"{"k":[1]}"#),
        part("n", "text/plain", "7"),
        part("s", "text/plain", "y"),
        format!("--{boundary}--\r\n"),
    ]
    .concat();
    assert_eq!(wire.body.as_deref(), Some(expected.as_str()));
    // Such a body is sendable, so a secured target asks for its credential.
    assert_eq!(
        send(
            &src,
            "/nullable/secured",
            "post",
            None,
            r#"{"body":{"s":"y"}}"#
        )
        .await
        .unwrap_err()
        .code(),
        "CONTEXT_REQUIRED"
    );
}

#[tokio::test]
async fn a_30_type_that_is_no_one_name_leaves_the_part_to_its_content_type() {
    // OA30-016 and OA30-017 (Q30-034, Q30-081 to Q30-084): OAS 3.0 has no list of types. In
    // `multipart/form-data` a list gives its member no default media type and stops nothing
    // else: the member's own `contentType` types the part, wherever the list is written, and a
    // body without the member goes as it is.
    use openbindings_openapi::RefusalClass;
    let listed = json!({"type": ["string", "null"]});
    let body = |meta: Value| json!({"type": "object", "properties": {"meta": meta, "note": {"type": "string"}}});
    let own = |content_type: &str| Some(json!({"meta": {"contentType": content_type}}));
    let as_json = own("application/json");
    let with = |key: &str, applied: Value| {
        let mut schema = body(listed.clone());
        schema[key] = applied;
        schema
    };
    let (multipart, urlencoded) = ("multipart/form-data", "application/x-www-form-urlencoded");
    let mut api = document("3.0.4");
    api["components"] = json!({"schemas": {
        "Listed": listed.clone(),
        "Body": body(listed.clone()),
        "Chained": {"$ref": "#/components/schemas/Body"}
    }});
    let reference = |name: &str| json!({"$ref": format!("#/components/schemas/{name}")});
    let sent_as_json = [
        ("/json", body(listed.clone())),
        ("/all-of", body(json!({"allOf": [listed.clone()]}))),
        (
            "/one-of",
            body(json!({"type": ["string", "null"], "oneOf": [{"type": "string"}]})),
        ),
        ("/ref", body(reference("Listed"))),
        ("/composed", json!({"allOf": [body(listed.clone())]})),
        ("/body-ref", reference("Body")),
        ("/body-chain", reference("Chained")),
        (
            "/body-any-of",
            with("anyOf", json!([{"required": ["note"]}])),
        ),
        ("/unknown", body(json!({"type": ["string", "nothing"]}))),
        ("/repeated", body(json!({"type": ["string", "string"]}))),
        ("/named", body(json!({"type": "file"}))),
        ("/number", body(json!({"type": 7}))),
        ("/untyped", body(json!({}))),
    ];
    let transfer = json!({"meta": {"contentType": "application/json", "headers": {
        "Content-Transfer-Encoding": {"schema": {"type": "string", "enum": ["base64"]}}}}});
    let binary = json!({"type": ["string", "null"], "format": "binary"});
    let byte = json!({"type": ["string", "null"], "format": "byte"});
    let items = json!({"type": "array", "items": listed.clone()});
    let others = [
        ("/text", multipart, body(listed.clone()), own("text/plain")),
        ("/absent", multipart, body(listed.clone()), None),
        ("/ref-absent", multipart, body(reference("Listed")), None),
        (
            "/all-of-absent",
            multipart,
            body(json!({"allOf": [{"type": "string"}, listed.clone()]})),
            None,
        ),
        ("/items-absent", multipart, body(items.clone()), None),
        (
            "/open-items-absent",
            multipart,
            body(json!({"items": listed.clone()})),
            None,
        ),
        (
            "/byte-all-of-absent",
            multipart,
            body(json!({"allOf": [{"type": "string", "format": "byte"}, listed.clone()]})),
            None,
        ),
        ("/byte-absent", multipart, body(byte.clone()), None),
        (
            "/byte-items-absent",
            multipart,
            body(json!({"type": "array", "items": byte})),
            None,
        ),
        ("/items", multipart, body(items), as_json.clone()),
        (
            "/named-absent",
            multipart,
            body(json!({"type": "file"})),
            None,
        ),
        (
            "/invalid",
            multipart,
            body(listed.clone()),
            own("not a media type"),
        ),
        (
            "/list",
            multipart,
            body(listed.clone()),
            own("application/json, text/plain"),
        ),
        (
            "/wildcard",
            multipart,
            body(listed.clone()),
            own("application/*"),
        ),
        (
            "/binary",
            multipart,
            body(binary),
            own("application/octet-stream"),
        ),
        ("/transfer", multipart, body(listed.clone()), Some(transfer)),
        (
            "/urlencoded",
            urlencoded,
            body(listed.clone()),
            as_json.clone(),
        ),
        ("/urlencoded-absent", urlencoded, body(listed.clone()), None),
    ];
    let paths = api["paths"].as_object_mut().unwrap();
    let as_json_rows = sent_as_json
        .iter()
        .map(|(path, schema)| (*path, multipart, schema.clone(), as_json.clone()));
    for (path, media, schema, encoding) in as_json_rows.chain(others) {
        let mut content = json!({"schema": schema});
        if let Some(encoding) = encoding {
            content["encoding"] = encoding;
        }
        paths.insert(
            path.into(),
            json!({"post": {
                "requestBody": {"content": {media: content}},
                "responses": {"204": {"description": "empty"}}
            }}),
        );
    }
    let src = source(KIND_30, &api, None);
    let sent = async |path: &str, input: &str| {
        let wire = send(&src, path, "post", None, input).await;
        let wire = wire.unwrap_or_else(|why| panic!("{path} {input}: {why:?}"));
        let media = wire.header("content-type").unwrap().to_owned();
        let body = wire.body.unwrap();
        match media.strip_prefix("multipart/form-data; boundary=") {
            Some(boundary) => body.replace(boundary, "B"),
            None => body,
        }
    };
    let part = |name: &str, headers: &str, content: &str| {
        format!(
            "--B\r\nContent-Disposition: form-data; name=\"{name}\"{headers}\r\n\r\n{content}\r\n"
        )
    };
    let typed = |media: &str| format!("\r\nContent-Type: {media}");
    let note = part("note", &typed("text/plain"), "y");
    let json = typed("application/json");
    let both = r#"{"body":{"meta":"x","note":"y"}}"#;
    for (path, _) in &sent_as_json {
        let expected = part("meta", &json, r#""x""#) + &note + "--B--\r\n";
        assert_eq!(sent(path, both).await, expected, "{path}");
    }
    for (path, meta, first) in [
        ("/json", r#"{"n":1}"#, part("meta", &json, r#"{"n":1}"#)),
        ("/text", r#""x""#, part("meta", &typed("text/plain"), "x")),
        // Only an array reads `items`: one value of a member without a `type` decides.
        (
            "/open-items-absent",
            r#""x""#,
            part("meta", &typed("text/plain"), "x"),
        ),
        (
            "/items",
            r#"["x",{"n":1}]"#,
            part("meta", &json, r#""x""#) + &part("meta", &json, r#"{"n":1}"#),
        ),
        (
            "/named-absent",
            r#"{"n":1}"#,
            part("meta", &json, r#"{"n":1}"#),
        ),
        (
            "/binary",
            r#""QUI=""#,
            part(
                "meta",
                "; filename=\"blob\"\r\nContent-Type: application/octet-stream",
                "AB",
            ),
        ),
    ] {
        let input = format!(r#"{{"body":{{"meta":{meta},"note":"y"}}}}"#);
        let expected = first + &note + "--B--\r\n";
        assert_eq!(sent(path, &input).await, expected, "{path}");
    }
    // OA30-019: a header that requires Base64 sends the text as it is, under that header.
    let coded = sent("/transfer", r#"{"body":{"meta":"QUI=","note":"y"}}"#).await;
    assert!(
        coded.contains("\r\nContent-Transfer-Encoding: base64\r\n"),
        "{coded}"
    );
    assert!(coded.contains("\r\n\r\nQUI=\r\n"), "{coded}");
    // In URL-encoded content the value decides without a `contentType`, as with no `type`.
    assert_eq!(sent("/urlencoded", both).await, "meta=%22x%22&note=y");
    assert_eq!(sent("/urlencoded-absent", both).await, "meta=x&note=y");
    // Without the member, or with a `null` that is left out, the list changes nothing.
    for path in [
        "/absent",
        "/ref-absent",
        "/all-of-absent",
        "/items-absent",
        "/open-items-absent",
        "/byte-absent",
        "/byte-all-of-absent",
        "/byte-items-absent",
        "/list",
        "/wildcard",
    ] {
        for input in [
            r#"{"body":{"note":"y"}}"#,
            r#"{"body":{"meta":null,"note":"y"}}"#,
        ] {
            assert_eq!(
                sent(path, input).await,
                note.clone() + "--B--\r\n",
                "{path}"
            );
        }
    }
    let no_default = "give no default media type (OA30-017)";
    let choose = "partMedia must choose its type (OA31-078)";
    let cannot = RefusalClass::CannotBeSent;
    for (path, meta, class, said) in [
        ("/absent", r#""x""#, cannot, no_default),
        ("/ref-absent", r#""x""#, cannot, no_default),
        ("/all-of-absent", r#""x""#, cannot, no_default),
        ("/items-absent", r#"["x"]"#, cannot, no_default),
        ("/open-items-absent", r#"["x"]"#, cannot, no_default),
        ("/byte-absent", r#""QUI=""#, cannot, no_default),
        ("/byte-all-of-absent", r#""QUI=""#, cannot, no_default),
        ("/byte-items-absent", r#"["QUI="]"#, cannot, no_default),
        ("/list", r#""x""#, cannot, choose),
        ("/wildcard", r#""x""#, cannot, choose),
        ("/text", r#"{"n":1}"#, cannot, "meta"),
        ("/json", r#""\ud800""#, cannot, "surrogate"),
        ("/invalid", r#""x""#, RefusalClass::Unusable, "contentType"),
    ] {
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let data = json!({"path": path, "method": "post"});
        let request = sdk::request(KIND_30, &src.data, &data, None);
        let input = format!(r#"{{"body":{{"meta":{meta}}}}}"#);
        let (result, why) = sdk::diagnosed(&provider, request, &[&input]).await;
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{path}");
        assert!(seen.borrow().is_empty(), "{path}");
        let why = why.unwrap();
        let refusal = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(
            (refusal.code(), refusal.class()),
            ("body-unsendable", Some(class)),
            "{path}"
        );
        let message = refusal.message().unwrap_or_default().to_owned();
        assert!(message.contains(said), "{path}: {message}");
    }
    // Under the 3.1 and 3.2 kinds a type that names no JSON type still makes the form
    // body unusable (OA31-079, OA32-020).
    for (kind, version) in [(KIND_31, "3.1.2"), (openbindings_openapi::KIND_32, "3.2.0")] {
        for member in [
            json!({"type": ["string", "nothing"]}),
            json!({"type": "file"}),
        ] {
            for media in ["multipart/form-data", "application/x-www-form-urlencoded"] {
                let mut api = document(version);
                api["paths"].as_object_mut().unwrap().insert(
                    "/listed".into(),
                    json!({"post": {
                        "requestBody": {"content": {media: {"schema": {
                            "type": "object", "properties": {"meta": member.clone()}
                        }}}},
                        "responses": {"204": {"description": "empty"}}
                    }}),
                );
                let src = source(kind, &api, None);
                assert_eq!(
                    send(
                        &src,
                        "/listed",
                        "post",
                        None,
                        r#"{"body":{"meta":{"n":1}}}"#
                    )
                    .await
                    .unwrap_err()
                    .code(),
                    "ERR_REFUSED",
                    "{version} {media} {member}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_part_the_value_types_is_refused_before_any_challenge_where_the_client_types_it_otherwise()
 {
    // OA31-078 and OA30-016 let a multipart member's value choose its part's media type when
    // no declaration does: no property schema, a `type` of several names, or one naming no
    // row of the default table. The client chooses from the declared types whenever they
    // agree, and from `additionalProperties` for a member `properties` does not name. Where
    // the two differ, a value its own declared types do not admit, the part cannot be sent
    // here, and it is refused before the credential is asked for; where they agree it is
    // sent.
    for (kind, version) in KINDS {
        let mut document = document(version);
        document["components"] =
            json!({"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}});
        let properties = if version.starts_with("3.0") {
            json!({"listed": {"type": "array"}, "any": {}})
        } else {
            json!({
                "several": {"type": ["string", "integer"]},
                "mixed": {"type": ["string", "object"]},
                "listed": {"type": "array"},
                "none": {"type": "null"},
                "any": {}
            })
        };
        let schema = json!({
            "type": "object",
            "properties": properties,
            "additionalProperties": {"type": "integer"}
        });
        let paths = document["paths"].as_object_mut().unwrap();
        paths.insert(
            "/secured".into(),
            json!({"post": {
                "security": [{"Token": []}],
                "requestBody": {"content": {"multipart/form-data": {"schema": schema}}},
                "responses": {"204": {"description": "empty"}}
            }}),
        );
        let src = source(kind, &document, None);
        let mut sendable = vec![
            r#"{"body":{"listed":["x",{"k":1}]}}"#,
            r#"{"body":{"extra":3}}"#,
            r#"{"body":{"extra":"x"}}"#,
        ];
        let mut refused = vec![
            r#"{"body":{"listed":"x"}}"#,
            r#"{"body":{"extra":{"k":1}}}"#,
        ];
        if version.starts_with("3.1") {
            // An array's items take the client's media from the property's `items`, which
            // `several` lacks, so its items go by their values in both.
            sendable.extend([
                r#"{"body":{"several":5}}"#,
                r#"{"body":{"several":"x"}}"#,
                r#"{"body":{"several":[{"k":1}]}}"#,
                r#"{"body":{"mixed":{"k":1}}}"#,
                r#"{"body":{"mixed":"x"}}"#,
            ]);
            refused.extend([
                r#"{"body":{"none":null}}"#,
                r#"{"body":{"several":{"k":1}}}"#,
                r#"{"body":{"none":"x"}}"#,
            ]);
        } else {
            sendable.push(r#"{"body":{"any":{"k":1}}}"#);
        }
        for input in sendable {
            assert_eq!(
                send(&src, "/secured", "post", None, input)
                    .await
                    .unwrap_err()
                    .code(),
                "CONTEXT_REQUIRED",
                "{version} {input}"
            );
        }
        for input in refused {
            assert_eq!(
                send(&src, "/secured", "post", None, input)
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
async fn a_part_is_refused_before_any_challenge_where_the_client_reads_another_schema_for_it() {
    // The client types an array member's parts by the property's `items`, whatever the
    // property's own `type`, where the kinds take the property's row for each item of a
    // property not typed `array` (OA31-078, OA31-080); and it selects no schema at all for a
    // member of a 3.1 body schema with `patternProperties`. A part whose media type it would
    // choose otherwise than the kinds is refused here, before the credential is asked for,
    // and one it chooses alike is sent.
    let mut document = document("3.1.2");
    document["components"] =
        json!({"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}});
    let paths = document["paths"].as_object_mut().unwrap();
    let secured = |schema: Value| {
        json!({"post": {
            "security": [{"Token": []}],
            "requestBody": {"content": {"multipart/form-data": {"schema": schema}}},
            "responses": {"204": {"description": "empty"}}
        }})
    };
    paths.insert(
        "/typed".into(),
        secured(json!({"type": "object", "properties": {
            "text": {"type": "string"},
            "meta": {"type": "object"},
            "raw": {"items": {"type": "string"}}
        }})),
    );
    paths.insert(
        "/patterned".into(),
        secured(json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "patternProperties": {"^x-": {"type": "string"}}
        })),
    );
    paths.insert(
        "/open".into(),
        json!({"post": {
            "requestBody": {"content": {"multipart/form-data": {"schema": {"type": "object", "properties": {
                "text": {"type": "string"}
            }}}}},
            "responses": {"204": {"description": "empty"}}
        }}),
    );
    let src = source(KIND_31, &document, None);
    for (path, input, code) in [
        (
            "/typed",
            r#"{"body":{"text":["a",1.50]}}"#,
            "CONTEXT_REQUIRED",
        ),
        (
            "/typed",
            r#"{"body":{"meta":[{"k":1}]}}"#,
            "CONTEXT_REQUIRED",
        ),
        ("/typed", r#"{"body":{"meta":["x"]}}"#, "ERR_REFUSED"),
        ("/typed", r#"{"body":{"raw":["AAE="]}}"#, "ERR_REFUSED"),
        ("/typed", r#"{"body":{"raw":"AAE="}}"#, "CONTEXT_REQUIRED"),
        ("/patterned", r#"{"body":{"text":"a"}}"#, "ERR_REFUSED"),
    ] {
        assert_eq!(
            send(&src, path, "post", None, input)
                .await
                .unwrap_err()
                .code(),
            code,
            "{path} {input}"
        );
    }
    // Each item of a `string` member is a text part, numbers as their canonical numerals.
    let wire = send(
        &src,
        "/open",
        "post",
        None,
        r#"{"body":{"text":["a",1.50]}}"#,
    )
    .await
    .unwrap();
    let boundary = wire
        .header("content-type")
        .unwrap()
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap()
        .to_owned();
    let part = |content: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"text\"\r\nContent-Type: text/plain\r\n\r\n{content}\r\n"
        )
    };
    assert_eq!(
        wire.body.as_deref(),
        Some(
            [part("a"), part("1.5"), format!("--{boundary}--\r\n")]
                .concat()
                .as_str()
        )
    );
}

#[tokio::test]
async fn a_form_urlencoded_member_declaring_content_encoding_is_its_own_text() {
    // OA31-085, as ruling R3-10 reads OA31-084: in form-urlencoded content a member or item
    // whose schema declares `contentEncoding` is sent as its own text, a schema without
    // `type` included, which would otherwise be Base64 octets (OA31-078).
    let mut document = document("3.1.2");
    document["paths"].as_object_mut().unwrap().insert(
        "/coded".into(),
        json!({"post": {
            "requestBody": {"content": {"application/x-www-form-urlencoded": {"schema": {
                "type": "object",
                "properties": {
                    "c": {"contentEncoding": "base64"},
                    "cs": {"type": "array", "items": {"contentEncoding": "base64"}},
                    "raw": {}
                }
            }}}},
            "responses": {"204": {"description": "empty"}}
        }}),
    );
    let src = source(KIND_31, &document, None);
    let wire = send(
        &src,
        "/coded",
        "post",
        None,
        r#"{"body":{"c":"AAE=","cs":["AAE=","AQ=="],"raw":"AAE="}}"#,
    )
    .await
    .unwrap();
    assert_eq!(
        wire.body.as_deref(),
        Some("c=AAE%3D&cs=AAE%3D&cs=AQ%3D%3D&raw=AAE%3D")
    );
}

#[tokio::test]
async fn an_openapi_30_byte_member_is_its_own_text_whatever_its_content_type() {
    // OA30-020: in form-urlencoded content a 3.0 `string` with `format: byte` is sent as its
    // own text under each concrete image type. A range needs a choice under OA31-078.
    let mut document = document("3.0.4");
    let paths = document["paths"].as_object_mut().unwrap();
    for (path, content_type) in [
        ("/one", "image/png"),
        ("/list", "image/png, image/jpeg"),
        ("/range", "image/*"),
    ] {
        paths.insert(
            path.into(),
            json!({"post": {
                "requestBody": {"content": {"application/x-www-form-urlencoded": {
                    "schema": {"type": "object", "properties": {
                        "icon": {"type": "string", "format": "byte"},
                        "logo": {"type": "string"}
                    }},
                    "encoding": {"icon": {"contentType": content_type}, "logo": {"contentType": content_type}}
                }}},
                "responses": {"204": {"description": "empty"}}
            }}),
        );
    }
    let src = source(KIND_30, &document, None);
    for path in ["/one", "/list"] {
        let wire = send(&src, path, "post", None, r#"{"body":{"icon":"AAE+/w=="}}"#)
            .await
            .unwrap();
        assert_eq!(
            wire.body.as_deref(),
            Some("icon=AAE%2B%2Fw%3D%3D"),
            "{path}"
        );
    }
    // Both concrete image types send the same Base64 text. A range needs a choice.
    let wire = send(&src, "/list", "post", None, r#"{"body":{"logo":"AAE="}}"#)
        .await
        .unwrap();
    assert_eq!(wire.body.as_deref(), Some("logo=AAE%3D"));
    for input in [r#"{"body":{"logo":"AAE="}}"#, r#"{"body":{"icon":"AAE="}}"#] {
        assert_eq!(
            send(&src, "/range", "post", None, input)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
    }
}

#[tokio::test]
async fn a_coded_form_urlencoded_member_is_its_own_text_whatever_its_content_type() {
    // Ruling R3-13: OA31-085 holds even beside a `contentType`, as OAS 3.1.2 section
    // 4.8.15.2.2's own example sends `icon` (`contentEncoding: base64url` beside
    // `image/png, image/jpeg`) as its Base64 text; and OA30-019 counts `format: byte`
    // whatever `type` the schema declares, so OA30-020 sends an untyped one as its own text
    // too. Such a member or item is never decoded. A range still needs a concrete choice.
    for (version, kind, member) in [
        (
            "3.1.2",
            KIND_31,
            json!({"type": "string", "contentEncoding": "base64url"}),
        ),
        ("3.1.2", KIND_31, json!({"contentEncoding": "base64"})),
        (
            "3.1.2",
            KIND_31,
            json!({"type": "integer", "contentEncoding": "base64"}),
        ),
        ("3.0.4", KIND_30, json!({"format": "byte"})),
        (
            "3.0.4",
            KIND_30,
            json!({"type": "integer", "format": "byte"}),
        ),
    ] {
        for content_type in [
            "image/png",
            "application/octet-stream",
            "image/png, image/jpeg",
            "image/*",
        ] {
            for (property, input, expected) in [
                (
                    member.clone(),
                    r#"{"body":{"icon":"AAE+/w=="}}"#,
                    "icon=AAE%2B%2Fw%3D%3D",
                ),
                // Q298's value, which is no canonical Base64 and so could not be decoded.
                (
                    member.clone(),
                    r#"{"body":{"icon":"AAE-_w=="}}"#,
                    "icon=AAE-_w%3D%3D",
                ),
                (
                    json!({"type": "array", "items": member.clone()}),
                    r#"{"body":{"icon":["AA==","AAE="]}}"#,
                    "icon=AA%3D%3D&icon=AAE%3D",
                ),
                (
                    json!({"items": member.clone()}),
                    r#"{"body":{"icon":["AA==","AAE="]}}"#,
                    "icon=AA%3D%3D&icon=AAE%3D",
                ),
            ] {
                let mut document = document(version);
                document["paths"].as_object_mut().unwrap().insert(
                    "/coded".into(),
                    json!({"post": {
                        "requestBody": {"content": {"application/x-www-form-urlencoded": {
                            "schema": {"type": "object", "properties": {"icon": property}},
                            "encoding": {"icon": {"contentType": content_type}}
                        }}},
                        "responses": {"204": {"description": "empty"}}
                    }}),
                );
                let src = source(kind, &document, None);
                let result = send(&src, "/coded", "post", None, input).await;
                if content_type == "image/*" {
                    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
                    continue;
                }
                let wire = result.unwrap();
                assert_eq!(
                    wire.body.as_deref(),
                    Some(expected),
                    "{version} {property} {content_type} {input}"
                );
            }
        }
    }
}

#[tokio::test]
async fn coded_items_of_an_array_value_are_their_own_text_whatever_the_property_type() {
    // OA31-085 and OA30-020 send such a member or item as its own text, and the item of a
    // member whose value is an array is its `items` (ruling R3-12), whatever the property's
    // `type`: so items declaring `contentEncoding` (3.1) or `format: byte` (3.0) under a
    // property with no `type` are their own text, never decoded, and in 3.0 even beside a
    // `contentType`, as for an `array`-typed property.
    for (version, kind, items, encoding) in [
        (
            "3.1.2",
            KIND_31,
            json!({"type": "string", "contentEncoding": "base64"}),
            json!({}),
        ),
        (
            "3.1.2",
            KIND_31,
            json!({"contentEncoding": "base64"}),
            json!({}),
        ),
        (
            "3.0.4",
            KIND_30,
            json!({"type": "string", "format": "byte"}),
            json!({"p": {"contentType": "application/octet-stream"}}),
        ),
    ] {
        for property in [
            json!({"items": items}),
            json!({"type": "array", "items": items}),
        ] {
            let mut document = document(version);
            document["paths"].as_object_mut().unwrap().insert(
                "/items".into(),
                json!({"post": {
                    "requestBody": {"content": {"application/x-www-form-urlencoded": {
                        "schema": {"type": "object", "properties": {"p": property}},
                        "encoding": encoding
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }}),
            );
            let src = source(kind, &document, None);
            let wire = send(
                &src,
                "/items",
                "post",
                None,
                r#"{"body":{"p":["AA==","AAE="]}}"#,
            )
            .await
            .unwrap();
            assert_eq!(
                wire.body.as_deref(),
                Some("p=AA%3D%3D&p=AAE%3D"),
                "{version} {property}"
            );
        }
    }
}

#[tokio::test]
async fn an_array_value_takes_its_coding_from_items_alone() {
    // OA31-084 and OA30-019 name the schema whose coding counts: the member's property
    // schema or, for a member whose value is an array, its `items`; JSON Schema applies
    // `contentEncoding` to a string, never to an array's items. So a property schema
    // declaring `contentEncoding` (3.1) or `format: byte` (3.0) codes no item of an array
    // value whose `items` declares none, whatever the property's `type` (Q299). Such items
    // take the media type OA31-078 or OA30-016 gives the member: beside an octet
    // `contentType`, or under the default for a coded `string` (octets) or, in 3.1, for a
    // schema without `type` (octets), they are the octets their Base64 encodes. A value that
    // is not an array keeps its own text (OA31-085, OA30-020).
    let octets = json!({"icon": {"contentType": "application/octet-stream"}});
    let none = json!({});
    for (version, kind, property, encoding, expected) in [
        // Q299.
        (
            "3.1.2",
            KIND_31,
            json!({"contentEncoding": "base64"}),
            &octets,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
        (
            "3.1.2",
            KIND_31,
            json!({"type": "string", "contentEncoding": "base64"}),
            &octets,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
        (
            "3.1.2",
            KIND_31,
            json!({"type": "array", "contentEncoding": "base64", "items": {"type": "string"}}),
            &octets,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
        (
            "3.1.2",
            KIND_31,
            json!({"contentEncoding": "base64"}),
            &none,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
        (
            "3.1.2",
            KIND_31,
            json!({"type": "string", "contentEncoding": "base64"}),
            &none,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
        // Under an `array` property the items' own schema gives them text.
        (
            "3.1.2",
            KIND_31,
            json!({"type": "array", "contentEncoding": "base64", "items": {"type": "string"}}),
            &none,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
        (
            "3.0.4",
            KIND_30,
            json!({"format": "byte"}),
            &octets,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
        (
            "3.0.4",
            KIND_30,
            json!({"type": "string", "format": "byte"}),
            &octets,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
        (
            "3.0.4",
            KIND_30,
            json!({"type": "array", "format": "byte", "items": {"type": "string"}}),
            &octets,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
        (
            "3.0.4",
            KIND_30,
            json!({"type": "string", "format": "byte"}),
            &none,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
        // A 3.0 schema without `type` follows the value: a string item is text.
        (
            "3.0.4",
            KIND_30,
            json!({"format": "byte"}),
            &none,
            "icon=AAE%2B%2Fw%3D%3D",
        ),
    ] {
        let mut document = document(version);
        document["paths"].as_object_mut().unwrap().insert(
            "/icons".into(),
            json!({"post": {
                "requestBody": {"content": {"application/x-www-form-urlencoded": {
                    "schema": {"type": "object", "properties": {"icon": property}},
                    "encoding": encoding
                }}},
                "responses": {"204": {"description": "empty"}}
            }}),
        );
        let src = source(kind, &document, None);
        let wire = send(
            &src,
            "/icons",
            "post",
            None,
            r#"{"body":{"icon":["AAE+/w=="]}}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            wire.body.as_deref(),
            Some(expected),
            "{version} {property} {encoding}"
        );
        // A value that is not an array is the member itself, which the property schema's own
        // coding makes its own text (the `array`-typed property is given only arrays here).
        if property["type"] != "array" {
            let wire = send(
                &src,
                "/icons",
                "post",
                None,
                r#"{"body":{"icon":"AAE+/w=="}}"#,
            )
            .await
            .unwrap();
            assert_eq!(
                wire.body.as_deref(),
                Some("icon=AAE%2B%2Fw%3D%3D"),
                "{version} {property} {encoding}"
            );
        }
    }

    // In multipart such a property codes no part of an array value either, so OA31-084 and
    // OA30-019 do not exclude its parts, in either branch: each is the octets its Base64
    // encodes, or in 3.0 under an untyped schema its text, as above.
    for (version, kind, property, encoding, binary) in [
        (
            "3.1.2",
            KIND_31,
            json!({"contentEncoding": "base64"}),
            json!({}),
            true,
        ),
        (
            "3.1.2",
            KIND_31,
            json!({"type": "string", "contentEncoding": "base64"}),
            json!({}),
            true,
        ),
        (
            "3.1.2",
            KIND_31,
            json!({"type": "array", "contentEncoding": "base64", "items": {"type": "string"}}),
            json!({"icon": {"contentType": "application/octet-stream"}}),
            true,
        ),
        (
            "3.0.4",
            KIND_30,
            json!({"type": "string", "format": "byte"}),
            json!({}),
            true,
        ),
        (
            "3.0.4",
            KIND_30,
            json!({"format": "byte"}),
            json!({}),
            false,
        ),
    ] {
        let mut document = document(version);
        document["paths"].as_object_mut().unwrap().insert(
            "/upload".into(),
            json!({"post": {
                "requestBody": {"content": {"multipart/form-data": {
                    "schema": {"type": "object", "properties": {"icon": property}},
                    "encoding": encoding
                }}},
                "responses": {"204": {"description": "empty"}}
            }}),
        );
        let src = source(kind, &document, None);
        let wire = send(
            &src,
            "/upload",
            "post",
            None,
            r#"{"body":{"icon":["aGk=","b2s="]}}"#,
        )
        .await
        .unwrap();
        let boundary = wire
            .header("content-type")
            .unwrap()
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap()
            .to_owned();
        let part = |content: &str| {
            if binary {
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"icon\"; filename=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\n{content}\r\n"
                )
            } else {
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"icon\"\r\nContent-Type: text/plain\r\n\r\n{content}\r\n"
                )
            }
        };
        let (first, second) = if binary {
            ("hi", "ok")
        } else {
            ("aGk=", "b2s=")
        };
        let expected = [part(first), part(second), format!("--{boundary}--\r\n")].concat();
        assert_eq!(
            wire.body.as_deref(),
            Some(expected.as_str()),
            "{version} {property}"
        );
        if property["type"] != "array" {
            let part = send(&src, "/upload", "post", None, r#"{"body":{"icon":"aGk="}}"#)
                .await
                .unwrap()
                .body
                .unwrap();
            assert!(
                part.contains("Content-Transfer-Encoding: base64\r\n\r\naGk=\r\n"),
                "{part}"
            );
        }
    }
    // A style-branch array value under such a property is its pairs, as any other.
    let mut document = document("3.1.2");
    document["paths"].as_object_mut().unwrap().insert(
        "/styled".into(),
        json!({"post": {
            "requestBody": {"content": {"multipart/form-data": {
                "schema": {"type": "object", "properties": {"icon": {"contentEncoding": "base64"}}},
                "encoding": {"icon": {"style": "form", "explode": true}}
            }}},
            "responses": {"204": {"description": "empty"}}
        }}),
    );
    let src = source(KIND_31, &document, None);
    let wire = send(
        &src,
        "/styled",
        "post",
        None,
        r#"{"body":{"icon":["aGk="]}}"#,
    )
    .await
    .unwrap();
    let boundary = wire
        .header("content-type")
        .unwrap()
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap()
        .to_owned();
    assert_eq!(
        wire.body.as_deref(),
        Some(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"icon\"\r\n\r\naGk=\r\n--{boundary}--\r\n"
            )
            .as_str()
        )
    );
}

#[tokio::test]
async fn a_form_array_member_is_one_field_per_item_under_its_media_type() {
    // OA31-080: an array member is one field per item, each with the media type OA31-078
    // gives it, a declared `contentType` included; a null item contributes nothing. An item
    // schema reached through `$ref` supplies the same type as an inline schema.
    // Text in an explicit charset holds only what that charset can (OA31-074).
    let form = |schema: Value, encoding: Value| {
        json!({"post": {
            "requestBody": {"content": {"application/x-www-form-urlencoded": {"schema": schema, "encoding": encoding}}},
            "responses": {"204": {"description": "empty"}}
        }})
    };
    let mut document = document("3.1.2");
    document["components"] = json!({"schemas": {"S": {"type": "string"}}});
    let paths = document["paths"].as_object_mut().unwrap();
    paths.insert(
        "/json-items".into(),
        form(json!({}), json!({"x": {"contentType": "application/json"}})),
    );
    paths.insert(
        "/object-items".into(),
        form(
            json!({"type": "object", "properties": {"x": {"type": "object"}}}),
            json!({}),
        ),
    );
    paths.insert(
        "/referenced-items".into(),
        form(
            json!({"type": "object", "properties": {"x": {"type": "array", "items": {"$ref": "#/components/schemas/S"}}}}),
            json!({}),
        ),
    );
    paths.insert(
        "/ascii".into(),
        form(
            json!({}),
            json!({"x": {"contentType": "text/plain; charset=us-ascii"}, "y": {"contentType": "text/plain; charset=utf-8"}}),
        ),
    );
    let src = source(KIND_31, &document, None);
    let sent = |path: &'static str, input: &'static str| {
        let src = &src;
        async move { send(src, path, "post", None, input).await }
    };
    let wire = sent("/json-items", r#"{"body":{"x":[1,null,{"b":2,"a":"é"}]}}"#)
        .await
        .unwrap();
    assert_eq!(
        wire.body.as_deref(),
        Some("x=1&x=%7B%22a%22%3A%22%C3%A9%22%2C%22b%22%3A2%7D")
    );
    // A property schema of type object makes each item JSON.
    let wire = sent("/object-items", r#"{"body":{"x":["s",true]}}"#)
        .await
        .unwrap();
    assert_eq!(wire.body.as_deref(), Some("x=%22s%22&x=true"));
    // The referenced string schema gives text, so the Base64-looking value stays text.
    let wire = sent("/referenced-items", r#"{"body":{"x":["QQ=="]}}"#)
        .await
        .unwrap();
    assert_eq!(wire.body.as_deref(), Some("x=QQ%3D%3D"));
    // US-ASCII text holds no "é"; UTF-8 text does.
    assert_eq!(
        sent("/ascii", r#"{"body":{"x":"é"}}"#)
            .await
            .unwrap_err()
            .code(),
        "ERR_REFUSED"
    );
    let wire = sent("/ascii", r#"{"body":{"x":"e","y":"é"}}"#)
        .await
        .unwrap();
    assert_eq!(wire.body.as_deref(), Some("x=e&y=%C3%A9"));
}

#[tokio::test]
async fn a_comma_inside_a_quoted_content_type_parameter_does_not_make_a_list() {
    // An Encoding `contentType` is a list only where a comma stands outside a quoted
    // parameter value: `text/plain; note="a,b"` is one media type, which a form member is
    // sent under in either form media type, the client reading it in a part as well. A list
    // of concrete text types writes the same URL-encoded field. A multipart part still
    // needs a choice of which media header to send.
    let one = r#"text/plain; note="a,b""#;
    let list = r#"text/plain; note="a,b", text/html"#;
    let mut document = document("3.1.2");
    let paths = document["paths"].as_object_mut().unwrap();
    for media in ["application/x-www-form-urlencoded", "multipart/form-data"] {
        for (name, content_type) in [("one", one), ("list", list)] {
            paths.insert(
                format!("/{name}/{}", media.split('/').next().unwrap()),
                json!({"post": {
                    "requestBody": {"content": {media: {
                        "schema": {"type": "object", "properties": {"p": {"type": "string"}, "w": {"type": "string"}}},
                        "encoding": {"p": {"contentType": content_type}}
                    }}},
                    "responses": {"204": {"description": "empty"}}
                }}),
            );
        }
    }
    let src = source(KIND_31, &document, None);
    let wire = send(
        &src,
        "/one/application",
        "post",
        None,
        r#"{"body":{"p":"x y"}}"#,
    )
    .await
    .unwrap();
    assert_eq!(wire.body.as_deref(), Some("p=x+y"));
    let wire = send(
        &src,
        "/one/multipart",
        "post",
        None,
        r#"{"body":{"p":"x y"}}"#,
    )
    .await
    .unwrap();
    let body = wire.body.unwrap();
    assert!(
        body.contains(&format!("Content-Type: {one}\r\n\r\nx y\r\n")),
        "{body}"
    );
    for path in ["/list/application", "/list/multipart"] {
        let result = send(&src, path, "post", None, r#"{"body":{"p":"x y"}}"#).await;
        if path == "/list/application" {
            assert_eq!(result.unwrap().body.as_deref(), Some("p=x+y"));
        } else {
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{path}");
        }
        assert!(
            send(&src, path, "post", None, r#"{"body":{"w":"z"}}"#)
                .await
                .is_ok(),
            "{path}"
        );
    }
}

#[tokio::test]
async fn empty_request_content_offers_only_a_bodyless_call_when_optional() {
    for (kind, version) in KINDS {
        let mut doc = document(version);
        doc["paths"] = json!({"/ping": {"post": {
            "operationId": "ping",
            "requestBody": {"content": {}},
            "responses": {"204": {"description": "empty"}}
        }}});
        for required in [false, true] {
            doc["paths"]["/ping"]["post"]["requestBody"]["required"] = json!(required);
            let src = source(kind, &doc, None);
            let result = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
            let binding = sdk::binding_for(&result, "/ping", "post");
            if required {
                assert!(binding.is_none(), "{version}");
                assert!(send(&src, "/ping", "post", None, "{}").await.is_err());
            } else {
                let result = sdk::result_json(&result);
                let binding = &result["additions"]["bindings"][binding.unwrap()]["data"];
                assert_eq!(binding["input"], json!({}));
                assert!(binding.get("media").is_none());
                for media in [None, Some("application/json")] {
                    let wire = send(&src, "/ping", "post", media, "{}").await.unwrap();
                    assert_eq!(wire.method, "POST");
                    assert!(wire.body.is_none());
                    assert!(wire.header("content-type").is_none());
                }
            }
            for media in [None, Some("application/json")] {
                assert!(
                    send(&src, "/ping", "post", media, r#"{"body":null}"#)
                        .await
                        .is_err()
                );
            }
        }
    }
}

#[tokio::test]
async fn fastapi_login_sends_text_and_upload_sends_file_octets() {
    let mut doc = document("3.1.0");
    for (path, media, properties) in [
        (
            "/login",
            "application/x-www-form-urlencoded",
            json!({"grant_type": {"anyOf":[{"type":"string","pattern":"^password$"},{"type":"null"}]}}),
        ),
        (
            "/photo",
            "multipart/form-data",
            json!({"file":{"type":"string","format":"binary"}, "caption":{"oneOf":[{"allOf":[{"$ref":"#/components/schemas/Text"}]},{"type":"null"}]}}),
        ),
    ] {
        doc["paths"][path] = json!({"post":{"requestBody":{"content":{media:{"schema":{"type":"object","properties":properties}}}},"responses":{"204":{"description":"empty"}}}});
    }
    let photo =
        &mut doc["paths"]["/photo"]["post"]["requestBody"]["content"]["multipart/form-data"];
    photo["schema"]["properties"]["caption"]["not"] = json!({"type":"number"});
    photo["schema"]["properties"]["tags"] = json!({"type":"array","items":{"type":"string"}});
    photo["encoding"] = json!({"tags":{"style":"form","explode":false}});
    doc["components"]["schemas"]["Text"] = json!({"type":"string"});
    let pulled = openbindings_openapi::OpenApi::default();
    let data = sdk::source_data(&doc, None);
    let result = sdk::result_json(&sdk::pulled(&pulled, KIND_31, &data).await);
    let grant = &result["additions"]["operations"]["post_login"]["input"]["properties"]["payload"]
        ["properties"]["grant_type"];
    assert_eq!(
        grant,
        &doc["paths"]["/login"]["post"]["requestBody"]["content"]["application/x-www-form-urlencoded"]
            ["schema"]["properties"]["grant_type"]
    );
    let src = source(KIND_31, &doc, None);
    for (input, expected) in [
        (
            r#"{"body":{"grant_type":"password"}}"#,
            "grant_type=password",
        ),
        (r#"{"body":{"grant_type":null}}"#, ""),
    ] {
        let wire = send(&src, "/login", "post", None, input).await.unwrap();
        assert_eq!(wire.body.as_deref(), Some(expected));
    }
    let wire = send(
        &src,
        "/photo",
        "post",
        None,
        r#"{"body":{"file":"Q0xBWQ==","caption":"clay","tags":["red","blue"]}}"#,
    )
    .await
    .unwrap();
    let boundary = wire
        .header("content-type")
        .unwrap()
        .split_once("boundary=")
        .unwrap()
        .1
        .to_owned();
    assert_eq!(
        wire.body.unwrap(),
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"caption\"\r\nContent-Type: text/plain\r\n\r\nclay\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\nCLAY\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"tags\"\r\n\r\nred,blue\r\n--{boundary}--\r\n"
        )
    );
}

#[tokio::test]
async fn a_form_style_refusal_gives_the_binding_entry_for_nested_arrays() {
    for (kind, version) in KINDS {
        for media in ["application/x-www-form-urlencoded", "multipart/form-data"] {
            if kind == KIND_30 && media == "multipart/form-data" {
                continue;
            }
            let api = json!({"openapi":version,"info":{"title":"Form","version":"1"},"servers":[{"url":"https://media.example.test"}],
                "paths":{"/cards":{"post":{"requestBody":{"content":{media:{
                    "schema":{"type":"object","properties":{"controls":{"type":"object","properties":{"categories":{"type":"array","items":{"type":"string"}}}}}},
                    "encoding":{"controls":{"style":"deepObject","explode":true}}
                }}},"responses":{"204":{"description":"ok"}}}}}});
            let src = source(kind, &api, None);
            let request = sdk::request(
                kind,
                &src.data,
                &json!({"path":"/cards","method":"post"}),
                None,
            );
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let (result, why) = sdk::diagnosed(
                &provider,
                request,
                &[r#"{"body":{"controls":{"categories":["x"]}}}"#],
            )
            .await;
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
            let message = why.unwrap().to_string();
            assert!(
                message.contains(r#""arrayFormat": {"body":{"controls":"brackets"}}"#),
                "{message}"
            );
            assert!(seen.borrow().is_empty());
            let binding = json!({"path":"/cards", "method":"post", "arrayFormat":{"body":{"controls":"brackets"}}});
            let (result, _) = sdk::diagnosed(
                &provider,
                sdk::request(kind, &src.data, &binding, None),
                &[r#"{"body":{"controls":{"categories":["x"]}}}"#],
            )
            .await;
            result.unwrap();
            assert_eq!(seen.borrow().len(), 1);
            assert!(
                seen.borrow()[0]
                    .body
                    .as_deref()
                    .unwrap()
                    .contains("categories")
            );
        }
    }
}

#[tokio::test]
async fn a_json_request_past_a_host_bound_reports_the_limit_class() {
    let mut options = openbindings_openapi::Options::default();
    options.limits.depth = 24;
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(host(Seen::default()));
    let request = sdk::request(
        KIND_31,
        &sdk::source_data(&document("3.1.2"), None),
        &json!({"path":"/json","method":"post"}),
        None,
    );
    let input = format!(r#"{{"body":{}0{}}}"#, "[".repeat(32), "]".repeat(32));
    let (result, why) = sdk::diagnosed(&provider, request, &[&input]).await;
    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
    let why = why.unwrap();
    let why = sdk::openapi(&why);
    assert_eq!(why.refusal().unwrap().code(), "body-unsendable");
    assert_eq!(why.limit(), Some("limits.depth"));
    assert_eq!(
        why.class(),
        Some(openbindings_openapi::RefusalClass::NotSupported)
    );
}

#[tokio::test]
async fn form_schema_diagnostics_keep_only_classes_the_client_identifies() {
    use openbindings_openapi::RefusalClass::{NotSupported, Unusable};
    for (kind, version) in KINDS {
        for (schema, class) in [
            (json!({"$ref":"https://missing.test/schema"}), None),
            (
                json!({"$ref":"#/components/schemas/Absent"}),
                Some(Unusable),
            ),
            (
                json!({"$dynamicRef":"#/components/schemas/Other"}),
                Some(NotSupported),
            ),
        ] {
            if kind == KIND_30 && schema.get("$dynamicRef").is_some() {
                continue;
            }
            let mut api = document(version);
            api["paths"]["/json"]["post"]["requestBody"]["content"] = json!({
                "multipart/form-data":{"schema":{"type":"object","properties":{"n":schema}}}
            });
            let provider = OpenApi::default().with_transport(host(Seen::default()));
            let request = sdk::request(
                kind,
                &sdk::source_data(&api, None),
                &json!({"path":"/json","method":"post"}),
                None,
            );
            let (result, why) =
                sdk::diagnosed(&provider, request, &[r#"{"body":{"n":"v"}}"#]).await;
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
            let why = why.unwrap();
            let refusal = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(
                (refusal.code(), refusal.class()),
                ("body-unsendable", class),
                "{why}"
            );
        }
    }
}

#[tokio::test]
async fn misplaced_form_schema_dialect_is_a_document_defect() {
    let mut api = document("3.1.2");
    api["paths"]["/json"]["post"]["requestBody"]["required"] = json!(true);
    api["paths"]["/json"]["post"]["requestBody"]["content"] = json!({
        "multipart/form-data":{"schema":{"type":"object","properties":{
            "n":{"type":"string","$schema":"https://json-schema.org/draft/2020-12/schema"}
        }}}
    });
    let provider = OpenApi::default().with_transport(host(Seen::default()));
    let data = sdk::source_data(&api, None);
    let pull = sdk::pulled(&provider, KIND_31, &data).await;
    assert!(pull.report().exhaustive());
    let report = sdk::result_json(&pull);
    let entry = report["report"]["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["details"]["target"] == "/paths/~1json/post")
        .unwrap();
    assert_eq!(entry["status"], "excluded", "{entry}");
    assert_eq!(entry["rule"], "OA31-079", "{entry}");
    let request = sdk::request(
        KIND_31,
        &data,
        &json!({"path":"/json","method":"post"}),
        None,
    );
    let (result, why) = sdk::diagnosed(&provider, request, &[r#"{"body":{"n":"v"}}"#]).await;
    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
    let why = why.unwrap();
    let refusal = sdk::openapi(&why).refusal().unwrap();
    assert_eq!(
        refusal.class(),
        Some(openbindings_openapi::RefusalClass::Unusable)
    );
    let message = refusal.message().unwrap();
    assert!(
        message.contains("misplaced dialect declaration"),
        "{message}"
    );
    assert!(
        message.contains("/properties/n/$schema") && message.contains("OA31-079"),
        "{message}"
    );
}

/// The decision follows the declared value, before receiving an input. In particular
/// a null, an empty string and an absent body must not select the same wire request.
#[tokio::test]
async fn a_wildcard_string_body_needs_an_author_choice_only_when_sent() {
    use openbindings_openapi::{KIND_20, KIND_32};
    for (kind, version) in [(KIND_20, "2.0"), KINDS[0], KINDS[1], (KIND_32, "3.2.0")] {
        let mut shapes = vec![
            json!({"type":"string"}),
            json!({"type":"string","format":"binary"}),
            json!({"allOf":[{"type":"string"}]}),
        ];
        if matches!(kind, KIND_31 | KIND_32) {
            shapes.push(json!({"type":["string","null"]}));
        }
        for shape in shapes {
            for reference in [false, true] {
                let schema = if !reference {
                    shape.clone()
                } else if kind == KIND_20 {
                    json!({"$ref":"#/definitions/Text"})
                } else {
                    json!({"$ref":"#/components/schemas/Text"})
                };
                let api = if kind == KIND_20 {
                    json!({
                        "swagger":"2.0","info":{"title":"Send","version":"1"},
                        "host":"media.example.test","schemes":["https"],
                        "definitions":{"Text":shape},
                        "consumes":["*/*"],
                        "paths":{"/send":{"post":{
                            "parameters":[{"name":"body","in":"body","schema":schema}],
                            "responses":{"204":{"description":"empty"}}
                        }}}
                    })
                } else {
                    json!({
                        "openapi":version,"info":{"title":"Send","version":"1"},
                        "servers":[{"url":"https://media.example.test"}],
                        "components":{"schemas":{"Text":shape}},
                        "paths":{"/send":{"post":{
                            "requestBody":{"content":{"*/*":{"schema":schema}}},
                            "responses":{"204":{"description":"empty"}}
                        }}}
                    })
                };
                let src = source(kind, &api, None);
                let case = format!("{version} {shape} reference={reference}");
                let absent = send(&src, "/send", "post", None, "{}").await.unwrap();
                assert_eq!(absent.header("content-type"), None, "{case}");
                assert!(absent.body.is_none(), "{case}");
                for value in [r#""""#, "null"] {
                    let supplied = format!(r#"{{"body":{value}}}"#);
                    let refusal = send(&src, "/send", "post", None, &supplied).await;
                    assert!(refusal.is_err(), "sent without election: {case} {value}");
                    let wire = send(&src, "/send", "post", Some("application/json"), &supplied)
                        .await
                        .unwrap();
                    assert_eq!(
                        wire.header("content-type"),
                        Some("application/json"),
                        "{case}"
                    );
                    assert_eq!(wire.body.as_deref(), Some(value), "{case}");
                }
                if kind != KIND_20 {
                    let text = send(
                        &src,
                        "/send",
                        "post",
                        Some("text/plain"),
                        r#"{"body":"message"}"#,
                    )
                    .await
                    .unwrap();
                    assert_eq!(text.header("content-type"), Some("text/plain"), "{case}");
                    assert_eq!(text.body.as_deref(), Some("message"), "{case}");
                }
            }
        }
    }
}

#[tokio::test]
async fn application_range_cannot_mean_plain_text_but_can_mean_raw_octets() {
    for (kind, version) in [KINDS[0], KINDS[1], (openbindings_openapi::KIND_32, "3.2.0")] {
        let mut api = document(version);
        let schema = &mut api["paths"]["/application"]["post"]["requestBody"]["content"]["application/*"]
            ["schema"];
        *schema = json!({"type":"string"});
        let src = source(kind, &api, None);
        let input = r#"{"body":"YQ=="}"#;
        let wire = send(&src, "/application", "post", None, input)
            .await
            .unwrap();
        assert_eq!(wire.body.as_deref(), Some(r#""YQ==""#));
        api["paths"]["/application"]["post"]["requestBody"]["content"]["application/*"]["schema"]
            ["format"] = json!("binary");
        let src = source(kind, &api, None);
        assert!(
            send(&src, "/application", "post", None, input)
                .await
                .is_err()
        );
        let wire = send(
            &src,
            "/application",
            "post",
            Some("application/octet-stream"),
            input,
        )
        .await
        .unwrap();
        assert_eq!(wire.body.as_deref(), Some("a"));
    }
}

#[tokio::test]
async fn wildcard_ambiguity_uses_the_applicable_key_and_its_body_schema() {
    use openbindings_openapi::KIND_32;
    for (kind, version) in [KINDS[0], KINDS[1], (KIND_32, "3.2.0")] {
        let mut api = document(version);
        for other in ["bad", "application/x-ndjson"] {
            if other != "bad" && kind != KIND_32 {
                continue;
            }
            let mut cases = vec![
                (json!({"allOf":[{"type":"string"}]}), true),
                (
                    json!({"type":"object","properties":{"foo":{"type":"string"}}}),
                    false,
                ),
                (json!({"type":"object","format":"binary"}), false),
            ];
            if kind != KIND_30 {
                cases.extend([
                    (json!({"contentMediaType":"image/png"}), true),
                    (
                        json!({"contentMediaType":"image/png","contentEncoding":"base64"}),
                        false,
                    ),
                    (json!({"contentMediaType":"application/json"}), false),
                    (
                        json!({"allOf":[{"type":["object","string"]},{"type":"object"}]}),
                        false,
                    ),
                ]);
            }
            for (shape, hold) in cases {
                api["paths"]["/any"]["post"]["requestBody"]["content"] = json!({
                    other: {"schema":{"type":"object"}},
                    "*/*":{"schema":shape}
                });
                // A sequence key this implementation cannot write is still a second key.
                let hold = hold || other != "bad";
                let src = source(kind, &api, None);
                let call = send(&src, "/any", "post", None, r#"{"body":{}}"#).await;
                assert_eq!(call.is_err(), hold, "{version} {other} {shape}: {call:?}");
                let wire = send(
                    &src,
                    "/any",
                    "post",
                    Some("application/json"),
                    r#"{"body":{}}"#,
                )
                .await
                .unwrap();
                assert_eq!(wire.header("content-type"), Some("application/json"));
            }
        }
    }
}

/// OAS 3.2 gives `deepObject` a row for an object alone, so a primitive or an array cannot be
/// sent, in a parameter, a form or a whole query (OA32-031). 3.1 leaves it undefined and
/// OA31-059 sends a primitive as `name=value`.
#[tokio::test]
async fn openapi32_deep_object_takes_only_an_object() {
    use openbindings_openapi::KIND_32;
    let deep = json!({"q":{"style":"deepObject","explode":true}});
    let open = json!({"type":["integer","string","object"]});
    let form = json!({"application/x-www-form-urlencoded":{"schema":{"type":"object",
        "properties":{"q":open}},"encoding":deep}});
    let api = |version: &str| {
        let mut api = json!({"openapi":version,"info":{"title":"Deep","version":"1"},
            "servers":[{"url":"https://media.example.test"}],"paths":{
                "/query":{"post":{"parameters":[{"name":"q","in":"query","style":"deepObject",
                    "explode":true,"schema":open}],"responses":{"204":{"description":"empty"}}}},
                "/form":{"post":{"requestBody":{"content":form},"responses":{"204":{"description":"empty"}}}}
        }});
        if version.starts_with("3.2") {
            api["paths"]["/whole"] = json!({"post":{"parameters":[
                {"name":"all","in":"querystring","content":form}],"responses":{"204":{"description":"empty"}}}});
        }
        api
    };
    let held = source(KIND_32, &api("3.2.1"), None);
    let inputs = |value: &str| {
        [
            ("/query", format!(r#"{{"query":{{"q":{value}}}}}"#)),
            ("/form", format!(r#"{{"body":{{"q":{value}}}}}"#)),
            (
                "/whole",
                format!(r#"{{"querystring":{{"all":{{"q":{value}}}}}}}"#),
            ),
        ]
    };
    for value in ["1", r#""a""#, "false", "[1]", r#"[{"a":1},2]"#] {
        for (path, input) in inputs(value) {
            let provider = OpenApi::default().with_transport(host(Seen::default()));
            let data = json!({"path":path,"method":"post"});
            let request = sdk::request(KIND_32, &held.data, &data, None);
            let (_, why) = sdk::diagnosed(&provider, request, &[&input]).await;
            let why = why.unwrap().to_string();
            assert!(why.contains("OA32-031"), "{path} {value}: {why}");
        }
    }
    for (path, input) in inputs(r#"{"a":"1"}"#) {
        let provider = OpenApi::default().with_transport(host(Seen::default()));
        let data = json!({"path":path,"method":"post"});
        let request = sdk::request(KIND_32, &held.data, &data, None);
        let (_, why) = sdk::diagnosed(&provider, request, &[&input]).await;
        assert!(why.is_none(), "{path}: {}", why.unwrap());
        let wire = send(&held, path, "post", None, &input).await.unwrap();
        let sent = format!("{} {}", wire.target, wire.body.unwrap_or_default());
        assert!(sent.contains("q%5Ba%5D=1"), "{path} {sent}");
    }
    // Undefined values are left out before the value's type is read (OA32-030).
    for value in ["null", "[]", "{}"] {
        for (path, input) in inputs(value) {
            send(&held, path, "post", None, &input).await.unwrap();
        }
    }
    let earlier = source(KIND_31, &api("3.1.2"), None);
    let [query, form, _] = inputs("1");
    let wire = send(&earlier, query.0, "post", None, &query.1)
        .await
        .unwrap();
    assert_eq!(wire.target, "https://media.example.test/query?q=1");
    let wire = send(&earlier, form.0, "post", None, &form.1).await.unwrap();
    assert_eq!(wire.body.as_deref(), Some("q=1"));
}

#[tokio::test]
async fn equal_item_schemas_leave_two_json_keys_one_representation() {
    // OA32-021: the keys agree when their `itemSchema` values are equal JSON or all absent.
    for (other, sent) in [
        (json!({"itemSchema": {"type": "number"}}), true),
        (json!({"itemSchema": {"type": "string"}}), false),
        (json!({}), false),
    ] {
        let mut api = document("3.2.0");
        api["paths"] = json!({"/x": {"patch": {
            "requestBody": {"content": {
                "application/json": {"itemSchema": {"type": "number"}},
                "text/json": other
            }},
            "responses": {"204": {"description": "empty"}}
        }}});
        let src = source(KIND_32, &api, None);
        let result = send(&src, "/x", "patch", None, r#"{"body":1}"#).await;
        assert_eq!(result.is_ok(), sent, "{other}: {result:?}");
    }
}

#[tokio::test]
async fn fields_for_items_leave_a_form_described_as_an_object() {
    // OA32-042: an object ignores them. A form given as an array is not sent here.
    for fields in [
        json!({"prefixEncoding": [{"contentType": "application/json"}]}),
        json!({"itemEncoding": {"contentType": "application/json"}}),
        json!({"itemSchema": {"type": "object"}}),
    ] {
        for (schema, sent) in [
            (Some(json!({"type": "object"})), true),
            (Some(json!({"properties": {"a": {"type": "string"}}})), true),
            (Some(json!({"type": "array"})), false),
            (Some(json!({"type": ["object", "array"]})), false),
            (None, false),
        ] {
            let mut media = fields.clone();
            if let Some(schema) = &schema {
                media["schema"] = schema.clone();
            }
            let mut api = document("3.2.0");
            api["paths"] = json!({"/x": {"post": {
                "requestBody": {"content": {"multipart/form-data": media}},
                "responses": {"204": {"description": "empty"}}
            }}});
            let src = source(KIND_32, &api, None);
            let result = send(&src, "/x", "post", None, r#"{"body":{"a":"b"}}"#).await;
            assert_eq!(result.is_ok(), sent, "{fields} {schema:?}: {result:?}");
            if !sent {
                // OA32-042 admits such a form, so only this implementation stands in the way.
                let provider = OpenApi::default().with_transport(host(Seen::default()));
                let data = json!({"path": "/x", "method": "post"});
                let request = sdk::request(KIND_32, &src.data, &data, None);
                let (_, why) = sdk::diagnosed(&provider, request, &[r#"{"body":{"a":"b"}}"#]).await;
                let why = why.unwrap();
                let refusal = sdk::openapi(&why).refusal().unwrap();
                assert_eq!(
                    refusal.class(),
                    Some(openbindings_openapi::RefusalClass::NotSupported)
                );
                assert_eq!(refusal.remedy().kind(), "implementation");
                let why = why.to_string();
                assert!(why.contains("whose parts may be a list"), "{why}");
            }
            if let Ok(wire) = result {
                let body = wire.body.unwrap();
                assert!(
                    body.contains("Content-Type: text/plain\r\n\r\nb\r\n"),
                    "{body}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_sequence_body_is_admitted_and_not_sent_here() {
    // OA32-041 admits these in a request, so only this implementation stands in the way.
    for media in [
        "application/jsonl",
        "application/x-ndjson",
        "application/json-seq",
        "text/event-stream",
    ] {
        let mut api = document("3.2.0");
        api["paths"] = json!({"/x": {"post": {
            "operationId": "add",
            "requestBody": {"required": true, "content": {media: {"itemSchema": {}}}},
            "responses": {"204": {"description": "empty"}}
        }}});
        let src = source(KIND_32, &api, None);
        let provider = OpenApi::default().with_transport(host(Seen::default()));
        let data = json!({"path": "/x", "method": "post"});
        let request = sdk::request(KIND_32, &src.data, &data, None);
        let (_, why) = sdk::diagnosed(&provider, request, &[r#"{"body":[1]}"#]).await;
        let why = why.unwrap();
        let refusal = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(
            refusal.class(),
            Some(openbindings_openapi::RefusalClass::NotSupported)
        );
        assert_eq!(refusal.remedy().kind(), "implementation");
        let said = format!(
            "This implementation does not send {media:?}, whose content is a sequence of items (OA32-041)."
        );
        assert!(why.to_string().starts_with(&said), "{why}");
        let report = sdk::result_json(&sdk::pulled(&provider, KIND_32, &src.data).await);
        let row = &report["report"]["omitted"][0];
        assert_eq!(row["status"], "implementation-unsupported", "{report}");
        assert_eq!(
            row["reasonCode"],
            "openbindings.openapi.request-media-unimplemented"
        );
        assert!(row["message"].as_str().unwrap().starts_with(&said), "{row}");
    }
}

/// In OpenAPI 3.2 the types of `anyOf` and `oneOf` entries are one constraint beside the field's own
/// `type` (OA32-020). An entry that has no type in common with it is no reason to refuse a field that
/// another entry admits.
#[tokio::test]
async fn a_form_field_is_sent_when_one_combination_of_its_types_is_left() {
    let entries = json!([{"type": "string"}, {"type": "null"}]);
    let form = "application/x-www-form-urlencoded";
    let fields = [
        ("any", json!({"type": "string", "anyOf": entries})),
        ("one", json!({"type": "string", "oneOf": entries})),
        (
            "none",
            json!({"type": "integer", "anyOf": [{"type": "string"}, {"type": "null"}]}),
        ),
    ];
    for media in [form, "multipart/form-data"] {
        for (name, schema) in &fields {
            let case = format!("{media} {name}");
            let body = json!({"type": "object", "properties": {"color": schema}});
            let api = json!({"openapi": "3.2.0", "info": {"title": "Fields", "version": "1"},
                "servers": [{"url": "https://media.example.test"}],
                "paths": {"/things": {"post": {"operationId": "send",
                    "requestBody": {"content": {(media): {"schema": body}}},
                    "responses": {"204": {"description": "empty"}}}}}});
            let src = source(KIND_32, &api, None);
            let pulled = sdk::pull_new(&OpenApi::default(), KIND_32, &src.data).await;
            let pulled = pulled.ok().unwrap();
            let offered = sdk::added_operations(&pulled.result)["send"].to_string();
            let possible = *name != "none";
            assert_eq!(offered.contains("color"), possible, "{case}: {offered}");
            let report = sdk::result_json(&pulled.result).to_string();
            let said = "admits no JSON type (OA32-020)";
            assert_eq!(report.contains(said), !possible, "{case}: {report}");

            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let binding = json!({"path": "/things", "method": "post"});
            let request = sdk::request(KIND_32, &src.data, &binding, None);
            let input = r#"{"body": {"color": "red"}}"#;
            let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
            if !possible {
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{case}");
                let why = why.unwrap().to_string();
                assert!(why.contains("(OA32-020)"), "{case}: {why}");
                assert!(seen.borrow().is_empty(), "{case}");
                continue;
            }
            assert!(result.is_ok(), "{case}: {why:?}");
            let seen = seen.borrow();
            assert_eq!(seen.len(), 1, "{case}");
            let sent = seen[0].body.as_deref().unwrap();
            if media == form {
                assert_eq!(sent, "color=red", "{case}");
            } else {
                let part = "name=\"color\"\r\nContent-Type: text/plain\r\n\r\nred\r\n";
                assert!(sent.contains(part), "{case}: {sent:?}");
            }
        }
    }
}

/// A style writes a form field without reading its types (OA32-020), so one that several
/// `patternProperties` entries declare goes out also where their types have none in common.
#[tokio::test]
async fn a_styled_form_field_declared_by_patterns_is_sent_whatever_its_types() {
    let patterns = json!({"^a": {"type": "string"}, "a$": {"type": "number"}});
    for (entry, sendable) in [(json!({}), false), (json!({"style": "form"}), true)] {
        for (media, written) in [
            ("application/x-www-form-urlencoded", "a=red"),
            ("multipart/form-data", "name=\"a\"\r\n\r\nred\r\n"),
        ] {
            let case = format!("{media} {entry}");
            let body = json!({"type": "object", "patternProperties": patterns});
            let content = json!({"schema": body, "encoding": {"a": entry}});
            let api = json!({"openapi": "3.2.0", "info": {"title": "Fields", "version": "1"},
                "servers": [{"url": "https://media.example.test"}],
                "paths": {"/things": {"post": {"requestBody": {"content": {(media): content}},
                    "responses": {"204": {"description": "empty"}}}}}});
            let src = source(KIND_32, &api, None);
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let binding = json!({"path": "/things", "method": "post"});
            let request = sdk::request(KIND_32, &src.data, &binding, None);
            let (result, why) =
                sdk::diagnosed(&provider, request, &[r#"{"body": {"a": "red"}}"#]).await;
            assert_eq!(result.is_ok(), sendable, "{case}: {why:?}");
            let seen = seen.borrow();
            assert_eq!(seen.len(), usize::from(sendable), "{case}");
            if let Some(sent) = seen.first() {
                let sent = sent.body.as_deref().unwrap();
                assert!(sent.contains(written), "{case}: {sent:?}");
            }
        }
    }
}

/// A schema's `$id` can be the address of its document (OA32-010). The description is read, a
/// pull offers the operations, and each call goes out. The schema of the form is the document's own.
#[tokio::test]
async fn a_schema_id_that_is_the_address_of_its_document_stops_nothing() {
    let me = "https://docs.example.test/api.json";
    for (kind, version, itself, location) in [
        (KIND_32, "3.2.0", true, None),
        (KIND_32, "3.2.0", false, Some(me)),
        (KIND_31, "3.1.2", false, Some(me)),
    ] {
        let case = format!("{version} {location:?}");
        let body = |name: &str| json!({"schema": {"$ref": format!("#/components/schemas/{name}")}});
        let done = json!({"204": {"description": "empty"}});
        let mut api = json!({"openapi": version, "info": {"title": "Same", "version": "1"},
            "servers": [{"url": "https://media.example.test"}],
            "components": {"schemas": {
                "Thing": {"$id": me, "type": "object", "properties": {"a": {"type": "string"}}},
                "Plain": {"type": "object", "properties": {"b": {"type": "string"}}}}},
            "paths": {
                "/none": {"get": {"operationId": "none", "responses": done}},
                "/plain": {"post": {"operationId": "plain", "responses": done,
                    "requestBody": {"content": {"application/x-www-form-urlencoded": body("Plain")}}}},
                "/thing": {"post": {"operationId": "thing", "responses": done,
                    "requestBody": {"content": {"application/x-www-form-urlencoded": body("Thing")}}}}}});
        if itself {
            api["$self"] = me.into();
        }
        let src = source(kind, &api, location);
        let pulled = sdk::pull_new(&OpenApi::default(), kind, &src.data).await;
        let pulled = pulled.ok().unwrap();
        let offered = sdk::added_operations(&pulled.result);
        for name in ["none", "plain", "thing"] {
            assert!(offered.get(name).is_some(), "{case} {name}: {offered:?}");
        }
        for (path, method, input, sent) in [
            ("/none", "get", "{}", None),
            ("/plain", "post", r#"{"body": {"b": "v"}}"#, Some("b=v")),
            ("/thing", "post", r#"{"body": {"a": "v"}}"#, Some("a=v")),
        ] {
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let binding = json!({"path": path, "method": method});
            let request = sdk::request(kind, &src.data, &binding, None);
            let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
            assert!(result.is_ok(), "{case} {path}: {why:?}");
            assert_eq!(seen.borrow().len(), 1, "{case} {path}");
            assert_eq!(seen.borrow()[0].body.as_deref(), sent, "{case} {path}");
        }
    }
}

/// Only the entries of `anyOf` that admit an array state its items (OA32-020), so an entry for
/// null beside them leaves the items as the field declares them.
#[tokio::test]
async fn a_list_that_can_also_be_null_sends_its_items() {
    let list = json!({"type": "array", "items": {"type": "string"}});
    let mut field = list.clone();
    field["anyOf"] = json!([list, {"type": "null"}]);
    for (media, written) in [
        ("application/x-www-form-urlencoded", "f=v"),
        (
            "multipart/form-data",
            "name=\"f\"\r\nContent-Type: text/plain\r\n\r\nv\r\n",
        ),
    ] {
        let schema = json!({"type": "object", "properties": {"f": field}});
        let api = json!({"openapi": "3.2.0", "info": {"title": "Fields", "version": "1"},
            "servers": [{"url": "https://media.example.test"}],
            "paths": {"/things": {"post": {"operationId": "send",
                "requestBody": {"content": {(media): {"schema": schema}}},
                "responses": {"204": {"description": "empty"}}}}}});
        let src = source(KIND_32, &api, None);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let binding = json!({"path": "/things", "method": "post"});
        let request = sdk::request(KIND_32, &src.data, &binding, None);
        let (result, why) =
            sdk::diagnosed(&provider, request, &[r#"{"body": {"f": ["v"]}}"#]).await;
        assert!(result.is_ok(), "{media}: {why:?}");
        let sent = seen.borrow()[0].body.clone().unwrap();
        assert!(sent.contains(written), "{media}: {sent:?}");
    }
}

/// The items of an array are those of the `anyOf` entries that admit an array (OA32-020), and
/// `items` beside another type says nothing of them.
#[tokio::test]
async fn items_beside_another_type_say_nothing_of_an_array() {
    let list = json!({"type": "array", "items": {"type": "string"}});
    let other = json!({"type": "object"});
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        for (entry, sendable) in [
            (json!({"type": "string", "items": other}), true),
            (
                json!({"type": "array", "allOf": [{"type": "string"}], "items": other}),
                true,
            ),
            (
                json!({"type": "string", "items": {"contentEncoding": "base64"}}),
                true,
            ),
            (json!({"type": "array", "items": other}), false),
        ] {
            for (media, written) in [
                ("application/x-www-form-urlencoded", "f=YWI%3D"),
                (
                    "multipart/form-data",
                    "name=\"f\"\r\nContent-Type: text/plain\r\n\r\nYWI=\r\n",
                ),
            ] {
                let case = format!("{version} {media} {entry}");
                let schema =
                    json!({"type": "object", "properties": {"f": {"anyOf": [entry, list]}}});
                let api = json!({"openapi": version, "info": {"title": "Fields", "version": "1"},
                    "servers": [{"url": "https://media.example.test"}],
                    "paths": {"/things": {"post": {"operationId": "send",
                        "requestBody": {"content": {(media): {"schema": schema}}},
                        "responses": {"204": {"description": "empty"}}}}}});
                let src = source(kind, &api, None);
                let seen = Seen::default();
                let provider = OpenApi::default().with_transport(host(seen.clone()));
                let binding = json!({"path": "/things", "method": "post"});
                let request = sdk::request(kind, &src.data, &binding, None);
                let input = r#"{"body": {"f": ["YWI="]}}"#;
                let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
                assert_eq!(result.is_ok(), sendable, "{case}: {why:?}");
                let sent = seen.borrow().first().and_then(|sent| sent.body.clone());
                assert_eq!(sent.is_some(), sendable, "{case}");
                assert!(sent.is_none_or(|sent| sent.contains(written)), "{case}");
            }
        }
    }
}
