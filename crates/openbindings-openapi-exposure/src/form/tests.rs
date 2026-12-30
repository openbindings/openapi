//! Expectations come from the URL Standard, the OpenAPI texts, the kinds' own conformance
//! vectors, and bodies made by other software. `sent` asks our adapter for a body, to show
//! that what it writes is read back.
use super::*;
use openbindings::ConformantDocument;
use openbindings_invocation::{BindingInvokerExt, BindingRequest, CancellationToken, OutputEvent};
use openbindings_openapi::{
    Cancellation, KIND_31, KIND_32, OpenApi, Outcome, Transport,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
};

const URLENCODED: &str = "application/x-www-form-urlencoded";
pub(crate) const EDITIONS: [(&str, &str); 2] = [("3.1.2", KIND_31), ("3.2.1", KIND_32)];

pub(crate) fn text() -> Item {
    Content::Text(Scalar::String).into()
}
pub(crate) fn number() -> Item {
    Content::Text(Scalar::Number).into()
}
pub(crate) fn json_text() -> Item {
    Content::Json.into()
}
pub(crate) fn octets() -> Item {
    Content::Octets.into()
}
pub(crate) fn list(item: Item) -> Member {
    Member::List(Positions::every(item))
}
pub(crate) fn fields(members: Vec<(&str, Member)>) -> Fields {
    Fields::new(members.into_iter().map(|(name, it)| (name.to_owned(), it))).unwrap()
}
fn strings(names: &[&str]) -> BTreeMap<String, Scalar> {
    (names.iter())
        .map(|name| (name.to_string(), Scalar::String))
        .collect()
}
fn read(fields: &Fields, body: &str) -> Result<String, String> {
    let read = fields.read(body.as_bytes(), &FormLimits::default());
    read.map(|value| value.text().into_owned()).map_err(|why| {
        assert_eq!((why.at, why.status), (At::Body, StatusCode::BAD_REQUEST));
        why.message
    })
}
/// The members in the order of their names, as the readers give them, and exact numbers.
pub(crate) fn sorted(value: &Value) -> String {
    serde_json::to_string(value).unwrap()
}

/// A request as it was sent: its Content-Type and body.
type Sent = Arc<Mutex<Vec<(String, Vec<u8>)>>>;
#[derive(Clone, Default)]
struct Wire(Sent);
impl Transport for Wire {
    type Execution<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;
    fn execute(&self, request: PreparedRequest, cancel: Cancellation) -> Self::Execution<'_> {
        Box::pin(async move {
            let serve = |request: PreparedRequest, _| async move {
                let media = (request.headers().iter())
                    .find(|field| field.name().eq_ignore_ascii_case("content-type"))
                    .map(|field| String::from_utf8(field.value().to_vec()).unwrap());
                let body = request.body().map_or(vec![], |body| body.to_vec());
                self.0.lock().unwrap().push((media.unwrap(), body));
                let mut response = ResponseInput::new(
                    204,
                    vec![],
                    Arc::from([]),
                    BodyState::Complete,
                    Provenance::Wire,
                );
                response.header_delivery = HeaderDelivery::Complete;
                TransportResult {
                    upload: UploadState::Complete,
                    response: Some(response),
                    error_detail: None,
                }
            };
            request
                .invoke(cancel, &HostCapabilities::programmable(), serve)
                .await
        })
    }
}
/// What our adapter sends for this native request, or `None` where it refuses to.
pub(crate) async fn sent(
    (version, kind): (&str, &str),
    media: &str,
    content: Value,
    binding: Value,
    request: Value,
) -> Option<(String, Vec<u8>)> {
    let mut data = json!({"path": "/x", "method": "post"});
    for (name, value) in binding.as_object().unwrap() {
        data[name] = value.clone();
    }
    let api = json!({"openapi": version, "info": {"title": "Forms", "version": "1"},
        "servers": [{"url": "https://forms.example"}],
        "paths": {"/x": {"post": {"requestBody": {"content": {media: content}},
            "responses": {"204": {"description": "Done"}}}}}});
    let document = json!({"openbindings": "0.2.0", "operations": {"send": {"input": true}},
        "sources": {"api": {"kind": kind, "data": {"document": api}}},
        "bindings": {"send.api": {"operation": "send", "source": "api", "data": data}}});
    let document: ConformantDocument = openbindings::Document::parse(document.to_string())
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap();
    let wire = Wire::default();
    let provider = OpenApi::default().with_transport(wire.clone());
    let request_value = JsonValue::parse(request.to_string()).unwrap();
    let call = provider.invoke(
        BindingRequest::new(document, "send.api"),
        CancellationToken::new(),
    );
    let (mut sender, mut output) = call.ok()?.split();
    let _ = sender.send(request_value).await;
    sender.close();
    while let Some(event) = output.next().await {
        if let OutputEvent::Error(why) = event {
            assert!(wire.0.lock().unwrap().is_empty(), "{why:?}");
        }
    }
    let mut all = wire.0.lock().unwrap();
    assert!(all.len() <= 1);
    all.pop()
}

