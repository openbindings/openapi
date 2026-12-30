//! What each method can carry, and where a description of either edition says so.
mod support;
use http::{HeaderValue, Method, StatusCode, header};
use openbindings::{ConformantDocument, JsonLimits, JsonValue};
use openbindings_openapi::{KIND_31, KIND_32};
use openbindings_openapi_exposure::{
    Described, Edition, Exposures, Found, Logins, Loss, Mount, Mounts, Place, clashes, reassigned,
};
use serde_json::{Value, json};
use support::*;

const OPENAPI: &str = "(a limit of OpenAPI)";
const KIND: &str = "(a limit of the OpenAPI kind)";
const MAPPING: &str = "(to be settled in the mapping)";
const BOTH: [Edition; 2] = [Edition::V31, Edition::V32];
const EDITIONS: [(&str, &str); 2] = [("3.1.2", KIND_31), ("3.2.1", KIND_32)];
const V32: (&str, &str) = EDITIONS[1];

#[track_caller]
fn says(text: &str, words: &str, limit: &str) {
    assert!(
        text.lines()
            .any(|line| line.contains(words) && line.ends_with(limit)),
        "wanted {words:?} {limit}, got:\n{text}"
    );
}
#[track_caller]
fn noted(notes: &[String], words: &str) {
    assert!(
        notes.iter().any(|it| it.contains(words)),
        "wanted {words:?}, got: {notes:?}"
    );
}
fn text() -> Value {
    json!({"type": "string"})
}
/// `use` needs an id, can have a note, and gives no value.
fn item() -> ConformantDocument {
    let input = object(json!({"id": text(), "note": text()}), &["id"]);
    document(json!({"use": {"input": input, "output": false}}))
}
fn one(document: &ConformantDocument, place: Place) -> Exposures {
    set(document, vec![("use", place)]).unwrap_or_else(|why| panic!("{why:?}"))
}
fn refused(document: &ConformantDocument, place: Place) -> String {
    reasons(set(document, vec![("use", place)]))
}
fn data(described: &Described) -> Value {
    let text = described.document.value().text().into_owned();
    let whole: Value = serde_json::from_str(&text).unwrap();
    whole["bindings"]["use.http"]["data"].clone()
}
/// The method and the target of one call, with what the operation got.
async fn sent(
    all: &Exposures,
    described: &Described,
    input: Option<&str>,
) -> Result<(String, String, Option<String>), String> {
    let host = Host::new(all, Gives::One(None));
    let seen = call(&host, described, "use", input).await;
    let Some(head) = host.heads.lock().unwrap().pop() else {
        return Err(seen.error.expect("a call that sends nothing fails"));
    };
    assert_eq!(seen.error, None);
    let (_, got) = host.reached.lock().unwrap().pop().expect("it was called");
    let target = head.uri.path_and_query().unwrap().to_string();
    let got = got.map(|it| it.text().into_owned());
    Ok((head.method.to_string(), target, got))
}

#[tokio::test]
async fn every_method_with_a_field_in_both_editions_carries_the_input() {
    let input = r#"{"id":"7","note":"a b"}"#;
    for (method, in_body) in [
        ("GET", false),
        ("HEAD", false),
        ("DELETE", false),
        ("OPTIONS", false),
        ("TRACE", false),
        ("PUT", true),
        ("POST", true),
        ("PATCH", true),
    ] {
        let all = one(&item(), Place::at(method, "/items/{id}"));
        for edition in BOTH {
            let described = all.describe_for(&address(), edition).unwrap();
            let field = method.to_lowercase();
            let item = &described.openapi["paths"]["/items/{id}"];
            assert_eq!(item.as_object().unwrap().len(), 1);
            assert_eq!(item[&field].get("requestBody").is_some(), in_body);
            assert_eq!(data(&described)["method"], field);
            let target = match in_body {
                true => "/shop/items/7",
                false => "/shop/items/7?note=a%20b",
            };
            let found = sent(&all, &described, Some(input)).await.unwrap();
            assert_eq!(found, (method.into(), target.into(), Some(input.into())));
        }
    }
}

