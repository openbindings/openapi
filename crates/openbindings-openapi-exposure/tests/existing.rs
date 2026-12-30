//! Start with an independently authored OBI. No generated description or manual places.
use http::{
    Method, Request, StatusCode, header,
    request::{Builder, Parts},
};
use openbindings::{ConformantDocument, Document, JsonLimits, JsonValue};
use openbindings_openapi::{KIND_31, KIND_32};
use openbindings_openapi_exposure::Mounts;
use serde_json::{Value, json};

const EDITIONS: [(&str, &str); 2] = [("3.1.2", KIND_31), ("3.2.1", KIND_32)];

fn read(raw: &Value) -> ConformantDocument {
    let checked = Document::parse(raw.to_string())
        .unwrap()
        .validate()
        .unwrap();
    checked
        .conformant()
        .unwrap_or_else(|| panic!("{:?}", checked.report().findings))
}

fn query(version: &str, kind: &str, path: &str, name: &str) -> Value {
    let spec = json!({"openapi": version, "info": {"title":"Read", "version":"1"},
        "paths": {(path): {
            "parameters": [{"in":"query", "name":name, "required":true, "schema":{"type":"string"}}],
            "get": {"responses": {
                "200":{"description":"Found","content":{"application/json":{}}},
                "204":{"description":"None"}
            }}
        }}
    });
    json!({"openbindings":"0.2.0",
        "operations":{"read":{"input":{"type":"object","properties":{"id":{"type":"string"}},
            "required":["id"], "additionalProperties":false}}},
        "sources":{"wire":{"kind":kind,"data":{"document":spec}}},
        "bindings":{"selected":{"operation":"read","source":"wire","data":{
            "path":path,"method":"get","input":{"query":{(name):"id"}}
        }}}
    })
}

