//! What a preflight and a call each say of a member map's constants that only the client finds
//! it cannot write: in a `path`, `query`, `header` or `cookie` slot of each 3.x kind, and in the
//! forms that the client writes for 3.0 and 3.1.
//!
//! Each row that is refused has a control beside it that is sent. A preflight sends nothing. It
//! gives the refusal the call gives, also while a server or a credential is still to be chosen
//! or a required parameter comes from the input. It never refuses what some call completes.
//! Run with `--nocapture` to read the record.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{
    KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Options, Preflight, Refusal,
};
use serde_json_compat::{Value, json};

const URLENCODED: &str = "application/x-www-form-urlencoded";
const MULTIPART: &str = "multipart/form-data";
const ORIGIN: &str = "https://example.test";
const EDITIONS: [(&str, &str); 3] = [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")];
const NEEDS_ENTRY: &str = "array-format-required";

/// What a preflight is to say.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Says {
    Ready,
    Challenge,
    /// The refusal the call gives.
    TheRefusal,
}

struct Row {
    name: String,
    kind: &'static str,
    api: Value,
    binding: Value,
    context: Option<Value>,
    input: &'static str,
    preflight: Says,
    /// Part of what a call sends, as its target, fields and body, or the code it ends with.
    call: Result<&'static str, &'static str>,
}

/// A description of `operation` at `path`, with one server.
fn describe(version: &str, path: &str, operation: Value) -> Value {
    json!({
        "openapi": version,
        "info": {"title": "Constants", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {
            "Token": {"type": "http", "scheme": "bearer"},
            "Key": {"type": "apiKey", "in": "query", "name": "key"}
        }},
        "paths": {(path): {"post": operation}}
    })
}

fn row(name: impl Into<String>, kind: &'static str, api: Value, path: &str, input: Value) -> Row {
    Row {
        name: name.into(),
        kind,
        api,
        binding: json!({"path": path, "method": "post", "input": input}),
        context: None,
        input: "{}",
        preflight: Says::TheRefusal,
        call: Err(NEEDS_ENTRY),
    }
}

impl Row {
    /// The control: a preflight is ready and the call sends `part`.
    fn sends(mut self, part: &'static str) -> Self {
        (self.preflight, self.call) = (Says::Ready, Ok(part));
        self
    }
    fn refuses(mut self, code: &'static str) -> Self {
        self.call = Err(code);
        self
    }
    fn says(mut self, preflight: Says) -> Self {
        self.preflight = preflight;
        self
    }
    fn takes(mut self, input: &'static str) -> Self {
        self.input = input;
        self
    }
    fn holding(mut self, context: Value) -> Self {
        self.context = Some(context);
        self
    }
}

fn described(refusal: &Refusal) -> String {
    let remedy = refusal.remedy();
    format!(
        "refused {} ({:?}) at {} {}: {}",
        refusal.code(),
        refusal.class(),
        remedy.kind(),
        remedy.target(),
        refusal.message().unwrap_or_default()
    )
}

/// Preflight and call every row, print what each says, then check them all.
async fn check(rows: Vec<Row>) {
    let mut faults = Vec::new();
    for row in rows {
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let source = sdk::source_data(&row.api, None);
        let request = sdk::request(row.kind, &source, &row.binding, row.context.as_ref());
        let (says, foreseen) = match sdk::checked_preflight(&provider, &request) {
            Ok(Preflight::Ready) => (Says::Ready, None),
            Ok(Preflight::Challenge(_)) => (Says::Challenge, None),
            Ok(Preflight::Refused(refusal)) => (Says::TheRefusal, Some(refusal)),
            other => panic!("{}: {other:?}", row.name),
        };
        let quiet = seen.borrow().is_empty();
        let (result, why) = sdk::diagnosed(&provider, request, &[row.input]).await;
        let ended = result.err().map(|error| error.code().to_string());
        let refusal = why
            .as_ref()
            .filter(|_| ended.as_deref() == Some("ERR_REFUSED"))
            .and_then(|why| sdk::openapi(why).refusal())
            .cloned();
        let sent: Vec<_> = (seen.borrow().iter())
            .map(|wire| {
                let cookie = wire.header("cookie").unwrap_or_default();
                let field = wire.header("x-v").unwrap_or_default();
                let body = wire.body.as_deref().unwrap_or_default();
                format!("{} [{field}] [{cookie}] {body}", wire.target)
            })
            .collect();
        println!(
            "{} | preflight: {says:?} {} | call: {} {sent:?}",
            row.name,
            foreseen.as_ref().map(described).unwrap_or_default(),
            refusal.as_ref().map_or(format!("{ended:?}"), described),
        );
        let called = match (&ended, &refusal) {
            (None, _) => sent.len() == 1 && row.call.is_ok_and(|part| sent[0].contains(part)),
            (Some(_), Some(refusal)) => sent.is_empty() && row.call == Err(refusal.code()),
            (Some(code), None) => sent.is_empty() && row.call == Err(code),
        };
        // The whole refusal is compared: its code, class, message and remedy.
        let agrees = foreseen.is_none() || foreseen == refusal;
        if !(quiet && called && agrees && says == row.preflight) {
            faults.push(row.name);
        }
    }
    assert!(faults.is_empty(), "{faults:#?}");
}