#[tokio::test]
async fn query_and_other_methods_stand_where_openapi_3_2_has_them_and_3_1_is_refused() {
    let input = r#"{"id":"7","note":"a b"}"#;
    for method in ["QUERY", "COPY", "Copy", "M-SEARCH", "query", "connect"] {
        let all = one(&item(), Place::at(method, "/items/{id}"));
        let why = reasons(all.describe_for(&address(), Edition::V31));
        says(
            &why,
            &format!("use: OpenAPI 3.1 has no place for the method {method}"),
            OPENAPI,
        );
        says(&why, "/items/{id}", OPENAPI);

        let described = all.describe(&address()).unwrap();
        let item = &described.openapi["paths"]["/items/{id}"];
        assert_eq!(item.as_object().unwrap().len(), 1, "{item}");
        let data = data(&described);
        let operation = match method {
            "QUERY" => {
                assert_eq!(
                    (&data["method"], data.get("additionalMethod")),
                    (&json!("query"), None)
                );
                &item["query"]
            }
            _ => {
                assert_eq!(
                    (data.get("method"), &data["additionalMethod"]),
                    (None, &json!(method))
                );
                assert_eq!(item["additionalOperations"].as_object().unwrap().len(), 1);
                &item["additionalOperations"][method]
            }
        };
        assert_eq!(operation["operationId"], "use");
        assert!(operation["requestBody"].is_object());
        let found = sent(&all, &described, Some(input)).await.unwrap();
        assert_eq!(
            found,
            (method.into(), "/shop/items/7".into(), Some(input.into()))
        );
    }
}

#[test]
fn a_method_is_one_token_whose_letters_count() {
    for wrong in ["", "GE T", "GET/", "Ü"] {
        let why = refused(&item(), Place::at(wrong, "/items/{id}"));
        says(&why, &format!("{wrong:?} is no method"), MAPPING);
    }
    let connect = refused(&item(), Place::at("CONNECT", "/items/{id}"));
    says(&connect, "CONNECT opens a tunnel", KIND);
    let all = one(&item(), Place::at("get", "/items/{id}"));
    noted(all.notes(), "the method get is another one than GET");
    for usual in ["GET", "COPY", "copy"] {
        let all = one(&item(), Place::at(usual, "/items/{id}"));
        assert!(!all.notes().iter().any(|it| it.contains("another one")));
    }
}

#[test]
fn a_405_names_further_methods_as_they_are_written() {
    let document = item();
    let places = ["GET", "HEAD", "QUERY", "COPY", "TRACE"];
    let places = places.map(|method| ("use", Place::at(method, "/items/{id}")));
    let all = set(&document, places.to_vec()).unwrap();
    let find = |method: &str| all.find(&Method::from_bytes(method.as_bytes()).unwrap(), "/items/7");
    for method in ["GET", "HEAD", "QUERY", "COPY", "TRACE"] {
        assert_eq!(find(method).one().unwrap().method().as_str(), method);
    }
    for other in ["copy", "query", "get", "MOVE", "DELETE"] {
        let Found::Method(methods) = find(other) else {
            panic!("{other} finds an operation");
        };
        let allow: Vec<_> = methods.iter().map(Method::as_str).collect();
        let allow = allow.join(", ");
        assert_eq!(allow, "GET, HEAD, QUERY, COPY, TRACE");
        assert!(HeaderValue::from_str(&allow).is_ok());
    }

    // Two sets, or two times, meet only at the very same method.
    let set = |method: &str| one(&document, Place::at(method, "/items/{id}"));
    let (upper, lower) = (set("COPY"), set("copy"));
    assert!(clashes(&[("", &upper), ("", &lower)], &[("copY", "/items/7")]).is_empty());
    assert_eq!(clashes(&[("", &upper)], &[("COPY", "/items/7")]).len(), 1);
    let before = upper.targets("", "a");
    let other = |_: &_, _: &_| false;
    assert_eq!(before[0].method, "COPY");
    assert!(reassigned(&before, &lower.targets("", "b"), other).is_empty());
    assert_eq!(reassigned(&before, &upper.targets("", "b"), other).len(), 1);
}

