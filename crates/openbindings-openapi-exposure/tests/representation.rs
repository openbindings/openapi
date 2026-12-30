//! Independently specified wire examples, then a caller with only the generated OBI.
mod support;
use http::{Request, StatusCode, header::CONTENT_TYPE};
use openbindings::{JsonLimits, JsonValue};
use openbindings_openapi_exposure::{At, Edition, Exposures, Place, Representation};
use serde_json::{Value, json};
use support::*;

const TEXT: &str = "text/plain; charset=utf-8";
const OCTETS: &str = "application/octet-stream";

fn routes(rep: Representation, schema: Value) -> Exposures {
    let doc = document(json!({"echo": {"input":schema, "output":schema}}));
    let place = Place::at("POST", "/echo").request_as(rep).respond_as(rep);
    set(&doc, vec![("echo", place)]).unwrap()
}

fn binary() -> Value {
    json!({"type":"string","contentEncoding":"base64"})
}

#[test]
fn exact_bytes_and_typed_empty_content_are_distinct_from_absence() {
    let text = routes(Representation::Text, json!({"type":"string"}));
    let bytes = routes(Representation::Binary, binary());
    for (all, media, value, wire) in [
        (&text, TEXT, "π\n\"\0", "π\n\"\0".as_bytes()),
        (&text, TEXT, "", b""),
        (&bytes, OCTETS, "AP8=", b"\0\xff"),
        (&bytes, OCTETS, "", b""),
    ] {
        let one = all.get("echo").unwrap();
        let parts = Request::post("/echo")
            .header(CONTENT_TYPE, media)
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let input = one
            .decode(&parts, "/echo", wire, JsonLimits::default())
            .unwrap()
            .unwrap();
        assert_eq!(input.view().as_str().as_deref(), Some(value));
        let answer = one.answer(Some(&input)).unwrap();
        assert_eq!(answer.headers()[CONTENT_TYPE], media);
        assert_eq!(answer.body().as_slice(), wire);
        let absent = Request::post("/echo").body(()).unwrap().into_parts().0;
        assert!(
            one.decode(&absent, "/echo", b"", JsonLimits::default())
                .unwrap()
                .is_none()
        );
        let no_value = one.answer(None).unwrap();
        assert_eq!(no_value.status(), StatusCode::NO_CONTENT);
        assert!(!no_value.headers().contains_key(CONTENT_TYPE));
    }
}