fn parameter(location: &str, declared: Value) -> Value {
    let mut parameter = declared;
    parameter["name"] = json!(if location == "header" { "X-V" } else { "v" });
    parameter["in"] = json!(location);
    parameter["required"] = json!(location == "path");
    json!({"parameters": [parameter], "responses": {"204": {"description": "empty"}}})
}

#[tokio::test]
async fn a_parameter_constant_its_style_cannot_write_is_foreseen() {
    let mut rows = Vec::new();
    for (kind, version) in EDITIONS {
        let object = json!({"type": "object"});
        let deep = json!({"style": "deepObject", "explode": true, "schema": object});
        let label = json!({"style": "label", "explode": true, "schema": {"type": "array"}});
        let text = json!({"schema": {"type": "string"}});
        for (location, declared, bad, code, good, part) in [
            (
                "query",
                &deep,
                json!({"a": ["x", "y"]}),
                NEEDS_ENTRY,
                json!({"a": "x"}),
                "?v%5Ba%5D=x",
            ),
            (
                "path",
                &label,
                json!(["x.y", "z"]),
                "parameter-value-unsendable",
                json!(["x", "z"]),
                "/items/.x.z",
            ),
            (
                "path",
                &text,
                json!(".."),
                "path-dot-segment",
                json!("..x"),
                "/items/..x",
            ),
            (
                "path",
                &text,
                json!("mine"),
                "path-concrete-collision",
                json!("yours"),
                "/items/yours",
            ),
            (
                "header",
                &json!({"schema": {"type": "array"}}),
                json!(["x,y"]),
                "parameter-value-unsendable",
                json!(["x", "y"]),
                "[x,y]",
            ),
            (
                "cookie",
                &json!({"content": {"text/plain": {}}}),
                json!("x;y"),
                "parameter-value-unsendable",
                json!("x"),
                "[v=x]",
            ),
        ] {
            let path = if location == "path" {
                "/items/{v}"
            } else {
                "/items"
            };
            let mut api = describe(version, path, parameter(location, declared.clone()));
            api["paths"]["/items/mine"] =
                json!({"post": {"responses": {"204": {"description": "empty"}}}});
            let name = if location == "header" { "X-V" } else { "v" };
            for (value, call) in [(bad, Err(code)), (good, Ok(part))] {
                let case = format!("{version} {location} {value}");
                let map = json!({(location): {(name): {"const": value}}});
                let row = row(case, kind, api.clone(), path, map);
                rows.push(match call {
                    Err(code) => row.refuses(code),
                    Ok(part) => row.sends(part),
                });
            }
        }
    }
    // A 3.2 `cookie` style sends its text as it is, which only the client reads.
    let raw = json!({"style": "cookie", "schema": {"type": "string"}});
    let api = describe("3.2.1", "/items", parameter("cookie", raw));
    let map = |value| json!({"cookie": {"v": {"const": value}}});
    rows.push(
        row("raw cookie", KIND_32, api.clone(), "/items", map("x;y"))
            .refuses("request-unbuildable"),
    );
    rows.push(row("control: raw cookie", KIND_32, api, "/items", map("x")).sends("[v=x]"));
    check(rows).await;
}

/// An operation whose body is a form of the open objects `v` and `w`, in `deepObject` style.
fn form(media: &str) -> Value {
    let deep = json!({"style": "deepObject", "explode": true});
    let object = json!({"type": "object"});
    json!({
        "requestBody": {"required": true, "content": {(media): {
            "schema": {"type": "object", "properties": {"v": object, "w": object}},
            "encoding": {"v": deep, "w": deep}
        }}},
        "responses": {"204": {"description": "empty"}}
    })
}