#[test]
fn only_the_selected_route_and_its_effective_parameters_apply() {
    for (version, kind) in EDITIONS {
        for (path, name, other, stale) in
            [("/a", "tag", "/b", "label"), ("/b", "label", "/a", "tag")]
        {
            let mut raw = query(version, kind, path, name);
            if path == "/b" {
                let route = &mut raw["sources"]["wire"]["data"]["document"]["paths"][path];
                // An operation replaces the inherited declaration by name and location.
                route["get"]["parameters"] = route["parameters"].clone();
                route["parameters"][0]["schema"] = json!({"type":"integer"});
                route["parameters"][0]["required"] = false.into();
            }
            let doc = read(&raw);
            let before = doc.value().text().into_owned();
            let mounts = Mounts::new(&doc, ["selected"]).unwrap();
            assert!(mounts.find(&Method::GET, other).one().is_none());
            assert!(mounts.find(&Method::POST, path).one().is_none());
            let target = mounts.find(&Method::GET, path).one().unwrap();
            assert_eq!(target.operation(), "read");
            assert_eq!(target.binding(), "selected");
            let decode = |uri: String| {
                let (parts, ()) = Request::get(uri).body(()).unwrap().into_parts();
                target.decode(&parts, path, b"", JsonLimits::default())
            };
            let value = decode(format!("{path}?{name}=A%2BB")).unwrap().unwrap();
            assert_eq!(value.text(), r#"{"id":"A+B"}"#);
            assert!(decode(format!("{path}?{stale}=A%2BB")).is_err());
            assert!(decode(path.into()).is_err());
            assert_eq!(doc.value().text(), before);
        }
    }
}

#[test]
fn path_field_repeated_query_body_and_both_successes_come_from_the_source() {
    for (version, kind) in EDITIONS {
        let spec = json!({"openapi":version, "info":{"title":"Orders","version":"1"},
            "servers":[{"url":"https://shop.example/shop"}],
            "paths":{"/orders/{order-id}":{"post":{
                "parameters":[
                    {"name":"order-id","in":"path","required":true,"schema":{"type":"string"}},
                    {"name":"tag","in":"query","schema":{"type":"array","items":{"type":"string"}}}
                ],
                "requestBody":{"content":{"application/json":{}}},
                "responses":{"201":{"description":"Saved","content":{"application/json":{}}},
                    "202":{"description":"Accepted"},"4XX":{"description":"Refused"}}
            }}}
        });
        let input = json!({"type":"object","required":["id"],"additionalProperties":false,
            "properties":{"id":{"type":"string"},"tags":{"type":"array","items":{"type":"string"},"minItems":1},"note":{}}});
        let doc = read(&json!({"openbindings":"0.2.0",
            "operations":{"change":{"input":input}},
            "sources":{"api":{"kind":kind,"data":{"document":spec}}},
            "bindings":{"selected":{"operation":"change","source":"api","data":{
                "path":"/orders/{order-id}","method":"post",
                "input":{"path":{"order-id":"id"},"query":{"tag":"tags"},"body":"note"}
            }}}
        }));
        let mounts = Mounts::new(&doc, ["selected"]).unwrap();
        let path = "/orders/7";
        let target = mounts.find(&Method::POST, path).one().unwrap();
        assert_eq!(target.operation(), "change");
        let (parts, ()) = Request::post("/shop/orders/7?tag=a&tag=b")
            .header(header::CONTENT_TYPE, "application/json")
            .body(())
            .unwrap()
            .into_parts();
        let value = target
            .decode(&parts, path, b"[null]", JsonLimits::default())
            .unwrap()
            .unwrap();
        let actual: Value = serde_json::from_str(&value.text()).unwrap();
        assert_eq!(actual, json!({"id":"7","note":[null],"tags":["a","b"]}));
        let response = target
            .answer(Some(&JsonValue::parse("[1]").unwrap()))
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(response.body().as_slice(), b"[1]");
        let empty = target.answer(None).unwrap();
        assert_eq!(empty.status(), StatusCode::ACCEPTED);
        assert!(empty.body().is_empty());
    }
}

#[test]
fn a_binding_key_alone_cannot_choose_between_two_targets_or_invert_a_loss() {
    for (version, kind) in EDITIONS {
        let mut raw = query(version, kind, "/a", "tag");
        raw["operations"]["other"] = raw["operations"]["read"].clone();
        raw["bindings"]["second"] = raw["bindings"]["selected"].clone();
        raw["bindings"]["second"]["operation"] = "other".into();
        let doc = read(&raw);
        assert!(Mounts::new(&doc, ["missing"]).is_err());
        for (key, operation) in [("selected", "read"), ("second", "other")] {
            let mounts = Mounts::new(&doc, [key]).unwrap();
            assert_eq!(
                mounts.find(&Method::GET, "/a").one().unwrap().operation(),
                operation
            );
        }
        assert!(Mounts::new(&doc, ["selected", "second"]).is_err());
        assert!(Mounts::new(&doc, ["second", "selected"]).is_err());

        let mut wrong = query(version, kind, "/a", "tag");
        wrong["bindings"]["selected"]["data"]["input"] = json!({"query":{"label":"id"}});
        assert!(Mounts::new(&read(&wrong), ["selected"]).is_err());
        // Different IDs give the same request. There is no inverse.
        wrong["bindings"]["selected"]["data"]["input"] = r#"{"query":{"tag":"fixed"}}"#.into();
        assert!(Mounts::new(&read(&wrong), ["selected"]).is_err());
    }
}

#[test]
fn no_synthetic_success_when_the_description_omits_one() {
    for (version, kind) in EDITIONS {
        for missing in ["200", "204"] {
            let mut raw = query(version, kind, "/a", "tag");
            let route = &mut raw["sources"]["wire"]["data"]["document"]["paths"]["/a"]["get"];
            route["responses"]
                .as_object_mut()
                .unwrap()
                .remove(missing)
                .unwrap();
            let doc = read(&raw);
            // Decline the mapping or refuse the undeclared answer.
            match Mounts::new(&doc, ["selected"]) {
                Err(why) => assert!(!why.is_empty()),
                Ok(mounts) => {
                    let target = mounts.find(&Method::GET, "/a").one().unwrap();
                    let value = JsonValue::parse("null").unwrap();
                    assert!(target.answer((missing == "200").then_some(&value)).is_err());
                }
            }
        }
    }
}

fn orders(version: &str, kind: &str) -> Value {
    let spec = json!({"openapi":version,"info":{"title":"Orders","version":"1"},
        "paths":{"/orders/{id}":{"get":{
            "parameters":[{"name":"id","in":"path","required":true,"schema":{"type":"string"}}],
            "responses":{"200":{"description":"Order","content":{"application/json":{}}},"204":{"description":"None"}}
        }}}
    });
    json!({"openbindings":"0.2.0",
        "operations":{"order":{"input":{"type":"object","properties":{"id":{"type":"string"}},
            "required":["id"],"additionalProperties":false}}},
        "sources":{"wire":{"kind":kind,"data":{"document":spec}}},
        "bindings":{"byId":{"operation":"order","source":"wire","data":{
            "path":"/orders/{id}","method":"get","input":{"path":{"id":"id"}}
        }}}
    })
}

fn recent() -> Value {
    json!({"responses":{"200":{"description":"Recent orders","content":{"application/json":{}}},
        "204":{"description":"None"}}})
}

/// OA31-092: a caller cannot send the template's request where a fixed path declares the same
/// method. A fixed path with another method keeps nobody from it.
#[test]
fn a_concrete_path_cannot_fall_through_to_a_selected_template() {
    for (version, kind) in EDITIONS {
        for method in ["get", "post"] {
            let mut raw = orders(version, kind);
            raw["sources"]["wire"]["data"]["document"]["paths"]["/orders/recent"] =
                json!({(method): recent()});
            // The public description still owns this path, even without a binding for it.
            let doc = read(&raw);
            let mounts = Mounts::new(&doc, ["byId"]).unwrap();
            for path in ["/orders/recent", "/orders/%72ecent"] {
                let found = mounts.find(&Method::GET, path).one();
                let expected = (method == "post").then_some("byId");
                assert_eq!(found.as_ref().map(|it| it.binding()), expected, "{path}");
            }
            assert_eq!(
                mounts
                    .find(&Method::GET, "/orders/7")
                    .one()
                    .unwrap()
                    .binding(),
                "byId"
            );
        }
    }
}

#[test]
fn callers_of_a_separate_source_cannot_know_of_a_new_concrete_path() {
    for (version, kind) in EDITIONS {
        let mut raw = orders(version, kind);
        let second = json!({"openapi":version,"info":{"title":"Recent","version":"1"},
            "paths":{"/orders/recent":{"get":recent()}}});
        raw["sources"]["separate"] = json!({"kind":kind,"data":{"document":second}});
        raw["operations"]["recent"] = json!({"input":false});
        raw["bindings"]["latest"] = json!({"operation":"recent","source":"separate",
            "data":{"path":"/orders/recent","method":"get","input":{}}});
        let doc = read(&raw);
        for key in ["byId", "latest"] {
            let mounts = Mounts::new(&doc, [key]).unwrap();
            let selected = mounts.find(&Method::GET, "/orders/recent").one().unwrap();
            assert_eq!(selected.binding(), key);
        }
        assert!(Mounts::new(&doc, ["byId", "latest"]).is_err());
        assert!(Mounts::new(&doc, ["latest", "byId"]).is_err());
    }
}

#[test]
fn decode_keeps_the_matched_method_and_exact_path_below_the_mount() {
    for (version, kind) in EDITIONS {
        let doc = read(&orders(version, kind));
        let mounts = Mounts::new(&doc, ["byId"]).unwrap();
        let selected = mounts.find(&Method::GET, "/orders/7").one().unwrap();
        // This host passes the original URI and its unmodified path below /shop.
        let decode = |method: Method, uri: &str, path: &str| {
            let (parts, ()) = Request::builder()
                .method(method)
                .uri(uri)
                .body(())
                .unwrap()
                .into_parts();
            selected.decode(&parts, path, b"", JsonLimits::default())
        };
        let actual = decode(Method::GET, "/shop/orders/7", "/orders/7")
            .unwrap()
            .unwrap();
        assert_eq!(actual.text(), r#"{"id":"7"}"#);
        assert!(decode(Method::POST, "/shop/orders/7", "/orders/7").is_err());
        assert!(decode(Method::GET, "/shop/orders/7", "/orders/8").is_err());
        assert!(decode(Method::GET, "/shop/orders/8", "/orders/7").is_err());
        assert!(decode(Method::GET, "/shop/orders/8", "/orders/8").is_err());
    }
}

#[test]
fn a_public_sibling_template_can_still_make_a_selected_operation_ambiguous() {
    for (version, kind) in EDITIONS {
        for method in ["get", "post"] {
            let mut raw = orders(version, kind);
            raw["sources"]["wire"]["data"]["document"]["paths"]["/{account}/events"] = json!({"parameters":[{"name":"account","in":"path","required":true,"schema":{"type":"string"}}],
                    (method):recent()});
            let doc = read(&raw);
            let mounts = match Mounts::new(&doc, ["byId"]) {
                Err(why) if method == "get" => {
                    // Declining the set before advertising also avoids misdelivery.
                    assert!(!why.is_empty());
                    continue;
                }
                other => other.unwrap(),
            };
            assert_eq!(
                mounts
                    .find(&Method::GET, "/orders/7")
                    .one()
                    .unwrap()
                    .binding(),
                "byId"
            );
            assert!(mounts.find(&Method::POST, "/orders/events").one().is_none());
            for path in ["/orders/events", "/orders/%65vents"] {
                let matched = mounts.find(&Method::GET, path).one();
                if method == "get" {
                    assert!(matched.is_none());
                } else {
                    assert_eq!(matched.unwrap().binding(), "byId");
                }
            }
        }
    }
}

#[test]
fn an_unrelated_source_cannot_remove_a_valid_route_by_reserving_a_path_elsewhere() {
    for (version, kind) in EDITIONS {
        let mut raw = orders(version, kind);
        let second = json!({"openapi":version,"info":{"title":"Status","version":"1"},
        "paths":{
            "/status":{"get":recent()},
            "/orders/recent":{"servers":[{"url":"https://elsewhere.example"}],"post":recent()}
        }});
        raw["sources"]["second"] = json!({"kind":kind,"data":{"document":second}});
        raw["operations"]["status"] = json!({"input":false});
        raw["bindings"]["health"] = json!({"operation":"status","source":"second",
            "data":{"path":"/status","method":"get","input":{}}});
        let doc = read(&raw);
        for keys in [["byId", "health"], ["health", "byId"]] {
            let mounts = Mounts::new(&doc, keys).unwrap();
            assert_eq!(
                mounts
                    .find(&Method::GET, "/status")
                    .one()
                    .unwrap()
                    .binding(),
                "health"
            );
            let path = "/orders/recent";
            assert!(mounts.find(&Method::POST, path).one().is_none());
            let selected = mounts.find(&Method::GET, path).one().unwrap();
            assert_eq!(selected.binding(), "byId");
            let (parts, ()) = Request::get(path).body(()).unwrap().into_parts();
            let value = selected
                .decode(&parts, path, b"", JsonLimits::default())
                .unwrap()
                .unwrap();
            assert_eq!(value.text(), r#"{"id":"recent"}"#);
        }
    }
}

fn keyed(version: &str, kind: &str, location: &str, required: bool) -> Value {
    let mut raw = query(version, kind, "/a", "X-ID");
    let api = &mut raw["sources"]["wire"]["data"]["document"];
    let parameter = &mut api["paths"]["/a"]["parameters"][0];
    parameter["in"] = location.into();
    parameter["required"] = required.into();
    let name = if location == "header" { "x-id" } else { "X-ID" };
    let field = if location == "header" { "X-Id" } else { name };
    api["components"]["securitySchemes"] = json!({
        "login":{"type":"apiKey","in":location,"name":field},
        "other":{"type":"apiKey","in":location,"name":"other"}
    });
    api["security"] = json!([{"login":[]}]);
    raw["bindings"]["selected"]["data"]["input"] = json!({(location):{(name):"id"}});
    if !required {
        raw["operations"]["read"]["input"]
            .as_object_mut()
            .unwrap()
            .remove("required");
    }
    raw
}

fn ambiguous_key(raw: &Value) {
    let document = read(raw);
    let errors = Mounts::new(&document, ["selected"])
        .err()
        .expect("an API key can supply this parameter");
    assert!(
        errors
            .iter()
            .any(|error| error.operation.as_deref() == Some("read")
                && error.message.contains("API key can also supply")),
        "{errors:?}"
    );
}

/// The key arrives as a pair of its own (OA31-069). It reaches the host under the name of its
/// scheme, and neither the input, a note nor a refusal has it.
fn query_key(raw: &Value, (scheme, name): (&str, &str), at: Builder, body: &[u8], input: &str) {
    let mounts = Mounts::new(&read(raw), ["selected"]).unwrap();
    let note = format!("read: {name} in the query is the API key of the security scheme {scheme}.");
    assert!(
        mounts.notes().iter().any(|it| it.starts_with(&note)),
        "{:?}",
        mounts.notes()
    );
    let (mut parts, ()) = at.body(()).unwrap().into_parts();
    let path = parts.uri.path().to_owned();
    let ask = |parts: &Parts| {
        let target = mounts.find(&parts.method, &path).one().unwrap();
        let keys = target.query_keys(parts);
        let keys: Vec<_> = keys.into_iter().map(|(a, b)| (a.to_owned(), b)).collect();
        (
            keys,
            target.decode(parts, &path, body, JsonLimits::default()),
        )
    };
    let value = |answer: Result<Option<JsonValue>, _>| answer.unwrap().unwrap().text().into_owned();
    let (keys, unsigned) = ask(&parts);
    assert_eq!((keys, value(unsigned)), (vec![], input.to_owned()));

    let bare = parts.uri.clone();
    let joint = if bare.query().is_some() { '&' } else { '?' };
    let mut sent = |query: String| {
        parts.uri = format!("{bare}{joint}{query}").parse().unwrap();
        ask(&parts)
    };
    let (keys, signed) = sent(format!("{name}=K%26+1"));
    assert_eq!(keys, [(scheme.to_owned(), "K& 1".to_owned())]);
    assert_eq!(value(signed), input);
    for (wrong, claims) in [
        (format!("{name}=SECRET%FF"), 0),
        (format!("{name}=SECRET&more=1"), 1),
        (format!("{name}=SECRET&{name}=SECRET"), 2),
    ] {
        let (keys, answer) = sent(wrong);
        assert_eq!(keys.len(), claims);
        let why = answer.unwrap_err();
        assert_eq!(why.status, StatusCode::BAD_REQUEST);
        assert!(!why.message.contains("SECRET"), "{why}");
    }
}

const A7: &str = r#"{"id":"A7"}"#;

fn ordinary_id(raw: &Value, location: &str) {
    let document = read(raw);
    let mounts = Mounts::new(&document, ["selected"]).unwrap();
    let target = mounts.find(&Method::GET, "/a").one().unwrap();
    let request = if location == "header" {
        Request::get("/a").header("X-Id", "A7")
    } else {
        Request::get("/a?X-ID=A7")
    };
    let (parts, ()) = request.body(()).unwrap().into_parts();
    let id = target
        .decode(&parts, "/a", b"", JsonLimits::default())
        .unwrap()
        .unwrap();
    assert_eq!(id.text(), r#"{"id":"A7"}"#);
}

#[test]
fn an_effective_api_key_makes_the_original_input_ambiguous() {
    for (version, kind) in EDITIONS {
        for location in ["query", "header"] {
            for required in [false, true] {
                let mut raw = keyed(version, kind, location, required);
                ambiguous_key(&raw);
                let api = &mut raw["sources"]["wire"]["data"]["document"];
                api["security"] = json!([]);
                api["components"]["securitySchemes"]["alias"] =
                    json!({"$ref":"#/components/securitySchemes/login"});
                api["paths"]["/a"]["get"]["security"] = json!([{},{"alias":[],"other":[]}]);
                ambiguous_key(&raw);
            }
        }
    }
}

#[test]
fn only_an_effective_api_key_in_the_same_field_conflicts() {
    for (version, kind) in EDITIONS {
        for location in ["query", "header"] {
            for replacement in [json!([]), json!([{}]), json!([{"other":[]}])] {
                let mut raw = keyed(version, kind, location, true);
                let signed = replacement == json!([{"other":[]}]);
                raw["sources"]["wire"]["data"]["document"]["paths"]["/a"]["get"]["security"] =
                    replacement;
                match location {
                    "query" if signed => {
                        let request = Request::get("/a?X-ID=A7");
                        query_key(&raw, ("other", "other"), request, b"", A7);
                    }
                    _ => ordinary_id(&raw, location),
                }
            }
            let mut raw = keyed(version, kind, location, true);
            let api = &mut raw["sources"]["wire"]["data"]["document"];
            api["components"]["securitySchemes"]["login"] = json!({"type":"http","scheme":"basic"});
            ordinary_id(&raw, location);
            for other in ["query", "header", "cookie"] {
                if other != location {
                    let mut raw = keyed(version, kind, location, true);
                    let api = &mut raw["sources"]["wire"]["data"]["document"];
                    api["components"]["securitySchemes"]["login"]["in"] = other.into();
                    match other {
                        "query" => {
                            let request = Request::get("/a").header("X-Id", "A7");
                            query_key(&raw, ("login", "X-Id"), request, b"", A7);
                        }
                        _ => ordinary_id(&raw, location),
                    }
                }
            }
        }
        let mut raw = keyed(version, kind, "query", true);
        let api = &mut raw["sources"]["wire"]["data"]["document"];
        api["components"]["securitySchemes"]["login"]["name"] = "x-id".into();
        let request = Request::get("/a?X-ID=A7");
        query_key(&raw, ("login", "x-id"), request, b"", A7);
    }
}

/// OA31-069 adds the key's pair to the query, whatever else the binding puts in the request.
#[test]
fn an_effective_query_api_key_is_named_and_left_out_of_the_input() {
    let partner = ("partner", "api_key");
    let x = r#"{"id":"x"}"#;
    let tag = || Request::get("/items?tag=x");
    for (version, kind) in EDITIONS {
        let mut signed = query(version, kind, "/items", "tag");
        let api = &mut signed["sources"]["wire"]["data"]["document"];
        api["components"]["securitySchemes"] = json!({
            "partner":{"type":"apiKey","in":"query","name":"api_key"},
            "staff":{"type":"http","scheme":"bearer"}
        });
        api["security"] = json!([{"partner":[]}]);
        query_key(&signed, partner, tag(), b"", x);
        for effective in [
            json!([{}, {"partner":[]}]),
            json!([{"staff":[]}, {"partner":[]}]),
            json!([{"partner":[], "staff":[]}]),
        ] {
            let mut raw = signed.clone();
            raw["sources"]["wire"]["data"]["document"]["paths"]["/items"]["get"]["security"] =
                effective;
            query_key(&raw, partner, tag(), b"", x);
        }
        for without in [json!([]), json!([{"staff":[]}])] {
            let mut raw = signed.clone();
            raw["sources"]["wire"]["data"]["document"]["paths"]["/items"]["get"]["security"] =
                without;
            let mounts = Mounts::new(&read(&raw), ["selected"]).unwrap();
            let target = mounts.find(&Method::GET, "/items").one().unwrap();
            let request = Request::get("/items?tag=x&api_key=K").body(()).unwrap();
            let (parts, ()) = request.into_parts();
            assert!(target.query_keys(&parts).is_empty());
            let answer = target.decode(&parts, "/items", b"", JsonLimits::default());
            assert!(answer.is_err());
        }

        // Nothing else needs to stand in the query or a header.
        let mut path = signed.clone();
        let item = json!({
            "parameters":[{"in":"path","name":"id","required":true,"schema":{"type":"string"}}],
            "get":{"responses":{"204":{"description":"None"}}}
        });
        path["sources"]["wire"]["data"]["document"]["paths"] = json!({"/items/{id}": item});
        path["bindings"]["selected"]["data"] =
            json!({"path":"/items/{id}","method":"get","input":{"path":{"id":"id"}}});
        query_key(&path, partner, Request::get("/items/x"), b"", x);
        for input in [json!(r#"{"body": $}"#), json!({"body":"*"})] {
            let mut body = signed.clone();
            body["sources"]["wire"]["data"]["document"]["paths"] = json!({"/items":{"post":{
                "requestBody":{"content":{"application/json":{}}},
                "responses":{"204":{"description":"None"}}
            }}});
            body["bindings"]["selected"]["data"] =
                json!({"path":"/items","method":"post","input":input});
            let request = Request::post("/items").header(header::CONTENT_TYPE, "application/json");
            query_key(&body, partner, request, x.as_bytes(), x);
        }
    }
}

/// These keys arrive outside everything that the binding maps. The host reads them itself.
#[test]
fn a_header_or_cookie_api_key_leaves_the_decoded_input_alone() {
    for (version, kind) in EDITIONS {
        for (place, name, field) in [
            ("header", "X-Key", ("X-Key", "K")),
            ("cookie", "session", ("Cookie", "session=K")),
        ] {
            let mut raw = query(version, kind, "/items", "tag");
            let api = &mut raw["sources"]["wire"]["data"]["document"];
            api["components"]["securitySchemes"]["partner"] =
                json!({"type":"apiKey","in":place,"name":name});
            api["security"] = json!([{"partner":[]}]);
            let mounts = Mounts::new(&read(&raw), ["selected"]).unwrap();
            let target = mounts.find(&Method::GET, "/items").one().unwrap();
            let request = Request::get("/items?tag=x").header(field.0, field.1);
            let (parts, ()) = request.body(()).unwrap().into_parts();
            let input = target
                .decode(&parts, "/items", b"", JsonLimits::default())
                .unwrap()
                .unwrap();
            assert_eq!(input.text(), r#"{"id":"x"}"#);
        }
    }
}

fn cookie_key(version: &str, kind: &str, location: &str, required: bool) -> Value {
    let mut raw = keyed(version, kind, location, required);
    let api = &mut raw["sources"]["wire"]["data"]["document"];
    api["paths"]["/a"]["parameters"][0]["name"] = "Cookie".into();
    api["components"]["securitySchemes"]["login"] =
        json!({"type":"apiKey","in":"cookie","name":"session"});
    api["security"] = json!([{}, {"login":[]}]);
    let name = if location == "header" {
        "cOOkie"
    } else {
        "Cookie"
    };
    raw["bindings"]["selected"]["data"]["input"] = json!({(location):{(name):"id"}});
    raw
}

#[test]
fn a_cookie_api_key_contributes_to_the_mapped_header_regardless_of_its_name() {
    for (version, kind) in EDITIONS {
        for required in [false, true] {
            let raw = cookie_key(version, kind, "header", required);
            let document = read(&raw);
            let errors = Mounts::new(&document, ["selected"])
                .err()
                .expect("a cookie pair can come from the elected alternative");
            assert!(
                errors.iter().any(|e| e.operation.as_deref() == Some("read")
                    && e.message.contains("cookie API key")
                    && e.message.contains("Cookie header")),
                "{errors:?}"
            );
        }
    }
}

/// OAS 3.1.2 §4.8.12.2.1 does not forbid a header parameter named `Cookie`, and OA31-072 sends
/// its value as supplied.
#[test]
fn an_existing_parameter_named_cookie_is_read_as_supplied() {
    for (version, kind) in EDITIONS {
        let query = cookie_key(version, kind, "query", true);
        let mut unrelated = cookie_key(version, kind, "header", true);
        unrelated["sources"]["wire"]["data"]["document"]["components"]["securitySchemes"]["login"] =
            json!({"type":"apiKey","in":"query","name":"Cookie"});
        let mut disabled = cookie_key(version, kind, "header", true);
        disabled["sources"]["wire"]["data"]["document"]["paths"]["/a"]["get"]["security"] =
            json!([]);
        for (raw, request, whole) in [
            (query, Request::get("/a?Cookie=theme%3Dblue"), false),
            (
                unrelated,
                Request::get("/a?Cookie=K").header("Cookie", "theme=blue"),
                true,
            ),
            (
                disabled,
                Request::get("/a").header("Cookie", "theme=blue"),
                true,
            ),
        ] {
            let mounts = Mounts::new(&read(&raw), ["selected"]).unwrap();
            let note = "read: id is the whole Cookie field";
            assert_eq!(
                mounts.notes().iter().any(|it| it.starts_with(note)),
                whole,
                "{:?}",
                mounts.notes()
            );
            let target = mounts.find(&Method::GET, "/a").one().unwrap();
            let (parts, ()) = request.body(()).unwrap().into_parts();
            let id = target
                .decode(&parts, "/a", b"", JsonLimits::default())
                .unwrap()
                .unwrap();
            assert_eq!(id.text(), r#"{"id":"theme=blue"}"#);
        }
    }
}

/// A scheme that this source does not hold could be any key. It matters where such a key could
/// also be a mapped parameter. Elsewhere the route is as clear as before (OA32-022, OA31-022).
#[test]
fn a_scheme_outside_the_source_blocks_only_what_it_could_supply() {
    let outside = "https://auth.example/schemes.json#/login";
    for (version, kind) in EDITIONS {
        // In 3.1 only a Reference Object can lead there. In 3.2 the name can be the reference.
        let named = if kind == KIND_31 { "login" } else { outside };
        let mut raw = query(version, kind, "/items", "tag");
        let api = &mut raw["sources"]["wire"]["data"]["document"];
        if kind == KIND_31 {
            api["components"]["securitySchemes"]["login"] = json!({"$ref":outside});
        }
        for security in [json!([{(named):[]}]), json!([{}, {(named):["read"]}])] {
            let mut mapped = raw.clone();
            mapped["sources"]["wire"]["data"]["document"]["security"] = security.clone();
            let errors = Mounts::new(&read(&mapped), ["selected"]).err().unwrap();
            assert_eq!(errors.len(), 1, "{errors:?}");
            for part in [named, "tag in the query", "API key"] {
                assert!(errors[0].message.contains(part), "{errors:?}");
            }

            for input in [json!(r#"{"body": $}"#), json!({"body":"*"})] {
                let mut body = mapped.clone();
                body["sources"]["wire"]["data"]["document"]["paths"] = json!({"/items":{"post":{
                    "requestBody":{"content":{"application/json":{}}},
                    "responses":{"204":{"description":"None"}}
                }}});
                body["bindings"]["selected"]["data"] =
                    json!({"path":"/items","method":"post","input":input});
                let mounts = Mounts::new(&read(&body), ["selected"]).unwrap();
                assert!(
                    mounts.notes().iter().any(|note| note.starts_with("read: ")
                        && note.contains(&format!("the security scheme {named} cannot be read"))),
                    "{:?}",
                    mounts.notes()
                );
                let target = mounts.find(&Method::POST, "/items").one().unwrap();
                let request = Request::post("/items")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer T");
                let (parts, ()) = request.body(()).unwrap().into_parts();
                let sent = br#"{"id":"x"}"#;
                let input = target
                    .decode(&parts, "/items", sent, JsonLimits::default())
                    .unwrap()
                    .unwrap();
                assert_eq!(input.bytes().as_ref(), sent);
            }
        }
    }
}

#[test]
fn a_local_api_key_uri_in_32_can_supply_an_effective_parameter() {
    let mut raw = keyed("3.2.1", KIND_32, "query", true);
    raw["sources"]["wire"]["data"]["document"]["security"] =
        json!([{"#/components/securitySchemes/login":[]}]);
    ambiguous_key(&raw);
    raw["sources"]["wire"]["data"]["document"]["security"] =
        json!([{"#/components/securitySchemes/other":[]}]);
    let key = ("#/components/securitySchemes/other", "other");
    query_key(&raw, key, Request::get("/a?X-ID=A7"), b"", A7);
    let schemes = &mut raw["sources"]["wire"]["data"]["document"]["components"]["securitySchemes"];
    schemes["other"]["in"] = "header".into();
    ordinary_id(&raw, "query");
}

#[test]
fn a_header_override_ignores_ascii_case_but_a_query_name_keeps_it() {
    for (version, kind) in EDITIONS {
        let mut raw = query(version, kind, "/a", "X-ID");
        let route = &mut raw["sources"]["wire"]["data"]["document"]["paths"]["/a"];
        route["parameters"] = json!([{"name":"X-ID","in":"header","schema":{"type":"integer"}}]);
        route["get"]["parameters"] =
            json!([{"name":"x-id","in":"header","required":true,"schema":{"type":"string"}}]);
        raw["bindings"]["selected"]["data"]["input"] = json!({"header":{"x-id":"id"}});
        let doc = read(&raw);
        let mounts = Mounts::new(&doc, ["selected"]).unwrap();
        let target = mounts.find(&Method::GET, "/a").one().unwrap();
        let (parts, ()) = Request::get("/a")
            .header("X-Id", "A7")
            .body(())
            .unwrap()
            .into_parts();
        let value = target
            .decode(&parts, "/a", b"", JsonLimits::default())
            .unwrap()
            .unwrap();
        assert_eq!(value.text(), r#"{"id":"A7"}"#);
        let (missing, ()) = Request::get("/a").body(()).unwrap().into_parts();
        assert!(
            target
                .decode(&missing, "/a", b"", JsonLimits::default())
                .is_err()
        );

        let route = &mut raw["sources"]["wire"]["data"]["document"]["paths"]["/a"];
        route["get"]["parameters"][0]["name"] = "X-ID".into();
        let duplicate =
            json!({"name":"x-id","in":"header","required":true,"schema":{"type":"string"}});
        route["get"]["parameters"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        assert!(Mounts::new(&read(&raw), ["selected"]).is_err());

        let mut raw = query(version, kind, "/a", "X-ID");
        raw["bindings"]["selected"]["data"]["input"] = json!({"query":{"x-id":"id"}});
        assert!(Mounts::new(&read(&raw), ["selected"]).is_err());
    }
}

// Selecting /status brings a second public description to this mount.
// Omitting one of its GET bindings does not disambiguate the caller's request.
#[test]
fn a_get_from_another_mounted_source_must_not_become_an_order_id() {
    for (version, kind) in EDITIONS {
        for explicit in [true, false] {
            for (path, item, conflict, escaped) in [
                (
                    "/orders/recent",
                    json!({"get":recent()}),
                    "/orders/recent",
                    "/orders/%72ecent",
                ),
                (
                    "/{account}/events",
                    json!({"parameters":[{"name":"account","in":"path","required":true,
                        "schema":{"type":"string"}}], "get":recent()}),
                    "/orders/events",
                    "/orders/%65vents",
                ),
            ] {
                let mut raw = orders(version, kind);
                let mut second = json!({"openapi":version,"info":{"title":"Status","version":"1"},
                    "paths":{"/status":{"get":recent()}, (path):item}});
                if explicit {
                    let servers = json!([{"url":"https://public.example/shop"}]);
                    raw["sources"]["wire"]["data"]["document"]["servers"] = servers.clone();
                    second["servers"] = servers;
                }
                raw["sources"]["second"] = json!({"kind":kind,"data":{"document":second}});
                raw["operations"]["status"] = json!({"input":false});
                raw["bindings"]["health"] = json!({"operation":"status","source":"second",
                    "data":{"path":"/status","method":"get","input":{}}});
                let doc = read(&raw);
                for keys in [["byId", "health"], ["health", "byId"]] {
                    let mounts = match Mounts::new(&doc, keys) {
                        Err(why) => {
                            assert!(!why.is_empty());
                            continue;
                        }
                        Ok(mounts) => mounts,
                    };
                    for target in [conflict, escaped] {
                        assert!(
                            mounts.find(&Method::GET, target).one().is_none(),
                            "{version} {keys:?} {path}: GET {target} could reach byId"
                        );
                    }
                    assert_eq!(
                        mounts
                            .find(&Method::GET, "/status")
                            .one()
                            .unwrap()
                            .binding(),
                        "health"
                    );
                    assert_eq!(
                        mounts
                            .find(&Method::GET, "/orders/7")
                            .one()
                            .unwrap()
                            .binding(),
                        "byId"
                    );
                }
            }
        }
    }
}

#[test]
fn an_unmounted_partial_template_must_be_provably_disjoint() {
    for (version, kind) in EDITIONS {
        for (template, disjoint) in [
            ("/reports/{name}.json", true),
            ("/orders/{name}.json", false),
            ("/%6Frders/{name}.json", false),
        ] {
            let mut raw = orders(version, kind);
            raw["sources"]["wire"]["data"]["document"]["paths"][template] = json!({
                "parameters":[{"name":"name","in":"path","required":true,"schema":{"type":"string"}}],
                "get":recent()});
            let doc = read(&raw);
            let result = Mounts::new(&doc, ["byId"]);
            if disjoint {
                assert!(
                    result
                        .unwrap()
                        .find(&Method::GET, "/orders/j.json")
                        .one()
                        .is_some()
                );
            } else if let Ok(mounts) = result {
                assert!(mounts.find(&Method::GET, "/orders/j.json").one().is_none());
            }
        }
    }
}

/// OAS 3.2 §4.8.2 permits a slash inside a parameter name. When a/b is j,
/// the path has the same number of segments as /orders/{id}.
#[test]
fn a_slash_inside_a_template_name_does_not_make_a_route_disjoint() {
    for (prefix, method, disjoint) in [
        ("reports", "get", true),
        ("orders", "post", true),
        ("orders", "get", false),
        ("%6Frders", "get", false),
    ] {
        let mut raw = orders("3.2.1", KIND_32);
        let template = format!("/{prefix}/{{a/b}}.json");
        raw["sources"]["wire"]["data"]["document"]["paths"][&template] = json!({
            "parameters":[{"name":"a/b","in":"path","required":true,"schema":{"type":"string"}}],
            (method):recent()});
        let doc = read(&raw);
        let mounts = Mounts::new(&doc, ["byId"]);
        let path = "/orders/j.json";
        if disjoint {
            let mounts = mounts.unwrap();
            let found = mounts.find(&Method::GET, path).one().unwrap();
            assert_eq!(found.binding(), "byId");
            let parts = Request::get(path).body(()).unwrap().into_parts().0;
            let input = found
                .decode(&parts, path, b"", JsonLimits::default())
                .unwrap()
                .unwrap();
            assert_eq!(input.text(), r#"{"id":"j.json"}"#);
        } else if let Ok(mounts) = mounts {
            assert!(
                mounts.find(&Method::GET, path).one().is_none(),
                "the unmounted {method} {template} can also name {path}"
            );
        }
    }
}

/// The same beside a delimiter in the fixed part, which is another text than its escape.
#[test]
fn a_slash_inside_a_template_name_leaves_an_escaped_delimiter_apart() {
    for (own, prefix, disjoint) in [
        ("or,ders", "or%2Cders", true),
        ("or,ders", "or,ders", false),
        ("or,ders", "%6Fr,ders", false),
        // A key can hold this character as itself, and a request cannot.
        ("%C3%A9", "é", false),
        ("%C3%A9", "e", true),
    ] {
        let raw = orders("3.2.1", KIND_32).to_string();
        let raw = raw.replace("/orders/{id}", &format!("/{own}/{{id}}"));
        let mut raw: Value = serde_json::from_str(&raw).unwrap();
        let template = format!("/{prefix}/{{a/b}}.json");
        raw["sources"]["wire"]["data"]["document"]["paths"][&template] = json!({
            "parameters":[{"name":"a/b","in":"path","required":true,"schema":{"type":"string"}}],
            "get":recent()});
        match Mounts::new(&read(&raw), ["byId"]) {
            Ok(mounts) => {
                assert!(disjoint, "{prefix}");
                let path = format!("/{own}/j.json");
                let found = mounts.find(&Method::GET, &path).one();
                assert_eq!(found.unwrap().binding(), "byId");
            }
            Err(why) => assert!(!disjoint, "{prefix}: {why:?}"),
        }
    }
}

#[test]
fn the_server_path_of_an_unmounted_operation_can_put_it_inside_the_template() {
    for (version, kind) in EDITIONS {
        for on_operation in [false, true] {
            for prefix in ["orders", "reports"] {
                let mut raw = orders(version, kind);
                let api = &mut raw["sources"]["wire"]["data"]["document"];
                api["servers"] = json!([{"url":"https://shop.example/shop"}]);
                let sibling = &mut api["paths"]["/recent"];
                *sibling = json!({"get":recent()});
                let scope = if on_operation {
                    &mut sibling["get"]
                } else {
                    sibling
                };
                scope["servers"] = json!([{"url":format!("https://shop.example/shop/{prefix}")}]);
                let doc = read(&raw);
                let routes = match Mounts::new(&doc, ["byId"]) {
                    Err(why) if prefix == "orders" => {
                        assert!(!why.is_empty());
                        continue;
                    }
                    result => result.unwrap(),
                };
                for id in ["7", "recent", "%72ecent"] {
                    let path = format!("/orders/{id}");
                    let found = routes.find(&Method::GET, &path).one();
                    if prefix == "orders" && id != "7" {
                        assert!(found.is_none(), "{version} {path} may be the recent orders");
                    } else {
                        assert_eq!(found.unwrap().binding(), "byId");
                    }
                }
            }
        }
    }
}

#[test]
fn empty_lists_inherit_the_mount_prefix_on_either_side() {
    for (version, kind) in EDITIONS {
        for selected in [false, true] {
            for root in [false, true] {
                for prefix in ["orders", "reports"] {
                    let mut raw = orders(version, kind);
                    let api = &mut raw["sources"]["wire"]["data"]["document"];
                    let base = json!([{"url":"https://shop.example/shop"}]);
                    let other = json!([{"url":format!("https://shop.example/shop/{prefix}")}]);
                    let (here, there) = if selected {
                        ("/orders/{id}", "/recent")
                    } else {
                        ("/recent", "/orders/{id}")
                    };
                    let (inherited, direct) = if selected {
                        (base, other)
                    } else {
                        (other, base)
                    };
                    api["paths"]["/recent"] = json!({"get":recent()});
                    api["paths"][there]["get"]["servers"] = direct;
                    if root {
                        api["servers"] = inherited;
                        api["paths"][here]["servers"] = json!([]);
                    } else {
                        api["paths"][here]["servers"] = inherited;
                    }
                    api["paths"][here]["get"]["servers"] = json!([]);
                    let doc = read(&raw);
                    let routes = Mounts::new(&doc, ["byId"]);
                    if prefix == "orders" {
                        // Both routes can own /shop/orders/recent.
                        assert!(
                            routes.is_err(),
                            "{version} selected={selected}, root={root}"
                        );
                    } else {
                        let mounted = routes.unwrap();
                        for path in ["/orders/recent", "/orders/7"] {
                            assert_eq!(
                                mounted.find(&Method::GET, path).one().unwrap().binding(),
                                "byId"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn remounting_one_address_keeps_the_exclusion_that_only_applies_there() {
    use openbindings_openapi_exposure::{Address, Edition, Exposures, Found, Place};

    let doc = read(&orders("3.2.1", KIND_32));
    let get = Place::at("GET", "/orders/{id}").except("id", &["recent"]);
    let post = Place::usual("order");
    let original = Exposures::new(&doc, [("order", post), ("order", get)], &[]).unwrap();
    let address = Address {
        server: "https://shop.example/shop".into(),
        ..Address::default()
    };
    for edition in [Edition::V31, Edition::V32] {
        let public = original.describe_for(&address, edition).unwrap();
        // POST still permits this id. An operation schema check cannot guard GET.
        let operation = public.document.operation("order").unwrap();
        assert!(!operation.input().unwrap().json().text().contains("not"));
        let routes = Mounts::new(&public.document, ["order.http-2"]).unwrap();
        for path in ["/orders/recent", "/orders/%72ecent"] {
            assert!(matches!(original.find(&Method::GET, path), Found::Nothing));
            assert!(routes.find(&Method::GET, path).one().is_none(), "{path}");
        }
        let path = "/orders/7";
        let target = routes.find(&Method::GET, path).one().unwrap();
        let parts = Request::get("/shop/orders/7")
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let input = target
            .decode(&parts, path, b"", JsonLimits::default())
            .unwrap()
            .unwrap();
        assert_eq!(input.text(), r#"{"id":"7"}"#);
    }
}

#[test]
fn a_fragment_is_not_part_of_the_path_on_the_wire() {
    for (version, kind) in EDITIONS {
        for (key, wire, free) in [
            (
                "/orders/recent#legacy",
                "/orders/recent",
                "/orders/recent%23legacy",
            ),
            (
                "/orders/recent%23legacy",
                "/orders/recent%23legacy",
                "/orders/recent",
            ),
            ("/orders/recent?view=all", "/orders/recent", "/orders/later"),
        ] {
            let mut raw = orders(version, kind);
            raw["sources"]["wire"]["data"]["document"]["paths"][key] = json!({"get":recent()});
            let doc = read(&raw);
            let routes = Mounts::new(&doc, ["byId"]).unwrap();
            assert!(
                routes.find(&Method::GET, wire).one().is_none(),
                "{version} {key}"
            );
            assert!(
                routes.find(&Method::GET, free).one().is_some(),
                "{version} {key}"
            );
        }
    }
}

#[test]
fn inheriting_the_same_servers_does_not_prove_the_same_prefix_was_chosen() {
    for (version, kind) in EDITIONS {
        for (second, conflict) in [
            ("https://shop.example/shop/orders", true),
            ("https://shop.example/shop/reports", false),
            ("https://other.example/shop", false),
        ] {
            for reversed in [false, true] {
                let mut raw = orders(version, kind);
                let api = &mut raw["sources"]["wire"]["data"]["document"];
                let mut urls = ["https://shop.example/shop", second];
                if reversed {
                    urls.reverse();
                }
                api["servers"] = json!(urls.map(|url| json!({"url":url})));
                api["paths"]["/recent"] = json!({"get":recent()});
                // Both operations inherit the list. A caller choosing /shop/orders
                // for /recent reaches the host serving /orders/{id} under /shop.
                let doc = read(&raw);
                let routes = match Mounts::new(&doc, ["byId"]) {
                    Err(why) if conflict => {
                        assert!(!why.is_empty());
                        continue;
                    }
                    result => result.unwrap(),
                };
                for id in ["7", "recent", "%72ecent"] {
                    let path = format!("/orders/{id}");
                    let found = routes.find(&Method::GET, &path).one();
                    if conflict && id != "7" {
                        assert!(found.is_none(), "{version} {urls:?} {path}");
                    } else {
                        assert_eq!(found.unwrap().binding(), "byId");
                    }
                }
            }
        }
    }
}
