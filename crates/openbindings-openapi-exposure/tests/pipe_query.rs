//! Read the OpenAPI style example through a separately authored binding.
mod support;
use http::{Method, StatusCode};
use openbindings::JsonLimits;
use openbindings_openapi::{KIND_31, KIND_32};
use openbindings_openapi_exposure::{At, Mounts};
use serde_json::{Value, json};
use support::*;

const EDITIONS: [(&str, &str); 2] = [("3.1.2", KIND_31), ("3.2.1", KIND_32)];
const EXAMPLE: &str = "/shop/items?color=blue%7Cblack%7Cbrown";
const INPUT: &str = r#"{"palette":["blue","black","brown"]}"#;

fn source(version: &str, kind: &str, ty: &str) -> Value {
    let schema = json!({"type":"array","items":{"type":ty},"minItems":1});
    let api = json!({"openapi":version,"info":{"title":"Paint","version":"1"},
        "servers":[{"url":"https://shop.example/shop"}],
        "paths":{"/items":{
            "parameters":[{"in":"query","name":"color","required":true,
                "style":"pipeDelimited","explode":false,"schema":schema}],
            "get":{"responses":{"204":{"description":"Done"}}}
        }}
    });
    json!({"openbindings":"0.2.0",
    "operations":{"match":{"input":object(json!({"palette":schema}), &["palette"])}},
    "sources":{"api":{"kind":kind,"data":{"document":api}}},
    "bindings":{"picked":{"operation":"match","source":"api","data":{
        "method":"get","path":"/items","input":{"query":{"color":"palette"}}
    }}}})
}

fn read(routes: &Mounts, uri: &str) -> Result<String, At> {
    let target = routes.find(&Method::GET, "/items").unwrap();
    let parts = get(Method::GET, uri);
    target
        .decode(&parts, "/items", b"", JsonLimits::default())
        .map(|v| v.unwrap().text().into_owned())
        .map_err(|err| {
            assert_eq!(err.status, StatusCode::BAD_REQUEST);
            err.at
        })
}

#[test]
fn the_single_array_pair_preserves_order_and_encoded_data() {
    for (version, kind) in EDITIONS {
        let mut raw = source(version, kind, "string");
        let routes = Mounts::new(&conformant(&raw), ["picked"]).unwrap();
        assert_eq!(read(&routes, EXAMPLE).unwrap(), INPUT);
        assert_eq!(
            read(&routes, "/shop/items?color=%257C%7c%7C%2B%26%3D%7C%257C").unwrap(),
            r#"{"palette":["%7C","","+&=","%7C"]}"#
        );
        assert_eq!(
            read(&routes, "/shop/items?color=").unwrap(),
            r#"{"palette":[""]}"#
        );
        for query in [
            "",
            "color",
            "color=a&color=b",
            "color=a&%63olor=b",
            "color=a|b",
            "color=%FF",
            "color=%7",
            "color=a%7Cb&other=c",
        ] {
            assert_eq!(
                read(&routes, &format!("/shop/items?{query}")),
                Err(At::Query),
                "{query}"
            );
        }
        // An operation's declaration replaces the inherited style.
        raw["sources"]["api"]["data"]["document"]["paths"]["/items"]["get"]["parameters"] = json!([
            {"name":"color","in":"query","required":true,"schema":{"type":"array","items":{"type":"string"}}}]);
        let form = Mounts::new(&conformant(&raw), ["picked"]).unwrap();
        assert_eq!(
            read(&form, "/shop/items?color=a%7Cb&color=c").unwrap(),
            r#"{"palette":["a|b","c"]}"#
        );
    }
}

#[test]
fn omitted_explode_keeps_pipe_separation_and_exact_numbers() {
    for (version, kind) in EDITIONS {
        let mut raw = source(version, kind, "integer");
        raw["sources"]["api"]["data"]["document"]["paths"]["/items"]["parameters"][0]
            .as_object_mut()
            .unwrap()
            .remove("explode");
        let routes = Mounts::new(&conformant(&raw), ["picked"]).unwrap();
        assert_eq!(
            read(&routes, "/shop/items?color=9007199254740993%7C2").unwrap(),
            r#"{"palette":[9007199254740993,2]}"#
        );
        assert_eq!(read(&routes, "/shop/items?color=2%7Cbad"), Err(At::Query));
    }
}

#[test]
fn only_unambiguous_query_arrays_can_use_the_pipe_reader() {
    for (version, kind) in EDITIONS {
        for (name, value) in [
            ("explode", json!(true)),
            ("allowReserved", json!(true)),
            ("allowEmptyValue", json!(true)),
            ("schema", json!({"type":"string"})),
        ] {
            let mut raw = source(version, kind, "string");
            raw["sources"]["api"]["data"]["document"]["paths"]["/items"]["parameters"][0][name] =
                value;
            assert!(Mounts::new(&conformant(&raw), ["picked"]).is_err());
        }
    }
}

#[tokio::test]
async fn native_invocation_refuses_a_pipe_in_data_and_writes_the_example_once() {
    for (version, kind) in EDITIONS {
        let doc = conformant(&source(version, kind, "string"));
        // A host with no registered route records only the request target and returns 404.
        let host = Host::new(&set(&doc, vec![]).unwrap(), Gives::One(None));
        let invalid = call_with(
            &host,
            &doc,
            "picked",
            Some(r#"{"palette":["blue|black"]}"#),
            None,
        )
        .await;
        assert!(invalid.error.is_some());
        assert!(host.sent.lock().unwrap().is_empty());
        let _ = call_with(&host, &doc, "picked", Some(INPUT), None).await;
        assert_eq!(*host.sent.lock().unwrap(), [EXAMPLE]);
        assert!(host.reached.lock().unwrap().is_empty());
    }
}

#[test]
fn optional_color_distinguishes_omission_from_each_empty_item() {
    for (version, kind) in EDITIONS {
        let mut raw = source(version, kind, "string");
        let input = &mut raw["operations"]["match"]["input"];
        input["required"] = json!(["seed"]);
        input["properties"]["seed"] = json!({"type":"string"});
        let parameters = raw["sources"]["api"]["data"]["document"]["paths"]["/items"]["parameters"]
            .as_array_mut()
            .unwrap();
        parameters[0]["required"] = false.into();
        parameters
            .push(json!({"name":"key","in":"query","required":true,"schema":{"type":"string"}}));
        raw["bindings"]["picked"]["data"]["input"]["query"]["key"] = "seed".into();
        let routes = Mounts::new(&conformant(&raw), ["picked"]).unwrap();
        for (suffix, expected) in [
            ("", r#"{"seed":"A"}"#),
            ("&color=", r#"{"palette":[""],"seed":"A"}"#),
            ("&color=%7C", r#"{"palette":["",""],"seed":"A"}"#),
            ("&color=%2B%7C%20", r#"{"palette":["+"," "],"seed":"A"}"#),
        ] {
            assert_eq!(
                read(&routes, &format!("/shop/items?key=A{suffix}")).unwrap(),
                expected
            );
        }
        for query in ["key=A&color=+", "key=A&color=blue+green", "color=blue"] {
            assert_eq!(
                read(&routes, &format!("/shop/items?{query}")),
                Err(At::Query)
            );
        }
    }
}
