//! The pair: what a caller sends by the generated description is what the operation
//! receives, and what the operation gives is what the caller receives.
mod support;
use openbindings_openapi_exposure::{Exposures, Found, Logins, Loss, Place};
use serde_json::{Value, json};
use support::*;

fn shop() -> openbindings::ConformantDocument {
    let text = json!({"type": "string"});
    document(json!({
        "getOrder": {"input": object(json!({"id": text}), &["id"]), "output": {"type": "object"}},
        "recentOrders": {"input": false},
        "searchOrders": {"input": object(json!({
            "tag": {"type": "array", "items": text, "minItems": 1}, "limit": {"type": "integer"},
            "open": {"type": "boolean"}, "above": {"type": "number"}}), &[])},
        "placeOrder": {"input": object(json!({
            "key": text, "shop": text, "lines": {"type": "array"}, "note": {"type": ["string", "null"]}}), &["key", "shop", "lines"])},
        "renameOrder": {"input": object(json!({"id": text, "order": {"type": ["object", "null"]}}), &["id", "order"])},
        "watchOrder": {"input": object(json!({"id": text}), &["id"])},
        "anything": {},
        "never": {"input": object(json!({}), &[]), "output": false},
    }))
}
fn places() -> Vec<(&'static str, Place)> {
    vec![
        (
            "getOrder",
            Place::at("GET", "/orders/{id}")
                .outcome(410)
                .fails("503", json!({"description": "Busy"})),
        ),
        ("recentOrders", Place::at("GET", "/orders/recent")),
        (
            "searchOrders",
            Place::at("GET", "/orders").accept(Loss::NoInput),
        ),
        (
            "placeOrder",
            Place::at("POST", "/shops/{shop}/orders")
                .header("Request-Key", "key")
                .success(201),
        ),
        (
            "renameOrder",
            Place::at("PUT", "/orders/{id}").body("order"),
        ),
        (
            "watchOrder",
            Place::at("GET", "/orders/{id}/events").events(),
        ),
        ("anything", Place::usual("anything")),
        ("never", Place::usual("never").empty(202)),
    ]
}
fn exposures() -> Exposures {
    set(&shop(), places()).unwrap()
}