/// The request that a conformance vector of the kinds expects: its Content-Type, its octets
/// and the input it was made from.
pub(crate) fn vector(id: &str) -> (String, Vec<u8>, Value) {
    let folder = if id.starts_with("Q32-") {
        "conformance-32"
    } else {
        "conformance"
    };
    let path = format!("../openbindings-openapi/tests/fixtures/{folder}/requests.json");
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path);
    let all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let one = (all.as_array().unwrap().iter())
        .find(|it| it["id"] == id)
        .unwrap_or_else(|| panic!("no vector {id}"));
    let request = &one["expected"]["operationRequests"][0];
    let media = (request["headers"].as_array().unwrap().iter())
        .find(|field| field[0] == "Content-Type")
        .unwrap()[1]
        .as_str()
        .unwrap();
    let hex = request["bodyHex"].as_str().unwrap();
    let body = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect();
    let input = one["inputEvents"][0]["valueJson"].as_str().unwrap();
    (media.to_owned(), body, serde_json::from_str(input).unwrap())
}
/// A body that other software made, with its Content-Type.
pub(crate) fn made(name: &str) -> (String, Vec<u8>) {
    let file = |end: &str| {
        let path = format!("tests/fixtures/bodies/{name}.{end}");
        std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
    };
    let media = String::from_utf8(file("type")).unwrap();
    (media.trim_end().to_owned(), file("body"))
}

#[test]
fn the_vectors_of_both_kinds_are_read_back() {
    let encoded = |coding: &str| Item::from(Content::Encoded(coding.into()));
    let joined =
        |delimiter| Member::One(Content::Joined(delimiter, Joined::List(Scalar::String)).into());
    let nested = |members| Member::One(Content::Form(fields(members)).into());
    for (id, form) in [
        (
            "Q072",
            vec![
                ("n", Member::One(number())),
                ("skip", Member::One(text())),
                ("tag", list(text())),
            ],
        ),
        ("Q073", vec![("v", joined('|'))]),
        ("Q158", vec![("v", joined(','))]),
        ("Q180", vec![("v", Member::One(json_text()))]),
        (
            "Q286",
            vec![("v", Member::One(text())), ("w", Member::One(text()))],
        ),
        ("Q288", vec![("v", Member::One(text()))]),
        ("Q297", vec![("p", list(encoded("base64")))]),
        ("Q298", vec![("icon", Member::One(encoded("base64url")))]),
        ("Q299", vec![("icon", list(octets()))]),
        ("Q385", vec![("icon", Member::One(json_text()))]),
        ("Q386", vec![("icon", Member::One(text()))]),
        (
            "Q32-029",
            vec![
                ("code", Member::One(text())),
                ("extra", Member::One(json_text())),
                ("list", list(json_text())),
            ],
        ),
        (
            "Q32-053",
            vec![(
                "q",
                Member::Keyed([("x".to_owned(), Scalar::Number)].into()),
            )],
        ),
        ("Q32-059", vec![("tags", list(text()))]),
        (
            "Q32-072",
            vec![(
                "a",
                Member::List(Positions {
                    prefix: vec![json_text()],
                    rest: Some(text()),
                }),
            )],
        ),
        (
            "Q32-248",
            vec![(
                "o",
                nested(vec![("a", Member::One(text())), ("b", Member::One(text()))]),
            )],
        ),
    ] {
        let (_, body, mut input) = vector(id);
        // `null` is not written, so it comes back as left out.
        input["body"]
            .as_object_mut()
            .unwrap()
            .retain(|_, it| !it.is_null());
        let body = String::from_utf8(body).unwrap();
        assert_eq!(
            read(&fields(form), &body).unwrap(),
            sorted(&input["body"]),
            "{id}"
        );
    }
}

