//! A caller using only the generated OpenAPI should reach the same schema.
use http::Request;
use openbindings::{ConformantDocument, Document, JsonLimits};
use openbindings_openapi_exposure::{Address, Described, Edition, Exposures, Loss, Place};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};

fn document(value: Value) -> ConformantDocument {
    Document::parse(value.to_string())
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap()
}

/// The bound counts a member that may be absent, so it is refused until the author accepts that.
fn accepted(document: &ConformantDocument, place: Place) -> Exposures {
    let refused = Exposures::new(document, [("orders", place.clone())], &[]).unwrap_err();
    assert_eq!(refused.len(), 1);
    let why = refused[0].to_string();
    assert!(why.contains("the input's minProperties,") && why.contains("Loss::Constraint"));
    Exposures::new(document, [("orders", place)], &[Loss::Constraint]).unwrap()
}

fn describe(routes: &Exposures, edition: Edition) -> Described {
    let address = Address {
        server: "https://example.invalid".into(),
        ..Default::default()
    };
    let made = routes.describe_for(&address, edition).unwrap();
    let version = if edition == Edition::V31 {
        "3.1.1"
    } else {
        "3.2.1"
    };
    assert_eq!(made.openapi["openapi"], version);
    made
}

// A URI fragment is decoded once, before interpreting JSON Pointer escapes.
fn resolve<'a>(root: &'a Value, reference: &Value) -> &'a Value {
    let fragment = reference["$ref"]
        .as_str()
        .unwrap()
        .strip_prefix('#')
        .unwrap();
    let pointer = percent_decode_str(fragment).decode_utf8().unwrap();
    root.pointer(&pointer).unwrap()
}

#[test]
fn moving_a_reference_preserves_the_identity_of_every_pointer_token() {
    for edition in [Edition::V31, Edition::V32] {
        let mut names = json!({
            "A": {"type":"string"},
            "%41": {"type":"integer"},
            "x/y~z": {"type":"boolean"},
            "": {"type":"null"},
            "é #": {"type":"array"},
            "%2F": {"type":"object"}
        });
        names["alias"] = json!({"$ref":"#/schemas/Box/$defs/%2541"});
        for (token, kind) in [
            ("A", "string"),
            ("%2541", "integer"),
            ("x~1y~0z", "boolean"),
            ("", "null"),
            ("%C3%A9%20%23", "array"),
            ("%252F", "object"),
            ("alias", "integer"),
        ] {
            let reference = format!("#/schemas/Box/$defs/{token}");
            let input = json!({"openbindings":"0.2.0","schemas":{"Box":{"$defs":names}},
            "operations":{"read":{"output":{"$ref":reference}}}});
            let d = document(input.clone());
            let routes = Exposures::new(&d, [("read", Place::usual("read"))], &[]).unwrap();
            let generated = describe(&routes, edition);
            let public: Value = serde_json::from_str(&generated.document.value().text()).unwrap();
            assert_eq!(public["operations"], input["operations"]);
            assert_eq!(public["schemas"], input["schemas"]);
            assert_eq!(
                public["sources"]["http"]["data"]["document"],
                generated.openapi
            );
            let api = &generated.openapi;
            let output = &api["paths"]["/read"]["post"]["responses"]["200"]["content"]["application/json"]
                ["schema"];
            assert_eq!(
                output["$ref"],
                format!("#/components/schemas/Box/$defs/{token}")
            );
            for (root, start) in [
                (&public, &public["operations"]["read"]["output"]),
                (api, output),
            ] {
                let mut schema = resolve(root, start);
                if token == "alias" {
                    schema = resolve(root, schema);
                }
                assert_eq!(schema["type"], kind, "{token}");
            }
        }
    }
}

