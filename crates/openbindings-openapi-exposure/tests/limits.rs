//! Requests at the edge of the host's limits, and requests that nobody would write. Each is an
//! input or a refusal, and none stops the host.
mod support;
use http::{HeaderValue, Method, Request, StatusCode, header};
use openbindings::JsonLimits;
use openbindings_openapi_exposure::{Exposed, Place, Style};
use serde_json::json;
use support::*;

fn nested(depth: usize) -> String {
    "[".repeat(depth) + &"]".repeat(depth)
}
/// `Ok` for an input, or the status of the refusal.
fn read(one: &Exposed, path: &str, body: &str, limits: JsonLimits) -> Result<(), StatusCode> {
    let request = Request::post("/x").header(header::CONTENT_TYPE, "application/json");
    let (parts, ()) = request.body(()).unwrap().into_parts();
    let read = one.decode(&parts, path, body.as_bytes(), limits);
    read.map(drop).map_err(|why| why.status)
}

/// The host's limits are on the body as it was sent, whatever the mapping makes of it. The
/// member that holds it adds a level, a name and some bytes, and none of these counts.
#[test]
fn a_body_at_a_limit_is_read_in_every_mapping() {
    let text = json!({"type": "string"});
    let input = object(json!({"id": text, "note": {}}), &["id"]);
    let document = document(json!({"whole": {"input": {}}, "save": {"input": input}}));
    let default = JsonLimits::default;
    let with = |change: fn(&mut JsonLimits, usize), most: usize| {
        let mut limits = default();
        change(&mut limits, most);
        limits
    };
    let mut cases = Vec::new();
    for depth in [1, 2, 100, default().max_depth, 20_000] {
        let limits = with(|limits, most| limits.max_depth = most, depth);
        cases.push((limits, nested(depth), nested(depth + 1)));
    }
    let bytes = with(|limits, most| limits.max_bytes = most, 7);
    cases.push((bytes, "[1,2,3]".into(), "[1,2,34]".into()));
    let nodes = with(|limits, most| limits.max_nodes = most, 4);
    cases.push((nodes, "[1,2,3]".into(), "[1,2,3,4]".into()));
    for (key, place, path) in [
        ("whole", Place::at("POST", "/notes"), "/notes"),
        (
            "save",
            Place::at("POST", "/notes/{id}").body("note"),
            "/notes/7",
        ),
    ] {
        let all = set(&document, vec![(key, place)]).unwrap();
        let one = all.get(key).unwrap();
        for (limits, most, more) in &cases {
            let what = &most[..most.len().min(20)];
            assert_eq!(read(one, path, most, *limits), Ok(()), "{key} {what}");
            let refused = Err(StatusCode::BAD_REQUEST);
            assert_eq!(read(one, path, more, *limits), refused, "{key} {what}");
        }
    }
}

