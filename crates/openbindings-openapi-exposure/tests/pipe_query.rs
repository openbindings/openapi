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
    let target = routes.find(&Method::GET, "/items").one().unwrap();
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
        // A | that is not percent-encoded is the delimiter where no %7C stands beside it. A +
        // is a space in a query (OpenAPI 3.1.2 section 4.8.12.4). A name without = has an empty
        // text, as in every other style.
        for (query, items) in [
            ("color=a|b|c", r#"["a","b","c"]"#),
            ("color=a|b%257Cc", r#"["a","b%7Cc"]"#),
            ("color=light+blue%7Cred", r#"["light blue","red"]"#),
            ("color=light+blue|red", r#"["light blue","red"]"#),
            ("color=a+b%7Cc%2B", r#"["a b","c+"]"#),
            ("color", r#"[""]"#),
        ] {
            assert_eq!(
                read(&routes, &format!("/shop/items?{query}")).unwrap(),
                format!(r#"{{"palette":{items}}}"#)
            );
        }
        for query in [
            "",
            "color=a&color=b",
            "color=a|b&color=c",
            // Nothing says which of the two is data.
            "color=a|b%7Cc",
            "color=a%7cb|c",
            "color=a&%63olor=b",
            "color=a+%FF",
            "color=a|%7",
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
        let mount = |ty: &str, name: &str, value: Value| {
            let mut raw = source(version, kind, ty);
            raw["sources"]["api"]["data"]["document"]["paths"]["/items"]["parameters"][0][name] =
                value;
            Mounts::new(&conformant(&raw), ["picked"])
        };
        for (name, value, why) in [
            (
                "explode",
                json!(true),
                "OpenAPI gives pipeDelimited no result with explode",
            ),
            (
                "schema",
                json!({"type":"string"}),
                "need different representations",
            ),
            // A caller's %2F would arrive as /, and nobody has accepted that here.
            ("allowReserved", json!(true), "Accept Loss::Escapes"),
        ] {
            let refused = reasons(mount("string", name, value));
            assert!(refused.contains(why), "{refused}");
        }
        // No number holds an escape, and allowEmptyValue changes nothing that is sent.
        let numbers = mount("integer", "allowReserved", json!(true)).unwrap();
        assert_eq!(
            read(&numbers, "/shop/items?color=1%7C2").unwrap(),
            r#"{"palette":[1,2]}"#
        );
        let same = mount("string", "allowEmptyValue", json!(true)).unwrap();
        assert_eq!(read(&same, EXAMPLE).unwrap(), INPUT);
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
            ("&color=+", r#"{"palette":[" "],"seed":"A"}"#),
            (
                "&color=blue+green",
                r#"{"palette":["blue green"],"seed":"A"}"#,
            ),
        ] {
            assert_eq!(
                read(&routes, &format!("/shop/items?key=A{suffix}")).unwrap(),
                expected
            );
        }
        for query in ["key=A&colour=blue", "color=blue"] {
            assert_eq!(
                read(&routes, &format!("/shop/items?{query}")),
                Err(At::Query)
            );
        }
    }
}

/// OpenAPI 3.1.2, Appendix C: split at the delimiter first, and decode each piece after.
#[tokio::test]
async fn a_comma_of_an_item_stays_apart_from_the_comma_between_items() {
    for (version, kind) in EDITIONS {
        let mut raw = source(version, kind, "string");
        raw["sources"]["api"]["data"]["document"]["paths"]["/items"]["parameters"][0]["style"] =
            "form".into();
        let doc = conformant(&raw);
        let routes = Mounts::new(&doc, ["picked"]).unwrap();
        for (query, input) in [
            ("a,b%2Cc", r#"{"palette":["a","b,c"]}"#),
            ("%252C,%2c", r#"{"palette":["%2C",","]}"#),
            ("", r#"{"palette":[""]}"#),
            (",+%2B%7C", r#"{"palette":[""," +|"]}"#),
        ] {
            let uri = format!("/shop/items?color={query}");
            assert_eq!(read(&routes, &uri).as_deref(), Ok(input), "{query}");
            // The adapter writes the same value, and what it writes says the same.
            let host = Host::new(&set(&doc, vec![]).unwrap(), Gives::One(None));
            let _ = call_with(&host, &doc, "picked", Some(input), None).await;
            let sent = host.sent.lock().unwrap().pop().unwrap();
            assert_eq!(read(&routes, &sent).as_deref(), Ok(input), "{sent}");
        }
        for query in ["color=a,b&color=c", "color=a,%FF", "color=a,%2"] {
            let uri = format!("/shop/items?{query}");
            assert_eq!(read(&routes, &uri), Err(At::Query), "{query}");
        }
    }
}
