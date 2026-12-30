//! What is not offered, and whose limit each reason names.
mod support;
use openbindings_openapi_exposure::{Address, Logins, Loss, Place, clashes};
use serde_json::{Value, json};
use support::*;

const PART: &str = "(a limit of this package)";
const OPENAPI: &str = "(a limit of OpenAPI)";
const KIND: &str = "(a limit of the OpenAPI kind)";
const MAPPING: &str = "(to be settled in the mapping)";

/// An operation `one` with this input, at a place.
fn refused(input: Value, place: Place) -> String {
    reasons(set(
        &document(json!({"one": {"input": input}})),
        vec![("one", place)],
    ))
}
#[track_caller]
fn says(text: &str, words: &str, limit: &str) {
    assert!(
        text.lines()
            .any(|line| line.contains(words) && line.ends_with(limit)),
        "wanted {words:?} {limit}, got:\n{text}"
    );
}

#[test]
fn each_shape_is_refused_by_name() {
    let text = || json!({"type": "string"});
    let with = |schema: Value| object(json!({"a": schema}), &["a"]);
    let get = || Place::at("GET", "/x");
    says(
        &refused(with(json!({"type": "object"})), get()),
        "a cannot stand in the query: it is of type object",
        PART,
    );
    says(
        &refused(
            with(json!({"type": "array", "items": {"type": "object"}})),
            get(),
        ),
        "its items are not all strings",
        PART,
    );
    says(
        &refused(with(json!({"type": ["string", "integer"]})), get()),
        "does not state one type",
        PART,
    );
    says(
        &refused(
            with(json!({"type": "array", "items": text(), "minItems": 1})),
            Place::at("GET", "/x/{a}"),
        ),
        "a is a list",
        PART,
    );
    says(
        &refused(
            with(json!({"type": "array", "items": text(), "minItems": 1})),
            get().header("A", "a"),
        ),
        "a is a list",
        PART,
    );
    says(
        &refused(
            object(json!({"a": text()}), &[]),
            Place::at("GET", "/x/{a}"),
        ),
        "a path cannot leave it out",
        OPENAPI,
    );
    says(
        &refused(with(text()), get().header("Authorization", "a")),
        "a cannot be the header field Authorization",
        OPENAPI,
    );
    for (name, limit) in [
        ("Content-Length", KIND),
        ("accept-encoding", KIND),
        ("Host", KIND),
        ("TE", KIND),
        ("Proxy-Authorization", KIND),
        ("Content-Encoding", PART),
        ("Cookie", PART),
        ("cookie", PART),
        ("cOOkie", PART),
        ("Request Key", MAPPING),
    ] {
        says(
            &refused(with(text()), get().header(name, "a")),
            &format!("a cannot be the header field {name}"),
            limit,
        );
    }
    says(
        &refused(with(text()), get().header("Cookie", "a")),
        "it holds every cookie of the site. Place::cookie takes one of them",
        PART,
    );
    says(
        &refused(with(text()), get().header("B", "b")),
        "does not name b",
        MAPPING,
    );
    says(
        &refused(with(text()), get().query("a", "a").header("A", "a")),
        "a has two places",
        PART,
    );
    says(
        &refused(with(text()), Place::at("TRACE", "/x").body("a")),
        "a body cannot be sent: the kind sends none with TRACE",
        KIND,
    );
    says(
        &refused(with(text()), Place::at("CONNECT", "/x")),
        "CONNECT opens a tunnel",
        KIND,
    );
    says(
        &refused(with(text()), Place::at("GET", "/x/{a}.<json>")),
        "each part of a path",
        PART,
    );
    says(
        &refused(with(text()), Place::at("GET", "/x/%2e%2E/{a}")),
        "each part of a path",
        PART,
    );
    says(
        &refused(with(text()), get().empty(200)),
        "200 cannot stand for a value and for none",
        KIND,
    );
    says(
        &refused(with(text()), get().success(204)),
        "a value needs a success status",
        KIND,
    );
    says(
        &refused(with(text()), get().outcome(401)),
        "401 cannot come with a value",
        KIND,
    );
    says(
        &refused(with(text()), get().outcome(400)),
        "400 refuses a request here",
        PART,
    );
    for (key, place) in [
        ("+409", get()),
        ("0409", get()),
        ("409", get().outcome(409)),
    ] {
        says(
            &refused(with(text()), place.fails(key, json!({}))),
            &format!("{key} is no failure"),
            MAPPING,
        );
    }
    let gone = || json!({"description": "Gone"});
    for key in ["400", "409", "5XX", "default"] {
        says(
            &refused(with(text()), get().fails(key, gone()).fails(key, gone())),
            &format!("the failure {key} is stated twice"),
            MAPPING,
        );
    }
    // The binding's `*` would send every member there, under its own name.
    let star = || object(json!({"*": {"type": "object"}}), &["*"]);
    let post = || Place::at("POST", "/x");
    says(
        &refused(star(), post().body("*")),
        "the body cannot hold the member * alone",
        KIND,
    );
    let whole = document(json!({"one": {"input": star()}}));
    assert!(set(&whole, vec![("one", post())]).is_ok());
    let never = document(json!({"one": {"input": false, "output": false}}));
    says(
        &reasons(set(&never, vec![("one", get().outcome(404))])),
        "its output allows none",
        MAPPING,
    );
    says(
        &refused(with(text()), get().fails("200", json!({}))),
        "200 is no failure",
        MAPPING,
    );
    says(
        &refused(json!({"anyOf": [with(text())]}), get()),
        "not all members of its input can be seen",
        PART,
    );
    says(
        &refused(json!(true), Place::at("PUT", "/x/{a}")),
        "does not name a",
        MAPPING,
    );
    says(
        &refused(with(text()), Place::usual("one").except("a", &["b"])),
        "which is no text in the path",
        MAPPING,
    );
}