/// `(operation, input)`, each to arrive as it is.
#[tokio::test]
async fn each_input_arrives_exactly() {
    let all = exposures();
    let same = [
        ("getOrder", r#"{"id":"7"}"#),
        ("getOrder", r#"{"id":"a/b?c#d%2F+ é"}"#),
        ("getOrder", r#"{"id":"events"}"#),
        ("searchOrders", r#"{"tag":["a,b","","c d"]}"#),
        ("searchOrders", r#"{"tag":["one"]}"#),
        (
            "searchOrders",
            r#"{"above":12345678901234567890.125,"limit":12345678901234567890,"open":false}"#,
        ),
        (
            "placeOrder",
            r#"{"key":"k 1","lines":[],"note":null,"shop":"s"}"#,
        ),
        ("placeOrder", r#"{"key":"","lines":[1e400],"shop":"é"}"#),
        ("renameOrder", r#"{"id":"7","order":null}"#),
        ("renameOrder", r#"{"id":"7","order":{"a":{}}}"#),
        ("anything", "null"),
        ("anything", "{}"),
        ("anything", "[]"),
        ("anything", "[[1]]"),
        ("anything", r#""text""#),
        ("anything", "false"),
        ("never", "{}"),
    ];
    for (operation, input) in same {
        assert_eq!(
            travels(&all, operation, Some(input)).await,
            Ok(Some(input.to_owned())),
            "{operation}"
        );
    }
    for operation in ["anything", "never", "recentOrders"] {
        assert_eq!(
            travels(&all, operation, None).await,
            Ok(None),
            "{operation}"
        );
    }
}

/// The loss that was accepted, and is named.
#[tokio::test]
async fn an_accepted_loss_is_what_happens_and_is_named() {
    let all = exposures();
    assert_eq!(
        travels(&all, "searchOrders", None).await,
        Ok(Some("{}".into()))
    );
    assert_eq!(
        travels(&all, "searchOrders", Some("{}")).await,
        Ok(Some("{}".into()))
    );
    let notes = all.notes().join("\n");
    assert!(
        notes.contains("searchOrders: accepted, a call without input arrives with {}"),
        "{notes}"
    );
    assert!(
        all.describe(&address())
            .unwrap()
            .notes
            .iter()
            .any(|note| note.contains("accepted"))
    );
}

#[tokio::test]
async fn what_cannot_be_said_is_refused_before_sending_and_named() {
    let all = exposures();
    let host = Host::new(&all, Gives::One(None));
    let described = all.describe(&address()).unwrap();
    for (input, code) in [
        (r#"{"id":""}"#, "path-segment-empty"),
        (r#"{"id":"."}"#, "path-dot-segment"),
        (r#"{"id":".."}"#, "path-dot-segment"),
        (r#"{"id":"recent"}"#, "path-concrete-collision"),
        ("{}", "parameter-required-absent"),
    ] {
        assert_eq!(
            call(&host, &described, "getOrder", Some(input))
                .await
                .error
                .as_deref(),
            Some(code),
            "{input}"
        );
    }
    // A header field cannot keep spaces at its ends, and holds no line end.
    for key in [" a", "a\\t", "a\\nb"] {
        let input = format!(r#"{{"key":"{key}","lines":[],"shop":"s"}}"#);
        let seen = call(&host, &described, "placeOrder", Some(&input)).await;
        assert_eq!(
            seen.error.as_deref(),
            Some("parameter-value-unsendable"),
            "{input}"
        );
    }
    assert!(host.sent.lock().unwrap().is_empty());
    let notes = all.notes().join("\n");
    assert!(
        notes.contains("getOrder: callers cannot send id as an empty text"),
        "{notes}"
    );
    assert!(notes.contains("/orders/recent"), "{notes}");
}

#[tokio::test]
async fn one_value_none_and_an_outcome_stay_apart() {
    let all = exposures();
    let described = all.describe(&address()).unwrap();
    let seen = async |operation: &str, input: &str, gives: Gives| {
        let host = Host::new(&all, gives);
        let seen = call(&host, &described, operation, Some(input)).await;
        assert_eq!(host.reached.lock().unwrap().len(), 1);
        seen
    };
    let good = |values: &[&str]| Seen {
        values: values.iter().map(|it| it.to_string()).collect(),
        error: None,
    };
    let id = r#"{"id":"7"}"#;
    assert_eq!(
        seen("getOrder", id, Gives::One(Some(json!({"n": 1})))).await,
        good(&[r#"{"n":1}"#])
    );
    assert_eq!(seen("getOrder", id, Gives::One(None)).await, good(&[]));
    assert_eq!(
        seen("getOrder", id, Gives::Outcome(410, json!({"gone": true}))).await,
        good(&[r#"{"gone":true}"#])
    );
    let failed = seen("getOrder", id, Gives::Fails(503)).await;
    assert_eq!(
        failed,
        Seen {
            values: vec![],
            error: Some("openbindings.openapi.status".into())
        }
    );
    assert_eq!(
        seen("anything", "1", Gives::One(Some(Value::Null))).await,
        good(&["null"])
    );
    assert_eq!(seen("never", "{}", Gives::One(None)).await, good(&[]));
}

/// A range or `default` beside a status that comes with a value. The kind reads the exact
/// status first, so a failure with it would be a success for the caller.
#[tokio::test]
async fn a_failure_never_arrives_as_a_value() {
    let status = |code: u16| http::StatusCode::from_u16(code).unwrap();
    let at = || Place::at("GET", "/orders/{id}").outcome(404);
    // The same where a success holds several values.
    for (range, place) in [
        ("4XX", at()),
        ("default", at()),
        ("4XX", at().events()),
        ("default", at().lines()),
    ] {
        let place = place.fails(range, json!({"description": "It did not work"}));
        let all = set(&shop(), vec![("getOrder", place)]).unwrap();
        let described = all.describe(&address()).unwrap();
        let said = format!("404 comes with a value, so no failure stated by {range} can have it");
        assert!(
            described.notes.iter().any(|note| note.contains(&said)),
            "{:?}",
            described.notes
        );
        let id = Some(r#"{"id":"7"}"#);
        let host = Host::new(&all, Gives::Fails(404));
        let failed = call(&host, &described, "getOrder", id).await;
        let error = Some("openbindings.openapi.status".to_owned());
        assert_eq!(
            failed,
            Seen {
                values: vec![],
                error
            }
        );
        let host = Host::new(&all, Gives::Outcome(404, json!({"gone": true})));
        let value = call(&host, &described, "getOrder", id).await;
        assert_eq!(
            value,
            Seen {
                values: vec![r#"{"gone":true}"#.into()],
                error: None
            }
        );

        let one = all.get("getOrder").unwrap();
        assert!(!one.declares(status(404)) && one.declares(status(405)));
        assert!(one.failure(failing(404, "", b"")).is_err());
        // Nor may a refusal have it, where a host brings a request to the wrong operation.
        let request = get(http::Method::GET, "/x");
        let why = one.decode(&request, "/elsewhere", b"", Default::default());
        assert_eq!(why.unwrap_err().status, status(400));
    }
}

/// `default` stands beside the successes and says nothing of them. A 3xx without a `Location`
/// is final, and so a failure for the caller (OA31-046, OA31-113).
#[tokio::test]
async fn only_what_callers_read_as_a_failure_is_declared_as_one() {
    let status = |code: u16| http::StatusCode::from_u16(code).unwrap();
    let place = Place::at("GET", "/orders/{id}");
    let place = place.fails("default", json!({"description": "It did not work"}));
    let all = set(&shop(), vec![("getOrder", place)]).unwrap();
    let one = all.get("getOrder").unwrap();
    for code in 100..700 {
        let failure = (300..600).contains(&code);
        assert_eq!(one.declares(status(code)), failure, "{code}");
        // The description says that a request refused here gets the reason as text.
        let answer = match code {
            400 => failing(code, "text/plain; charset=utf-8", b"No"),
            _ => failing(code, "", b""),
        };
        assert_eq!(one.failure(answer).is_ok(), failure, "{code}");
    }
    assert!(one.failure(failing(400, "", b"")).is_err());
    let text = one.failure(failing(304, "text/plain", b"No"));
    assert!(text.is_err(), "a 304 has no content");

    let host = Host::new(&all, Gives::Fails(302));
    let described = all.describe(&address()).unwrap();
    let seen = call(&host, &described, "getOrder", Some(r#"{"id":"7"}"#)).await;
    let error = Some("openbindings.openapi.status".to_owned());
    assert_eq!(
        seen,
        Seen {
            values: vec![],
            error
        }
    );
}

/// Values that an evaluator could unwrap or drop.
#[tokio::test]
async fn several_values_arrive_one_by_one_and_a_cut_is_a_failure() {
    let values = vec![
        json!([]),
        json!([1]),
        json!([[2]]),
        Value::Null,
        json!(false),
        json!("a\nb\u{2028}"),
        json!({"a": {}}),
        json!(""),
    ];
    let wanted: Vec<_> = values.iter().map(|it| it.to_string()).collect();
    let document = shop();
    for place in [
        Place::at("GET", "/watch/{id}").lines(),
        Place::at("GET", "/watch/{id}").events(),
    ] {
        let all = set(&document, vec![("watchOrder", place)]).unwrap();
        use openbindings_openapi_exposure::Edition;
        for edition in [Edition::V31, Edition::V32] {
            let described = all.describe_for(&address(), edition).unwrap();
            for whole in [true, false] {
                let host = Host::new(&all, Gives::Many(values.clone(), whole));
                let seen = call(&host, &described, "watchOrder", Some(r#"{"id":"7"}"#)).await;
                assert_eq!(seen.values, wanted);
                assert_eq!(seen.error.is_none(), whole, "{seen:?}");
            }
            let host = Host::new(&all, Gives::Many(vec![], true));
            assert_eq!(
                call(&host, &described, "watchOrder", Some(r#"{"id":"7"}"#)).await,
                Seen {
                    values: vec![],
                    error: None
                }
            );
        }
    }
}

/// One operation at two addresses, each with a binding of its own.
#[tokio::test]
async fn an_operation_can_have_several_addresses() {
    let second = Place::at("GET", "/orders/{id}").except("id", &["x"]);
    let all = set(
        &shop(),
        vec![("getOrder", Place::usual("getOrder")), ("getOrder", second)],
    )
    .unwrap();
    let described = all.describe(&address()).unwrap();
    for (binding, sent) in [
        ("getOrder.http", "/shop/getOrder"),
        ("getOrder.http-2", "/shop/orders/7"),
    ] {
        assert!(all.iter().any(|one| one.binding() == binding));
        let host = Host::new(&all, Gives::One(None));
        let seen = call_with(
            &host,
            &described.document,
            binding,
            Some(r#"{"id":"7"}"#),
            None,
        )
        .await;
        assert_eq!(
            (seen.error, host.sent.lock().unwrap().clone()),
            (None, vec![sent.to_owned()])
        );
    }
    let preferred = |binding: &str| {
        let read = serde_json::from_str::<Value>(&described.document.value().text()).unwrap();
        read["bindings"][binding]["preference"].clone()
    };
    assert_eq!(
        (preferred("getOrder.http"), preferred("getOrder.http-2")),
        (json!(0), json!(-1))
    );
    // Only one of them never takes x, so the operation still does.
    let operation = described.document.operation("getOrder").unwrap();
    assert!(!operation.input().unwrap().json().text().contains("not"));
    let ids =
        |path: &str, method: &str| described.openapi["paths"][path][method]["operationId"].clone();
    assert_eq!(
        (ids("/getOrder", "post"), ids("/orders/{id}", "get")),
        (json!("getOrder"), Value::Null)
    );
}

/// A person who reads the OpenAPI document sees each member at its place, and only there.
#[test]
fn the_body_is_described_without_the_members_that_stand_elsewhere() {
    let openapi = exposures().describe(&address()).unwrap().openapi;
    let body = &openapi["paths"]["/shops/{shop}/orders"]["post"]["requestBody"]["content"]["application/json"]
        ["schema"];
    let required = |path: &str| openapi["paths"][path]["post"]["requestBody"]["required"].clone();
    // One needs `lines`, and the other takes anything, no input too.
    assert_eq!(
        (required("/shops/{shop}/orders"), required("/anything")),
        (json!(true), json!(false))
    );
    let note = json!({"type": ["string", "null"]});
    assert_eq!(
        *body,
        json!({"type": "object", "properties": {"lines": {"type": "array"}, "note": note}, "required": ["lines"], "additionalProperties": false})
    );
}

/// What the OpenAPI document can say of a schema it says. The author accepts the rest.
#[tokio::test]
async fn no_part_of_a_schema_is_left_out_silently() {
    let text = json!({"type": "string"});
    let with = |more: Value| {
        let mut input = object(
            json!({"id": {"$ref": "#/schemas/Id"}, "note": text}),
            &["id"],
        );
        input
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        json!({"input": input})
    };
    let document = conformant(&json!({
        "openbindings": "0.2.0", "name": "Shop",
        "schemas": {"Id": {"type": "string", "maxLength": 9}, "Big": {"type": "object", "properties": {"id": {"$ref": "#/schemas/Id"}}}},
        "operations": {
            "one": {"input": object(json!({"id": {"$ref": "#/schemas/Id"}, "b": {"$ref": "#/schemas/Big"}}), &["id", "b"])},
            "far": {"input": object(json!({"id": text, "b": {"$ref": "https://schemas.example/b"}}), &["id", "b"])},
            "rest": with(json!({"title": "T", "propertyNames": {"maxLength": 9}, "minProperties": 2, "oneOf": [true], "not": {"required": ["note", "x"]}})),
            "patterns": with(json!({"patternProperties": {"^x": text}})),
            "query": with(json!({"maxProperties": 1})),
            "watch": {"input": false, "output": {"$ref": "#/schemas/Big"}},
        }
    }));
    let places = vec![
        ("one", Place::at("PUT", "/one/{id}").body("b")),
        ("far", Place::at("PUT", "/far/{id}").body("b")),
        ("rest", Place::at("POST", "/rest/{id}")),
        ("patterns", Place::at("POST", "/patterns/{id}")),
        ("query", Place::at("GET", "/query").accept(Loss::Constraint)),
        ("watch", Place::at("GET", "/watch").events()),
    ];
    let why = reasons(set(&document, vec![("query", Place::at("GET", "/query"))]));
    assert_eq!(
        why,
        "query: this package finds no part of the request that can say the input's maxProperties, as the members stand in several parts. Accept Loss::Constraint, or choose another place (a limit of this package)"
    );
    let all = set(&document, places).unwrap();
    let described = all
        .describe_for(&address(), openbindings_openapi_exposure::Edition::V31)
        .unwrap();
    let paths = &described.openapi["paths"];
    let body = |of: &Value| of["requestBody"]["content"]["application/json"]["schema"].clone();
    let id = json!({"$ref": "#/components/schemas/Id"});
    let one = &paths["/one/{id}"]["put"];
    assert_eq!(
        (&one["parameters"][0]["schema"], body(one)),
        (&id, json!({"$ref": "#/components/schemas/Big"}))
    );
    let schemas = &described.openapi["components"]["schemas"];
    assert!(schemas["Id"]["maxLength"] == 9 && schemas["Big"]["properties"]["id"] == id);
    let note = json!({"note": text});
    assert_eq!(
        body(&paths["/rest/{id}"]["post"]),
        json!({"type": "object", "properties": note, "additionalProperties": false, "propertyNames": {"maxLength": 9}, "minProperties": 1, "not": {"required": ["note", "x"]}})
    );
    assert_eq!(paths["/rest/{id}"]["post"]["requestBody"]["required"], true);
    assert_eq!(
        body(&paths["/patterns/{id}"]["post"]),
        json!({"type": "object", "properties": {"note": text, "id": false}, "patternProperties": {"^x": text}, "additionalProperties": false})
    );
    assert_eq!(
        body(&paths["/far/{id}"]["put"]),
        json!({"$ref": "https://schemas.example/b"})
    );
    let named = |start: &str, words: &[&str]| {
        let mut notes = described
            .notes
            .iter()
            .filter(|note| note.starts_with(start));
        assert!(
            notes.any(|note| note.contains("not in the OpenAPI document")
                && words.iter().all(|word| note.contains(word))),
            "{start} {words:?}: {:?}",
            described.notes
        );
    };
    named("rest: ", &["title"]);
    assert!(
        !described
            .notes
            .iter()
            .any(|note| note.contains("minProperties"))
    );
    named("watch: ", &["each value"]);
    let accepted = "query: accepted, this package finds no part of the request that can say the input's maxProperties";
    assert!(described.notes.iter().any(|it| it.starts_with(accepted)));
    let left = |note: &&String| note.contains("not in the OpenAPI document");
    assert_eq!(
        described.notes.iter().filter(left).count(),
        2,
        "{:?}",
        described.notes
    );
    let input = r#"{"b":{"id":"x"},"id":"7"}"#;
    assert_eq!(
        travels(&all, "one", Some(input)).await,
        Ok(Some(input.into()))
    );
}

/// One schema has an identifier of its own, and the name of the other only begins alike.
#[test]
fn like_names_are_not_taken_for_one_another() {
    for (whole, own) in [("Big", "BigOther"), ("BigOther", "Big")] {
        let document = conformant(&json!({
            "openbindings": "0.2.0", "name": "Shop",
            "schemas": {
                (whole): {"type": "object"},
                (own): {"$id": "https://schemas.example/own", "$ref": "#/$defs/a", "$defs": {"a": {"type": "string"}}},
            },
            "operations": {
                "one": {"output": {"$ref": format!("#/schemas/{whole}")}},
                "two": {"output": {"$ref": format!("#/schemas/{own}")}},
            },
        }));
        let places = vec![("one", Place::usual("one")), ("two", Place::usual("two"))];
        let described = set(&document, places)
            .unwrap()
            .describe(&address())
            .unwrap();
        let schemas = &described.openapi["components"]["schemas"];
        assert_eq!(
            *schemas,
            json!({
                (whole): {"type": "object"},
                (own): {"$id": "https://schemas.example/own", "$ref": "#/$defs/a", "$defs": {"a": {"type": "string"}}},
            })
        );
        for (path, name) in [("/one", whole), ("/two", own)] {
            let answer = &described.openapi["paths"][path]["post"]["responses"]["200"];
            assert_eq!(
                answer["content"]["application/json"]["schema"],
                json!({"$ref": format!("#/components/schemas/{name}")})
            );
        }
        assert!(described.notes.is_empty(), "{:?}", described.notes);
    }
}

/// An item with line ends between its tokens, and a number no double holds.
#[test]
fn an_item_is_one_line() {
    let all = exposures();
    let value = openbindings::JsonValue::parse("{\n\"a\":\r\n 1.10 }").unwrap();
    assert_eq!(
        all.get("watchOrder").unwrap().item(&value).unwrap(),
        b"data: { \"a\":   1.10 }\n\n"
    );
    let single = all.get("getOrder").unwrap();
    assert!(!single.several() && single.item(&value).is_err());
}

#[test]
fn every_status_is_declared_where_it_can_come_and_no_other_is_answered() {
    let all = exposures();
    let openapi = all.describe(&address()).unwrap().openapi;
    let statuses = |path: &str, method: &str| -> Vec<String> {
        openapi["paths"][path][method]["responses"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    };
    assert_eq!(
        statuses("/orders/{id}", "get"),
        ["200", "204", "400", "410", "503"]
    );
    assert_eq!(statuses("/orders/recent", "get"), ["200", "204", "400"]);
    assert_eq!(
        statuses("/shops/{shop}/orders", "post"),
        ["201", "204", "400", "415"]
    );
    assert_eq!(statuses("/orders/{id}/events", "get"), ["200", "400"]);
    assert_eq!(statuses("/never", "post"), ["202", "400", "415"]);
    let status = |code: u16| http::StatusCode::from_u16(code).unwrap();
    let (order, never) = (all.get("getOrder").unwrap(), all.get("never").unwrap());
    assert!(order.failure(failing(503, "", b"")).is_ok());
    // It is declared without content.
    let text = order.failure(failing(503, "text/plain", b"Busy"));
    assert!(text.unwrap_err().to_string().contains("has no content"));
    assert!(order.failure(failing(500, "", b"")).is_err());
    assert!(
        order.failure(failing(410, "", b"")).is_err(),
        "callers would read it as a value"
    );
    assert!(
        order
            .outcome(status(503), &openbindings::JsonValue::null())
            .is_err()
    );
    assert!(order.start().is_err());
    assert!(
        never
            .answer(Some(&openbindings::JsonValue::null()))
            .is_err()
    );
    assert!(all.get("watchOrder").unwrap().answer(None).is_err());
}

#[test]
fn requests_that_say_no_input_are_refused_with_a_declared_status() {
    let all = exposures();
    let limits = openbindings::JsonLimits::default;
    let post = |target: &str, media: &str| {
        let made = http::Request::post(target)
            .header("content-type", media)
            .header("Request-Key", "k")
            .body(());
        made.unwrap().into_parts().0
    };
    let search = |target: &str| {
        all.get("searchOrders")
            .unwrap()
            .decode(&get(http::Method::GET, target), "/orders", b"", limits())
            .unwrap_err()
    };
    let path = |path: &str| {
        let parts = get(http::Method::GET, "/x");
        let Found::One(one) = all.find(&parts.method, path) else {
            panic!("{path} is an order's address")
        };
        one.decode(&parts, path, b"", limits()).unwrap_err()
    };
    let order = |body: &[u8], media: &str| {
        let one = all.get("placeOrder").unwrap();
        one.decode(&post("/x", media), "/shops/s/orders", body, limits())
            .unwrap_err()
    };
    let json = "application/json";
    let cases = [
        (search("/x?limit=SECRET"), 400),
        (search("/x?limit=1&limit=2"), 400),
        (search("/x?SECRET=1"), 400),
        (search("/x?tag=%ff"), 400),
        (search("/x?tag=%ZZ"), 400),
        (search("/x?tag=a%4"), 400),
        (search("/x?%ZZ=1"), 400),
        (path("/orders/%ff"), 400),
        (path("/orders/%ZZ"), 400),
        (path("/orders/a%"), 400),
        (path("/orders/%%341"), 400),
        (order(b"{", json), 400),
        (order(b"[1]", json), 400),
        (order(b"", json), 400),
        (order(br#"{"lines":1,"lines":2}"#, json), 400),
        (order(br#"{"key":"SECRET"}"#, json), 400),
        (order(b"SECRET", "text/plain"), 415),
        (
            all.get("renameOrder")
                .unwrap()
                .decode(&post("/x", json), "/orders/7", b"", limits())
                .unwrap_err(),
            400,
        ),
        (
            all.get("getOrder")
                .unwrap()
                .decode(&post("/x", json), "/orders/7", b"{}", limits())
                .unwrap_err(),
            400,
        ),
    ];
    for (why, status) in cases {
        assert_eq!(why.status.as_u16(), status, "{why}");
        assert!(!why.to_string().contains("SECRET"), "{why}");
        assert!(all.iter().any(|one| one.declares(why.status)));
    }
}

#[test]
fn a_path_finds_its_operation() {
    let all = exposures();
    let found = |method: http::Method, path: &str| match all.find(&method, path) {
        Found::One(one) => one.operation().to_owned(),
        Found::Method(methods) => format!("{methods:?}"),
        Found::Nothing => "nothing".into(),
    };
    use http::Method;
    assert_eq!(found(Method::GET, "/orders/recent"), "recentOrders");
    assert_eq!(found(Method::GET, "/orders/rec%65nt"), "recentOrders");
    assert_eq!(found(Method::PUT, "/orders/recent"), "renameOrder");
    assert_eq!(found(Method::GET, "/orders/a%2fevents"), "getOrder");
    assert_eq!(found(Method::HEAD, "/orders"), "[GET]");
    // Two operations answer GET there, and `Allow` names it once.
    assert_eq!(found(Method::DELETE, "/orders/recent"), "[GET, PUT]");
    assert_eq!(found(Method::GET, "/orders/"), "nothing");
    assert_eq!(found(Method::GET, "/orders/7/"), "nothing");
}

/// RFC 3986 section 2.2: a delimiter and the same character in a triple are two texts, also
/// where a template meets fixed text. A caller that sends `a` as the id writes `/x/a,z`.
#[test]
fn a_delimiter_in_fixed_text_is_not_its_escape() {
    let with = json!({"input": object(json!({"id": {"type": "string"}}), &["id"])});
    let none = json!({"input": false});
    let both = |one: &str, two: &str| {
        let first = if one.contains('{') { &with } else { &none };
        let document = document(json!({"one": first, "two": none}));
        let (one, two) = (Place::at("GET", one), Place::at("GET", two));
        set(&document, vec![("one", one), ("two", two)])
    };
    for first in ["/x/{id},z", "/x/a,z"] {
        let all = both(first, "/x/a%2Cz").unwrap();
        assert!(!all.notes().iter().any(|it| it.contains("cannot ask for")));
        for (path, name) in [
            ("/x/a,z", "one"),
            ("/x/%61,z", "one"),
            ("/x/a%2Cz", "two"),
            ("/x/a%2cz", "two"),
        ] {
            let found = all.find(&http::Method::GET, path).one();
            assert_eq!(found.unwrap().operation(), name, "{path}");
        }
    }
    // The same text in another spelling is one path still.
    let same = both("/x/%61%2cz", "/x/a%2Cz");
    assert!(same.is_err());
    // And a template that a fixed path does fit is named.
    // One that callers never write for a value is not: they send the id `a,z` as `a%2Cz`.
    for (one, two, meets) in [
        ("/x/{id}%2cz", "/x/a%2Cz", true),
        ("/x/{id}", "/x/a%2Cz", true),
        ("/x/{id}", "/x/a,z", false),
    ] {
        let met = both(one, two).unwrap();
        let noted = met.notes().iter().any(|it| it.contains("cannot ask for"));
        assert_eq!(noted, meets, "{one} and {two}: {:?}", met.notes());
    }
}

/// The supplier's side of the OBI stays with the host, also where a schema is shared.
#[test]
fn nothing_of_the_supplier_is_published() {
    let private = json!({
        "openbindings": "0.2.0", "name": "Shop", "x-owner": "SECRET",
        "schemas": {"Order": {"type": "object", "properties": {"next": {"$ref": "#/schemas/Order"}, "of": {"$ref": "#/schemas/a~1b"}}},
            "a/b": {"type": "string"}, "Unused": {"description": "SECRET"}},
        "operations": {
            "getOrder": {"x-note": "SECRET", "input": object(json!({"id": {"type": "string"}}), &["id"]), "output": {"$ref": "#/schemas/Order"}},
            "hidden": {"description": "SECRET"}},
        "sources": {"db": {"kind": "example.db", "data": {"url": "http://10.0.0.1/SECRET"}}},
        "bindings": {"getOrder.db": {"operation": "getOrder", "source": "db", "data": {"token": "SECRET"}}},
    });
    let all = set(
        &conformant(&private),
        vec![("getOrder", Place::at("GET", "/orders/{id}"))],
    )
    .unwrap();
    let described = all.describe(&address()).unwrap();
    let text = described.document.value().text().into_owned();
    assert!(
        !text.contains("SECRET") && !text.contains("10.0.0.1"),
        "{text}"
    );
    assert_eq!(described.document.bindings().unwrap().len(), 1);
    assert!(text.contains(r##""$ref":"#/schemas/Order""##));
    // OpenAPI has no component of that name, so its document has another one, and says so.
    let schemas = &described.openapi["components"]["schemas"];
    assert_eq!(schemas["a_2Fb"], json!({"type": "string"}));
    assert_eq!(
        schemas["Order"]["properties"]["of"],
        json!({"$ref": "#/components/schemas/a_2Fb"})
    );
    assert!(
        described.notes.iter().any(|note| note.contains("a/b")),
        "{:?}",
        described.notes
    );
}

/// The whole input is the body at a path of the author's choice, and no input is not `{}`.
#[tokio::test]
async fn the_whole_input_can_be_the_body_at_any_path() {
    let input = object(json!({"note": {}}), &[]);
    let document = document(json!({"note": {"input": input}}));
    for method in ["POST", "PUT", "PATCH"] {
        let all = set(&document, vec![("note", Place::at(method, "/notes/all"))]).unwrap();
        let described = all.describe(&address()).unwrap();
        for input in [None, Some("{}"), Some(r#"{"note":null}"#)] {
            let host = Host::new(&all, Gives::One(None));
            let seen = call(&host, &described, "note", input).await;
            assert_eq!(seen.error, None);
            let reached = host.reached.lock().unwrap();
            assert_eq!(
                reached[0]
                    .1
                    .as_ref()
                    .map(|it| it.text().into_owned())
                    .as_deref(),
                input
            );
        }
    }
}

/// A schema elsewhere is never fetched, and a place that needs its type is refused.
#[test]
fn a_schema_outside_the_document_is_not_followed() {
    let with = |target: &str| {
        document(json!({"note": {"input": object(json!({"a": {"$ref": target}}), &["a"])}}))
    };
    let absolute = with("https://schemas.example/common.json");
    let described = set(&absolute, vec![("note", Place::usual("note"))])
        .unwrap()
        .describe(&address())
        .unwrap();
    assert!(
        described
            .document
            .value()
            .text()
            .contains("https://schemas.example/common.json")
    );
    let body = &described.openapi["paths"]["/note"]["post"]["requestBody"];
    assert_eq!(
        body["content"]["application/json"]["schema"],
        object(
            json!({"a": {"$ref": "https://schemas.example/common.json"}}),
            &["a"]
        )
    );
    assert!(described.notes.is_empty(), "{:?}", described.notes);
    let why = reasons(set(&absolute, vec![("note", Place::at("GET", "/x"))]));
    assert!(
        why.contains("https://schemas.example/common.json is not in this document"),
        "{why}"
    );
}

/// A sign-in is described, and a caller without it sends nothing.
#[tokio::test]
async fn a_sign_in_is_described_and_never_checked() {
    let all = set(
        &shop(),
        vec![("getOrder", Place::at("GET", "/orders/{id}"))],
    )
    .unwrap();
    let scheme = json!({"type": "http", "scheme": "bearer"});
    let all = all.logins(Logins::one("caller", scheme)).unwrap();
    let described = all.describe(&address()).unwrap();
    let host = Host::new(&all, Gives::One(None));
    let seen = call(&host, &described, "getOrder", Some(r#"{"id":"7"}"#)).await;
    assert_eq!(seen.error.as_deref(), Some("CONTEXT_REQUIRED"));
    assert!(host.sent.lock().unwrap().is_empty());
    let context = json!({"credentials": {"https://shop.example": {"caller": "SECRET"}}});
    let context = openbindings_invocation::Context::new(
        openbindings::JsonValue::parse(context.to_string())
            .unwrap()
            .try_into()
            .unwrap(),
    )
    .unwrap();
    let seen = call_with(
        &host,
        &described.document,
        "getOrder.http",
        Some(r#"{"id":"7"}"#),
        Some(context),
    )
    .await;
    assert_eq!(seen.error, None);
    assert_eq!(host.reached.lock().unwrap().len(), 1);
}

/// A described sign-in without a described 401 would first show when a caller's key is wrong.
#[test]
fn a_sign_in_without_a_401_is_named() {
    let refused = || json!({"description": "No sign-in"});
    let get = |path: &str| Place::at("GET", path);
    let named = |places: Vec<(&'static str, Place)>, sign_in: bool| {
        let all = set(&shop(), places).unwrap();
        let scheme = json!({"type": "http", "scheme": "bearer"});
        let all = match sign_in {
            true => all.logins(Logins::one("caller", scheme)).unwrap(),
            false => all,
        };
        let notes = all.describe(&address()).unwrap().notes;
        assert!(all.notes().iter().all(|note| !note.contains("401")));
        let notes = notes.into_iter().filter(|note| note.contains("401"));
        (notes.collect::<Vec<_>>(), all)
    };
    let (notes, all) = named(vec![("getOrder", get("/orders/{id}"))], true);
    assert_eq!(notes.len(), 1, "{notes:?}");
    let said =
        "getOrder: a sign-in is described, and no failure with status 401 at GET /orders/{id}.";
    assert!(notes[0].starts_with(said), "{notes:?}");
    // This is the error that the note foretells.
    let one = all.iter().next().unwrap();
    assert!(one.failure(failing(401, "", b"")).is_err());

    assert!(
        named(vec![("getOrder", get("/orders/{id}"))], false)
            .0
            .is_empty()
    );
    for status in ["401", "4XX", "default"] {
        let place = get("/orders/{id}").fails(status, refused());
        assert!(
            named(vec![("getOrder", place)], true).0.is_empty(),
            "{status}"
        );
    }
    // Only the operation that lacks it.
    let places = vec![
        ("getOrder", get("/orders/{id}").fails("401", refused())),
        ("searchOrders", Place::usual("searchOrders")),
    ];
    let (notes, _) = named(places, true);
    assert!(
        notes.len() == 1 && notes[0].starts_with("searchOrders: "),
        "{notes:?}"
    );
}