#[test]
fn a_required_path_member_accounts_for_exactly_one_property() {
    for edition in [Edition::V31, Edition::V32] {
        let input = json!({"type":"object","properties":{"id":{"type":"string"},"note":{"type":"string"}},
        "required":["id"],"additionalProperties":false,"minProperties":2});
        let d = document(json!({"openbindings":"0.2.0","operations":{"orders":{"input":input}}}));
        let whole = Exposures::new(&d, [("orders", Place::usual("orders"))], &[]).unwrap();
        let all = describe(&whole, edition);
        let schema = &all.openapi["paths"]["/orders"]["post"]["requestBody"]["content"]["application/json"]
            ["schema"];
        assert_eq!(*schema, input);
        let routes =
            Exposures::new(&d, [("orders", Place::at("POST", "/orders/{id}"))], &[]).unwrap();
        let generated = describe(&routes, edition);
        let request = &generated.openapi["paths"]["/orders/{id}"]["post"]["requestBody"];
        assert_eq!(request["required"], true);
        assert_eq!(
            request["content"]["application/json"]["schema"],
            json!({
                "type":"object","properties":{"note":{"type":"string"}},"additionalProperties":false,"minProperties":1
            })
        );
        assert!(!generated.notes.iter().any(|s| s.contains("minProperties")));
        let public: Value = serde_json::from_str(&generated.document.value().text()).unwrap();
        assert_eq!(public["operations"]["orders"]["input"], input);
        let path = "/orders/7";
        let (parts, _) = Request::post(path)
            .header("content-type", "application/json")
            .body(())
            .unwrap()
            .into_parts();
        let route = routes.get("orders").unwrap();
        let decode = |bytes: &[u8]| route.decode(&parts, path, bytes, JsonLimits::default());
        assert!(decode(b"").is_err());
        let value = decode(br#"{"note":"fine"}"#).unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&value.text()).unwrap(),
            json!({"id":"7","note":"fine"})
        );
    }
}

#[test]
fn an_optional_query_may_supply_a_property_without_the_body() {
    for edition in [Edition::V31, Edition::V32] {
        let input = json!({"type":"object","properties":{"id":{"type":"string"},"tag":{"type":"string"},"note":{"type":"string"}},
        "required":["id"],"additionalProperties":false,"minProperties":2});
        let d = document(json!({"openbindings":"0.2.0","operations":{"orders":{"input":input}}}));
        let place = Place::at("POST", "/orders/{id}").query("label", "tag");
        let routes = accepted(&d, place);
        let generated = describe(&routes, edition);
        let request = &generated.openapi["paths"]["/orders/{id}"]["post"]["requestBody"];
        assert_eq!(request["required"], false);
        assert!(
            request["content"]["application/json"]["schema"]
                .get("minProperties")
                .is_none()
        );
        assert!(generated.notes.iter().any(|s| s.contains("minProperties")));
        let (parts, _) = Request::post("/orders/7?label=x")
            .body(())
            .unwrap()
            .into_parts();
        let value = routes
            .get("orders")
            .unwrap()
            .decode(&parts, "/orders/7", b"", JsonLimits::default())
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&value.text()).unwrap(),
            json!({"id":"7","tag":"x"})
        );
    }
}