#[test]
fn the_wrong_representation_is_never_guessed() {
    let text = routes(Representation::Text, json!({"type":"string"}));
    let bytes = routes(Representation::Binary, binary());
    for (all, media, wrong) in [(&text, TEXT, OCTETS), (&bytes, OCTETS, TEXT)] {
        let one = all.get("echo").unwrap();
        for types in [
            &[][..],
            &[wrong],
            &["application/json"],
            &[media, media],
            &["text/plain; charset=us-ascii"],
            &["text/plain; charset=utf-8; charset=utf-8"],
            &["application/octet-stream; charset=utf-8"],
        ] {
            let mut request = Request::post("/echo");
            for ty in types {
                request = request.header(CONTENT_TYPE, *ty);
            }
            let parts = request.body(()).unwrap().into_parts().0;
            let refused = one
                .decode(&parts, "/echo", b"null", JsonLimits::default())
                .unwrap_err();
            assert_eq!(refused.at, At::Media);
            assert_eq!(refused.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let parts = Request::post("/echo")
            .header(CONTENT_TYPE, media)
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let mut limits = JsonLimits::default();
        // The limit is on the body as it was sent, not on the JSON text or the Base64 of it.
        limits.max_bytes = 2;
        assert!(one.decode(&parts, "/echo", b"xy", limits).is_ok());
        assert!(one.decode(&parts, "/echo", b"xyz", limits).is_err());
        assert!(
            one.answer(Some(&JsonValue::parse("null").unwrap()))
                .is_err()
        );
    }
    let route = text.get("echo").unwrap();
    let parts = Request::post("/echo")
        .header(CONTENT_TYPE, "Text/Plain; Charset=\"UTF-8\"")
        .body(())
        .unwrap()
        .into_parts()
        .0;
    assert_eq!(
        route
            .decode(&parts, "/echo", b"\xff", JsonLimits::default())
            .unwrap_err()
            .at,
        At::Body
    );
    let bom = "\u{feff}X";
    let v = route
        .decode(&parts, "/echo", bom.as_bytes(), JsonLimits::default())
        .unwrap()
        .unwrap();
    assert_eq!(v.view().as_str().as_deref(), Some(bom));
    assert_eq!(
        route.answer(Some(&v)).unwrap().body().as_slice(),
        "\u{feff}\u{feff}X".as_bytes()
    );
    for text in ["AP8", "AP8=\n", "AP9=", "_w=="] {
        assert!(
            bytes
                .get("echo")
                .unwrap()
                .answer(Some(&JsonValue::string(text).unwrap()))
                .is_err()
        );
    }
}

#[test]
fn incompatible_shapes_and_response_choices_fail_before_advertising() {
    let doc = document(
        json!({"stream":{"input":{"type":"array"},"output":{"type":"string"}},
                             "file":{"output":{"type":"string","contentEncoding":"base64","maxLength":4}}}),
    );
    let stream = || Place::at("POST", "/stream");
    for place in [
        stream().request_as(Representation::Text),
        stream().respond_as(Representation::Binary),
        stream().respond_as(Representation::Text).events(),
        stream().lines().respond_as(Representation::Text),
    ] {
        assert!(set(&doc, vec![("stream", place)]).is_err());
    }
    assert!(
        set(
            &doc,
            vec![(
                "file",
                Place::usual("file").respond_as(Representation::Binary)
            )]
        )
        .is_err()
    );
}

#[tokio::test]
async fn generated_callers_preserve_the_operation_value_as_one_value() {
    for (rep, schema, media, example) in [
        (
            Representation::Text,
            json!({"type":"string","maxLength":32}),
            TEXT,
            "été\n\0",
        ),
        (Representation::Binary, binary(), OCTETS, "AP8="),
    ] {
        let all = routes(rep, schema.clone());
        for edition in [Edition::V31, Edition::V32] {
            let described = all.describe_for(&address(), edition).unwrap();
            let obi: Value = serde_json::from_str(&described.document.value().text()).unwrap();
            let op = &obi["operations"]["echo"];
            assert_eq!(op["input"], schema);
            assert_eq!(op["output"], schema);
            let post = &described.openapi["paths"]["/echo"]["post"];
            for content in [
                &post["requestBody"]["content"],
                &post["responses"]["200"]["content"],
            ] {
                let shape = if rep == Representation::Text {
                    json!({"schema":schema})
                } else {
                    json!({})
                };
                assert_eq!(content, &json!({(media):shape}));
            }
            for value in [example, ""] {
                let host = Host::new(&all, Gives::One(Some(json!(value))));
                let input = json!(value).to_string();
                let seen = call(&host, &described, "echo", Some(&input)).await;
                assert_eq!(seen.error, None);
                assert_eq!(seen.values.len(), 1);
                assert_eq!(
                    serde_json::from_str::<Value>(&seen.values[0]).unwrap(),
                    value
                );
                let calls = host.reached.lock().unwrap();
                assert_eq!(calls.len(), 1);
                assert_eq!(
                    calls[0].1.as_ref().unwrap().view().as_str().as_deref(),
                    Some(value)
                );
            }
        }
    }
}

#[tokio::test]
async fn the_two_directions_are_independent_and_invalid_input_never_reaches_the_host() {
    let doc = document(json!({
        "encode": {"input":{"type":"string"}, "output":binary()},
        "read": {"input":binary(), "output":{"type":"string"}}
    }));
    let all = set(
        &doc,
        vec![
            (
                "encode",
                Place::usual("encode")
                    .request_as(Representation::Text)
                    .respond_as(Representation::Binary),
            ),
            (
                "read",
                Place::usual("read")
                    .request_as(Representation::Binary)
                    .respond_as(Representation::Text),
            ),
        ],
    )
    .unwrap();
    for edition in [Edition::V31, Edition::V32] {
        let described = all.describe_for(&address(), edition).unwrap();
        let paths = &described.openapi["paths"];
        let encode = &paths["/encode"]["post"];
        let read = &paths["/read"]["post"];
        let send = &encode["requestBody"]["description"];
        assert!(
            send.as_str()
                .unwrap()
                .contains("preserve every leading U+FEFF")
        );
        let receive = &read["responses"]["200"]["description"];
        assert!(
            receive
                .as_str()
                .unwrap()
                .contains("remove exactly one leading UTF-8 signature")
        );
        assert!(read["requestBody"].get("description").is_none());
        assert_eq!(
            encode["responses"]["200"]["description"],
            "The operation's value"
        );
        assert_eq!(
            read["responses"]["204"]["description"],
            "Success without a value"
        );
        let bom = "\u{feff}first";
        for (name, input, output) in [("encode", bom, "AP8="), ("read", "AP8=", bom)] {
            let host = Host::new(&all, Gives::One(Some(json!(output))));
            let seen = call(&host, &described, name, Some(&json!(input).to_string())).await;
            assert_eq!(seen.error, None);
            assert_eq!(seen.values.len(), 1);
            assert_eq!(
                serde_json::from_str::<Value>(&seen.values[0]).unwrap(),
                output
            );
            let calls = host.reached.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0].1.as_ref().unwrap().view().as_str().as_deref(),
                Some(input)
            );
        }
        let host = Host::new(&all, Gives::One(None));
        let bad = call(&host, &described, "read", Some(r#""AP9=""#)).await;
        assert!(bad.error.is_some());
        assert!(bad.values.is_empty());
        assert!(host.sent.lock().unwrap().is_empty());
        assert!(host.reached.lock().unwrap().is_empty());
        let absent = call(&host, &described, "read", None).await;
        assert_eq!(absent.error, None);
        assert!(absent.values.is_empty());
        let calls = host.reached.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].1.is_none());
    }
}