#[tokio::test]
async fn a_body_without_general_meaning_is_the_authors_word() {
    let input = r#"{"id":"7","note":"a b"}"#;
    for (method, section) in [
        ("GET", "1"),
        ("HEAD", "2"),
        ("DELETE", "5"),
        ("OPTIONS", "7"),
    ] {
        let at = || Place::at(method, "/items/{id}");
        let warning =
            format!("HTTP gives a body with {method} no general meaning (RFC 9110 §9.3.{section})");
        let usual = one(&item(), at());
        assert!(
            !usual
                .notes()
                .iter()
                .any(|it| it.contains("general meaning"))
        );
        for (place, body) in [
            (
                at().whole_body(),
                json!({"type": "object", "properties": {"note": text()}, "additionalProperties": false}),
            ),
            (at().body("note"), text()),
        ] {
            let all = one(&item(), place);
            noted(all.notes(), &warning);
            for edition in BOTH {
                let described = all.describe_for(&address(), edition).unwrap();
                let operation = &described.openapi["paths"]["/items/{id}"][method.to_lowercase()];
                let declared = &operation["requestBody"];
                assert_eq!(declared["required"], false);
                let schema = &declared["content"]["application/json"]["schema"];
                assert_eq!(schema["type"], body["type"]);
                assert_eq!(schema.get("properties"), body.get("properties"));
                assert_eq!(operation["parameters"].as_array().unwrap().len(), 1);
                let found = sent(&all, &described, Some(input)).await.unwrap();
                assert_eq!(
                    found,
                    (method.into(), "/shop/items/7".into(), Some(input.into()))
                );
            }
        }
        // Without a member elsewhere it is the whole input, whatever JSON that is.
        let list = document(json!({"use": {"input": {"type": "array"}, "output": false}}));
        let all = one(&list, Place::at(method, "/items").whole_body());
        let described = all.describe(&address()).unwrap();
        let found = sent(&all, &described, Some("[1,null]")).await.unwrap();
        assert_eq!(found.2.as_deref(), Some("[1,null]"));
    }
    // Where a body is usual, nothing changes and nothing is said.
    let post = one(&item(), Place::at("POST", "/items/{id}").whole_body());
    let same = one(&item(), Place::at("POST", "/items/{id}"));
    assert_eq!(post.notes(), same.notes());
    let described = |all: &Exposures| all.describe(&address()).unwrap().openapi;
    assert_eq!(described(&post), described(&same));
}

#[test]
fn a_stated_body_needs_something_to_hold() {
    let nothing = document(json!({"use": {"input": false, "output": false}}));
    let id = document(
        json!({"use": {"input": object(json!({"id": text()}), &["id"]), "output": false}}),
    );
    for method in ["GET", "DELETE", "POST"] {
        for (document, path) in [(&nothing, "/items"), (&id, "/items/{id}")] {
            let why = refused(document, Place::at(method, path).whole_body());
            says(&why, "nothing of the input is left for the body", MAPPING);
        }
    }
}