/// The client writes a 3.0 or 3.1 form once the binding holds an entry for one of its members.
#[tokio::test]
async fn an_unwritable_constant_form_is_foreseen_in_every_edition() {
    let mut rows = Vec::new();
    for (kind, version) in EDITIONS {
        for media in [URLENCODED, MULTIPART] {
            // Only 3.1 and 3.2 give a multipart member a style.
            if media == MULTIPART && version == "3.0.4" {
                continue;
            }
            let api = describe(version, "/items", form(media));
            let map = json!({"body": {"const": {"v": {"a": ["x"]}, "w": {"b": ["y"]}}}});
            let mut missing = row(
                format!("{version} {media}: the entry of v is missing"),
                kind,
                api.clone(),
                "/items",
                map.clone(),
            );
            missing.binding["arrayFormat"] = json!({"body": {"w": "brackets"}});
            rows.push(missing);
            let part = if media == MULTIPART {
                "v[a][]"
            } else {
                "v%5Ba%5D%5B%5D=x"
            };
            let name = format!("control: {version} {media}");
            let mut held = row(name, kind, api, "/items", map).sends(part);
            held.binding["arrayFormat"] = json!({"body": {"v": "brackets", "w": "brackets"}});
            rows.push(held);
        }
    }
    check(rows).await;
}

/// What a call still needs, beside a constant form: a value from the input, a server or a
/// credential. None of them can repair the form.
#[tokio::test]
async fn an_unwritable_constant_is_foreseen_beside_what_a_call_still_needs() {
    let bad = json!({"v": {"a": ["x", "y"]}});
    let good = json!({"v": {"a": "x"}});
    let written = "v%5Ba%5D=x";
    let mut rows = Vec::new();
    for (value, refused) in [(&bad, true), (&good, false)] {
        let body = json!({"const": value});
        let mut add = |name: &str, row: Row, control: Says, call| {
            let row = if refused {
                row
            } else {
                let mut row = row.sends(written).says(control);
                row.call = call;
                row
            };
            rows.push(Row {
                name: format!("{name} | refused: {refused}"),
                ..row
            });
        };
        let done = Ok(written);

        let mut operation = form(URLENCODED);
        operation["parameters"] = json!([
            {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}},
            {"name": "q", "in": "query", "required": true, "schema": {"type": "string"}},
            {"name": "X-V", "in": "header", "required": true, "schema": {"type": "string"}}
        ]);
        let map = json!({
            "path": {"id": "id"}, "query": {"q": "q"}, "header": {"X-V": "h"}, "body": body
        });
        let api = describe("3.2.1", "/items/{id}", operation);
        let taken = row("", KIND_32, api, "/items/{id}", map);
        let taken = taken.takes(r#"{"id": "1", "q": "2", "h": "3"}"#);
        add("parameters from the input", taken, Says::Ready, done);

        let mut api = describe("3.2.1", "/items", form(URLENCODED));
        api["servers"] = json!([{"url": ORIGIN}, {"url": "https://other.example.test"}]);
        let unchosen = row("", KIND_32, api, "/items", json!({"body": body}));
        add(
            "server not chosen",
            unchosen,
            Says::Challenge,
            Err("CONTEXT_REQUIRED"),
        );

        // The key is a parameter of its own, which the client reads before the form.
        let mut operation = form(URLENCODED);
        operation["security"] = json!([{"Key": []}]);
        operation["parameters"] = json!([
            {"name": "key", "in": "query", "required": true, "schema": {"type": "string"}}
        ]);
        let api = describe("3.2.1", "/items", operation);
        let map = json!({"query": {"key": "key"}, "body": body});
        let keyed = row("", KIND_32, api, "/items", map).holding(key("fixture-key"));
        add("a held key fills a parameter", keyed, Says::Ready, done);

        // The key is a member of the whole query, beside the constant's.
        let content = &form(URLENCODED)["requestBody"]["content"];
        let mut content = content.clone();
        content[URLENCODED]["schema"]["properties"]["key"] = json!({"type": "string"});
        let operation = json!({
            "parameters": [{"name": "filter", "in": "querystring", "content": content}],
            "security": [{"Key": []}],
            "responses": {"204": {"description": "empty"}}
        });
        let api = describe("3.2.1", "/items", operation);
        let map = json!({"querystring": {"filter": body}});
        let keyed = row("", KIND_32, api, "/items", map).holding(key("fixture-key"));
        add("a held key joins the whole query", keyed, Says::Ready, done);
    }
    check(rows).await;
}

fn key(value: &str) -> Value {
    json!({"credentials": {ORIGIN: {"Key": value}}})
}

