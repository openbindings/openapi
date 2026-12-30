//! What a caller may expect of an answer: its representation, its header fields and its
//! failures. The adapter that callers use makes the requests wherever a caller is meant.
mod support;
use http::{HeaderValue, Method, Request, StatusCode, header};
use openbindings::{JsonLimits, JsonValue};
use openbindings_openapi::{KIND_31, KIND_32};
use openbindings_openapi_exposure::{
    At, Described, Edition, Exposures, Loss, Mount, Mounts, Place, Refused, Representation,
};
use serde_json::{Value, json};
use support::*;

const JSON: &str = "application/json";
const TEXT: &str = "text/plain; charset=utf-8";
const PROBLEM: &str = "application/problem+json";
const BOTH: [Edition; 2] = [Edition::V31, Edition::V32];
const EDITIONS: [(&str, &str); 2] = [("3.1.2", KIND_31), ("3.2.1", KIND_32)];

fn read_place() -> Place {
    Place::at("GET", "/read")
}
/// One operation without input, `read`, that has this output.
fn read(
    output: Value,
    place: Place,
) -> Result<Exposures, Vec<openbindings_openapi_exposure::Unfit>> {
    let document = document(json!({"read": {"input": false, "output": output}}));
    set(&document, vec![("read", place)])
}
fn text() -> Value {
    json!({"type": "string"})
}
fn value(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
/// The data of the generated binding.
fn bound(described: &Described) -> Value {
    let whole: Value = serde_json::from_str(&described.document.value().text()).unwrap();
    whole["bindings"]["read.http"]["data"].clone()
}
/// A request whose `Accept` has these lines.
fn accepting(lines: &[&str]) -> http::request::Parts {
    let mut request = get(Method::GET, "/shop/read");
    for line in lines {
        let line = HeaderValue::from_str(line).unwrap();
        request.headers.append(header::ACCEPT, line);
    }
    request
}
/// The media type of the answer to such a request, or none if it is refused.
fn chosen(all: &Exposures, lines: &[&str]) -> Option<String> {
    let one = all.get("read").unwrap();
    let media = |headers: &http::HeaderMap| {
        let media = headers[header::CONTENT_TYPE].to_str().unwrap();
        media.to_owned()
    };
    match one.choose(&accepting(lines)) {
        Ok(reply) if reply.several() => Some(media(reply.start().unwrap().headers())),
        Ok(reply) => Some(media(
            reply.answer(Some(&value(r#""x""#))).unwrap().headers(),
        )),
        Err(why) => {
            assert_eq!((why.status.as_u16(), why.at), (406, At::Header));
            assert!(!why.message.contains("SECRET"), "{why}");
            None
        }
    }
}

/// RFC 9110 §12.5.1: the closest range decides, the highest weight wins, and zero refuses.
#[test]
fn accept_decides_by_the_closest_range_and_the_highest_weight() {
    let first = |a, b| read(text(), read_place().respond_as(a).also_respond_as(b)).unwrap();
    let text_first = first(Representation::Text, Representation::Json);
    let json_first = first(Representation::Json, Representation::Text);
    let cases: &[(&[&str], Option<&str>)] = &[
        (&["application/json;q=0, text/plain"], Some(TEXT)),
        (&["text/plain;q=0, */*"], Some(JSON)),
        (&["text/plain;q=0.2, application/json;q=0.7"], Some(JSON)),
        (&["application/json;q=0.7, text/plain;q=0.701"], Some(TEXT)),
        (&["text/*;q=0.5, */*;q=0.1"], Some(TEXT)),
        (&["*/*;q=0.9, text/*;q=0.1"], Some(JSON)),
        (&["application/*, text/plain;q=0.9"], Some(JSON)),
        // The parameter makes the range closer, and it is the one that refuses.
        (
            &["text/plain; charset=utf-8;q=0, text/plain, application/json;q=0.1"],
            Some(JSON),
        ),
        (
            &["text/plain; charset=us-ascii, application/json;q=0.1"],
            Some(JSON),
        ),
        (&["application/json; charset=utf-8"], Some(JSON)),
        (&["APPLICATION/JSON"], Some(JSON)),
        (&["image/png", "application/json;q=0.1"], Some(JSON)),
        // A comma in a quoted text ends no member.
        (
            &[r#"image/png; a="b, text/plain", application/json"#],
            Some(JSON),
        ),
        // It is small, and no refusal.
        (&["application/json;q=0.0001"], Some(JSON)),
        (&["*/*;q=0"], None),
        (&["application/json;q=0"], None),
        (&["application/json;q=0, text/plain;q=0.000, */*"], None),
        (&["image/png"], None),
        (&["image/SECRET, text/html"], None),
    ];
    for (lines, media) in cases {
        for all in [&text_first, &json_first] {
            assert_eq!(chosen(all, lines).as_deref(), *media, "{lines:?}");
        }
    }
    // Nothing prefers one of them, or nothing that can be read. Then the author's order holds.
    let open: &[&[&str]] = &[
        &[],
        &[""],
        &["*/*"],
        &["*; q=.2, */*; q=.2"],
        &["application/json, text/plain"],
        &["text/plain, application/json"],
        &["SECRET"],
    ];
    for lines in open {
        assert_eq!(
            chosen(&text_first, lines).as_deref(),
            Some(TEXT),
            "{lines:?}"
        );
        assert_eq!(
            chosen(&json_first, lines).as_deref(),
            Some(JSON),
            "{lines:?}"
        );
    }
}

/// RFC 9110 §12.5.1 lets a server disregard the field, and one representation leaves no choice.
#[test]
fn one_representation_is_given_whatever_accept_says() {
    let all = read(text(), read_place()).unwrap();
    let any: [&[&str]; 3] = [&[], &["*/*;q=0"], &["image/png"]];
    for lines in any {
        assert_eq!(chosen(&all, lines).as_deref(), Some(JSON));
    }
    let answer = all.get("read").unwrap().answer(Some(&value("1"))).unwrap();
    assert!(!answer.headers().contains_key(header::VARY));
    for edition in BOTH {
        let openapi = all.describe_for(&address(), edition).unwrap().openapi;
        let responses = &openapi["paths"]["/read"]["get"]["responses"];
        assert!(responses.get("406").is_none());
    }
}

#[test]
fn a_request_that_takes_no_representation_reaches_no_operation() {
    let place = read_place().also_respond_as(Representation::Text);
    let all = read(text(), place).unwrap();
    let one = all.get("read").unwrap();
    let host = Host::new(&all, Gives::One(Some(json!("x"))));
    let ask = |accept: &str| {
        let request = Request::get("/shop/read").header(header::ACCEPT, accept);
        host.serve(request.body(vec![]).unwrap()).0
    };
    for accept in ["*/*;q=0", "image/SECRET"] {
        let answer = ask(accept);
        assert_eq!(answer.status(), StatusCode::NOT_ACCEPTABLE);
        assert_eq!(answer.headers()[header::CONTENT_TYPE], TEXT);
        assert_eq!(answer.headers()[header::VARY], "Accept");
        let reason = String::from_utf8(answer.into_body()).unwrap();
        assert!(reason.contains(JSON) && reason.contains(TEXT), "{reason}");
        assert!(!reason.contains("SECRET"));
    }
    assert!(host.reached.lock().unwrap().is_empty());
    let answer = ask("text/plain");
    assert_eq!(answer.headers()[header::VARY], "Accept");
    assert_eq!(answer.body().as_slice(), b"x");
    assert_eq!(host.reached.lock().unwrap().len(), 1);

    // A host that does not choose is told, and cannot give the wrong one.
    let why = one.answer(Some(&value("1"))).unwrap_err().to_string();
    assert!(why.contains("choose"), "{why}");
    for edition in BOTH {
        let described = all.describe_for(&address(), edition).unwrap();
        let responses = &described.openapi["paths"]["/read"]["get"]["responses"];
        assert_eq!(responses["406"]["content"][TEXT]["schema"], text());
        let content = responses["200"]["content"].as_object().unwrap();
        let media: Vec<_> = content.keys().collect();
        assert_eq!(media, [JSON, TEXT]);
        assert_eq!(bound(&described)["responseMedia"], JSON);
        // An application that reads its requests itself states its own refusal.
        let own = || {
            let mut at = address();
            at.own_reading = true;
            at
        };
        let notes = |all: &Exposures| all.describe_for(&own(), edition).unwrap().notes;
        let says = |notes: Vec<String>| notes.iter().any(|it| it.contains("406"));
        assert!(says(notes(&all)));
        let place = read_place().also_respond_as(Representation::Text);
        let place = place.fails("406", json!({"description": "No"}));
        assert!(!says(notes(&read(text(), place).unwrap())));
    }
}

fn lines() -> Place {
    let place = read_place().lines().success(201);
    place.also_respond_as(Representation::Json)
}
fn several() -> Exposures {
    let place = lines().accept(Loss::LateFailure);
    let place = place.fails("500", json!({"description": "It did not work"}));
    read(json!({"type": ["array", "null"]}), place).unwrap()
}

/// Programs that read only the OpenAPI document often take JSON first. The author has to
/// accept what happens to them then, and the document says it.
#[test]
fn a_single_value_beside_several_is_a_loss_that_callers_are_told_of() {
    let output = json!({"type": ["array", "null"]});
    let why = reasons(read(output.clone(), lines()));
    assert!(why.contains("Loss::LateFailure"), "{why}");
    assert!(why.contains("fails after the call has run"), "{why}");
    assert!(why.contains("none or several"), "{why}");

    let all = several();
    let says = |all: &Exposures, part: &str| all.notes().iter().any(|it| it.contains(part));
    assert!(says(&all, "accepted, an answer as application/json"));
    assert!(!says(&all, "State 500"));
    // The host needs an answer for that failure.
    let silent = read(output, lines().accept(Loss::LateFailure)).unwrap();
    assert!(says(&silent, "State 500"));

    let schema = json!({"type": ["array", "null"]});
    for edition in BOTH {
        let described = all.describe_for(&address(), edition).unwrap();
        let responses = &described.openapi["paths"]["/read"]["get"]["responses"];
        assert!(responses.get("204").is_none());
        let success = &responses["201"];
        assert_eq!(success["content"].as_object().unwrap().len(), 2);
        assert_eq!(success["content"][JSON], json!({"schema": schema}));
        let each = match edition {
            Edition::V32 => json!({"itemSchema": schema}),
            _ => json!({}),
        };
        assert_eq!(success["content"]["application/jsonl"], each);
        let said = success["description"].as_str().unwrap();
        for part in [
            "application/json holds exactly one value",
            "it fails after it has run",
            "Ask for application/jsonl to get every value",
        ] {
            assert!(said.contains(part), "{said}");
        }
        let data = bound(&described);
        assert_eq!(data["responseMedia"], "application/jsonl");
        assert_eq!(
            data.get("responseRecords").is_some(),
            edition == Edition::V31
        );
    }
}

#[tokio::test]
async fn a_single_value_is_the_whole_result_or_a_failure() {
    let all = several();
    for edition in BOTH {
        let described = all.describe_for(&address(), edition).unwrap();
        for values in [vec![], vec![json!([1, 2]), Value::Null]] {
            let expected: Vec<_> = values.iter().map(Value::to_string).collect();
            let host = Host::new(&all, Gives::Many(values, true));
            let seen = call(&host, &described, "read", None).await;
            assert_eq!((seen.values, seen.error), (expected, None));
        }
        // Another caller of the same address reads JSON.
        let text = described.document.value().text().into_owned();
        let mut raw: Value = serde_json::from_str(&text).unwrap();
        let data = &mut raw["bindings"]["read.http"]["data"];
        data["responseMedia"] = JSON.into();
        data.as_object_mut().unwrap().remove("responseRecords");
        let single = conformant(&raw);
        for (values, expected) in [
            // An array is one value.
            (vec![json!([1, 2])], Some("[1,2]")),
            (vec![Value::Null], Some("null")),
            (vec![], None),
            (vec![json!([1]), json!([2])], None),
        ] {
            let host = Host::new(&all, Gives::Many(values, true));
            let seen = call_with(&host, &single, "read.http", None, None).await;
            assert_eq!(seen.values.first().map(String::as_str), expected);
            assert_eq!(seen.error.is_some(), expected.is_none(), "{:?}", seen.error);
            assert_eq!(host.reached.lock().unwrap().len(), 1);
        }
    }
    let one = all.get("read").unwrap();
    let reply = one.choose(&accepting(&[JSON])).unwrap();
    let why = reply.answer(None).unwrap_err().to_string();
    assert!(why.contains("exactly one value"), "{why}");
    assert!(reply.start().is_err() && reply.item(&value("1")).is_err());
    let answer = reply.answer(Some(&value("[1.10]"))).unwrap();
    assert_eq!(answer.status(), StatusCode::CREATED);
    assert_eq!(answer.body().as_slice(), b"[1.10]");
    let reply = one.choose(&accepting(&[])).unwrap();
    assert!(reply.several() && reply.answer(Some(&value("1"))).is_err());
    assert_eq!(reply.start().unwrap().headers()[header::VARY], "Accept");
}

#[test]
fn representations_that_say_nothing_or_cannot_be_written_are_refused() {
    let json = Representation::Json;
    for (output, place, part) in [
        (text(), read_place().also_respond_as(json), "twice"),
        (
            json!({"type": "object"}),
            read_place().also_respond_as(Representation::Text),
            "explicit string schema",
        ),
        (json!(false), lines(), "allows none"),
        (
            text(),
            read_place()
                .also_respond_as(Representation::Text)
                .outcome(406),
            "406",
        ),
    ] {
        let why = reasons(read(output, place));
        assert!(why.contains(part), "{why}");
    }
}

fn tagged() -> Value {
    let mut schema = object(
        json!({"etag": text(), "next": text(), "name": text(), "size": {"type": "integer"}}),
        &["etag", "name"],
    );
    schema["properties"]["maybe"] = json!({"type": ["string", "null"]});
    schema
}
fn headed() -> Place {
    let place = read_place().response_header("ETag", "etag");
    let place = place.response_header("X-Next", "next");
    place.fails("500", json!({"description": "It did not work"}))
}

/// OA31-045 and OA31-123: a member of the output comes from the header, as a string.
#[tokio::test]
async fn members_of_the_output_travel_in_the_header() {
    let all = read(tagged(), headed()).unwrap();
    for edition in BOTH {
        let described = all.describe_for(&address(), edition).unwrap();
        let responses = &described.openapi["paths"]["/read"]["get"]["responses"];
        assert!(responses.get("204").is_none(), "callers would read {{}}");
        let headers = &responses["200"]["headers"];
        assert_eq!(headers["etag"]["required"], true);
        assert_eq!(headers["etag"]["schema"], text());
        assert_eq!(headers["x-next"]["required"], false);
        let body = &responses["200"]["content"][JSON]["schema"];
        assert_eq!(body["required"], json!(["name"]));
        assert_eq!(body["additionalProperties"], false);
        let named = body["properties"].as_object().unwrap();
        assert!(!named.contains_key("etag") && !named.contains_key("next"));
        for given in [
            json!({"etag": "\"v1\"", "name": "a", "next": "é, b"}),
            json!({"etag": "", "name": "a", "size": 3}),
        ] {
            let host = Host::new(&all, Gives::One(Some(given.clone())));
            let seen = call(&host, &described, "read", None).await;
            assert_eq!(seen.error, None);
            let got: Vec<Value> = (seen.values.iter())
                .map(|it| serde_json::from_str(it).unwrap())
                .collect();
            assert_eq!(got, [given]);
        }
        // The description says enough to mount it again.
        let mounts = Mounts::new(&described.document, ["read.http"]).unwrap();
        let one = mounts.find(&Method::GET, "/read").one().unwrap();
        let answer = one
            .answer(Some(&value(r#"{"etag":"v","name":"a"}"#)))
            .unwrap();
        assert_eq!(answer.headers()[header::ETAG], "v");
        assert_eq!(answer.body().as_slice(), br#"{"name":"a"}"#);
    }
    let one = all.get("read").unwrap();
    for (given, part) in [
        (r#"{"name":"a"}"#, "no etag"),
        (
            r#"{"etag":"SECRET","etag":"b","name":"a"}"#,
            "one member name twice",
        ),
        // The content alone would lose one of them without a word.
        (
            r#"{"etag":"v","name":"SECRET","name":"b"}"#,
            "one member name twice",
        ),
        (r#"{"etag":"SECRET\nx","name":"a"}"#, "etag"),
        (r#"{"etag":" SECRET","name":"a"}"#, "etag"),
        (r#"{"etag":"SECRET\u0100","name":"a"}"#, "etag"),
        (r#"{"etag":3,"name":"a"}"#, "etag"),
        ("[]", "an object"),
    ] {
        let why = one.answer(Some(&value(given))).unwrap_err().to_string();
        assert!(why.contains(part) && !why.contains("SECRET"), "{why}");
    }
    let why = one.answer(None).unwrap_err().to_string();
    assert!(why.contains("without a value"), "{why}");
}

#[test]
fn a_header_that_callers_could_not_read_as_the_member_is_refused() {
    let at = |field: &str, member: &str| read_place().response_header(field, member);
    for (place, part) in [
        (at("Content-Type", "name"), "OpenAPI ignores"),
        (at("Set-Cookie", "name"), "OA31-123"),
        (at("Content-Length", "name"), "OA31-123"),
        (at("no name", "name"), "no name of a field"),
        (at("X-Size", "size"), "not said to be a string"),
        (at("X-Maybe", "maybe"), "can be null"),
        (at("X-Other", "other"), "does not name other"),
        (
            at("X-A", "name").response_header("x-a", "etag"),
            "the header x-a twice",
        ),
        (
            at("X-A", "name").response_header("X-B", "name"),
            "name has two places",
        ),
        (at("X-A", "name").lines(), "several values"),
        (at("X-A", "name").respond_as(Representation::Text), "output"),
    ] {
        let why = reasons(read(tagged(), place));
        assert!(why.contains(part), "{part}: {why}");
    }
    let why = reasons(read(text(), at("X-A", "name")));
    assert!(why.contains("not said to be an object"), "{why}");

    // What the schema says of both parts together is a loss that is named.
    let mut output = tagged();
    output["dependentRequired"] = json!({"next": ["size"]});
    let why = reasons(read(output.clone(), headed()));
    assert!(why.contains("the output's dependentRequired"), "{why}");
    assert!(why.contains("the answer") && why.contains("Loss::Constraint"));
    assert!(read(output, headed().accept(Loss::Constraint)).is_ok());

    // Without a stated failure the host has none for a result that no header can hold.
    let all = read(tagged(), at("ETag", "etag")).unwrap();
    assert!(all.notes().iter().any(|it| it.contains("State 500")));
}

fn busy() -> Value {
    json!({"description": "Busy",
        "content": {JSON: {"schema": {"type": "object", "required": ["error"]}}},
        "headers": {"Retry-After": {"required": true, "schema": {"type": "integer"}}}})
}

#[test]
fn a_failure_is_what_its_response_object_says() {
    let place = read_place().fails("503", busy());
    let place = place.fails("502", json!({"$ref": "https://shop.example/a.json#/x"}));
    let place = place.fails(
        "4XX",
        json!({"description": "No", "content": {"text/*": {}}}),
    );
    let all = read(text(), place).unwrap();
    assert!(
        all.notes()
            .iter()
            .any(|it| it.contains("502 is declared in another document"))
    );
    let one = all.get("read").unwrap();
    let later = |mut answer: http::Response<Vec<u8>>| {
        let seconds = HeaderValue::from_static("7");
        answer.headers_mut().insert(header::RETRY_AFTER, seconds);
        answer
    };
    let refused = |answer, part: &str| {
        let why = one.failure(answer).unwrap_err().to_string();
        assert!(why.contains(part), "{why}");
    };
    refused(later(failing(503, "text/plain", b"{}")), JSON);
    refused(later(failing(503, "", b"")), JSON);
    refused(failing(503, JSON, b"{}"), "Retry-After");
    // It comes back as it was.
    let answer = one.failure(later(failing(503, JSON, b"{}"))).unwrap();
    assert_eq!(answer.headers()[header::RETRY_AFTER], "7");
    assert_eq!(answer.body().as_slice(), b"{}");
    // Nobody here can see what the other document says.
    assert!(one.failure(failing(502, "image/png", b"x")).is_ok());
    assert!(one.failure(failing(404, "text/html", b"x")).is_ok());
    refused(failing(404, JSON, b"{}"), "text/*");
    // This one has its own declaration beside the range: the reason as text.
    refused(failing(400, "text/html", b"x"), "text/plain");
    assert!(one.failure(failing(400, TEXT, b"x")).is_ok());
}

/// This package's own refusals are described without a word of the author, and a host can give
/// them too, for an input that the schema does not allow.
#[test]
fn a_status_that_this_package_refuses_with_is_a_declared_failure() {
    for (place, not_acceptable) in [
        (read_place(), false),
        (read_place().also_respond_as(Representation::Text), true),
    ] {
        let all = read(text(), place).unwrap();
        let one = all.get("read").unwrap();
        for (status, declared) in [(400, true), (406, not_acceptable), (422, false)] {
            let code = StatusCode::from_u16(status).unwrap();
            assert_eq!(one.declares(code), declared, "{status}");
            let answer = one.failure(failing(status, TEXT, b"x"));
            assert_eq!(answer.is_ok(), declared, "{status}");
            let described = all.describe_for(&address(), Edition::V32).unwrap().openapi;
            let responses = &described["paths"]["/read"]["get"]["responses"];
            assert_eq!(responses.get(status.to_string()).is_some(), declared);
        }
        assert!(one.failure(failing(400, JSON, b"{}")).is_err());
    }
}

/// OA31-122: callers read no text with half a surrogate pair, and keep the last of two members
/// with one name. So no answer has either, wherever a value is written as JSON.
#[test]
fn json_that_callers_cannot_read_back_is_never_written() {
    let one = |place: Place| {
        let all = read(json!({}), place.outcome(409)).unwrap();
        all.get("read").unwrap().clone()
    };
    let (whole, each) = (one(read_place()), one(read_place().lines()));
    let content = json!({"description": "-", "content": {JSON: {}}});
    let responses = json!({"200": content, "409": content});
    let says = json!({"failure": ["409"]});
    let mounts = mount(&existing(EDITIONS[0], responses, json!({}), says)).unwrap();
    let old = mounts.find(&Method::GET, "/a").one().unwrap();
    let conflict = StatusCode::CONFLICT;
    let written = |given: &str| {
        let given = value(given);
        let body = |it: http::Response<Vec<u8>>| it.into_body();
        [
            whole.answer(Some(&given)).map(body),
            whole.outcome(conflict, &given).map(body),
            each.item(&given),
            old.answer(Some(&given)).map(body),
            old.outcome(conflict, Some(&given)).map(body),
        ]
    };
    for (given, part) in [
        (r#"{"SECRET":1,"SECRET":2}"#, "one member name twice"),
        (r#"[{"a":{"b":1,"b":"SECRET"}}]"#, "one member name twice"),
        // The same name, written in two ways.
        (r#"{"a":1,"\u0061":2}"#, "one member name twice"),
        (r#""SECRET\ud800""#, "half a surrogate pair"),
        (r#"{"a":["\udc00SECRET"]}"#, "half a surrogate pair"),
        (r#"[{"\ud83dSECRET":1}]"#, "half a surrogate pair"),
    ] {
        for found in written(given) {
            let why = found.unwrap_err().to_string();
            assert!(why.contains(part) && !why.contains("SECRET"), "{why}");
        }
    }
    // Two halves are one character, an escaped backslash begins no escape, and members of two
    // objects can have one name.
    for given in [
        r#""\ud83d\ude00""#,
        r#""\\ud800""#,
        r#"[{"a":1},{"a":{"a":2}}]"#,
    ] {
        for found in written(given) {
            let found = found.unwrap();
            let found = value(std::str::from_utf8(&found).unwrap());
            assert_eq!(found.semantic_eq(&value(given)), Some(true), "{given}");
        }
    }
}

/// OpenAPI takes the most specific media type of a declaration, in the order of OA31-033.
#[test]
fn the_closest_media_type_says_what_a_failure_holds() {
    let stated = |content: Value| {
        let place = read_place().also_respond_as(Representation::Text);
        let response = json!({"description": "No", "content": content});
        read(text(), place.fails("406", response)).unwrap()
    };
    let (any, only) = (json!({}), json!({"schema": {"const": 3}}));
    for (content, media) in [
        (json!({"text/*": any, "text/plain": only}), None),
        (json!({"text/*": only, "text/plain": any}), Some(TEXT)),
        (json!({"*/*": any, "text/*": only}), Some(PROBLEM)),
        (json!({"text/plain": only, TEXT: any}), Some(TEXT)),
        (
            json!({"application/*": only, "application/*+json": any}),
            Some(PROBLEM),
        ),
        (json!({"application/*+json": any, PROBLEM: only}), None),
        (json!({"application/*+xml": any}), None),
    ] {
        let all = stated(content.clone());
        let named = all.notes().iter().any(|it| it.contains("406"));
        assert_eq!(named, media.is_none(), "{content}: {:?}", all.notes());
        let answer = all.get("read").unwrap().refuse(&turned_away(&all));
        let sent = answer
            .ok()
            .map(|it| it.headers()[header::CONTENT_TYPE].clone());
        assert_eq!(
            sent.as_ref().map(|it| it.to_str().unwrap()),
            media,
            "{content}"
        );
    }
}

/// One field says of which type the content is.
#[test]
fn a_failure_with_two_content_types_is_refused() {
    let place = read_place().fails("409", json!({"description": "-", "content": {JSON: {}}}));
    let all = read(text(), place).unwrap();
    let one = all.get("read").unwrap();
    let responses = json!({"200": {"description": "-", "content": {JSON: {}}},
        "409": {"description": "-", "content": {JSON: {}}}});
    let mounts = mount(&existing(EDITIONS[0], responses, json!({}), json!({}))).unwrap();
    let old = mounts.find(&Method::GET, "/a").one().unwrap();
    let mut answer = failing(409, JSON, b"{}");
    assert!(one.failure(answer.clone()).is_ok() && old.failure(answer.clone()).is_ok());
    let more = HeaderValue::from_static("text/html");
    answer.headers_mut().append(header::CONTENT_TYPE, more);
    for found in [one.failure(answer.clone()), old.failure(answer)] {
        let why = found.unwrap_err().to_string();
        assert!(why.contains("Content-Type twice"), "{why}");
    }
}

/// RFC 9110 §15.4: what stands at the `Location` would arrive in place of the failure. A 304
/// leads nowhere.
#[test]
fn a_redirect_is_no_failure() {
    let any = || json!({"description": "-"});
    let place = read_place().fails("default", any());
    let all = read(text(), place).unwrap();
    let one = all.get("read").unwrap();
    let responses = json!({"200": {"description": "-", "content": {JSON: {}}}, "3XX": any()});
    let mounts = mount(&existing(EDITIONS[0], responses, json!({}), json!({}))).unwrap();
    let old = mounts.find(&Method::GET, "/a").one().unwrap();
    for (status, leads) in [(300, true), (302, true), (308, true), (304, false)] {
        let mut answer = failing(status, "", b"");
        assert!(one.failure(answer.clone()).is_ok() && old.failure(answer.clone()).is_ok());
        let there = HeaderValue::from_static("/b");
        answer.headers_mut().insert(header::LOCATION, there);
        for found in [one.failure(answer.clone()), old.failure(answer)] {
            match found {
                Ok(_) => assert!(!leads, "{status}"),
                Err(why) => assert!(leads && why.to_string().contains("Location"), "{why}"),
            }
        }
    }
}

/// A refused request, by its status.
fn turned_away(all: &Exposures) -> Refused {
    let one = all.get("read").unwrap();
    let request = accepting(&["*/*;q=0"]);
    one.choose(&request).unwrap_err()
}

#[test]
fn a_refusal_has_the_form_that_its_author_states() {
    let stated = |response: Value| {
        let place = read_place().also_respond_as(Representation::Text);
        read(text(), place.fails("406", response)).unwrap()
    };
    let with = |media: &str, schema: Value| json!({"description": "No", "content": {media: {"schema": schema}}});
    let problem = |detail: Value| {
        json!({"type": "object", "required": ["title"], "properties": {
            "title": text(), "status": {"type": "integer"}, "detail": detail}})
    };
    for (response, media) in [
        (with(TEXT, text()), Some(TEXT)),
        (
            json!({"description": "No", "content": {"text/*": {}}}),
            Some(TEXT),
        ),
        (json!({"description": "No"}), None),
        (with(PROBLEM, problem(text())), Some(PROBLEM)),
        (
            json!({"description": "No", "content": {PROBLEM: {}}}),
            Some(PROBLEM),
        ),
    ] {
        let all = stated(response);
        assert!(
            !all.notes().iter().any(|it| it.contains("406")),
            "{:?}",
            all.notes()
        );
        let why = turned_away(&all);
        let answer = all.get("read").unwrap().refuse(&why).unwrap();
        assert_eq!(answer.status(), StatusCode::NOT_ACCEPTABLE);
        let sent = answer.headers().get(header::CONTENT_TYPE);
        assert_eq!(sent.map(|it| it.to_str().unwrap()), media);
        match media {
            Some(PROBLEM) => {
                let body: Value = serde_json::from_slice(answer.body()).unwrap();
                let whole =
                    json!({"title": "Not Acceptable", "status": 406, "detail": why.message});
                assert_eq!(body, whole);
            }
            Some(_) => assert_eq!(answer.body().as_slice(), why.message.as_bytes()),
            None => assert!(answer.body().is_empty()),
        }
        // It is what the description declares.
        assert!(all.get("read").unwrap().failure(answer).is_ok());
    }
    for (response, part) in [
        (with(JSON, json!({})), JSON),
        (
            with(TEXT, json!({"type": "string", "maxLength": 3})),
            "may not allow",
        ),
        (
            with(PROBLEM, problem(json!({"type": "integer"}))),
            "may not allow",
        ),
        (busy(), "Retry-After"),
    ] {
        let all = stated(response);
        let named = |it: &String| it.contains("406") && it.contains(part);
        assert!(all.notes().iter().any(named), "{:?}", all.notes());
        let why = turned_away(&all);
        let why = all
            .get("read")
            .unwrap()
            .refuse(&why)
            .unwrap_err()
            .to_string();
        assert!(why.contains(part) && why.contains("failure"), "{why}");
    }
}

/// The author may name a shared schema as the OBI does or as the OpenAPI document does.
#[test]
fn a_refusal_can_have_a_shared_schema_by_either_name() {
    let problem = json!({"type": "object", "properties": {"title": text(), "detail": text()}});
    let raw = |schemas: Value| {
        json!({"openbindings": "0.2.0", "schemas": schemas,
            "operations": {"read": {"input": false, "output": text()}}})
    };
    let stated = |raw: &Value, name: &str| {
        let content = json!({PROBLEM: {"schema": {"$ref": name}}});
        let place = read_place().also_respond_as(Representation::Text);
        let place = place.fails("406", json!({"description": "No", "content": content}));
        set(&conformant(raw), vec![("read", place)]).unwrap()
    };
    let one = raw(json!({"acme/Problem": problem}));
    for name in [
        "#/schemas/acme~1Problem",
        "#/components/schemas/acme_2FProblem",
    ] {
        let all = stated(&one, name);
        assert!(!all.notes().iter().any(|it| it.contains("406")), "{name}");
        let answer = all.get("read").unwrap().refuse(&turned_away(&all)).unwrap();
        assert_eq!(answer.headers()[header::CONTENT_TYPE], PROBLEM);
        all.describe_for(&address(), Edition::V32).unwrap();
    }
    // Two schemas have that name in the OpenAPI document, and one leads nowhere.
    let two = raw(json!({"acme/Problem": problem, "acme_2FProblem": problem}));
    for (raw, name) in [
        (&two, "#/components/schemas/acme_2FProblem"),
        (&one, "#/components/schemas/Other"),
    ] {
        let all = stated(raw, name);
        assert!(all.notes().iter().any(|it| it.contains("may not allow")));
        assert!(all.get("read").unwrap().refuse(&turned_away(&all)).is_err());
    }
}

/// An existing binding `picked` of `use`, whose GET /a has these responses.
fn existing(edition: (&str, &str), responses: Value, output: Value, says: Value) -> Value {
    let (version, kind) = edition;
    let mut data = json!({"path": "/a", "method": "get", "input": {}});
    for (name, it) in says.as_object().unwrap() {
        data[name] = it.clone();
    }
    json!({"openbindings": "0.2.0",
        "operations": {"use": {"input": false, "output": output}},
        "sources": {"api": {"kind": kind, "data": {"document": {
            "openapi": version, "info": {"title": "Shop", "version": "1"},
            "servers": [{"url": "https://shop.example/shop"}],
            "paths": {"/a": {"get": {"responses": responses}}}}}}},
        "bindings": {"picked": {"operation": "use", "source": "api", "data": data}}})
}
fn mount(raw: &Value) -> Result<Mounts, Vec<openbindings_openapi_exposure::Unfit>> {
    Mounts::new(&conformant(raw), [Mount::binding("picked")])
}
fn noted(mounts: &Mounts, parts: &[&str]) -> bool {
    let has = |note: &String| parts.iter().all(|part| note.contains(part));
    mounts.notes().iter().any(has)
}

#[tokio::test]
async fn an_existing_source_with_several_representations_is_negotiated_too() {
    for edition in EDITIONS {
        let schema = json!({"schema": text()});
        let content = json!({JSON: schema, "text/csv": schema, TEXT: schema});
        let responses = json!({"200": {"description": "-", "content": content}});
        let raw = existing(edition, responses, text(), json!({}));
        let mounts = mount(&raw).unwrap();
        assert!(noted(&mounts, &["text/csv", "never given here"]));
        assert!(noted(
            &mounts,
            &["with 406, which the source does not declare", "plain text"]
        ));
        let one = mounts.find(&Method::GET, "/a").one().unwrap();
        for (accept, media) in [("text/plain", TEXT), ("*/*", JSON), (JSON, JSON)] {
            let reply = one.choose(&accepting(&[accept])).unwrap();
            let answer = reply.answer(Some(&value(r#""x""#))).unwrap();
            assert_eq!(answer.headers()[header::CONTENT_TYPE], media);
            assert_eq!(answer.headers()[header::VARY], "Accept");
        }
        assert!(one.answer(Some(&value(r#""x""#))).is_err());
        let why = one.choose(&accepting(&["text/csv"])).unwrap_err();
        assert_eq!(
            one.refuse(&why).unwrap().status(),
            StatusCode::NOT_ACCEPTABLE
        );

        // A binding that selects one of them prefers it, and its callers get it.
        let mut picks = raw.clone();
        picks["bindings"]["picked"]["data"]["responseMedia"] = TEXT.into();
        let mounts = mount(&picks).unwrap();
        let one = mounts.find(&Method::GET, "/a").one().unwrap();
        let answer = one.choose(&accepting(&[])).unwrap();
        let answer = answer.answer(Some(&value(r#""x""#))).unwrap();
        assert_eq!(answer.headers()[header::CONTENT_TYPE], TEXT);
        let host = Host::mounted(mounts, Gives::One(Some(json!("x"))));
        let seen = call_with(&host, &conformant(&picks), "picked", None, None).await;
        assert_eq!((seen.values, seen.error), (vec![r#""x""#.to_owned()], None));

        picks["bindings"]["picked"]["data"]["responseMedia"] = "text/csv".into();
        assert!(reasons(mount(&picks)).contains("selected response media type"));
    }
}

#[tokio::test]
async fn an_existing_output_map_is_turned_round() {
    let output = |required: &[&str]| {
        object(
            json!({"etag": text(), "item": {"type": "integer"}}),
            required,
        )
    };
    let etag = |required: bool| json!({"ETag": {"required": required, "schema": text()}});
    let ok = |schema: Value, headers: Value| {
        json!({"200": {"description": "-", "headers": headers, "content": {JSON: {"schema": schema}}},
            "500": {"description": "-"}})
    };
    let map = |body: &str| json!({"output": {"body": body, "header": {"ETag": "etag"}}});
    let rest = || object(json!({"item": {"type": "integer"}}), &["item"]);
    let number = || json!({"type": "integer"});
    let both = ["etag", "item"];
    for edition in EDITIONS {
        for (raw, body) in [
            (
                existing(edition, ok(rest(), etag(true)), output(&both), map("*")),
                r#"{"item":3}"#,
            ),
            (
                existing(
                    edition,
                    ok(number(), etag(true)),
                    output(&both),
                    map("item"),
                ),
                "3",
            ),
        ] {
            let mounts = mount(&raw).unwrap();
            assert!(!noted(&mounts, &["allows values"]), "{:?}", mounts.notes());
            assert!(!noted(&mounts, &["cannot be told"]), "{:?}", mounts.notes());
            let one = mounts.find(&Method::GET, "/a").one().unwrap();
            let given = json!({"etag": "\"v\"", "item": 3});
            let answer = one.answer(Some(&value(&given.to_string()))).unwrap();
            assert_eq!(answer.headers()[header::ETAG], "\"v\"");
            assert_eq!(answer.body().as_slice(), body.as_bytes());
            // Left out, the member would be lost.
            let more = value(r#"{"etag":"v","item":3,"more":1}"#);
            assert_eq!(one.answer(Some(&more)).is_err(), body == "3");
            let twice = value(r#"{"etag":"v","item":3,"item":4}"#);
            assert!(one.answer(Some(&twice)).is_err());
            assert!(one.answer(None).is_err());
            let host = Host::mounted(mounts, Gives::One(Some(given.clone())));
            let seen = call_with(&host, &conformant(&raw), "picked", None, None).await;
            assert_eq!(seen.error, None);
            let got: Value = serde_json::from_str(&seen.values[0]).unwrap();
            assert_eq!(got, given);
        }

        // A success that is the header alone.
        let at = object(json!({"at": text()}), &["at"]);
        let made = json!({"201": {"description": "-",
            "headers": {"Location": {"required": true, "schema": text()}}}});
        let says = json!({"output": {"header": {"Location": "at"}}});
        let raw = existing(edition, made, at, says);
        let host = Host::mounted(mount(&raw).unwrap(), Gives::One(Some(json!({"at": "/b"}))));
        let seen = call_with(&host, &conformant(&raw), "picked", None, None).await;
        assert_eq!(
            (seen.values, seen.error),
            (vec![r#"{"at":"/b"}"#.to_owned()], None)
        );

        let none = json!({});
        for (responses, required, says, part) in [
            // The source promises a header that the operation can leave out.
            (
                ok(rest(), etag(true)),
                &["item"][..],
                map("*"),
                "can come without etag",
            ),
            (
                ok(rest(), etag(true)),
                &both[..],
                none.clone(),
                "no part of the output is mapped",
            ),
            (
                ok(rest(), etag(true)),
                &both[..],
                json!({"output": "$"}),
                "an expression",
            ),
            (
                ok(rest(), etag(true)),
                &both[..],
                map("other"),
                "does not name other",
            ),
            (
                ok(rest(), none.clone()),
                &both[..],
                json!({"output": {"body": "*", "header": {"Set-Cookie": "etag"}}}),
                "OA31-123",
            ),
            (
                ok(rest(), etag(false)),
                &both[..],
                json!({"output": {"header": {"ETag": "etag"}}}),
                "does not say which member",
            ),
            (
                json!({"204": {"description": "-", "headers": etag(false)}}),
                &both[..],
                map("*"),
                "no success with content",
            ),
        ] {
            let why = reasons(mount(&existing(edition, responses, output(required), says)));
            assert!(why.contains(part), "{part}: {why}");
        }
        // The author hears of a header that callers of the document are not told of.
        let raw = existing(edition, ok(rest(), none.clone()), output(&both), map("*"));
        assert!(noted(
            &mount(&raw).unwrap(),
            &["header ETag", "does not describe"]
        ));
        // A maximum in the source that the operation does not keep is no secret.
        let short = json!({"ETag": {"schema": {"type": "string", "maxLength": 3}}});
        let raw = existing(edition, ok(rest(), short), output(&both), map("*"));
        assert!(noted(
            &mount(&raw).unwrap(),
            &["the response header ETag", "allows values"]
        ));
    }
}

/// A listed failure holds the operation's whole value, without the output map (OA31-046), and
/// the source's own form of a refusal is kept.
#[test]
fn an_existing_failure_and_refusal_keep_the_form_of_the_source() {
    for edition in EDITIONS {
        let schema = json!({"$ref": "#/components/schemas/Problem"});
        let responses = json!({
            "200": {"description": "-", "content": {JSON: {}}},
            "400": {"description": "-", "content": {PROBLEM: {"schema": schema}}},
            "409": {"description": "-", "content": {JSON: {}, "application/xml": {}}},
            "503": busy()});
        let mut raw = existing(edition, responses, json!({}), json!({"failure": ["409"]}));
        raw["sources"]["api"]["data"]["document"]["components"]["schemas"]["Problem"] = json!({
            "type": "object", "properties": {"title": text(), "status": {"type": "integer"}, "detail": text()}});
        let mounts = mount(&raw).unwrap();
        assert!(!noted(&mounts, &["refused here"]), "{:?}", mounts.notes());
        let one = mounts.find(&Method::GET, "/a").one().unwrap();
        let conflict = one
            .outcome(StatusCode::CONFLICT, Some(&value("{}")))
            .unwrap();
        assert_eq!(conflict.headers()[header::CONTENT_TYPE], JSON);
        let request = get(Method::GET, "/a?b=1");
        let why = one.decode(&request, "/a", b"", JsonLimits::default());
        let answer = one.refuse(&why.unwrap_err()).unwrap();
        assert_eq!(answer.headers()[header::CONTENT_TYPE], PROBLEM);
        let body: Value = serde_json::from_slice(answer.body()).unwrap();
        assert_eq!(
            (&body["status"], &body["title"]),
            (&json!(400), &json!("Bad Request"))
        );
        assert!(
            one.failure(failing(503, JSON, b"{}")).is_err(),
            "no Retry-After"
        );
        assert!(one.failure(failing(400, TEXT, b"x")).is_err());
    }
}

/// No result could be answered without a required member. Of the others the author hears.
#[test]
fn a_member_that_an_existing_output_map_leaves_out_is_refused_or_named() {
    let made = || {
        json!({"201": {"description": "-",
            "headers": {"Location": {"required": true, "schema": text()}}}})
    };
    let both = || json!({"at": text(), "id": text()});
    let says = json!({"output": {"header": {"Location": "at"}}});
    let mount = |output: Value| mount(&existing(EDITIONS[0], made(), output, says.clone()));
    let why = reasons(mount(object(both(), &["at", "id"])));
    assert!(why.contains("the output requires id, which"), "{why}");

    let late = "cannot be answered after the call has run, as";
    let optional = mount(object(both(), &["at"])).unwrap();
    assert!(noted(&optional, &["a result with id", late]));
    let mut open = object(json!({"at": text()}), &["at"]);
    let whole = mount(open.clone()).unwrap();
    assert!(!noted(&whole, &[late]), "{:?}", whole.notes());
    assert!(noted(&whole, &["no header field can hold its at"]));
    open.as_object_mut().unwrap().remove("additionalProperties");
    let open = mount(open).unwrap();
    assert!(noted(&open, &["schema does not name", late]));

    // The same beside a member that is the content.
    let responses = json!({"200": {"description": "-", "content": {JSON: {}}}});
    let says = json!({"output": {"body": "id"}});
    let raw = existing(EDITIONS[1], responses, object(both(), &["at", "id"]), says);
    let why = reasons(self::mount(&raw));
    assert!(why.contains("the output requires at, which"), "{why}");
}

#[test]
fn a_listed_failure_with_a_required_header_is_no_silent_answer() {
    for edition in EDITIONS {
        for listed in ["409", "4XX"] {
            let responses = json!({"200": {"description": "-", "content": {JSON: {}}},
                "404": {"description": "-", "content": {JSON: {}}},
                "409": busy(), "4XX": {"description": "-", "content": {JSON: {}}}});
            let says = json!({"failure": [listed, "404"]});
            let mounts = mount(&existing(edition, responses, json!({}), says)).unwrap();
            let named = [
                "read 409 as a value",
                "requires the header field Retry-After",
            ];
            assert!(noted(&mounts, &named), "{:?}", mounts.notes());
            assert!(!noted(&mounts, &["read 404 as a value"]));
            let one = mounts.find(&Method::GET, "/a").one().unwrap();
            let outcome = |status| one.outcome(status, Some(&value("{}")));
            let why = outcome(StatusCode::CONFLICT).unwrap_err().to_string();
            assert!(why.contains("Retry-After"), "{why}");
            assert!(outcome(StatusCode::NOT_FOUND).is_ok());
        }
        // `default` speaks for the range, and nobody reads a 407 as a value.
        let ask = json!({"Proxy-Authenticate": {"required": true, "schema": text()}});
        let responses = json!({"200": {"description": "-", "content": {JSON: {}}},
            "407": {"description": "-", "headers": ask, "content": {JSON: {}}}, "default": busy()});
        let says = json!({"failure": ["4XX"]});
        let mounts = mount(&existing(edition, responses, json!({}), says)).unwrap();
        let named = [
            "read 4XX as a value",
            "requires the header field Retry-After",
        ];
        assert!(noted(&mounts, &named), "{:?}", mounts.notes());
        assert!(!noted(&mounts, &["read 407 as a value"]));
        let one = mounts.find(&Method::GET, "/a").one().unwrap();
        assert!(
            one.outcome(StatusCode::NOT_FOUND, Some(&value("{}")))
                .is_err()
        );
    }
}

/// A listed range reaches a status that is declared by itself, whose schema is then the one that
/// counts. Callers would read a text where the source promises a number.
#[test]
fn every_declared_answer_that_a_listed_range_reaches_is_compared() {
    let of = |schema: Value| json!({"description": "-", "content": {JSON: {"schema": schema}}});
    let responses = |conflict: Value, other: &str| json!({"200": of(text()), "409": of(conflict), other: of(text())});
    let number = || json!({"type": "integer"});
    let short = || json!({"type": "string", "maxLength": 3});
    for edition in EDITIONS {
        for (listed, other) in [("4XX", "4XX"), ("4XX", "default"), ("409", "4XX")] {
            let says = || json!({"failure": [listed]});
            let raw = existing(edition, responses(number(), other), text(), says());
            let why = reasons(mount(&raw));
            assert!(why.contains("the answer 409 is integer"), "{why}");
            let raw = existing(edition, responses(short(), other), text(), says());
            let mounts = mount(&raw).unwrap();
            assert!(noted(&mounts, &["the answer 409", "allows values"]));
            let raw = existing(edition, responses(text(), other), text(), says());
            assert!(!noted(&mount(&raw).unwrap(), &["the answer 409"]));
        }
        // A listed 409 without a declaration of its own is what the range says.
        let responses = json!({"200": of(text()), "4XX": of(number())});
        let raw = existing(edition, responses, text(), json!({"failure": ["409"]}));
        let why = reasons(mount(&raw));
        assert!(why.contains("the answer 409 is integer"), "{why}");
        // Nobody reads a value from a 407.
        let responses = json!({"200": of(text()), "407": of(number()), "4XX": of(text())});
        let raw = existing(edition, responses, text(), json!({"failure": ["4XX"]}));
        mount(&raw).unwrap();
    }
}

/// A 401 that asks for a login is no value under a listed range, so its schema stands for
/// itself. Named by itself it can still be read as one, and it is compared.
#[test]
fn a_401_for_a_login_is_compared_only_where_failure_names_it() {
    let of = |schema: Value| json!({"description": "-", "content": {JSON: {"schema": schema}}});
    for (listed, others, login, mounted) in [
        ("4XX", "4XX", true, true),
        ("401", "4XX", true, false),
        ("4XX", "4XX", false, false),
        ("4XX", "default", true, true),
        ("4XX", "default", false, false),
        ("401", "4XX", false, false),
    ] {
        let responses = json!({"200": of(text()), "401": of(json!({"type": "object"})),
            (others): of(text())});
        let says = json!({"failure": [listed]});
        let mut raw = existing(EDITIONS[0], responses, text(), says);
        if login {
            let source = &mut raw["sources"]["api"]["data"]["document"];
            source["security"] = json!([{"login": []}]);
            source["components"]["securitySchemes"]["login"] =
                json!({"type": "http", "scheme": "bearer"});
        }
        match mount(&raw) {
            Ok(_) => assert!(mounted, "{listed}, {others}, {login}"),
            Err(why) => {
                let why = reasons::<()>(Err(why));
                assert!(
                    !mounted && why.contains("the answer 401 is object"),
                    "{why}"
                );
            }
        }
    }
}

/// Such a 401 is answered with `failure`, header and all. No value is missing there.
#[test]
fn a_listed_401_that_asks_for_a_login_needs_no_value() {
    let ask = json!({"WWW-Authenticate": {"required": true, "schema": text()}});
    let responses = json!({"200": {"description": "-", "content": {JSON: {}}},
        "401": {"description": "-", "headers": ask, "content": {JSON: {}}}});
    let mut raw = existing(
        EDITIONS[0],
        responses,
        json!({}),
        json!({"failure": ["401"]}),
    );
    let source = &mut raw["sources"]["api"]["data"]["document"];
    source["security"] = json!([{"login": []}]);
    source["components"]["securitySchemes"]["login"] = json!({"type": "http", "scheme": "bearer"});
    let mounts = mount(&raw).unwrap();
    assert!(noted(&mounts, &["read a 401 as a request to sign in"]));
    let value = noted(&mounts, &["callers read 401 as a value"]);
    assert!(!value, "{:?}", mounts.notes());
    let one = mounts.find(&Method::GET, "/a").one().unwrap();
    let mut answer = failing(401, JSON, b"{}");
    let bearer = HeaderValue::from_static("Bearer");
    answer
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, bearer);
    assert!(one.failure(answer).is_ok());
}

#[test]
fn an_existing_operation_without_a_result_answers_with_none() {
    let responses = json!({"200": {"description": "-", "content": {JSON: {}}},
        "204": {"description": "-"}});
    let raw = existing(EDITIONS[0], responses, json!(false), json!({}));
    let mounts = mount(&raw).unwrap();
    let one = mounts.find(&Method::GET, "/a").one().unwrap();
    assert!(one.answer(Some(&value("1"))).is_err());
    assert_eq!(one.answer(None).unwrap().status(), StatusCode::NO_CONTENT);
}

/// `Vary` comes with each success where `Accept` decides, and only there.
#[test]
fn an_existing_source_can_describe_vary() {
    for (content, several) in [
        (
            json!({JSON: {"schema": text()}, TEXT: {"schema": text()}}),
            true,
        ),
        (json!({JSON: {"schema": text()}}), false),
    ] {
        let mounted = |required: bool| {
            let vary = json!({"vary": {"required": required, "schema": text()}});
            let ok = json!({"description": "-", "headers": vary, "content": content});
            mount(&existing(
                EDITIONS[1],
                json!({"200": ok}),
                text(),
                json!({}),
            ))
        };
        let optional = mounted(false).unwrap();
        assert_eq!(noted(&optional, &["response header vary"]), !several);
        match mounted(true) {
            Ok(mounts) => {
                let one = mounts.find(&Method::GET, "/a").one().unwrap();
                let answer = one.choose(&accepting(&[])).unwrap();
                let answer = answer.answer(Some(&value(r#""x""#))).unwrap();
                assert!(several && answer.headers()[header::VARY] == "Accept");
            }
            Err(why) => assert!(!several && reasons::<()>(Err(why)).contains("header vary")),
        }
    }
}
