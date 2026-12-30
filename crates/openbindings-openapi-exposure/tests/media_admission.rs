//! Admission to a route whose only declared request representation is application/json.
mod support;

use http::{Request, StatusCode, header};
use openbindings::JsonLimits;
use openbindings_openapi_exposure::{At, Edition, Place};
use serde_json::json;
use support::{address, document, object, set};

#[test]
fn only_the_declared_request_media_type_supplies_a_body() {
    let schema = object(json!({"value": {}}), &["value"]);
    let doc = document(json!({"save": {"input": schema}}));
    let all = set(&doc, vec![("save", Place::at("POST", "/save"))]).unwrap();
    let described = all.describe(&address()).unwrap();
    let post = &described.openapi["paths"]["/save"]["post"];
    let content = post["requestBody"]["content"].as_object().unwrap();
    assert_eq!(content.len(), 1);
    assert!(content.contains_key("application/json"));
    assert_eq!(post["requestBody"]["required"], true);

    let one = all.get("save").unwrap();
    let read = |types: &[&str], bytes: &[u8]| {
        let mut request = Request::post("/save");
        for media in types {
            request = request.header(header::CONTENT_TYPE, *media);
        }
        let parts = request.body(()).unwrap().into_parts().0;
        one.decode(&parts, "/save", bytes, JsonLimits::default())
    };
    let body = br#"{"value":[9007199254740993,null]}"#;
    for media in [
        "application/json",
        "Application/JSON; charset=UTF-8",
        r#"application/json ; charset="utf-8"; profile="a,b;c""#,
    ] {
        let input = read(&[media], body).unwrap().unwrap();
        assert_eq!(input.bytes().as_ref(), body);
    }

    let plain = "text/plain; charset=utf-8";
    let response = &post["responses"]["415"]["content"][plain];
    assert_eq!(response["schema"]["type"], "string");
    for types in [
        &["application/merge-patch+json"][..],
        &["application/json-patch+json"],
        &["application/problem+json"],
        &["text/json"],
        &["text/plain"],
        &["application/x-www-form-urlencoded"],
        &[],
        &["application/json", "text/plain"],
        &["text/plain", "application/json"],
        &["application/json", "application/json"],
        &["application/json; charset=utf-8, text/plain"],
        &["application/json; key=\"SECRET"],
    ] {
        let why = read(types, body).unwrap_err();
        assert_eq!(why.at, At::Media, "{types:?}");
        let answer = one.refuse(&why).unwrap();
        assert_eq!(answer.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(answer.headers()[header::CONTENT_TYPE], plain);
        assert!(!answer.headers().contains_key(header::ACCEPT_ENCODING));
        let reason = std::str::from_utf8(answer.body()).unwrap();
        assert!(reason.contains("application/json"));
        assert!(!reason.contains("SECRET"));
    }

    let missing = read(&[], b"").unwrap_err();
    let malformed = read(&["application/json"], b"{").unwrap_err();
    assert_ne!(missing.message, malformed.message);
    for why in [missing, malformed] {
        assert_eq!(why.at, At::Body);
        assert_eq!(why.status, StatusCode::BAD_REQUEST);
        assert!(
            !one.refuse(&why)
                .unwrap()
                .headers()
                .contains_key(header::ACCEPT_ENCODING)
        );
    }
}

#[test]
fn a_content_coding_cannot_be_ignored_even_when_the_bytes_look_like_json() {
    let doc = document(json!({"save":{"input":object(json!({"value":{}}),&["value"])}}));
    let all = set(&doc, vec![("save", Place::at("POST", "/save"))]).unwrap();
    let one = all.get("save").unwrap();
    for codings in [&["gzip"][..], &["PRIVATE"], &["gzip", "br"], &["gzip, br"]] {
        let mut request = Request::post("/save").header(header::CONTENT_TYPE, "application/json");
        for coding in codings {
            request = request.header(header::CONTENT_ENCODING, *coding);
        }
        let parts = request.body(()).unwrap().into_parts().0;
        for bytes in [br#"{"value":42}"#.as_slice(), b""] {
            let err = one
                .decode(&parts, "/save", bytes, JsonLimits::default())
                .unwrap_err();
            assert_eq!(err.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
            assert!(err.message.contains("Content-Encoding"));
            assert!(!err.message.contains("PRIVATE"));
            assert_eq!(err.at, At::Header);
            let answer = one.refuse(&err).unwrap();
            assert_eq!(answer.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
            assert_eq!(
                answer.headers()[header::CONTENT_TYPE],
                "text/plain; charset=utf-8"
            );
            assert_eq!(answer.headers()[header::ACCEPT_ENCODING], "identity");
            assert_eq!(answer.body().as_slice(), err.message.as_bytes());
        }
    }
}

#[test]
fn only_a_coding_refusal_advertises_the_uncoded_alternative() {
    let doc = document(json!({"save":{"input":{"type":"object"}},"read":{"input":false}}));
    let save = Place::at("POST", "/save");
    let all = set(
        &doc,
        vec![("save", save.clone()), ("read", Place::at("GET", "/read"))],
    )
    .unwrap();
    let custom = json!({"description":"A host refusal"});
    let own = set(&doc, vec![("save", save.fails("415", custom.clone()))]).unwrap();
    for edition in [Edition::V31, Edition::V32] {
        let described = all.describe_for(&address(), edition).unwrap();
        let paths = &described.openapi["paths"];
        let responses = &paths["/save"]["post"]["responses"];
        let coding = &responses["415"]["headers"]["Accept-Encoding"];
        assert_eq!(
            coding["schema"],
            json!({"type":"string","enum":["identity"]})
        );
        assert_ne!(coding["required"], true);
        assert!(responses["400"].get("headers").is_none());
        assert!(paths["/read"]["get"]["responses"].get("415").is_none());
        let described = own.describe_for(&address(), edition).unwrap();
        assert_eq!(
            described.openapi["paths"]["/save"]["post"]["responses"]["415"],
            custom
        );
    }
    let one = all.get("save").unwrap();
    let input = Request::post("/save")
        .header(header::ACCEPT_ENCODING, "gzip")
        .header(header::CONTENT_TYPE, "application/json")
        .body(())
        .unwrap()
        .into_parts()
        .0;
    let decode = |parts: &http::request::Parts, bytes: &[u8]| {
        one.decode(parts, "/save", bytes, JsonLimits::default())
    };
    assert!(decode(&input, b"").unwrap().is_none());
    assert_eq!(
        decode(&input, b"{}").unwrap().unwrap().bytes().as_ref(),
        b"{}"
    );
    for coding in ["gzip", "identity", ""] {
        let parts = Request::post("/save")
            .header(header::CONTENT_ENCODING, coding)
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let why = decode(&parts, b"").unwrap_err();
        assert_eq!(
            one.refuse(&why).unwrap().headers()[header::ACCEPT_ENCODING],
            "identity"
        );
    }
    let read = all.get("read").unwrap();
    let parts = Request::get("/read")
        .header(header::CONTENT_ENCODING, "gzip")
        .body(())
        .unwrap()
        .into_parts()
        .0;
    let why = read
        .decode(&parts, "/read", b"", JsonLimits::default())
        .unwrap_err();
    assert_eq!(why.status, StatusCode::BAD_REQUEST);
    assert!(
        !read
            .refuse(&why)
            .unwrap()
            .headers()
            .contains_key(header::ACCEPT_ENCODING)
    );
}
