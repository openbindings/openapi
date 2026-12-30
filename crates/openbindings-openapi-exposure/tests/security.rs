//! Callers are told which login each operation takes, and the adapter then sends it.
mod support;
use openbindings::JsonLimits;
use openbindings_invocation::Context;
use openbindings_openapi::{KIND_31, KIND_32};
use openbindings_openapi_exposure::{
    Address, At, Described, Edition, Exposures, Logins, Mounts, Place, Representation, Style,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use support::*;

const EDITIONS: [Edition; 2] = [Edition::V31, Edition::V32];

fn oauth() -> Value {
    json!({"type": "oauth2", "flows": {"clientCredentials": {
        "tokenUrl": "https://shop.example/token",
        "scopes": {"read": "Read orders", "write": "Change orders"}}}})
}
fn key(at: &str, name: &str) -> Value {
    json!({"type": "apiKey", "in": at, "name": name})
}
fn schemes(all: &[(&str, Value)]) -> BTreeMap<String, Value> {
    let all = all.iter().cloned();
    all.map(|(name, scheme)| (name.to_owned(), scheme))
        .collect()
}
fn logins(all: &[(&str, Value)], security: Vec<Value>) -> Logins {
    Logins {
        schemes: schemes(all),
        security,
    }
}
fn orders(places: [Place; 3]) -> Exposures {
    let text = json!({"type": "string"});
    let id = object(json!({"id": text}), &["id"]);
    let document =
        document(json!({"read": {"input": id}, "write": {"input": id}, "ping": {"input": false}}));
    let [read, write, ping] = places;
    set(
        &document,
        vec![("read", read), ("write", write), ("ping", ping)],
    )
    .unwrap()
}
fn places() -> [Place; 3] {
    let refused = || json!({"description": "No login"});
    [
        Place::at("GET", "/orders/{id}").fails("401", refused()),
        Place::at("PUT", "/orders/{id}").fails("401", refused()),
        Place::at("GET", "/ping"),
    ]
}
fn context(credentials: Value, elected: Option<Value>) -> Context {
    let mut context = json!({"credentials": {"https://shop.example": credentials}});
    if let Some(elected) = elected {
        context["security"] = elected;
    }
    let context = openbindings::JsonValue::parse(context.to_string()).unwrap();
    Context::new(context.try_into().unwrap()).unwrap()
}
/// The code of an error, or what was sent.
async fn sent(all: &Exposures, made: &Described, operation: &str, with: Option<Context>) -> String {
    let host = Host::new(all, Gives::One(None));
    let input = (operation != "ping").then_some(r#"{"id":"7"}"#);
    let binding = format!("{operation}.http");
    let seen = call_with(&host, &made.document, &binding, input, with).await;
    let sent = host.sent.lock().unwrap().join(" ");
    seen.error.unwrap_or(sent)
}

#[tokio::test]
async fn scopes_and_public_operations_are_described() {
    let [read, write, ping] = places();
    let all = orders([
        read,
        write.security([json!({"login": ["read", "write"]})]),
        ping.public(),
    ]);
    let all = all
        .logins(logins(
            &[("login", oauth())],
            vec![json!({"login": ["read"]})],
        ))
        .unwrap();
    for edition in EDITIONS {
        let made = all.describe_for(&address(), edition).unwrap();
        let api = &made.openapi;
        assert_eq!(
            api["components"]["securitySchemes"],
            json!({"login": oauth()})
        );
        assert_eq!(api["security"], json!([{"login": ["read"]}]));
        let order = &api["paths"]["/orders/{id}"];
        assert!(order["get"].get("security").is_none());
        assert_eq!(
            order["put"]["security"],
            json!([{"login": ["read", "write"]}])
        );
        assert_eq!(api["paths"]["/ping"]["get"]["security"], json!([]));
        assert!(
            !made.notes.iter().any(|note| note.contains("sign-in")),
            "{:?}",
            made.notes
        );

        assert_eq!(sent(&all, &made, "ping", None).await, "/shop/ping");
        for operation in ["read", "write"] {
            assert_eq!(sent(&all, &made, operation, None).await, "CONTEXT_REQUIRED");
            let with = context(json!({"login": "TOKEN"}), None);
            assert_eq!(
                sent(&all, &made, operation, Some(with)).await,
                "/shop/orders/7"
            );
        }
    }
}

#[tokio::test]
async fn alternatives_combinations_and_optional_logins_keep_their_meaning() {
    let both = json!({"app": [], "user": []});
    let [read, write, ping] = places();
    let all = orders([
        read.security([both.clone(), json!({"login": ["read"]})]),
        write.security([json!({}), json!({"user": []})]),
        ping.public(),
    ]);
    let stated = [
        ("app", key("header", "App-Key")),
        ("user", key("cookie", "session")),
        ("login", oauth()),
    ];
    let all = all.logins(logins(&stated, vec![])).unwrap();
    for edition in EDITIONS {
        let made = all.describe_for(&address(), edition).unwrap();
        assert!(made.openapi.get("security").is_none());
        let order = &made.openapi["paths"]["/orders/{id}"];
        assert_eq!(order["get"]["security"], json!([both, {"login": ["read"]}]));
        assert_eq!(order["put"]["security"], json!([{}, {"user": []}]));
        // One of two keys is not a login. Both are, and so is the other alternative.
        let one = context(json!({"app": "K"}), None);
        assert_eq!(
            sent(&all, &made, "read", Some(one)).await,
            "CONTEXT_REQUIRED"
        );
        let two = context(
            json!({"app": "K", "user": "S"}),
            Some(json!(["app", "user"])),
        );
        assert_eq!(sent(&all, &made, "read", Some(two)).await, "/shop/orders/7");
        let other = context(json!({"login": "T"}), Some(json!(["login"])));
        assert_eq!(
            sent(&all, &made, "read", Some(other)).await,
            "/shop/orders/7"
        );
        assert_eq!(sent(&all, &made, "write", None).await, "/shop/orders/7");
    }
}

/// The parts of the last request that the host got, and its path below the mount.
fn last(host: &Host) -> (http::request::Parts, String) {
    let sent = host.sent.lock().unwrap().last().unwrap().clone();
    let path = sent
        .split('?')
        .next()
        .unwrap()
        .strip_prefix(MOUNT)
        .unwrap()
        .to_owned();
    (get(http::Method::GET, &sent), path)
}

/// The caller's adapter puts the key into the query. The reader keeps it out of the input and
/// gives it to the host by the name of its scheme.
#[tokio::test]
async fn a_key_in_the_query_reaches_the_host_and_not_the_input() {
    let input = object(
        json!({"id": {"type": "string"}, "q": {"type": "string"}}),
        &["id"],
    );
    let document = document(json!({"one": {"input": input}, "open": {"input": input}}));
    let places = vec![
        ("one", Place::at("GET", "/one/{id}")),
        ("open", Place::at("GET", "/open/{id}").public()),
    ];
    let stated = logins(&[("k", key("query", "api+key"))], vec![json!({"k": []})]);
    let all = set(&document, places).unwrap().logins(stated).unwrap();
    for edition in EDITIONS {
        let made = all.describe_for(&address(), edition).unwrap();
        let scheme = &made.openapi["components"]["securitySchemes"]["k"];
        assert_eq!(*scheme, key("query", "api+key"));
        let host = Host::new(&all, Gives::One(None));
        let input = r#"{"id":"7","q":"a b"}"#;
        let with = Some(context(json!({"k": "S&E CRET"}), None));
        let seen = call_with(&host, &made.document, "one.http", Some(input), with).await;
        assert_eq!(seen.error, None);
        let (name, got) = host.reached.lock().unwrap().pop().unwrap();
        assert_eq!((&*name, &*got.unwrap().text()), ("one", input));
        let (request, _) = last(&host);
        assert!(request.uri.query().unwrap().contains("CRET"));
        let one = all.get("one").unwrap();
        assert_eq!(one.query_keys(&request), [("k", "S&E CRET".to_owned())]);
        assert!(
            !made.notes.iter().any(|it| it.contains("query")),
            "{:?}",
            made.notes
        );
    }

    // The public operation knows no such parameter, and no refusal repeats the key.
    let read = |operation: &str, target: &str| {
        let one = all.get(operation).unwrap();
        let request = get(http::Method::GET, target);
        let path = request.uri.path().to_owned();
        let keys: Vec<_> = one
            .query_keys(&request)
            .into_iter()
            .map(|(_, key)| key)
            .collect();
        let input = one.decode(&request, &path, b"", JsonLimits::default());
        (keys, input.map(|it| it.unwrap().text().into_owned()))
    };
    let (keys, input) = read("open", "/open/7?api%2Bkey=SECRET");
    let why = input.unwrap_err();
    assert_eq!((keys.len(), why.status.as_u16()), (0, 400));
    assert_eq!(why.message, "the query names a parameter that is not there");
    // Without its key, the call is read as well. The host decides.
    assert_eq!(read("one", "/one/7"), (vec![], Ok(r#"{"id":"7"}"#.into())));
    // A key that is there twice is refused, however its name is written.
    let (_, input) = read("one", "/one/7?api%2Bkey=SECRET&api%2bkey=SECRET");
    assert_eq!(
        input.unwrap_err().message,
        "api+key in the query is there twice"
    );
    let (_, input) = read("one", "/one/7?api%2Bkey=SECRET&other=1");
    assert!(!input.unwrap_err().to_string().contains("SECRET"));

    // The last statement counts, also where it takes the key away.
    let all = all
        .clone()
        .logins(logins(&[("login", oauth())], vec![]))
        .unwrap();
    let request = get(http::Method::GET, "/one/7?api%2Bkey=A");
    let one = all.get("one").unwrap();
    assert!(one.query_keys(&request).is_empty());
    assert!(
        one.decode(&request, "/one/7", b"", JsonLimits::default())
            .is_err()
    );
}

/// The same holds for a scheme that is a reference, for one of several alternatives, and for an
/// operation that alone names the key.
#[test]
fn only_operations_that_name_the_key_take_it() {
    let [read, write, ping] = places();
    let both = [json!({"login": []}), json!({"alias": []})];
    let all = orders([read.security(both), write, ping]);
    let alias = json!({"$ref": "#/components/securitySchemes/k"});
    let stated = [
        ("k", key("query", "key")),
        ("alias", alias),
        ("login", oauth()),
    ];
    let all = all
        .logins(logins(&stated, vec![json!({"login": []})]))
        .unwrap();
    let request = get(http::Method::GET, "/orders/7?key=K");
    let keys = |operation: &str| all.get(operation).unwrap().query_keys(&request);
    assert_eq!(keys("read"), [("alias", "K".to_owned())]);
    assert!(keys("write").is_empty() && keys("ping").is_empty());
}

#[test]
fn a_key_and_a_member_with_one_name_are_refused_where_they_meet() {
    let text = json!({"type": "string"});
    let document = document(json!({"one": {"input": object(json!({"id": text}), &["id"])}}));
    let place = || Place::at("GET", "/x").header("App-Key", "id");
    let stated = [("app", key("header", "app-key")), ("login", oauth())];
    let login = json!({"login": []});
    let refused = |place: Place, security: Vec<Value>| {
        let all = set(&document, vec![("one", place)]).unwrap();
        all.logins(logins(&stated, security)).err()
    };
    assert!(refused(place(), vec![login.clone()]).is_none());
    let why = refused(place(), vec![login, json!({"app": []})]).unwrap();
    assert!(
        why[0]
            .to_string()
            .starts_with("one: the header field app-key has two uses")
    );
    assert!(refused(place().public(), vec![json!({"app": []})]).is_none());
    let own = |at, wire: &str| {
        let place = Place::at("GET", "/x").query(wire, "id");
        let all = set(&document, vec![("one", place)]).unwrap();
        let why = all.logins(Logins::one("k", key(at, "k"))).err();
        why.map(|why| why[0].to_string())
    };
    assert!(
        own("query", "k")
            .unwrap()
            .contains("the parameter k has two uses")
    );
    // Names in the query differ by case, and a cookie is another place.
    assert_eq!((own("query", "K"), own("cookie", "k")), (None, None));
}

/// Refused when it is stated, with every reason at once.
#[test]
fn a_login_that_openapi_cannot_say_is_refused() {
    let [read, write, ping] = places();
    let all = orders([read.clone(), write.clone(), ping.clone()]);
    let login = || vec![json!({"login": []})];
    let to = |name: &str| json!({"$ref": format!("#/components/securitySchemes/{name}")});
    let mapping = "(to be settled in the mapping)";
    for (stated, words, limit) in [
        (
            logins(&[], login()),
            "the address needs the security scheme login, which is not stated",
            mapping,
        ),
        (
            logins(&[("login", oauth())], vec![json!(["login"])]),
            "no object with a list of texts",
            mapping,
        ),
        (
            logins(&[("login", oauth())], vec![json!({"login": "read"})]),
            "no object with a list of texts",
            mapping,
        ),
        (
            logins(&[("my login", oauth())], vec![]),
            "the security scheme my login needs another name",
            "(a limit of OpenAPI)",
        ),
        (
            logins(&[("login", json!("SECRET"))], vec![]),
            "the security scheme login is no object",
            mapping,
        ),
        (
            logins(&[("login", to("gone"))], vec![]),
            "leads to no stated scheme",
            mapping,
        ),
        (
            logins(&[("login", to("login"))], vec![]),
            "leads to no stated scheme",
            mapping,
        ),
        (
            logins(&[("k", key("body", "k"))], vec![]),
            "the security scheme k is an API key, so it needs",
            mapping,
        ),
        (
            logins(&[("k", json!({"type": "apiKey", "in": "query"}))], vec![]),
            "so it needs a name",
            mapping,
        ),
        (
            logins(&[("k", key("header", "Api Key"))], vec![]),
            "the security scheme k has a name that no header field can have",
            mapping,
        ),
        (
            logins(&[("k", key("cookie", "a=b"))], vec![]),
            "the security scheme k has a name that no cookie can have",
            mapping,
        ),
        (
            logins(&[("login", json!({"type": "http"}))], vec![]),
            "the security scheme login has no scheme, which its type needs",
            mapping,
        ),
        (
            logins(&[("login", json!({"type": "magic"}))], vec![]),
            "the security scheme login needs a type: apiKey, http,",
            mapping,
        ),
    ] {
        let why = reasons(all.clone().logins(stated));
        assert!(
            why.contains(words) && why.ends_with(limit),
            "wanted {words}, got {why}"
        );
        assert!(!why.contains("SECRET"), "{why}");
    }
    let all = orders([read, write.security([json!({"gone": []})]), ping]);
    let why = reasons(
        all.clone()
            .logins(logins(&[("my login", oauth())], login())),
    );
    assert!(
        why.contains("\nwrite: needs the security scheme gone"),
        "{why}"
    );
    assert_eq!(why.lines().count(), 3, "{why}");
    // An operation names a login, and nobody has stated the logins.
    for edition in EDITIONS {
        let why = reasons(all.describe_for(&address(), edition));
        assert!(
            why.starts_with("write: needs the security scheme gone"),
            "{why}"
        );
    }
}

/// An edition is chosen with the description, so its own limits show there.
#[test]
fn a_login_of_3_2_is_refused_for_3_1() {
    let mut device = oauth();
    device["flows"]["deviceAuthorization"] = json!({
        "deviceAuthorizationUrl": "https://shop.example/device",
        "tokenUrl": "https://shop.example/token", "scopes": {}});
    let with = |field: &str, value: Value| {
        let mut scheme = oauth();
        scheme[field] = value;
        scheme
    };
    let stated = |logins: Logins| orders(places()).logins(logins).unwrap();
    for (scheme, field) in [
        (device, "deviceAuthorization"),
        (with("deprecated", json!(true)), "deprecated"),
        (
            with("oauth2MetadataUrl", json!("https://shop.example/meta")),
            "oauth2MetadataUrl",
        ),
    ] {
        let all = stated(Logins::one("login", scheme.clone()));
        let why = reasons(all.describe_for(&address(), Edition::V31));
        assert!(
            why.contains(&format!("has {field}, which only OpenAPI 3.2 has")),
            "{why}"
        );
        let made = all.describe_for(&address(), Edition::V32).unwrap();
        assert_eq!(
            made.openapi["components"]["securitySchemes"]["login"],
            scheme
        );
    }
    // A scheme in another document has its URI as the name of the requirement, in 3.2 only.
    let far = "https://login.example/scheme.json";
    let all = stated(logins(&[], vec![json!({far: []})]));
    // OpenAPI can say it, and the kind has the last word: a caller could not log in.
    let why = reasons(all.describe_for(&address(), Edition::V32));
    assert!(
        why.contains(far) && why.contains("(a limit of the OpenAPI kind)"),
        "{why}"
    );
    let login = json!({"login": []});
    let all = stated(logins(
        &[("login", oauth())],
        vec![login.clone(), json!({far: []})],
    ));
    let why = reasons(all.describe_for(&address(), Edition::V31));
    assert!(why.contains("which is not stated"), "{why}");
    let made = all.describe_for(&address(), Edition::V32).unwrap();
    assert_eq!(made.openapi["security"], json!([login, {far: []}]));
    let named = |made: &Described| made.notes.iter().any(|it| it.contains(far));
    assert!(named(&made), "{:?}", made.notes);
    let own = Address {
        own_reading: true,
        ..address()
    };
    assert!(!named(&all.describe_for(&own, Edition::V32).unwrap()));
}

/// The one login of every operation can be narrowed for an operation as well.
#[test]
fn the_simple_way_and_an_operation_of_its_own_go_together() {
    let [read, write, ping] = places();
    let all = orders([
        read,
        write.security([json!({"login": ["write"]})]),
        ping.public(),
    ]);
    let all = all.logins(Logins::one("login", oauth())).unwrap();
    let api = all.describe(&address()).unwrap().openapi;
    assert_eq!(api["security"], json!([{"login": []}]));
    assert_eq!(
        api["paths"]["/orders/{id}"]["put"]["security"],
        json!([{"login": ["write"]}])
    );
    assert_eq!(api["paths"]["/ping"]["get"]["security"], json!([]));
}

#[test]
fn an_operation_without_a_word_on_logins_is_named() {
    let [read, write, ping] = places();
    let login = || [json!({"login": []})];
    let all = orders([read.security(login()), write, ping.security(login())]);
    let all = all.logins(logins(&[("login", oauth())], vec![])).unwrap();
    let notes = all.describe(&address()).unwrap().notes;
    let named: Vec<_> = notes.iter().filter(|it| it.contains("sign-in")).collect();
    assert_eq!(named.len(), 2, "{named:?}");
    assert!(named[0].starts_with("write: callers are told that PUT /orders/{id} needs no sign-in"));
    assert!(named[1].starts_with("ping: a sign-in is described, and no failure with status 401"));
}

/// An object in the query whose members have names of their own, beside a key.
#[tokio::test]
async fn a_key_beside_an_object_that_could_have_its_name() {
    let text = json!({"type": "string"});
    let place = || Place::at("GET", "/x").query_as("filter", "filter", Style::form());
    let filter = |more: Value| {
        let mut filter = json!({"type": "object", "properties": {"color": text}});
        filter
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let input = object(json!({"filter": filter}), &["filter"]);
        set(
            &document(json!({"one": {"input": input}})),
            vec![("one", place())],
        )
        .unwrap()
    };
    let login = |at: &str| Logins::one("k", key(at, "api_key"));

    // It takes the name, by its properties or by the type of every other member.
    for more in [
        json!({"properties": {"api_key": text}}),
        json!({"additionalProperties": text}),
    ] {
        let why = reasons(filter(more.clone()).logins(login("query")));
        let said = "one: filter is an object whose members have names of their own in the query, and api_key can be one of them.";
        assert!(why.starts_with(said), "{more}: {why}");
        assert!(filter(more).logins(login("cookie")).is_ok());
    }
    let closed = filter(json!({"additionalProperties": false}))
        .logins(login("query"))
        .unwrap();
    assert!(
        closed.notes().iter().all(|it| !it.contains("api_key")),
        "{:?}",
        closed.notes()
    );

    // It says nothing of the name. The key is the key, and nobody is promised a member.
    let all = filter(json!({})).logins(login("query")).unwrap();
    let said = "one: filter is an object that says nothing of a member api_key. A caller's member of that name arrives as the key of the security scheme k, and not in the input";
    assert_eq!(
        all.notes().iter().filter(|it| *it == said).count(),
        1,
        "{:?}",
        all.notes()
    );
    for edition in EDITIONS {
        let made = all.describe_for(&address(), edition).unwrap();
        let parameter = &made.openapi["paths"]["/x"]["get"]["parameters"][0];
        assert_eq!(parameter["schema"]["properties"], json!({"api_key": false}));
        assert_eq!(parameter["schema"]["type"], "object");
        assert_eq!(
            parameter["description"],
            "No member can have the name api_key: a query parameter of that name is read as the key of the security scheme k."
        );
        let host = Host::new(&all, Gives::One(None));
        let input = r#"{"filter":{"color":"red"}}"#;
        let with = Some(context(json!({"k": "K"}), None));
        let seen = call_with(&host, &made.document, "one.http", Some(input), with).await;
        assert_eq!(seen.error, None);
        let (_, got) = host.reached.lock().unwrap().pop().unwrap();
        assert_eq!(got.unwrap().text(), input);
        let one = all.get("one").unwrap();
        assert_eq!(one.query_keys(&last(&host).0), [("k", "K".to_owned())]);

        // A caller that has such a member all the same never loses it silently.
        let input = r#"{"filter":{"api_key":"MEMBER","color":"red"}}"#;
        let with = Some(context(json!({"k": "K"}), None));
        let seen = call_with(&host, &made.document, "one.http", Some(input), with).await;
        assert!(seen.error.is_some(), "{:?}", host.sent.lock().unwrap());
        assert!(host.reached.lock().unwrap().is_empty());
    }
    // Stated again without the key, nothing of it is left.
    let again = all.logins(Logins::one("login", oauth())).unwrap();
    assert!(!again.notes().iter().any(|it| it == said));
}

#[test]
fn a_key_beside_a_whole_query_or_a_fixed_pair_is_refused() {
    let text = json!({"type": "string"});
    let document = document(json!({
        "one": {"input": object(json!({"q": text}), &["q"])},
        "two": {"input": false}}));
    let whole = Place::at("GET", "/x").querystring("q", Representation::Text);
    let all = set(&document, vec![("one", whole)]).unwrap();
    let why = reasons(
        all.clone()
            .logins(Logins::one("k", key("query", "api_key"))),
    );
    let said =
        "one: q is the whole query, so the security scheme k cannot have its key api_key there";
    assert!(why.starts_with(said), "{why}");
    assert!(
        all.logins(Logins::one("k", key("header", "Api-Key")))
            .is_ok()
    );
    let fixed = Place::at("GET", "/x?mode=a");
    let all = set(&document, vec![("two", fixed)]).unwrap();
    let why = reasons(all.clone().logins(Logins::one("k", key("query", "mode"))));
    assert!(
        why.starts_with("two: the parameter mode has two uses"),
        "{why}"
    );
    assert!(all.logins(Logins::one("k", key("query", "key"))).is_ok());
}

type Twice = (
    String,
    &'static [(&'static str, &'static str)],
    &'static str,
    At,
);
/// Requests that have one key twice, in each place that a key can have.
fn twice(path: &str) -> [Twice; 4] {
    let with = |query: &str| format!("{path}{query}");
    [
        (
            with("?api_key=SECRET&api_key=SECRET"),
            &[][..],
            "api_key in the query",
            At::Query,
        ),
        (
            with(""),
            &[("Api-Key", "SECRET"), ("api-key", "SECRET2")][..],
            "Api-Key in the header",
            At::Header,
        ),
        (
            with(""),
            &[("Cookie", "session=SECRET; a=b; session=SECRET2")][..],
            "session in the cookie",
            At::Cookie,
        ),
        (
            with(""),
            &[("Cookie", "session=SECRET"), ("Cookie", "session=SECRET2")][..],
            "session in the cookie",
            At::Cookie,
        ),
    ]
}

/// Which of two keys counts is nobody's guess.
#[test]
fn a_key_that_is_there_twice_is_refused_wherever_it_stands() {
    let all = orders(places());
    let stated = [
        ("q", key("query", "api_key")),
        ("h", key("header", "Api-Key")),
        ("c", key("cookie", "session")),
    ];
    let any = vec![json!({"q": []}), json!({"h": []}), json!({"c": []})];
    let all = all.logins(logins(&stated, any)).unwrap();
    let read = |target: &str, fields: &[(&str, &str)]| {
        let mut request = http::Request::get(target);
        for (name, value) in fields {
            request = request.header(*name, *value);
        }
        let (parts, ()) = request.body(()).unwrap().into_parts();
        let one = all.get("read").unwrap();
        one.decode(&parts, "/orders/7", b"", JsonLimits::default())
    };
    for (target, fields, name, at) in twice("/orders/7") {
        let why = read(&target, fields).unwrap_err();
        assert_eq!(why.message, format!("{name} is there twice"));
        assert_eq!((why.status.as_u16(), why.at), (400, at));
    }
    // One of each is fine, and so is another cookie with a like name.
    let once = [
        ("Api-Key", "A"),
        ("Cookie", "session=B; session2=C; Session=D"),
    ];
    assert!(read("/orders/7?api_key=Q", &once).is_ok());
}

/// An existing binding is read by the same rule.
#[test]
fn a_mount_refuses_a_key_that_is_there_twice() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let document = conformant(&json!({
            "openbindings": "0.2.0", "operations": {"one": {"input": false}},
            "sources": {"api": {"kind": kind, "data": {"document": {
                "openapi": version, "info": {"title": "Shop", "version": "1"},
                "servers": [{"url": "https://shop.example/shop"}],
                "security": [{"h": []}, {"c": []}, {"q": []}],
                "components": {"securitySchemes": {
                    "h": key("header", "Api-Key"), "c": key("cookie", "session"),
                    "q": key("query", "api_key")}},
                "paths": {"/x": {"get": {"responses": {"204": {"description": "Done"}}}}}}}}},
            "bindings": {"it": {"operation": "one", "source": "api",
                "data": {"path": "/x", "method": "get"}}},
        }));
        let mounts = Mounts::new(&document, ["it"]).unwrap();
        let read = |target: &str, fields: &[(&str, &str)]| {
            let mut request = http::Request::get(target);
            for (name, value) in fields {
                request = request.header(*name, *value);
            }
            let (parts, ()) = request.body(()).unwrap().into_parts();
            let one = mounts.find(&parts.method, "/x").one().unwrap();
            one.decode(&parts, "/x", b"", JsonLimits::default())
        };
        for (target, fields, name, at) in twice("/x") {
            let why = read(&target, fields).unwrap_err();
            assert_eq!(why.message, format!("{name} is there twice"));
            assert_eq!((why.status.as_u16(), why.at), (400, at));
        }
        let once = [
            ("Api-Key", "A"),
            ("Cookie", "session=B; session2=C; Session=D"),
        ];
        assert!(read("/x?api_key=Q", &once).is_ok());
    }
}

/// Nothing here reads a scheme in another document. It could be a key with the name of a
/// member, which would then arrive as that member.
#[test]
fn a_scheme_outside_the_description_never_reaches_a_member() {
    let text = json!({"type": "string"});
    let input = object(json!({"id": text, "q": text}), &["id"]);
    let document = document(json!({"one": {"input": input}}));
    let uri = "https://login.example/scheme.json";
    let login = || json!({"login": []});
    for (name, stated) in [
        (
            "far",
            vec![("login", oauth()), ("far", json!({"$ref": uri}))],
        ),
        (uri, vec![("login", oauth())]),
    ] {
        let stated = || logins(&stated, vec![login(), json!({name: []})]);
        let at = |place: Place| set(&document, vec![("one", place)]).unwrap();
        let path = || Place::at("PUT", "/x/{id}");
        for (place, member) in [
            (path().query("q", "q"), "q in the query"),
            (path().header("X-Q", "q"), "X-Q in the header"),
            (path().cookie("q", "q"), "q in the cookie"),
        ] {
            let why = reasons(at(place.clone()).logins(stated()));
            let said = format!(
                "one: the security scheme {name} stands outside the description. It could be an API key that also supplies {member}."
            );
            assert!(why.starts_with(&said), "wanted {said}, got {why}");
            // An operation that does not take that login has nothing to fear from it.
            assert!(at(place.security([login()])).logins(stated()).is_ok());
        }
        // The path and the body hold no key.
        let all = at(path()).logins(stated()).unwrap();
        let made = all.describe_for(&address(), Edition::V32).unwrap();
        let said = format!(
            "one: the security scheme {name} stands outside the description, so this package's reader does not know it. If it is an API key in the query, calls with it are refused. An API key in a header or a cookie is not looked at"
        );
        assert!(made.notes.contains(&said), "{:?}", made.notes);
        let request = get(http::Method::PUT, "/x/7?q=SECRET");
        let one = all.get("one").unwrap();
        let why = one.decode(&request, "/x/7", b"", JsonLimits::default());
        assert_eq!(why.unwrap_err().status.as_u16(), 400);
    }
}

/// The whole Cookie field can be a key. A client may send it as several lines.
#[test]
fn a_key_that_is_the_whole_cookie_field() {
    let text = json!({"type": "string"});
    let document = document(json!({"one": {"input": object(json!({"id": text}), &["id"])}}));
    let at = |place: Place| {
        let all = set(&document, vec![("one", place)]).unwrap();
        all.logins(Logins::one("k", key("header", "Cookie")))
    };
    let all = at(Place::at("GET", "/x/{id}")).unwrap();
    let request = http::Request::get("/x/7")
        .header("Cookie", "a=1")
        .header("Cookie", "b=2");
    let (request, ()) = request.body(()).unwrap().into_parts();
    let one = all.get("one").unwrap();
    let input = one.decode(&request, "/x/7", b"", JsonLimits::default());
    assert_eq!(input.unwrap().unwrap().text(), r#"{"id":"7"}"#);
    let why = reasons(at(Place::at("GET", "/x").cookie("id", "id")));
    let said =
        "one: id is a cookie, and the security scheme k has the whole Cookie field as its key";
    assert!(why.starts_with(said), "{why}");
}