/// A call can complete, or another input could, so a preflight must not refuse.
#[tokio::test]
async fn what_the_input_can_repair_is_left_to_the_call() {
    let text = json!({"type": "string"});
    let mut rows = Vec::new();

    // The caller's value is refused, or is one that no stand-in could be.
    let deep = json!({"style": "deepObject", "explode": true, "schema": {"type": "object"}});
    let mut operation = parameter("query", deep);
    operation["parameters"][0]["required"] = json!(true);
    operation["parameters"].as_array_mut().unwrap().push(json!(
        {"name": "w", "in": "query", "schema": text}
    ));
    let api = describe("3.1.2", "/items", operation);
    let map = json!({"query": {"v": "v", "w": {"const": "x"}}});
    let object = row("a required object", KIND_31, api, "/items", map);
    rows.push(
        object
            .takes(r#"{"v": {"a": "1"}}"#)
            .sends("?v%5Ba%5D=1&w=x"),
    );

    // One part of the path is the caller's, so only a call knows the whole path.
    let mut operation = parameter("path", json!({"schema": text}));
    operation["parameters"].as_array_mut().unwrap().push(json!(
        {"name": "w", "in": "path", "required": true, "schema": text}
    ));
    let mut api = describe("3.1.2", "/{v}/{w}", operation);
    api["paths"]["/a/x"] = json!({"post": {"responses": {"204": {"description": "empty"}}}});
    let map = json!({"path": {"v": {"const": "a"}, "w": "w"}});
    let shared = |input| row("", KIND_31, api.clone(), "/{v}/{w}", map.clone()).takes(input);
    // "x" is also the text that stands in for `w`.
    let mut collides = shared(r#"{"w": "x"}"#).refuses("path-concrete-collision");
    collides.name = "the input completes a concrete path".into();
    rows.push(collides.says(Says::Ready));
    let mut other = shared(r#"{"w": "b"}"#).sends("/a/b");
    other.name = "the input completes another path".into();
    rows.push(other);

    // The held key cannot be written, and the caller can give the parameter instead of it.
    let mut operation = parameter("query", json!({"schema": text}));
    operation["security"] = json!([{"Key": []}]);
    operation["parameters"].as_array_mut().unwrap().push(json!(
        {"name": "key", "in": "query", "style": "spaceDelimited", "explode": false,
         "schema": {"type": "array"}}
    ));
    let api = describe("3.1.2", "/items", operation);
    let map = json!({"query": {"v": {"const": "x"}, "key": "key"}});
    let replaced = row("the input replaces a held key", KIND_31, api, "/items", map);
    let replaced = replaced.holding(key("fixture-key"));
    rows.push(replaced.takes(r#"{"key": ["a", "b"]}"#).sends("key=a%20b"));
    check(rows).await;
}

/// Swagger 2.0 constants follow the same rule: the caller's other values do not hide a path
/// that the constants alone complete.
#[tokio::test]
async fn a_swagger_path_of_constants_is_foreseen_beside_a_required_query() {
    let done = json!({"204": {"description": "empty"}});
    let api = json!({
        "swagger": "2.0",
        "info": {"title": "Constants", "version": "1"},
        "host": "example.test",
        "schemes": ["https"],
        "paths": {
            "/items/{v}": {"post": {
                "parameters": [
                    {"name": "q", "in": "query", "required": true, "type": "string"},
                    {"name": "v", "in": "path", "required": true, "type": "string"}
                ],
                "responses": done
            }},
            "/items/mine": {"post": {"responses": done}}
        }
    });
    let map = |v| json!({"path": {"v": {"const": v}}, "query": {"q": "q"}});
    let input = r#"{"q": "1"}"#;
    let path = "/items/{v}";
    check(vec![
        row("collision", KIND_20, api.clone(), path, map("mine"))
            .takes(input)
            .refuses("path-concrete-collision"),
        row("control", KIND_20, api, path, map("yours"))
            .takes(input)
            .sends("/items/yours?q=1"),
    ])
    .await;
}

/// The text that stands in for the caller's value counts toward a limit that a shorter value
/// would meet, so a limit passed beside it is left to the call.
#[tokio::test]
async fn a_limit_passed_beside_a_stand_in_is_left_to_the_call() {
    let text = json!({"type": "string"});
    let operation = json!({
        "parameters": [
            {"name": "q", "in": "query", "required": true, "schema": text},
            {"name": "v", "in": "query", "schema": text}
        ],
        "responses": {"204": {"description": "empty"}}
    });
    let api = describe("3.1.2", "/items", operation);
    let binding = json!({
        "path": "/items", "method": "post",
        "input": {"query": {"q": "q", "v": {"const": "abc"}}}
    });
    let target = format!("{ORIGIN}/items?q=&v=abc");
    let mut options = Options::default();
    options.limits.target_bytes = target.len();
    let seen = wire::Seen::default();
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(wire::host(seen.clone()));
    let request = sdk::request(KIND_31, &sdk::source_data(&api, None), &binding, None);
    let preflight = sdk::checked_preflight(&provider, &request);
    assert!(matches!(preflight, Ok(Preflight::Ready)), "{preflight:?}");
    let (result, _) = sdk::diagnosed(&provider, request, &[r#"{"q": ""}"#]).await;
    result.expect("the shortest call is sent");
    assert_eq!(seen.borrow()[0].target, target);
}
