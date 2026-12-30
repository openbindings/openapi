//! An author chose the representations and status codes before the adapter existed.
mod support;
use http::{
    Method, Request, StatusCode,
    header::{ACCEPT, CONTENT_TYPE},
};
use openbindings::{JsonLimits, JsonValue};
use openbindings_openapi::{KIND_31, KIND_32};
use openbindings_openapi_exposure::{Edition, Mounts, Place, Representation};
use serde_json::{Value, json};
use support::*;

const EDITIONS: [(&str, &str); 2] = [("3.1.2", KIND_31), ("3.2.1", KIND_32)];
const TEXT: &str = "text/plain; charset=utf-8";
const BYTES: &str = "application/octet-stream";

fn authored(version: &str, kind: &str, request: &str, response: &str) -> Value {
    let string = json!({"type":"string","maxLength":64});
    let schema = |media: &str| {
        if media == TEXT {
            string.clone()
        } else {
            json!({"type":"string","contentEncoding":"base64"})
        }
    };
    let content = |media: &str| {
        if media == TEXT {
            json!({(media):{"schema":string}})
        } else {
            json!({(media):{}})
        }
    };
    let source = json!({"openapi":version,"info":{"title":"Transfer","version":"1"},
        "paths":{"/store":{"post":{
            "requestBody":{"content":content(request)},
            "responses":{
                "201":{"description":"Stored","content":content(response)},
                "202":{"description":"Pending"}
            }
        }}}
    });
    json!({"openbindings":"0.2.0",
        "operations":{"save":{"input":schema(request),"output":schema(response)}},
        "sources":{"public":{"kind":kind,"data":{"document":source}}},
        "bindings":{"picked":{"operation":"save","source":"public",
            "data":{"path":"/store","method":"post","input":r#"{"body": $}"#}}}
    })
}

#[test]
fn one_declared_representation_in_each_direction_determines_the_bytes() {
    for (version, kind) in EDITIONS {
        for (request, response, incoming, outgoing) in [
            (TEXT, BYTES, "AP8=".as_bytes(), b"\0\xff".as_slice()),
            (BYTES, TEXT, b"\0\xff".as_slice(), "AP8=".as_bytes()),
        ] {
            let raw = authored(version, kind, request, response);
            let doc = conformant(&raw);
            let before = doc.value().text().into_owned();
            let routes = Mounts::new(&doc, ["picked"]).unwrap();
            let target = routes.find(&Method::POST, "/store").one().unwrap();
            let read = |media: &str, body: &[u8]| {
                let (parts, ()) = Request::post("/store")
                    .header(CONTENT_TYPE, media)
                    .body(())
                    .unwrap()
                    .into_parts();
                target.decode(&parts, "/store", body, JsonLimits::default())
            };
            assert!(read(response, incoming).is_err());
            let value = read(request, incoming).unwrap().unwrap();
            assert_eq!(value.text(), r#""AP8=""#);
            let answer = target.answer(Some(&value)).unwrap();
            assert_eq!(answer.status(), StatusCode::CREATED);
            assert_eq!(answer.headers()[CONTENT_TYPE], response);
            assert_eq!(answer.body().as_slice(), outgoing);
            let empty = read(request, b"").unwrap().unwrap();
            assert_eq!(empty.text(), r#""""#);
            let answer = target.answer(Some(&empty)).unwrap();
            assert_eq!(answer.status(), StatusCode::CREATED);
            assert_eq!(answer.headers()[CONTENT_TYPE], response);
            assert!(answer.body().is_empty());
            let (parts, ()) = Request::post("/store").body(()).unwrap().into_parts();
            assert!(
                target
                    .decode(&parts, "/store", b"", JsonLimits::default())
                    .unwrap()
                    .is_none()
            );
            let absent = target.answer(None).unwrap();
            assert_eq!(absent.status(), StatusCode::ACCEPTED);
            assert!(!absent.headers().contains_key(CONTENT_TYPE));
            assert_eq!(doc.value().text(), before);
        }
    }
}

#[test]
fn a_required_string_can_be_empty_and_is_never_inferred_from_missing_bytes() {
    for (version, kind) in EDITIONS {
        let mut raw = authored(version, kind, TEXT, BYTES);
        raw["sources"]["public"]["data"]["document"]["paths"]["/store"]["post"]["requestBody"]["required"] =
            true.into();
        let data = &mut raw["bindings"]["picked"]["data"];
        data["media"] = "Text/Plain; Charset=\"UTF-8\"".into();
        data["responseMedia"] = BYTES.into();
        let doc = conformant(&raw);
        let routes = Mounts::new(&doc, ["picked"]).unwrap();
        let target = routes.find(&Method::POST, "/store").one().unwrap();
        let (parts, ()) = Request::post("/store").body(()).unwrap().into_parts();
        assert!(
            target
                .decode(&parts, "/store", b"", JsonLimits::default())
                .is_err()
        );
        let (parts, ()) = Request::post("/store")
            .header(CONTENT_TYPE, TEXT)
            .body(())
            .unwrap()
            .into_parts();
        let v = target
            .decode(&parts, "/store", b"", JsonLimits::default())
            .unwrap()
            .unwrap();
        assert_eq!(v.text(), r#""""#);
        let v = target
            .decode(&parts, "/store", b"null", JsonLimits::default())
            .unwrap()
            .unwrap();
        assert_eq!(v.text(), r#""null""#);
        assert!(
            target
                .answer(Some(&JsonValue::string("AP9=").unwrap()))
                .is_err()
        );
    }
}

#[test]
fn the_source_and_binding_must_agree_and_have_an_inverse() {
    for (version, kind) in EDITIONS {
        let initial = authored(version, kind, TEXT, BYTES);
        let refuse = |raw: &Value| assert!(Mounts::new(&conformant(raw), ["picked"]).is_err());
        for (field, value) in [
            ("media", BYTES),
            ("responseMedia", TEXT),
            ("input", r#"{"body":"constant"}"#),
        ] {
            let mut raw = initial.clone();
            raw["bindings"]["picked"]["data"][field] = value.into();
            refuse(&raw);
        }
        for (pointer, value) in [
            ("/operations/save/output", json!({"type":"string"})),
            ("/operations/save/input", json!({"type":"integer"})),
        ] {
            let mut raw = initial.clone();
            *raw.pointer_mut(pointer).unwrap() = value;
            refuse(&raw);
        }
        // Every text still arrives as it was sent, so the author is told and decides.
        let mut wider = initial.clone();
        wider["operations"]["save"]["input"]["maxLength"] = 99.into();
        let mounts = Mounts::new(&conformant(&wider), ["picked"]).unwrap();
        let wide = "save: the body: the operation's schema allows values that the source does not describe";
        let found: Vec<_> = (mounts.notes().iter())
            .filter(|note| note.starts_with("save: the body: "))
            .collect();
        assert!(found.len() == 1 && found[0].starts_with(wide), "{found:?}");
        let mut raw = initial.clone();
        let post = &mut raw["sources"]["public"]["data"]["document"]["paths"]["/store"]["post"];
        post["requestBody"]["content"][BYTES] = json!({});
        refuse(&raw);
        // A second representation of the answer is no such loss: `Accept` decides.
        let mut raw = initial.clone();
        let post = &mut raw["sources"]["public"]["data"]["document"]["paths"]["/store"]["post"];
        post["responses"]["201"]["content"]["application/json"] = json!({});
        let mounts = Mounts::new(&conformant(&raw), ["picked"]).unwrap();
        let target = mounts.find(&Method::POST, "/store").one().unwrap();
        let value = JsonValue::string("AP8=").unwrap();
        for (accept, media, body) in [
            (
                "application/json",
                "application/json",
                br#""AP8=""#.as_slice(),
            ),
            (BYTES, BYTES, b"\0\xff".as_slice()),
        ] {
            let mut request = get(Method::POST, "/store");
            request.headers.insert(ACCEPT, accept.parse().unwrap());
            let reply = target.choose(&request).unwrap();
            let answer = reply.answer(Some(&value)).unwrap();
            assert_eq!(answer.headers()[CONTENT_TYPE], media);
            assert_eq!(answer.body().as_slice(), body);
        }
        let mut raw = initial.clone();
        let post = &mut raw["sources"]["public"]["data"]["document"]["paths"]["/store"]["post"];
        post["responses"]["201"]["content"][BYTES]["schema"] =
            json!({"type":"string","contentEncoding":"base64"});
        refuse(&raw);
    }
}

#[test]
fn a_generated_source_can_be_mounted_without_repeating_the_mapping() {
    for (rep, schema, content, body) in [
        (
            Representation::Text,
            json!({"type":"string"}),
            TEXT,
            "π".as_bytes(),
        ),
        (
            Representation::Binary,
            json!({"type":"string","contentEncoding":"base64"}),
            BYTES,
            b"\xff".as_slice(),
        ),
    ] {
        let doc = document(json!({"store":{"input":schema,"output":schema}}));
        let exposures = set(
            &doc,
            vec![(
                "store",
                Place::usual("store").request_as(rep).respond_as(rep),
            )],
        )
        .unwrap();
        for edition in [Edition::V31, Edition::V32] {
            let public = exposures.describe_for(&address(), edition).unwrap();
            let mounts = Mounts::new(&public.document, ["store.http"]).unwrap();
            let target = mounts.find(&Method::POST, "/store").one().unwrap();
            let (parts, ()) = Request::post("/shop/store")
                .header(CONTENT_TYPE, content)
                .body(())
                .unwrap()
                .into_parts();
            let value = target
                .decode(&parts, "/store", body, JsonLimits::default())
                .unwrap()
                .unwrap();
            let response = target.answer(Some(&value)).unwrap();
            assert_eq!(response.body().as_slice(), body);
            assert_eq!(response.headers()[CONTENT_TYPE], content);
        }
    }
}

fn with_selection(version: &str, kind: &str, declared: &str, selected: &str) -> Value {
    let mut raw = authored(version, kind, TEXT, TEXT);
    let post = &mut raw["sources"]["public"]["data"]["document"]["paths"]["/store"]["post"];
    let content = &mut post["responses"]["201"]["content"];
    *content = json!({(declared):content[TEXT]});
    raw["bindings"]["picked"]["data"]["responseMedia"] = selected.into();
    raw
}

fn check_selection(declared: &str, selected: &str, expected: &[u8]) {
    for (version, kind) in EDITIONS {
        let doc = conformant(&with_selection(version, kind, declared, selected));
        let routes = Mounts::new(&doc, ["picked"]).unwrap();
        let target = routes.find(&Method::POST, "/store").one().unwrap();
        let reply = target
            .answer(Some(&JsonValue::string("π").unwrap()))
            .unwrap();
        assert_eq!(reply.status(), StatusCode::CREATED);
        assert_eq!(reply.headers()[CONTENT_TYPE], declared);
        assert_eq!(reply.body().as_slice(), expected);
        assert_eq!(target.answer(None).unwrap().status(), StatusCode::ACCEPTED);
    }
}

#[test]
fn a_response_can_carry_parameters_the_caller_did_not_select() {
    check_selection(TEXT, "text/plain", "π".as_bytes());
    check_selection(TEXT, "Text/Plain; Charset=\"UTF-8\"", "π".as_bytes());
}

#[test]
fn a_json_response_keeps_its_utf8_bytes_and_needs_no_charset_label() {
    for choice in [
        "application/json; charset=utf-8",
        "application/json; charset=us-ascii",
    ] {
        check_selection("application/json", choice, "\"π\"".as_bytes());
    }
}

#[test]
fn selections_cannot_discard_request_requirements_or_invent_response_parameters() {
    for (version, kind) in EDITIONS {
        for (declared, selected) in [
            (TEXT, "text/plain; charset=us-ascii"),
            (TEXT, "text/plain; profile=other"),
            ("text/plain", TEXT),
            (
                "application/json",
                "application/json; charset=utf-8; profile=other",
            ),
            ("application/json", "text/json"),
        ] {
            let doc = conformant(&with_selection(version, kind, declared, selected));
            assert!(
                Mounts::new(&doc, ["picked"]).is_err(),
                "{declared}, {selected}"
            );
        }
        for choice in ["text/plain", "text/plain; charset=us-ascii"] {
            let mut raw = authored(version, kind, TEXT, TEXT);
            raw["bindings"]["picked"]["data"]["media"] = choice.into();
            assert!(Mounts::new(&conformant(&raw), ["picked"]).is_err());
        }
    }
}