/// Every member of the body stands beside another, and the input is no deeper than the body.
#[test]
fn a_body_at_the_exact_depth_is_read_where_its_members_are_the_inputs() {
    let text = json!({"type": "string"});
    let input = object(json!({"id": text, "note": {}}), &["id"]);
    let document = document(json!({"save": {"input": input}}));
    let all = set(&document, vec![("save", Place::at("POST", "/notes/{id}"))]).unwrap();
    let one = all.get("save").unwrap();
    let limits = JsonLimits::default();
    let body = |levels: usize| format!(r#"{{"note":{}}}"#, nested(levels));
    let read = |levels| read(one, "/notes/7", &body(levels), limits);
    assert_eq!(read(limits.max_depth - 1), Ok(()));
    assert_eq!(read(limits.max_depth), Err(StatusCode::BAD_REQUEST));
}

/// Such JSON follows the grammar, but no text can hold it (OA31-053), so the host is not given it.
#[test]
fn half_of_a_surrogate_pair_is_refused_in_a_body_and_in_a_parameter() {
    let input = object(json!({"q": {}, "note": {}}), &["q", "note"]);
    let document = document(json!({"whole": {"input": {}}, "save": {"input": input}}));
    let place = Place::at("POST", "/save")
        .query_as("q", "q", Style::json())
        .body("note");
    let places = vec![("whole", Place::at("POST", "/whole")), ("save", place)];
    let all = set(&document, places).unwrap();
    let ask = |key: &str, query: &str, body: &str| {
        let query: String = query.bytes().map(|it| format!("%{it:02X}")).collect();
        let query = match key {
            "save" => format!("?q={query}"),
            _ => String::new(),
        };
        let request = Request::post(format!("/{key}{query}"));
        let request = request.header(header::CONTENT_TYPE, "application/json");
        let (parts, ()) = request.body(()).unwrap().into_parts();
        let one = all.get(key).unwrap();
        let limits = JsonLimits::default();
        one.decode(&parts, &format!("/{key}"), body.as_bytes(), limits)
            .map(|input| input.unwrap().text().into_owned())
            .map_err(|why| (why.status, why.message))
    };
    let half = "has a text with half of a surrogate pair";
    for json in [
        r#""\ud83d""#,
        r#"{"a":["x","\uDE00"]}"#,
        r#"{"\ud83d":1}"#,
        r#""\\\ud83d""#,
    ] {
        for (key, query, body, place) in [
            ("whole", "", json, "the body"),
            ("save", "1", json, "the body"),
            ("save", json, "1", "q in the query"),
        ] {
            let refused = (StatusCode::BAD_REQUEST, format!("{place} {half}"));
            assert_eq!(ask(key, query, body), Err(refused), "{json}");
        }
    }
    for json in [
        r#""\ud83d\ude00""#,
        r#""\\ud83d""#,
        r#""😀""#,
        r#"{"\uD83D\uDE00":["\\ude00"]}"#,
    ] {
        assert_eq!(ask("whole", "", json).as_deref(), Ok(json));
        let both = format!(r#"{{"note":{json},"q":{json}}}"#);
        assert_eq!(ask("save", json, json), Ok(both));
    }
}

/// Every text of up to three pieces that mean something to a reader, at every place.
#[test]
fn no_request_stops_the_host() {
    let pieces = [
        "%", "%C3", "%A9", "%2e", "%00", "é", "{", "}", ".", ",", "=", "&", ";", "/", "|", "\"",
        "[", "]", "+", " ", "7", "a", "-", "\\ud800",
    ];
    let mut texts = vec![String::new()];
    let mut from = 0;
    for _ in 0..3 {
        let to = texts.len();
        for at in from..to {
            for piece in pieces {
                texts.push(format!("{}{piece}", texts[at]));
            }
        }
        from = to;
    }
    let (text, whole) = (json!({"type": "string"}), json!({"type": "integer"}));
    let list = json!({"type": "array", "items": text, "minItems": 1});
    let keys = json!({"type": "object", "properties": {"a": text, "n": whole},
        "additionalProperties": false, "minProperties": 1});
    let input = object(
        json!({"a": whole, "b": text, "list": list, "keys": keys, "any": {"type": "integer"},
            "h": list, "c": text, "body": {}}),
        &["a", "b"],
    );
    let document = document(json!({"use": {"input": input}}));
    let place = Place::at("POST", "/f/{a}.{b}.json")
        .query("list", "list")
        .query("any", "any")
        .query_as("keys", "keys", Style::deep_object())
        .header_as("X-List", "h", Style::simple())
        .cookie("c", "c")
        .body("body");
    let all = set(&document, vec![("use", place)]).unwrap();
    let one = all.get("use").unwrap();
    let good = "/f/7.x.json";
    let known = [400, 404, 415];
    let mut inputs = 0;
    for text in &texts {
        let request = |uri: &str| {
            Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(())
                .ok()
                .map(|made| made.into_parts().0)
        };
        let usual = request("/x").unwrap();
        let mut asked = Vec::new();
        for path in [
            format!("/f/7.{text}.json"),
            format!("/f/{text}.x.json"),
            format!("/f/{text}"),
            text.clone(),
        ] {
            let _ = all.find(&Method::POST, &path);
            asked.push(one.decode(&usual, &path, b"1", JsonLimits::default()));
        }
        for query in [
            format!("/x?{text}"),
            format!("/x?list={text}&any={text}"),
            format!("/x?list{text}"),
            format!("/x?keys[{text}]=1"),
            format!("/x?keys%5Ba%5D={text}"),
        ] {
            if let Some(parts) = request(&query) {
                asked.push(one.decode(&parts, good, b"1", JsonLimits::default()));
            }
        }
        for (name, before) in [("x-list", ""), ("cookie", ""), ("cookie", "c=")] {
            if let Ok(value) = HeaderValue::from_bytes(format!("{before}{text}").as_bytes()) {
                let mut parts = usual.clone();
                parts.headers.append(name, value);
                asked.push(one.decode(&parts, good, b"1", JsonLimits::default()));
            }
        }
        for body in [
            text.clone(),
            format!("\"{text}\""),
            format!("{{\"{text}\":1}}"),
        ] {
            asked.push(one.decode(&usual, good, body.as_bytes(), JsonLimits::default()));
        }
        for read in asked {
            match read {
                Ok(_) => inputs += 1,
                Err(why) => assert!(known.contains(&why.status.as_u16()), "{text:?}"),
            }
        }
    }
    assert!(inputs > texts.len(), "the places are read at all: {inputs}");
}