#[tokio::test]
async fn query_always_has_content() {
    let nothing = document(json!({"use": {"input": false, "output": false}}));
    let id = document(
        json!({"use": {"input": object(json!({"id": text()}), &["id"]), "output": false}}),
    );
    for (document, path) in [(&nothing, "/items"), (&id, "/items/{id}")] {
        let why = refused(document, Place::at("QUERY", path));
        says(&why, "QUERY asks with its content", KIND);
    }

    // The members in the body are all optional, and the body itself is not.
    let all = one(&item(), Place::at("QUERY", "/items/{id}"));
    assert!(!all.notes().iter().any(|it| it.contains("leave out")));
    let described = all.describe(&address()).unwrap();
    let operation = &described.openapi["paths"]["/items/{id}"]["query"];
    assert_eq!(operation["requestBody"]["required"], true);
    let found = sent(&all, &described, Some(r#"{"id":"7"}"#)).await.unwrap();
    assert_eq!(found.2.as_deref(), Some(r#"{"id":"7"}"#));
    let request = |media: Option<&'static str>| {
        let mut parts = get(Method::from_bytes(b"QUERY").unwrap(), "/items/7");
        if let Some(media) = media {
            parts
                .headers
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(media));
        }
        parts
    };
    let route = all.get("use").unwrap();
    let decode = |media, body: &[u8]| {
        let limits = JsonLimits::default();
        route.decode(&request(media), "/items/7", body, limits)
    };
    assert!(decode(Some("application/json"), b"{}").is_ok());
    let why = decode(None, b"").unwrap_err();
    assert_eq!(
        (why.status, &*why.message),
        (StatusCode::BAD_REQUEST, "the body is missing")
    );
    let why = decode(None, b"{}").unwrap_err();
    assert_eq!(why.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // What POST can leave out, QUERY cannot, and the author learns that.
    let any =
        document(json!({"use": {"input": object(json!({"note": text()}), &[]), "output": false}}));
    for (place, what) in [
        (Place::at("QUERY", "/items"), "leave out input"),
        (Place::at("QUERY", "/items").body("note"), "leave out note"),
    ] {
        let all = one(&any, place);
        noted(all.notes(), what);
        let described = all.describe(&address()).unwrap();
        assert!(sent(&all, &described, None).await.is_err());
        let given = Some(r#"{"note":"a"}"#);
        let found = sent(&all, &described, given).await.unwrap();
        assert_eq!(found.2.as_deref(), given);
    }
    let post = one(&any, Place::at("POST", "/items"));
    assert!(!post.notes().iter().any(|it| it.contains("leave out")));
}

#[tokio::test]
async fn trace_carries_a_path_and_a_query_alone() {
    let trace = || Place::at("TRACE", "/items/{id}");
    for (place, what) in [
        (trace().header("Note", "note"), "note in the header"),
        (trace().cookie("note", "note"), "note in the cookie"),
        (trace().body("note"), "a body"),
        (trace().whole_body(), "a body"),
    ] {
        let why = refused(&item(), place);
        says(
            &why,
            &format!("{what} cannot be sent: the kind sends none with TRACE"),
            KIND,
        );
    }
    // A login that every caller needs cannot be sent either, and `{}` lets them in without.
    let scheme = json!({"type": "http", "scheme": "bearer"});
    let login = |place: Place| {
        let all = one(&item(), place)
            .logins(Logins::one("login", scheme.clone()))
            .unwrap();
        BOTH.map(|edition| all.describe_for(&address(), edition))
    };
    for made in login(trace()) {
        says(&reasons(made), "TRACE cannot send the credentials", KIND);
    }
    let open = trace().security([json!({"login": []}), json!({})]);
    assert!(login(open).iter().all(Result::is_ok));
    assert!(login(trace().public()).iter().all(Result::is_ok));
}

#[tokio::test]
async fn an_answer_to_head_has_a_status_and_fields_only() {
    let head = || Place::at("HEAD", "/items/{id}");
    let id = object(json!({"id": text()}), &["id"]);
    let told = |output: Value| document(json!({"use": {"input": id, "output": output}}));
    let silent = document(json!({"use": {"input": id}}));
    let named = json!({"etag": text(), "size": text()});
    let etag = told(object(named.clone(), &["etag"]));
    for document in [&silent, &etag, &told(text())] {
        says(&refused(document, head()), "so it carries no result", KIND);
    }
    let one_left = refused(&etag, head().response_header("ETag", "etag"));
    says(&one_left, "so size needs a Place::response_header", KIND);
    let whole = || {
        head()
            .response_header("ETag", "etag")
            .response_header("Size", "size")
    };
    for place in [
        whole().outcome(404),
        whole().lines(),
        whole().also_respond_as(openbindings_openapi_exposure::Representation::Text),
    ] {
        says(&refused(&etag, place), "so it has no representation", KIND);
    }

    let all = one(&etag, whole());
    assert!(!all.notes().iter().any(|it| it.contains("does not name")));
    let open = json!({"type": "object", "properties": named, "required": ["etag"]});
    let open = one(&told(open), whole());
    noted(
        open.notes(),
        "a result with a member that the output's schema does not name",
    );
    for edition in BOTH {
        let described = all.describe_for(&address(), edition).unwrap();
        let responses = &described.openapi["paths"]["/items/{id}"]["head"]["responses"];
        for (status, response) in responses.as_object().unwrap() {
            assert!(response.get("content").is_none(), "{status}: {response}");
        }
        assert_eq!(responses["200"]["headers"].as_object().unwrap().len(), 2);
        let output = data(&described)["output"].clone();
        assert_eq!(output, json!({"header": {"etag": "etag", "size": "size"}}));
        for given in [
            json!({"etag": "\"a\"", "size": "3"}),
            json!({"etag": "\"a\""}),
        ] {
            let host = Host::new(&all, Gives::One(Some(given.clone())));
            let seen = call(&host, &described, "use", Some(r#"{"id":"7"}"#)).await;
            assert_eq!(seen.error, None);
            let [value] = &seen.values[..] else {
                panic!("{seen:?}");
            };
            assert_eq!(serde_json::from_str::<Value>(value).unwrap(), given);
        }
    }
    let route = all.get("use").unwrap();
    let value = |text: &str| JsonValue::parse(text).unwrap();
    let answer = route.answer(Some(&value(r#"{"etag":"a"}"#))).unwrap();
    assert_eq!(
        (answer.status(), answer.headers()[header::ETAG].as_bytes()),
        (StatusCode::OK, &b"a"[..])
    );
    assert!(answer.body().is_empty() && !answer.headers().contains_key(header::CONTENT_TYPE));
    let more = open
        .get("use")
        .unwrap()
        .answer(Some(&value(r#"{"etag":"a","more":1}"#)));
    assert!(more.unwrap_err().to_string().contains("more"));

    // Without a value it can have the status that its GET has.
    let all = one(&told(json!(false)), head().empty(200));
    for edition in BOTH {
        let described = all.describe_for(&address(), edition).unwrap();
        let found = sent(&all, &described, Some(r#"{"id":"7"}"#)).await.unwrap();
        assert_eq!(found.0, "HEAD");
    }
    assert_eq!(
        all.get("use").unwrap().answer(None).unwrap().status(),
        StatusCode::OK
    );
}

#[test]
fn a_refusal_or_failure_of_head_has_no_content() {
    let text = json!({"text/plain": {"schema": {"type": "string"}}});
    let stated = |status: &str| {
        let place = Place::at("HEAD", "/items/{id}");
        place.fails(status, json!({"description": "No", "content": text}))
    };
    for place in [
        Place::at("HEAD", "/items/{id}"),
        stated("400"),
        stated("409"),
    ] {
        let all = one(&item(), place);
        let route = all.get("use").unwrap();
        let request = get(Method::HEAD, "/items/7?other=1");
        let why = route.decode(&request, "/items/7", b"", JsonLimits::default());
        let answer = route.refuse(&why.unwrap_err()).unwrap();
        assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
        assert!(answer.body().is_empty(), "{answer:?}");
        assert!(!answer.headers().contains_key(header::CONTENT_TYPE));
    }
    let all = one(&item(), stated("409"));
    let unsent = "409 is described with the stated content, and callers never receive it";
    noted(all.notes(), unsent);
    let bare = Place::at("HEAD", "/items/{id}").fails("409", json!({"description": "No"}));
    let beside = Place::at("GET", "/items/{id}");
    let beside = beside.fails("409", json!({"description": "No", "content": text}));
    for place in [bare, beside] {
        let notes = one(&item(), place).notes().join("\n");
        assert!(!notes.contains("callers never receive it"), "{notes}");
    }
    let route = all.get("use").unwrap();
    assert!(route.failure(failing(409, "", b"")).is_ok());
    // It can still say which type the content of a GET would have.
    assert!(route.failure(failing(409, "text/plain", b"")).is_ok());
    let why = route
        .failure(failing(409, "text/plain", b"no"))
        .unwrap_err();
    assert!(
        why.to_string().contains("an answer to HEAD has no content"),
        "{why}"
    );
}

#[test]
fn head_and_get_at_one_path_are_two_operations() {
    let id = object(json!({"id": text()}), &["id"]);
    let document = document(json!({"look": {"input": id, "output": false}, "read": {"input": id}}));
    let look = ("look", Place::at("HEAD", "/items/{id}"));
    let read = ("read", Place::at("GET", "/items/{id}"));
    let all = set(&document, vec![look.clone(), read.clone()]).unwrap();
    let found = |all: &Exposures, method: Method| match all.find(&method, "/items/7") {
        Found::One(one) => one.operation().to_owned(),
        Found::Method(methods) => format!("{methods:?}"),
        Found::Nothing => "nothing".to_owned(),
    };
    assert_eq!(found(&all, Method::HEAD), "look");
    assert_eq!(found(&all, Method::GET), "read");
    let item = all.describe(&address()).unwrap().openapi["paths"]["/items/{id}"].clone();
    assert_eq!(item["head"]["operationId"], "look");
    assert_eq!(item["get"]["operationId"], "read");
    // A set never answers HEAD with its GET by itself.
    assert_eq!(
        found(&set(&document, vec![read]).unwrap(), Method::HEAD),
        "[GET]"
    );
    assert_eq!(
        found(&set(&document, vec![look]).unwrap(), Method::GET),
        "[HEAD]"
    );
}

/// Its answer can have content, as OpenAPI and HTTP allow.
#[tokio::test]
async fn options_can_give_a_value() {
    let document = document(json!({"use": {"input": false, "output": text()}}));
    let all = one(&document, Place::at("OPTIONS", "/items"));
    for edition in BOTH {
        let described = all.describe_for(&address(), edition).unwrap();
        let host = Host::new(&all, Gives::One(Some(json!("a"))));
        let seen = call(&host, &described, "use", None).await;
        assert_eq!((seen.values, seen.error), (vec![r#""a""#.to_owned()], None));
    }
}

/// `use` bound to the operation at this place of a Path Item, which is all that its source has.
fn bound(edition: (&str, &str), item: Value, data: Value) -> Value {
    let input = object(json!({"id": text(), "note": text()}), &["id"]);
    let mut data = data;
    data["path"] = "/items/{id}".into();
    json!({"openbindings": "0.2.0",
        "operations": {"use": {"input": input, "output": false}},
        "sources": {"api": {"kind": edition.1, "data": {"document": {
            "openapi": edition.0, "info": {"title": "Shop", "version": "1"},
            "servers": [{"url": "https://shop.example/shop"}],
            "paths": {"/items/{id}": item}
        }}}},
        "bindings": {"picked": {"operation": "use", "source": "api", "data": data}}})
}
/// An operation with an id in the path, a note in an optional body, and no value.
fn noting() -> Value {
    json!({
        "parameters": [{"name": "id", "in": "path", "required": true, "schema": text()}],
        "requestBody": {"content": {"application/json": {"schema": text()}}},
        "responses": {"204": {"description": "Done"}}
    })
}
fn into_body() -> Value {
    json!({"path": {"id": "id"}, "body": "note"})
}
fn mount(raw: &Value, how: Mount) -> Mounts {
    Mounts::new(&conformant(raw), [how]).unwrap_or_else(|why| panic!("{why:?}"))
}
/// One call of an existing binding: the method that was sent, and what the operation got.
async fn mounted(raw: &Value, how: Mount, input: &str) -> Result<(String, Option<String>), String> {
    let host = Host::mounted(mount(raw, how), Gives::One(None));
    let seen = call_with(&host, &conformant(raw), "picked", Some(input), None).await;
    let Some(head) = host.heads.lock().unwrap().pop() else {
        return Err(seen.error.expect("a call that sends nothing fails"));
    };
    assert_eq!(seen.error, None);
    let (_, got) = host.reached.lock().unwrap().pop().expect("it was called");
    Ok((
        head.method.to_string(),
        got.map(|it| it.text().into_owned()),
    ))
}

#[tokio::test]
async fn an_existing_additional_method_is_found_by_its_exact_letters() {
    let input = r#"{"id":"7","note":"a b"}"#;
    for method in ["COPY", "Copy", "M-SEARCH", "get"] {
        let item = json!({"additionalOperations": {(method): noting()}});
        let raw = bound(
            V32,
            item,
            json!({"additionalMethod": method, "input": into_body()}),
        );
        let found = mounted(&raw, Mount::binding("picked"), input)
            .await
            .unwrap();
        assert_eq!(found, (method.into(), Some(input.into())));
        let mounts = mount(&raw, Mount::binding("picked"));
        let other = match method {
            "get" => "GET".to_owned(),
            _ => method.to_lowercase(),
        };
        let Found::Method(there) =
            mounts.find(&Method::from_bytes(other.as_bytes()).unwrap(), "/items/7")
        else {
            panic!("{other} finds {method}");
        };
        assert_eq!(
            there.iter().map(Method::as_str).collect::<Vec<_>>(),
            [method]
        );
        assert_eq!(mounts.targets("", "")[0].method, method);
    }
}

#[test]
fn a_fixed_path_keeps_a_request_only_with_the_same_usable_method() {
    let input = json!({"path": {"id": "id"}, "body": "note"});
    let entry = json!({"responses": {"204": {"description": "Done"}}});
    for (field, method, beside, kept) in [
        (
            "additionalMethod",
            "COPY",
            json!({"additionalOperations": {"COPY": entry}}),
            true,
        ),
        (
            "additionalMethod",
            "COPY",
            json!({"additionalOperations": {"copy": entry}}),
            false,
        ),
        ("additionalMethod", "COPY", json!({"put": entry}), false),
        ("method", "put", json!({"put": entry}), true),
        // No such key can stand there, so it says nothing of PUT (OA32-013).
        (
            "method",
            "put",
            json!({"additionalOperations": {"PUT": entry}}),
            false,
        ),
    ] {
        let item = match field {
            "method" => json!({(method): noting()}),
            _ => json!({"additionalOperations": {(method): noting()}}),
        };
        let mut raw = bound(V32, item, json!({(field): method, "input": input}));
        raw["sources"]["api"]["data"]["document"]["paths"]["/items/new"] = beside.clone();
        let mounts = mount(&raw, Mount::binding("picked"));
        let method = Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
        let found = mounts.find(&method, "/items/new").one().is_some();
        assert_eq!(found, !kept, "{method} beside {beside}");
        assert!(mounts.find(&method, "/items/7").one().is_some());
    }
}

/// A delimiter and its escape are two paths (RFC 3986 section 2.2), whatever the method. Callers
/// write the comma of an id as `%2C`, so their request is not the one of a fixed `a,b`.
#[tokio::test]
async fn an_escaped_delimiter_is_no_fixed_path_for_any_method() {
    let entry = json!({"responses": {"204": {"description": "Done"}}});
    let input = r#"{"id":"a,b","note":"c"}"#;
    for (field, name) in [
        ("method", "put"),
        ("method", "query"),
        ("additionalMethod", "COPY"),
    ] {
        let at = |operation: Value| match field {
            "method" => json!({(name): operation}),
            _ => json!({"additionalOperations": {(name): operation}}),
        };
        let method = Method::from_bytes(name.to_uppercase().as_bytes()).unwrap();
        let mut raw = bound(
            V32,
            at(noting()),
            json!({(field): name, "input": into_body()}),
        );
        for fixed in ["/items/a,b", "/items/new"] {
            raw["sources"]["api"]["data"]["document"]["paths"][fixed] = at(entry.clone());
        }
        let mounts = mount(&raw, Mount::binding("picked"));
        for (path, reached) in [
            ("/items/a,b", false),
            ("/items/new", false),
            ("/items/n%65w", false),
            ("/items/a%2Cb", true),
        ] {
            let found = mounts.find(&method, path).one().is_some();
            assert_eq!(found, reached, "{method} {path}");
        }
        // The source gives both whole paths away, and the id can still be `a,b`.
        assert_eq!(
            mounts.targets("", "")[0].reserved,
            ["/items/a,b", "/items/new"]
        );
        let found = mounted(&raw, Mount::binding("picked"), input)
            .await
            .unwrap();
        assert_eq!(found, (method.to_string(), Some(input.into())));
    }

    // At new addresses the methods for `Allow` follow the same rule.
    let shape = object(json!({"note": text()}), &["note"]);
    let fixed = json!({"input": shape, "output": false});
    let shape = object(json!({"id": text(), "note": text()}), &["id"]);
    let field = json!({"input": shape, "output": false});
    let document = document(json!({"fixed": fixed, "field": field}));
    let all = |one: &str, two: &str| {
        let one = ("fixed", Place::at(one, "/items/a,b"));
        set(
            &document,
            vec![one, ("field", Place::at(two, "/items/{id}"))],
        )
        .unwrap()
    };
    let both = all("QUERY", "COPY");
    let methods = |path: &str| match both.find(&Method::PUT, path) {
        Found::Method(methods) => methods.iter().map(ToString::to_string).collect::<Vec<_>>(),
        _ => vec![],
    };
    assert_eq!(methods("/items/a%2Cb"), ["COPY"]);
    assert!(methods("/items/a,b").contains(&"QUERY".to_owned()));
    let same = all("COPY", "COPY");
    let notes = same.notes().iter();
    assert!(!notes.clone().any(|it| it.contains("cannot ask for")));
    let copy = Method::from_bytes(b"COPY").unwrap();
    for (path, operation) in [("/items/a,b", "fixed"), ("/items/a%2Cb", "field")] {
        assert_eq!(same.find(&copy, path).one().unwrap().operation(), operation);
    }
}

#[tokio::test]
async fn an_existing_body_is_read_where_its_source_declares_one() {
    let input = r#"{"id":"7","note":"a b"}"#;
    for edition in EDITIONS {
        for method in ["get", "head", "delete", "options"] {
            let raw = bound(
                edition,
                json!({(method): noting()}),
                json!({"method": method, "input": into_body()}),
            );
            let found = mounted(&raw, Mount::binding("picked"), input)
                .await
                .unwrap();
            assert_eq!(found, (method.to_uppercase(), Some(input.into())));
            let mounts = mount(&raw, Mount::binding("picked"));
            noted(mounts.notes(), "no general meaning (RFC 9110");
        }
        // Nobody can send one with TRACE, and the call without it stays.
        let raw = bound(
            edition,
            json!({"trace": noting()}),
            json!({"method": "trace", "input": into_body()}),
        );
        noted(
            mount(&raw, Mount::binding("picked")).notes(),
            "callers cannot send a body, as the kind sends none with TRACE",
        );
        assert!(
            mounted(&raw, Mount::binding("picked"), input)
                .await
                .is_err()
        );
        let bare = r#"{"id":"7"}"#;
        let found = mounted(&raw, Mount::binding("picked"), bare).await.unwrap();
        assert_eq!(found, ("TRACE".into(), Some(bare.into())));
    }
}

#[tokio::test]
async fn an_existing_query_has_its_body_in_every_request() {
    let raw = bound(
        V32,
        json!({"query": noting()}),
        json!({"method": "query", "input": into_body()}),
    );
    let input = r#"{"id":"7","note":"a b"}"#;
    let found = mounted(&raw, Mount::binding("picked"), input)
        .await
        .unwrap();
    assert_eq!(found, ("QUERY".into(), Some(input.into())));
    let mounts = mount(&raw, Mount::binding("picked"));
    noted(
        mounts.notes(),
        "callers cannot leave out note, as QUERY always has content",
    );
    let query = Method::from_bytes(b"QUERY").unwrap();
    let route = mounts.find(&query, "/items/7").one().unwrap();
    let why = route.decode(
        &get(query.clone(), "/shop/items/7"),
        "/items/7",
        b"",
        JsonLimits::default(),
    );
    let why = why.unwrap_err();
    assert_eq!(
        (why.status, &*why.message),
        (StatusCode::BAD_REQUEST, "the body is missing")
    );

    let raw = bound(
        V32,
        json!({"query": noting()}),
        json!({"method": "query", "input": {"path": {"id": "id"}}}),
    );
    let how = [Mount::binding("picked")
        .accept(Loss::Parameters)
        .accept(Loss::Members)];
    let why = reasons(Mounts::new(&conformant(&raw), how));
    says(&why, "QUERY asks with its content", KIND);
}

/// No caller of the source leaves out the body of QUERY, so the author need not hear of one.
#[test]
fn an_optional_body_is_named_for_put_and_not_for_query() {
    for (method, named) in [("put", true), ("query", false)] {
        let mut operation = noting();
        let shape = object(json!({"note": text()}), &[]);
        operation["requestBody"]["content"]["application/json"]["schema"] = shape;
        let data = json!({"method": method, "input": {"path": {"id": "id"}, "body": "*"}});
        let mut raw = bound(V32, json!({(method): operation}), data);
        raw["operations"]["use"]["input"]["required"] = json!(["id", "note"]);
        let mounts = mount(&raw, Mount::binding("picked"));
        let mut notes = mounts.notes().iter();
        let found = notes.any(|it| it.contains("the source lets callers leave out the body"));
        assert_eq!(found, named, "{method}: {:?}", mounts.notes());
    }
}

/// Descriptions often repeat the content of the GET there. None is ever sent.
#[tokio::test]
async fn an_existing_head_answers_with_fields_whatever_content_is_declared() {
    let content = json!({"application/json": {}, "text/csv": {}});
    let looking = json!({
        "parameters": [{"name": "id", "in": "path", "required": true, "schema": text()}],
        "responses": {
            "200": {"description": "There", "content": content, "headers": {"ETag": {"schema": text()}}},
            "404": {"description": "Not there", "content": content}
        }
    });
    let filled = json!({"path": {"id": "id"}});
    for edition in EDITIONS {
        let raw = |more: Value| {
            let mut data = json!({"method": "head", "input": filled});
            for (name, value) in more.as_object().unwrap() {
                data[name] = value.clone();
            }
            let mut raw = bound(edition, json!({"head": looking}), data);
            raw["operations"]["use"]["input"] = object(json!({"id": text()}), &["id"]);
            raw
        };
        let input = r#"{"id":"7"}"#;
        for more in [json!({}), json!({"responseMedia": "application/json"})] {
            let bare = raw(more);
            let found = mounted(&bare, Mount::binding("picked"), input)
                .await
                .unwrap();
            assert_eq!(found, ("HEAD".into(), Some(input.into())));
            let mounts = mount(&bare, Mount::binding("picked"));
            noted(mounts.notes(), "as an answer to HEAD has no content");
            let route = mounts.find(&Method::HEAD, "/items/7").one().unwrap();
            assert_eq!(route.answer(None).unwrap().status(), StatusCode::OK);
            assert!(route.answer(Some(&JsonValue::parse("1").unwrap())).is_err());
            assert!(route.failure(failing(404, "application/json", b"")).is_ok());
            assert!(
                route
                    .failure(failing(404, "application/json", b"{}"))
                    .is_err()
            );
            let request = get(Method::HEAD, "/shop/items/7?other=1");
            let why = route.decode(&request, "/items/7", b"", JsonLimits::default());
            assert!(route.refuse(&why.unwrap_err()).unwrap().body().is_empty());
        }
        for output in [
            json!({"header": {"ETag": "etag"}}),
            json!({"body": "*", "header": {"ETag": "etag"}}),
        ] {
            let mut raw = raw(json!({"output": output}));
            raw["operations"]["use"]["output"] = object(json!({"etag": text()}), &["etag"]);
            let given = json!({"etag": "a"});
            let host = Host::mounted(
                mount(&raw, Mount::binding("picked")),
                Gives::One(Some(given.clone())),
            );
            let seen = call_with(&host, &conformant(&raw), "picked", Some(input), None).await;
            assert_eq!((seen.values, seen.error), (vec![given.to_string()], None));
        }
        let taken = raw(json!({"output": {"body": "it"}}));
        let why = reasons(Mounts::new(&conformant(&taken), ["picked"]));
        assert!(
            why.contains("takes it from the content, and an answer to HEAD has none"),
            "{why}"
        );
    }
}