#[test]
fn a_line_break_comes_back_as_the_edition_wrote_it() {
    let form = fields(vec![
        ("note", Member::One(text())),
        ("code", Member::One(text())),
    ]);
    // OA31-081 makes each of the three CR LF, and which one it was is lost.
    let (_, body, input) = vector("Q262");
    assert_eq!(input["body"]["note"], "a\nb\r\nc\rd");
    let body = String::from_utf8(body).unwrap();
    assert_eq!(
        read(&form, &body).unwrap(),
        r#"{"note":"a\r\nb\r\nc\r\nd"}"#
    );
    // OA32-018 keeps them.
    assert_eq!(
        read(&form, "code=a%0Ab%0Dc%0D%0Ad").unwrap(),
        r#"{"code":"a\nb\rc\r\nd"}"#
    );
}

#[test]
fn forms_by_other_software_say_what_was_put_in() {
    let form = fields(vec![
        ("note", Member::One(text())),
        ("tag", list(text())),
        ("empty", Member::One(text())),
        ("n", Member::One(number())),
        (
            "tags",
            Member::One(Content::Joined(',', Joined::List(Scalar::String)).into()),
        ),
    ]);
    for (name, value) in [
        (
            "python-urlencode",
            json!({"note": "a b&c=d+%\r\né", "tag": ["x", ""], "empty": "", "n": 5}),
        ),
        (
            "node-params",
            json!({"note": "a b&c=d+%\r\né*~", "tag": ["x", ""], "empty": "", "n": 5}),
        ),
        (
            "curl-urlencode",
            json!({"note": "a b&c+é", "tag": ["x", ""]}),
        ),
        // `%2C` is a comma in an item, and no delimiter.
        ("python-quote", json!({"note": "a b*~", "tags": ["x,y"]})),
    ] {
        let (media, body) = made(name);
        assert!(media.starts_with(URLENCODED));
        let body = String::from_utf8(body).unwrap();
        assert_eq!(read(&form, &body).unwrap(), sorted(&value), "{name}");
    }
}

