//! The pair: what a caller sends by the generated description is what the operation
//! receives, and what the operation gives is what the caller receives.
mod support;
use openbindings_openapi_exposure::{Address, Exposures, Found, Loss, Place};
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
        let described = all.describe(&address()).unwrap();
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
        json!({"type": "object", "properties": {"lines": {"type": "array"}, "note": note}, "required": ["lines"]})
    );
}

/// An item with line ends between its tokens, and a number no double holds.
#[test]
fn an_item_is_one_line() {
    let all = exposures();
    let value = openbindings::JsonValue::parse("{\n\"a\":\r\n 1.10 }").unwrap();
    assert_eq!(
        all.get("watchOrder").unwrap().item(&value),
        b"data: { \"a\":   1.10 }\n\n"
    );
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
    assert!(order.failure(status(503), "text/plain", vec![]).is_ok());
    assert!(order.failure(status(500), "text/plain", vec![]).is_err());
    assert!(
        order.failure(status(410), "text/plain", vec![]).is_err(),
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
    assert_eq!(found(Method::GET, "/orders/"), "nothing");
    assert_eq!(found(Method::GET, "/orders/7/"), "nothing");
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
    // OpenAPI has no component of that name, so its document says less, and a note says so.
    assert!(
        described.notes.iter().any(|note| note.contains("a~1b")),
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
    assert!(!described.openapi.to_string().contains("schemas.example"));
    assert!(
        described
            .notes
            .iter()
            .any(|note| note.contains("not in the OpenAPI document")),
        "{:?}",
        described.notes
    );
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
    let at = Address {
        sign_in: Some(("caller".into(), scheme)),
        ..address()
    };
    let described = all.describe(&at).unwrap();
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