/// A body cannot meet its minimum by repeating a member already given a parameter.
#[test]
fn an_open_split_body_counts_only_members_that_belong_there() {
    for (location, minimum) in [("path", 2), ("path-and-query", 3)] {
        let query = location == "path-and-query";
        let input = json!({"type":"object","properties":{"id":{"type":"string"},
            "tag":{"type":"string"},"note":{"type":"string"}},"required":["id"],
            "minProperties":minimum});
        let doc = document(json!({"openbindings":"0.2.0","operations":{"orders":{"input":input}}}));
        let mut place = Place::at("POST", "/orders/{id}");
        if query {
            place = place.query("label", "tag");
        }
        let routes = match query {
            true => accepted(&doc, place),
            false => Exposures::new(&doc, [("orders", place)], &[]).unwrap(),
        };
        for edition in [Edition::V31, Edition::V32] {
            let made = describe(&routes, edition);
            let body = &made.openapi["paths"]["/orders/{id}"]["post"]["requestBody"];
            assert_eq!(body["required"], true);
            let schema = &body["content"]["application/json"]["schema"];
            assert_eq!(schema["minProperties"], 1);
            assert_eq!(schema["properties"]["id"], false);
            assert_eq!(schema["properties"]["note"], json!({"type":"string"}));
            assert!(schema.get("additionalProperties").is_none());
            if query {
                assert_eq!(schema["properties"]["tag"], false);
                assert!(schema["properties"].get("label").is_none());
            } else {
                assert_eq!(schema["properties"]["tag"], json!({"type":"string"}));
            }
            assert_eq!(
                made.notes.iter().any(|s| s.contains("minProperties")),
                query
            );
        }
        let path = "/orders/7";
        let uri = if query { "/orders/7?label=x" } else { path };
        let (parts, _) = Request::post(uri)
            .header("content-type", "application/json")
            .body(())
            .unwrap()
            .into_parts();
        let route = routes.get("orders").unwrap();
        let decode = |body: &[u8]| route.decode(&parts, path, body, JsonLimits::default());
        assert!(decode(br#"{"id":"other"}"#).is_err());
        if query {
            assert!(decode(br#"{"tag":"other"}"#).is_err());
        }
        let actual = decode(br#"{"extra":42}"#).unwrap().unwrap();
        let mut expected = json!({"id":"7","extra":42});
        if query {
            expected["tag"] = "x".into();
        }
        assert_eq!(
            serde_json::from_str::<Value>(&actual.text()).unwrap(),
            expected
        );
    }
}

/// A parameter reserves its input member even if omitted and even on an optional body.
#[test]
fn reserved_members_stay_out_of_split_bodies_without_a_positive_minimum() {
    for (extra, required) in [
        (json!({}), false),
        (
            json!({"minProperties":0, "additionalProperties":true}),
            true,
        ),
        (
            json!({"minProperties":1, "additionalProperties":{"type":"string"}}),
            false,
        ),
        (json!({"additionalProperties":false}), true),
    ] {
        let mut input = json!({"type":"object","properties":{"id":{"type":"string"},
            "tag":{"type":"string"},"note":{"type":"string"}},"required":["id"]});
        if required {
            input["required"] = json!(["id", "note"]);
        }
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let doc = document(json!({"openbindings":"0.2.0","operations":{"orders":{"input":input}}}));
        let place = Place::at("POST", "/orders/{id}").query("label", "tag");
        let routes = Exposures::new(&doc, [("orders", place)], &[]).unwrap();
        let closed = extra["additionalProperties"] == false;
        for edition in [Edition::V31, Edition::V32] {
            let made = describe(&routes, edition);
            let body = &made.openapi["paths"]["/orders/{id}"]["post"]["requestBody"];
            assert_eq!(body["required"], required);
            let schema = &body["content"]["application/json"]["schema"];
            let mut expected = json!({"type":"object","properties":{"note":{"type":"string"}}});
            if !closed {
                expected["properties"]["id"] = false.into();
                expected["properties"]["tag"] = false.into();
            }
            if required {
                expected["required"] = json!(["note"]);
            }
            if let Some(additional) = extra.get("additionalProperties") {
                expected["additionalProperties"] = additional.clone();
            }
            assert_eq!(schema, &expected);
        }
        let path = "/orders/7";
        let (parts, _) = Request::post(path)
            .header("content-type", "application/json")
            .body(())
            .unwrap()
            .into_parts();
        let route = routes.get("orders").unwrap();
        let decode = |body: &[u8]| route.decode(&parts, path, body, JsonLimits::default());
        assert_eq!(decode(b"").is_err(), required);
        assert!(decode(br#"{"id":"7","note":"n"}"#).is_err());
        assert!(decode(br#"{"tag":"x","note":"n"}"#).is_err());
        // The spelling on the wire does not reserve a second name in the object.
        let value = if closed {
            decode(br#"{"note":"n"}"#)
        } else {
            decode(br#"{"label":"x","note":"n"}"#)
        }
        .unwrap()
        .unwrap();
        let mut expected = json!({"id":"7","note":"n"});
        if !closed {
            expected["label"] = "x".into();
        }
        assert_eq!(
            serde_json::from_str::<Value>(&value.text()).unwrap(),
            expected
        );
    }
}