#[test]
fn absent_and_empty_stay_apart() {
    let form = fields(vec![
        ("a", Member::One(text())),
        ("b", list(text())),
        (
            "c",
            Member::One(Content::Joined(',', Joined::List(Scalar::String)).into()),
        ),
        ("d", Member::One(number())),
    ]);
    for (body, value) in [
        ("", "{}"),
        ("&&", "{}"),
        ("a=", r#"{"a":""}"#),
        // The URL Standard reads a name alone as one with an empty value.
        ("a", r#"{"a":""}"#),
        ("b=", r#"{"b":[""]}"#),
        ("b=&b=", r#"{"b":["",""]}"#),
        ("c=", r#"{"c":[""]}"#),
        ("c=,", r#"{"c":["",""]}"#),
        (
            "a=+&b=%2B&d=9007199254740993",
            r#"{"a":" ","b":["+"],"d":9007199254740993}"#,
        ),
        ("a==b=", r#"{"a":"=b="}"#),
        ("%61=x", r#"{"a":"x"}"#),
    ] {
        assert_eq!(read(&form, body).unwrap(), value, "{body}");
    }
    assert_eq!(
        read(&form, "d=").unwrap_err(),
        "/d in the body is no number"
    );
}

#[test]
fn what_is_not_described_is_refused_without_repeating_it() {
    let form = fields(vec![
        ("a", Member::One(text())),
        ("b/~", list(number())),
        ("t", Member::One(Content::Text(Scalar::Boolean).into())),
        ("j", Member::One(json_text())),
        ("o", Member::One(octets())),
        ("k", Member::Keyed(strings(&["x", "y"]))),
        (
            "p",
            Member::One(Content::Joined(',', Joined::Object(strings(&["x", "y"]))).into()),
        ),
        (
            "one",
            Member::List(Positions {
                prefix: vec![text()],
                rest: None,
            }),
        ),
        (
            "bar",
            Member::One(Content::Joined('|', Joined::List(Scalar::String)).into()),
        ),
    ]);
    for (body, message) in [
        ("secret=1", "the body has a field that is not described"),
        ("A=1", "the body has a field that is not described"),
        ("=1", "the body has a field that is not described"),
        ("a=1&a=1", "/a in the body is there twice"),
        ("a=1&%61=2", "/a in the body is there twice"),
        (
            "one=1&one=2",
            "/one/1 in the body is past the last position that is described",
        ),
        ("a=secret%7", "/a in the body is no percent-encoded UTF-8"),
        ("a=%FF", "/a in the body is no percent-encoded UTF-8"),
        (
            "%FF=1",
            "the body has a name that is no percent-encoded UTF-8",
        ),
        ("b/~=1&b/~=secret", "/b~1~0/1 in the body is no number"),
        ("t=True", "/t in the body is no boolean"),
        (
            "j=%7B%22m%22%3A1%2C%22m%22%3A2%7D",
            "/j in the body has a member twice",
        ),
        // Pad bits that are set, no padding, another alphabet, a space.
        ("o=AP9%3D", "/o in the body is no canonical Base64"),
        ("o=AP8", "/o in the body is no canonical Base64"),
        ("o=_w%3D%3D", "/o in the body is no canonical Base64"),
        ("o=AP8%3D+", "/o in the body is no canonical Base64"),
        ("k=1", "the body has a field that is not described"),
        ("k%5Bz%5D=1", "the body has a field that is not described"),
        ("k%5Bx%5D=1&k%5Bx%5D=2", "/k/x in the body is there twice"),
        ("p=x", "/p in the body has a name without a value"),
        ("p=", "/p in the body has a name without a value"),
        ("p=x,1,x,2", "/p/x in the body is there twice"),
        (
            "p=secret,1",
            "/p in the body has a member that is not described",
        ),
        (
            "bar=a|secret%7Cc",
            "/bar in the body has both a | and a %7C, and nothing says which of them is data",
        ),
        (
            "bar=a%7csecret|c",
            "/bar in the body has both a | and a %7C, and nothing says which of them is data",
        ),
    ] {
        assert_eq!(read(&form, body).unwrap_err(), message, "{body}");
    }
    assert!(
        read(&form, "j=%7B")
            .unwrap_err()
            .starts_with("/j in the body cannot be read as JSON")
    );
    assert_eq!(
        form.read(b"a=\xff", &FormLimits::default())
            .unwrap_err()
            .message,
        "the body is not UTF-8"
    );
}

#[test]
fn styles_give_the_values_of_the_openapi_examples() {
    let color = || BTreeMap::from(["R", "G", "B"].map(|name| (name.to_owned(), Scalar::Integer)));
    let rgb = r#"{"color":{"B":150,"G":200,"R":100}}"#;
    let array = r#"{"color":["blue","black","brown"]}"#;
    let joined = |delimiter, joined| Member::One(Content::Joined(delimiter, joined).into());
    let names = || Joined::List(Scalar::String);
    // OAS 3.1.2 section 4.8.12.6 and 3.2.1 section 4.12.6, `color` in a query.
    for (member, body, value) in [
        (Member::One(text()), "color=blue", r#"{"color":"blue"}"#),
        (joined(',', names()), "color=blue,black,brown", array),
        (list(text()), "color=blue&color=black&color=brown", array),
        (joined(' ', names()), "color=blue%20black%20brown", array),
        (joined('|', names()), "color=blue%7Cblack%7Cbrown", array),
        (joined('|', names()), "color=blue|black|brown", array),
        (
            joined('|', names()),
            "color=light+blue%7Cred",
            r#"{"color":["light blue","red"]}"#,
        ),
        // The second item is the text %7C, and no delimiter.
        (
            joined('|', names()),
            "color=light+blue|%257C",
            r#"{"color":["light blue","%7C"]}"#,
        ),
        (
            joined(',', Joined::Object(color())),
            "color=R,100,G,200,B,150",
            rgb,
        ),
        (
            joined(' ', Joined::Object(color())),
            "color=R%20100%20G%20200%20B%20150",
            rgb,
        ),
        (
            joined('|', Joined::Object(color())),
            "color=R%7C100%7CG%7C200%7CB%7C150",
            rgb,
        ),
        (Member::Spread(color()), "R=100&G=200&B=150", rgb),
        (
            Member::Keyed(color()),
            "color%5BR%5D=100&color%5BG%5D=200&color%5BB%5D=150",
            rgb,
        ),
    ] {
        assert_eq!(
            read(&fields(vec![("color", member)]), body).unwrap(),
            value,
            "{body}"
        );
    }
}

#[test]
fn two_members_under_one_name_are_refused_before_any_request() {
    let spread = |names| Member::Spread(strings(names));
    for members in [
        vec![("o", spread(&["a", "b"])), ("a", Member::One(text()))],
        vec![("o", spread(&["a"])), ("p", spread(&["a"]))],
        vec![
            ("k", Member::Keyed(strings(&["x"]))),
            ("k[x]", Member::One(text())),
        ],
    ] {
        let members = members.into_iter().map(|(name, it)| (name.to_owned(), it));
        assert!(Fields::new(members).unwrap_err().contains("are sent as"));
    }
}

#[tokio::test]
async fn what_our_adapter_writes_is_read_back_in_both_editions() {
    let object = |properties: Value| json!({"type": "object", "properties": properties});
    let content = json!({
        "schema": object(json!({
            "text": {"type": "string"}, "n": {"type": "number"}, "yes": {"type": "boolean"},
            "tags": {"type": "array", "items": {"type": "string"}},
            "meta": {"type": "object"}, "raw": {"type": "string"},
            "code": {"type": "string", "contentEncoding": "base64"},
            "deep": object(json!({"x": {"type": "string"}, "y": {"type": "string"}})),
            "pairs": object(json!({"x": {"type": "string"}, "y": {"type": "string"}})),
            "flat": object(json!({"left": {"type": "string"}, "right": {"type": "string"}}))
        })),
        "encoding": {
            "raw": {"contentType": "application/octet-stream"},
            "deep": {"style": "deepObject", "explode": true},
            "pairs": {"style": "form", "explode": false},
            "flat": {"style": "form", "explode": true}
        }
    });
    let form = fields(vec![
        ("text", Member::One(text())),
        ("n", Member::One(number())),
        ("yes", Member::One(Content::Text(Scalar::Boolean).into())),
        ("tags", list(text())),
        ("meta", Member::One(json_text())),
        ("raw", Member::One(octets())),
        (
            "code",
            Member::One(Content::Encoded("base64".into()).into()),
        ),
        ("deep", Member::Keyed(strings(&["x", "y"]))),
        (
            "pairs",
            Member::One(Content::Joined(',', Joined::Object(strings(&["x", "y"]))).into()),
        ),
        ("flat", Member::Spread(strings(&["left", "right"]))),
    ]);
    for edition in EDITIONS {
        for body in [
            json!({}),
            json!({"text": ""}),
            json!({"text": "a b+c&d=e%41;é\u{1f600}\u{0}\u{feff}", "tags": ["", "a,b", " "], "yes": false}),
            json!({"n": 0.25, "meta": {"a": [null, "&=+%"], "b": {}}, "raw": "AP8=", "code": "AP8="}),
            json!({"deep": {"x": "&", "y": ""}, "pairs": {"x": "a=b", "y": "1 + 1"}, "flat": {"left": "[", "right": "]"}}),
            json!({"raw": "", "meta": {}, "tags": [""]}),
        ] {
            let request = json!({"body": body});
            let (media, wire) = sent(edition, URLENCODED, content.clone(), json!({}), request)
                .await
                .unwrap_or_else(|| panic!("{edition:?} {body}"));
            assert_eq!(media, URLENCODED);
            let wire = String::from_utf8(wire).unwrap();
            assert_eq!(
                read(&form, &wire).unwrap(),
                sorted(&body),
                "{edition:?} {wire}"
            );
        }
    }
}

/// Each pair is written as the same octets, so no reader can tell which it was. The author
/// has to accept the loss or choose another description.
#[tokio::test]
async fn these_values_are_written_alike() {
    let of = |ty: Value| json!({"schema": {"type": "object", "properties": {"v": ty}}});
    let styled = |ty: Value, encoding: Value| {
        let mut content = of(ty);
        content["encoding"] = json!({"v": encoding});
        content
    };
    let strings = json!({"type": "array", "items": {"type": ["string", "null"]}});
    let nullable = json!({"type": ["string", "null"]});
    let both = EDITIONS.as_slice();
    for (editions, content, one, other) in [
        (both, of(nullable), json!({"v": null}), json!({})),
        (both, of(strings.clone()), json!({"v": []}), json!({})),
        (
            both,
            of(strings.clone()),
            json!({"v": ["a", null]}),
            json!({"v": ["a"]}),
        ),
        (
            both,
            of(strings.clone()),
            json!({"v": [null]}),
            json!({"v": []}),
        ),
        (
            both,
            styled(json!({"type": "object"}), json!({"style": "form"})),
            json!({"v": {}}),
            json!({}),
        ),
        (
            both,
            of(json!({"type": ["string", "number"]})),
            json!({"v": "1"}),
            json!({"v": 1}),
        ),
        (
            both,
            of(json!({"type": ["string", "boolean"]})),
            json!({"v": "true"}),
            json!({"v": true}),
        ),
        (
            both,
            of(json!({"type": ["string", "array"], "items": {"type": "string"}})),
            json!({"v": "a"}),
            json!({"v": ["a"]}),
        ),
        // A list with positions says nothing of the item that is not there.
        (
            &both[1..],
            of(
                json!({"type": "array", "prefixItems": [{"type": ["number", "null"]}], "items": {"type": "string"}}),
            ),
            json!({"v": [null, "5"]}),
            json!({"v": [5]}),
        ),
        (
            &both[..1],
            of(json!({"type": "string"})),
            json!({"v": "a\nb"}),
            json!({"v": "a\r\nb"}),
        ),
        (
            &both[..1],
            of(json!({"type": "string"})),
            json!({"v": "a\rb"}),
            json!({"v": "a\r\nb"}),
        ),
    ] {
        for edition in editions {
            let write = |body: &Value| {
                sent(
                    *edition,
                    URLENCODED,
                    content.clone(),
                    json!({}),
                    json!({"body": body}),
                )
            };
            let (a, b) = (write(&one).await.unwrap(), write(&other).await.unwrap());
            assert_eq!(a, b, "{edition:?} {one} {other}");
        }
    }
    // So the item after a `null` is read at the position before its own.
    let positions = Positions {
        prefix: vec![number()],
        rest: Some(text()),
    };
    let form = fields(vec![("v", Member::List(positions))]);
    assert_eq!(read(&form, "v=5").unwrap(), r#"{"v":[5]}"#);
    assert_eq!(
        read(&form, "v=x").unwrap_err(),
        "/v/0 in the body is no number"
    );
    // These two are written differently and still mean one value.
    let form = fields(vec![("v", Member::One(text()))]);
    for (value, wire) in [("%41", "v=%41"), ("A", "v=A")] {
        let content = styled(json!({"type": "string"}), json!({"allowReserved": true}));
        let body = json!({"body": {"v": value}});
        let sent = sent(EDITIONS[1], URLENCODED, content, json!({}), body)
            .await
            .unwrap();
        assert_eq!(sent.1, wire.as_bytes());
        assert_eq!(read(&form, wire).unwrap(), r#"{"v":"A"}"#);
    }
    // A number keeps its value and not its digits.
    let write = |text: &str| {
        let body: Value = serde_json::from_str(&format!(r#"{{"body":{{"v":{text}}}}}"#)).unwrap();
        sent(
            EDITIONS[1],
            URLENCODED,
            of(json!({"type": "number"})),
            json!({}),
            body,
        )
    };
    for (text, sent) in [
        ("1e2", "v=100"),
        ("100.0", "v=100"),
        ("100", "v=100"),
        ("1e-6", "v=0.000001"),
    ] {
        assert_eq!(write(text).await.unwrap().1, sent.as_bytes(), "{text}");
    }
}

#[test]
fn each_limit_ends_the_reading_and_the_last_allowed_size_does_not() {
    let form = fields(vec![
        ("a", list(text())),
        ("j", Member::One(json_text())),
        (
            "c",
            Member::One(Content::Joined(',', Joined::List(Scalar::String)).into()),
        ),
        (
            "f",
            Member::One(
                Content::Form(fields(vec![
                    ("a", list(text())),
                    ("j", Member::One(json_text())),
                ]))
                .into(),
            ),
        ),
        ("o", Member::One(octets())),
    ]);
    let limits = FormLimits::default;
    let why = |body: &str, limits: FormLimits| {
        form.read(body.as_bytes(), &limits)
            .err()
            .map(|why| why.message)
    };
    let many = Some("the body has more parts than this address takes".to_owned());

    let parts = |parts| FormLimits { parts, ..limits() };
    assert_eq!(why("a=1&a=2", parts(2)), None);
    assert_eq!(why("a=1&a=2", parts(1)), many);
    // Three fields and the one that holds them.
    assert_eq!(why("f=a%3D1%26a%3D2%26a%3D3", parts(4)), None);
    assert_eq!(why("f=a%3D1%26a%3D2%26a%3D3", parts(3)), many);

    let value = |set: fn(&mut JsonLimits, usize), to| {
        let mut limits = limits();
        set(&mut limits.value, to);
        limits
    };
    // The octets are those of the body, however long the value is that they make.
    for body in ["a=xyz", "a=%22", "c=,,,,,,", "o=AAAA", "f=a%3D%2522"] {
        let bytes = |to| value(|it, to| it.max_bytes = to, to);
        assert_eq!(why(body, bytes(body.len())), None, "{body}");
        assert_eq!(
            why(body, bytes(body.len() - 1)).unwrap(),
            "the body is larger than this address takes",
            "{body}"
        );
    }
    // The depth is that of the value in a field, without the objects and lists around it.
    let most = JsonLimits::default().max_depth;
    for depth in [1, 2, 100, most, 20_000] {
        let limits = value(|it, to| it.max_depth = to, depth);
        for field in ["j=", "f=j%3D"] {
            let body = |depth| format!("{field}{}{}", "[".repeat(depth), "]".repeat(depth));
            assert_eq!(why(&body(depth), limits), None, "{field} {depth}");
            let refused = why(&body(depth + 1), limits).unwrap();
            assert!(refused.contains("cannot be read as JSON"), "{refused}");
        }
    }
    // The nodes are counted in the same way: a list of three has four.
    let nodes = |to| value(|it, to| it.max_nodes = to, to);
    assert_eq!(why("j=[1,2,3]&c=1,2,3&a=1&a=2&a=3&a=4", nodes(4)), None);
    assert!(why("j=[1,2,3]", nodes(3)).is_some());
    assert_eq!(
        why("c=1,2,3", nodes(3)).unwrap(),
        "/c in the body exceeds the input limits"
    );
}

/// JSON with half of a surrogate pair in a text, a nested text and a member's name, and JSON
/// that only looks like it.
pub(crate) const HALVES: [&str; 5] = [
    r#""\ud83d""#,
    r#""\ude00\ud83d""#,
    r#"{"a":["x","\uDE00"]}"#,
    r#"{"\ud83d":1}"#,
    r#""\\\ud83d""#,
];
pub(crate) const WHOLE: [&str; 5] = [
    r#""\ud83d\ude00""#,
    r#""\\ud83d""#,
    r#""😀""#,
    r#"{"\uD83D\uDE00":["\\ude00"]}"#,
    r#""\u00e9""#,
];
#[test]
fn half_of_a_surrogate_pair_in_a_field_is_refused() {
    let form = fields(vec![("j", Member::One(json_text()))]);
    for json in HALVES {
        assert_eq!(
            read(&form, &format!("j={json}")).unwrap_err(),
            "/j in the body has a text with half of a surrogate pair",
            "{json}"
        );
    }
    for json in WHOLE {
        assert_eq!(
            read(&form, &format!("j={json}")).unwrap(),
            format!(r#"{{"j":{json}}}"#)
        );
    }
}

/// One large body and 128 small ones of the same size together take about as long as each
/// other, and quadratic work tends to 128 times as long. Even so, a machine with too much to
/// do can fail this, so the tests that use it run on request alone, on a quiet one:
/// `cargo test -p openbindings-openapi-exposure --lib linear_time -- --ignored`.
pub(crate) fn takes_linear_time(what: &str, read: &dyn Fn(usize)) {
    let time = |bodies, pieces| {
        let start = std::time::Instant::now();
        (0..bodies).for_each(|_| read(pieces));
        start.elapsed()
    };
    let (mut small, mut large) = (std::time::Duration::MAX, std::time::Duration::MAX);
    for _ in 0..8 {
        small = time(128, 500).min(small);
        large = time(1, 64_000).min(large);
        if large < small * 4 {
            let times = large.as_secs_f64() / small.as_secs_f64();
            return println!("{what:?} took {times:.2} times as long");
        }
    }
    panic!("{what:?}: {small:?} became {large:?}");
}

/// The size of the hostile bodies that the required tests read, which takes a debug build a
/// few seconds. A reader that goes over the whole body again for each octet or short piece
/// takes many minutes, so a job runs into its limit, without a clock in the test. Work that
/// is repeated for each part ends sooner, and so does plain copying: only the comparison of
/// times notices those. The default limit of 1024 parts bounds the work for each part.
pub(crate) const MIB: usize = 1024 * 1024;
#[test]
fn hostile_forms_are_read_to_the_end() {
    hostile_forms(|piece, read| read(MIB / piece.len()));
}
#[test]
#[ignore = "compares times, which a busy machine disturbs"]
fn hostile_forms_take_linear_time() {
    hostile_forms(takes_linear_time);
}
/// Gives `check` each kind of hostile body, and the reading of it with this many pieces.
fn hostile_forms(check: impl Fn(&str, &dyn Fn(usize))) {
    let form = fields(vec![
        ("a", list(text())),
        ("j", Member::One(json_text())),
        (
            "c",
            Member::One(Content::Joined(',', Joined::List(Scalar::String)).into()),
        ),
    ]);
    let limits = FormLimits {
        parts: usize::MAX,
        ..FormLimits::default()
    };
    for (head, piece) in [
        ("", "a&"),
        ("", "&"),
        ("c=", ","),
        ("a=", "%00"),
        ("a=", "%"),
        ("j=", "["),
        ("j=", "%5B"),
    ] {
        check(piece, &|count| {
            let body = format!("{head}{}", piece.repeat(count));
            let _ = form.read(body.as_bytes(), &limits);
        });
    }
}