/// The kind could carry these members. It is this package that does not look for them.
#[test]
fn members_out_of_sight_are_a_limit_of_this_package() {
    let all = json!([object(json!({"a": {"type": "string"}, "b": {}}), &["a"])]);
    let put = || Place::at("PUT", "/x/{a}");
    let bare = refused(json!({"allOf": all}), put());
    says(&bare, "a is not found: the schema uses allOf", PART);
    says(&bare, "not all can be seen: the schema uses allOf", PART);
    let typed = json!({"type": "object", "allOf": all});
    let typed = [
        refused(typed.clone(), put().except("a", &["x"])),
        refused(typed, Place::at("PUT", "/x").body("a")),
    ]
    .join("\n");
    says(&typed, "a is not found: the schema uses allOf", PART);
    assert!(
        bare.lines()
            .chain(typed.lines())
            .all(|line| line.ends_with(PART)),
        "{bare}\n{typed}"
    );
    says(
        &refused(json!(true), put()),
        "its input need not be an object",
        KIND,
    );
}

/// A value that would arrive as something else is refused until the author accepts that.
#[tokio::test]
async fn a_loss_is_refused_until_it_is_accepted() {
    let list = |items: Value| json!({"type": "array", "items": items});
    let text = || json!({"type": "string"});
    let cases = [
        (
            object(json!({"a": text()}), &[]),
            Loss::NoInput,
            "a call without input arrives with {}",
            None,
            "{}",
        ),
        (
            object(json!({"a": list(text()), "b": text()}), &["b"]),
            Loss::Blank,
            "null and an empty list as a",
            Some(r#"{"a":[],"b":"x"}"#),
            r#"{"b":"x"}"#,
        ),
        (
            object(
                json!({"a": {"type": ["string", "null"]}, "b": text()}),
                &["b"],
            ),
            Loss::Blank,
            "null as a",
            Some(r#"{"a":null,"b":"x"}"#),
            r#"{"b":"x"}"#,
        ),
        (
            object(
                json!({"a": list(json!({"type": ["integer", "null"]}))}),
                &["a"],
            ),
            Loss::Blank,
            "a null inside a",
            Some(r#"{"a":[1,null,2]}"#),
            r#"{"a":[1,2]}"#,
        ),
    ];
    for (input, loss, words, sent, arrives) in cases {
        says(&refused(input.clone(), Place::at("GET", "/x")), words, KIND);
        let document = document(json!({"one": {"input": input}}));
        let all = set(
            &document,
            vec![("one", Place::at("GET", "/x").accept(loss))],
        )
        .unwrap();
        assert!(
            all.notes()
                .iter()
                .any(|note| note.contains("accepted") && note.contains(words)),
            "{:?}",
            all.notes()
        );
        assert_eq!(travels(&all, "one", sent).await, Ok(Some(arrives.into())));
        let whole = openbindings_openapi_exposure::Exposures::new(
            &document,
            [("one", Place::at("GET", "/x"))],
            &[loss],
        );
        assert_eq!(whole.unwrap().notes(), all.notes());
    }
    // A list that the input requires never arrives as another value, so it is only named.
    let required = document(json!({"one": {"input": object(json!({"a": list(text())}), &["a"])}}));
    let all = set(&required, vec![("one", Place::at("GET", "/x"))]).unwrap();
    assert!(all.notes()[0].contains("callers cannot send a without a value in it"));
    let empty = travels(&all, "one", Some(r#"{"a":[]}"#)).await;
    assert_eq!(empty, Err("parameter-required-absent".into()));
    let two = object(json!({"a": {"type": "object"}, "b": text()}), &["b"]);
    says(
        &refused(two.clone(), Place::at("PUT", "/x").body("b")),
        "callers cannot give a",
        KIND,
    );
    says(
        &refused(
            object(json!({"a": text(), "b": text()}), &["a", "b"]),
            Place::at("PUT", "/x").body("b"),
        ),
        "it needs a",
        MAPPING,
    );
}

fn orders() -> openbindings::ConformantDocument {
    let id = |kind: &str| json!({"input": object(json!({"id": {"type": kind}}), &["id"])});
    let kind = json!({"input": object(json!({"id": {"type": "string"}, "kind": {"type": "string"}}), &["id", "kind"])});
    document(
        json!({"getOrder": id("string"), "watchOrder": id("string"), "numbered": id("integer"), "getAny": kind, "list": {"input": false}}),
    )
}

/// The case the requirement names: `watchOrder` with `orders` must never reach `getOrder`.
#[tokio::test]
async fn an_overlap_needs_an_exception_on_both_sides_and_then_reaches_neither() {
    let document = orders();
    let (order, watch) = (
        Place::at("GET", "/orders/{id}"),
        Place::at("GET", "/{id}/events"),
    );
    let refused = |get: &Place, watch: &Place| {
        reasons(set(
            &document,
            vec![("getOrder", get.clone()), ("watchOrder", watch.clone())],
        ))
    };
    let (get2, watch2) = (
        order.clone().except("id", &["events"]),
        watch.clone().except("id", &["orders"]),
    );
    for (one, two) in [(&order, &watch), (&get2, &watch), (&order, &watch2)] {
        says(&refused(one, two), "some requests fit getOrder", MAPPING);
    }
    let all = set(&document, vec![("getOrder", get2), ("watchOrder", watch2)]).unwrap();
    let described = all.describe(&address()).unwrap();
    for (operation, id) in [("watchOrder", "orders"), ("getOrder", "events")] {
        let host = Host::new(&all, Gives::One(None));
        let input = format!(r#"{{"id":"{id}"}}"#);
        assert_eq!(
            call(&host, &described, operation, Some(&input))
                .await
                .error
                .as_deref(),
            Some("openbindings.openapi.status")
        );
        assert_eq!(*host.sent.lock().unwrap(), ["/shop/orders/events"]);
        assert!(host.reached.lock().unwrap().is_empty());
        let input = &described
            .document
            .operation(operation)
            .unwrap()
            .input()
            .unwrap()
            .json()
            .text()
            .into_owned();
        assert!(
            input.contains(&format!(r#"{{"not":{{"enum":["{id}"]}}}}"#)),
            "{input}"
        );
    }
    // Also where a host's own router brings the request to one of them.
    let watch = all.get("watchOrder").unwrap();
    let request = get(http::Method::GET, "/x");
    let why = watch
        .decode(&request, "/%6Frders/events", b"", Default::default())
        .unwrap_err();
    assert!(why.status == http::StatusCode::NOT_FOUND && watch.declares(why.status));
    let schema = &described.openapi["paths"]["/{id}/events"]["get"];
    assert_eq!(
        schema["parameters"][0]["schema"]["not"]["enum"],
        json!(["orders"])
    );
    assert!(schema["responses"]["404"].is_object());
    assert_eq!(
        travels(&all, "watchOrder", Some(r#"{"id":"7"}"#)).await,
        Ok(Some(r#"{"id":"7"}"#.into()))
    );
}

#[test]
fn overlaps_that_nothing_settles_are_refused() {
    let document = orders();
    let both =
        |one: (&'static str, Place), two: (&'static str, Place)| set(&document, vec![one, two]);
    let same = both(
        ("getOrder", Place::at("GET", "/x/{id}")),
        ("numbered", Place::at("GET", "/x/{id}")),
    );
    says(&reasons(same), "is getOrder and numbered", MAPPING);
    let any = Place::at("GET", "/{kind}/{id}").except("kind", &["orders"]);
    let inside = both(
        ("getOrder", Place::at("GET", "/orders/{id}")),
        ("getAny", any),
    );
    says(
        &reasons(inside),
        "no exception can tell them apart",
        MAPPING,
    );
    // A number is never the text `events`, which the description says and the address enforces.
    let watch = Place::at("GET", "/{id}/events").except("id", &["orders"]);
    both(
        ("numbered", Place::at("GET", "/orders/{id}")),
        ("watchOrder", watch),
    )
    .unwrap();
    // Other methods never meet, and a fixed path beside a template is safe in one description.
    both(
        ("getOrder", Place::at("GET", "/x/{id}")),
        ("watchOrder", Place::at("PUT", "/x/{id}")),
    )
    .unwrap();
    both(
        ("getOrder", Place::at("GET", "/x/{id}")),
        ("list", Place::at("GET", "/x/all")),
    )
    .unwrap();
    // OpenAPI takes both for one path.
    let named = both(
        ("getOrder", Place::at("GET", "/x/{id}")),
        ("getAny", Place::at("PUT", "/x/{kind}")),
    );
    says(
        &reasons(named),
        "getAny at /x/{kind} have one path",
        OPENAPI,
    );
}

#[test]
fn sets_under_one_origin_and_the_hosts_own_paths_are_compared() {
    let document = orders();
    let one = set(&document, vec![("getOrder", Place::at("GET", "/{id}"))]).unwrap();
    let two = set(&document, vec![("list", Place::at("GET", "/all"))]).unwrap();
    assert!(clashes(&[("/a", &one), ("/b", &two)], &[("GET", "/openapi.json")]).is_empty());
    assert_eq!(
        clashes(&[("/a", &one), ("/a", &two)], &[]).len(),
        1,
        "callers of one cannot see the other"
    );
    let own = clashes(&[("", &one)], &[("GET", "/openapi.json"), ("POST", "/x")]);
    assert_eq!(own.len(), 1);
    assert!(own[0].to_string().contains("the host itself"), "{}", own[0]);
}

#[test]
fn an_address_that_would_leak_or_mislead_is_refused() {
    let all = set(
        &orders(),
        vec![("getOrder", Place::at("GET", "/x").header("Key", "id"))],
    )
    .unwrap();
    let with = |at: Address| {
        use openbindings_openapi_exposure::Edition;
        let message = reasons(all.describe_for(&at, Edition::V31));
        assert_eq!(reasons(all.describe_for(&at, Edition::V32)), message);
        assert_eq!(reasons(all.describe(&at)), message);
        message
    };
    for server in [
        "/shop",
        "",
        "https://u:p@shop.example",
        "https://shop.example/?a=b",
        "ftp://shop.example",
    ] {
        says(
            &with(Address {
                server: server.into(),
                ..address()
            }),
            "the server is an absolute",
            MAPPING,
        );
    }
    // A login is refused before anything is described or read.
    let key = |name: &str| {
        let scheme = json!({"type": "apiKey", "in": "header", "name": name});
        all.clone().logins(Logins::one("key", scheme))
    };
    says(
        &reasons(key("KEY")),
        "the header field KEY has two uses",
        MAPPING,
    );
    assert!(key("Other").is_ok());
}
